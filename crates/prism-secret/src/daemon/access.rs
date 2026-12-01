//! Which app may read which secrets.
//!
//! An app is named by its process: "flatpak:<app id>" for a Flatpak, else its executable's
//! path (with the script for an interpreter: "/usr/bin/python3 /home/me/tool.py"), else
//! "comm:<name>" when the executable cannot be read. Prism's own programs (beside
//! prism-secretd, named prism*) are trusted. An app reads the items it created without asking;
//! for others' items the user is asked once per app and collection, and the answer (allow or
//! deny) is kept in the collection itself (meta "app-access", encrypted like the secrets).
//! Closing the card denies this once and asks again next time.
//!
//! This keeps apps that never asked from quietly reading every password. It is not a wall
//! against a hostile program running as the same user, which can imitate an allowed one.

use std::collections::HashMap;
use std::path::Path;
use std::sync::mpsc::{channel, Sender};
use std::sync::Mutex;

use super::*;
use crate::secmem::SecureVec;

const ACCESS: &str = "app-access";
const OWNERS: &str = "owners";
const INTERPRETERS: [&str; 12] = ["python", "python2", "python3", "perl", "ruby", "node", "bash", "sh", "dash", "zsh", "fish", "lua"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct App {
    pub id: String,
    pub name: String,
    pub trusted: bool,
}

impl App {
    pub fn unknown() -> App {
        App { id: "comm:?".into(), name: "An unknown program".into(), trusted: false }
    }
}

fn interpreter(base: &str) -> bool {
    let b = base.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    INTERPRETERS.contains(&base) || INTERPRETERS.contains(&b)
}

/// (id, shown name) of process `pid`.
pub fn app_of_pid(pid: u32) -> (String, String) {
    let proc = format!("/proc/{pid}");
    if let Ok(info) = std::fs::read_to_string(format!("{proc}/root/.flatpak-info")) {
        let mut in_app = false;
        for l in info.lines() {
            let l = l.trim();
            if l.starts_with('[') {
                in_app = l == "[Application]";
            } else if in_app {
                if let Some(n) = l.strip_prefix("name=") {
                    return (format!("flatpak:{n}"), n.to_string());
                }
            }
        }
    }
    let Ok(exe) = std::fs::read_link(format!("{proc}/exe")) else {
        let comm = std::fs::read_to_string(format!("{proc}/comm")).unwrap_or_default().trim().to_string();
        return (format!("comm:{comm}"), comm);
    };
    let exe = exe.to_string_lossy().trim_end_matches(" (deleted)").to_string();
    let base = Path::new(&exe).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    if interpreter(&base) {
        let cmdline = std::fs::read(format!("{proc}/cmdline")).unwrap_or_default();
        let args: Vec<String> = cmdline.split(|b| *b == 0).filter(|a| !a.is_empty()).map(|a| String::from_utf8_lossy(a).to_string()).collect();
        let mut it = args.iter().skip(1);
        while let Some(a) = it.next() {
            if a == "-m" || a == "-c" || a == "-e" {
                // A module, or code given inline (named by its first line only).
                let what = it.next().map(|s| s.lines().next().unwrap_or("").to_string()).unwrap_or_default();
                return (format!("{exe} {a} {what}"), format!("{base} {a} {what}"));
            }
            if a.starts_with('-') {
                continue;
            }
            let script = if Path::new(a).is_absolute() {
                a.clone()
            } else {
                std::fs::read_link(format!("{proc}/cwd")).map(|cwd| cwd.join(a).to_string_lossy().to_string()).unwrap_or_else(|_| a.clone())
            };
            let name = Path::new(&script).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| script.clone());
            return (format!("{exe} {script}"), name);
        }
    }
    (exe, base)
}

/// Prism's own programs: next to prism-secretd and named prism*.
fn trusted(id: &str) -> bool {
    let Some(here) = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)) else { return false };
    let p = Path::new(id);
    p.parent() == Some(here.as_path()) && p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("prism"))
}

/// The app behind bus name `sender` (cached until it leaves the bus).
pub async fn identify(d: &Daemon, conn: &zbus::Connection, sender: &str) -> App {
    if let Some(a) = d.state().apps.get(sender) {
        return a.clone();
    }
    let pid = conn
        .call_method(Some("org.freedesktop.DBus"), "/org/freedesktop/DBus", Some("org.freedesktop.DBus"), "GetConnectionUnixProcessID", &(sender,))
        .await
        .ok()
        .and_then(|m| m.body().deserialize::<u32>().ok());
    let app = match pid {
        Some(pid) => {
            let (id, name) = app_of_pid(pid);
            App { trusted: trusted(&id), id, name }
        }
        None => App::unknown(),
    };
    d.state().apps.insert(sender.to_string(), app.clone());
    app
}

fn lines(k: &Keyring, key: &str) -> Vec<String> {
    k.collection.meta.get(key).map(|v| String::from_utf8_lossy(v).lines().map(str::to_string).collect()).unwrap_or_default()
}

fn set_lines(k: &mut Keyring, key: &str, lines: &[String]) {
    let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
    k.collection.meta.insert(key.to_string(), SecureVec::from_slice(text.as_bytes()));
}

/// The remembered answer for `app` in this keyring: Some(true) allow, Some(false) deny.
pub fn remembered(k: &Keyring, app: &str) -> Option<bool> {
    lines(k, ACCESS).iter().find_map(|l| {
        let mut f = l.splitn(3, '\t');
        let (verdict, id) = (f.next()?, f.next()?);
        (id == app).then_some(verdict == "allow")
    })
}

/// Every remembered answer: (id, name, allowed).
pub fn list(k: &Keyring) -> Vec<(String, String, bool)> {
    lines(k, ACCESS)
        .iter()
        .filter_map(|l| {
            let mut f = l.splitn(3, '\t');
            let (verdict, id, name) = (f.next()?, f.next()?, f.next().unwrap_or(""));
            Some((id.to_string(), name.to_string(), verdict == "allow"))
        })
        .collect()
}

pub fn remember(k: &mut Keyring, app: &App, allow: bool) {
    let mut l: Vec<String> = lines(k, ACCESS).into_iter().filter(|l| l.split('\t').nth(1) != Some(app.id.as_str())).collect();
    l.push(format!("{}\t{}\t{}", if allow { "allow" } else { "deny" }, app.id, app.name.replace(['\t', '\n'], " ")));
    set_lines(k, ACCESS, &l);
}

/// Forget the answer for `id`; true when there was one.
pub fn forget(k: &mut Keyring, id: &str) -> bool {
    let all = lines(k, ACCESS);
    let kept: Vec<String> = all.iter().filter(|l| l.split('\t').nth(1) != Some(id)).cloned().collect();
    let changed = kept.len() != all.len();
    set_lines(k, ACCESS, &kept);
    changed
}

pub fn set_owner(k: &mut Keyring, item: u64, app: &App) {
    let mut l = lines(k, OWNERS);
    l.retain(|x| x.split('\t').next() != Some(item.to_string().as_str()));
    l.push(format!("{item}\t{}", app.id));
    set_lines(k, OWNERS, &l);
}

fn owner(k: &Keyring, item: u64) -> Option<String> {
    let key = item.to_string();
    lines(k, OWNERS).into_iter().find_map(|l| {
        let (i, a) = l.split_once('\t')?;
        (i == key).then(|| a.to_string())
    })
}

#[derive(Debug, PartialEq, Eq)]
pub enum Need {
    Ok,
    Denied,
    Ask,
}

/// May `app` use item `item` of collection `coll`? (Locked collections answer Ok: the caller
/// reports them as locked.)
pub fn check(st: &State, coll: &str, item: u64, app: &App) -> Need {
    if app.trusted || coll == SESSION_COLLECTION {
        return Need::Ok;
    }
    let Some(k) = st.colls.get(coll).and_then(|c| c.open()) else { return Need::Ok };
    if owner(k, item).as_deref() == Some(app.id.as_str()) {
        return Need::Ok;
    }
    match remembered(k, &app.id) {
        Some(true) => Need::Ok,
        Some(false) => Need::Denied,
        None => Need::Ask,
    }
}

/// Requests waiting for the answer to one (collection, app id) question.
type Waiting = HashMap<(String, String), Vec<Sender<bool>>>;
pub static ASKING: Mutex<Option<Waiting>> = Mutex::new(None);

/// Ask the user whether `app` may read collection `coll` (one card for all its waiting
/// requests). Blocks; run it off the executor. True when allowed.
pub fn ask(d: &Daemon, coll: &str, app: &App) -> bool {
    let key = (coll.to_string(), app.id.clone());
    {
        let mut g = ASKING.lock().unwrap_or_else(|e| e.into_inner());
        let map = g.get_or_insert_with(HashMap::new);
        if let Some(waiting) = map.get_mut(&key) {
            let (tx, rx) = channel();
            waiting.push(tx);
            drop(g);
            return rx.recv().unwrap_or(false);
        }
        map.insert(key.clone(), Vec::new());
    }
    let label = d.state().colls.get(coll).map(|c| c.label()).unwrap_or_default();
    let props = [
        ("title", "Keyring access".to_string()),
        ("message", format!("{} wants to read passwords saved in your keyring “{label}”.", app.name)),
        ("description", app.id.clone()),
    ];
    let answer = ask::choose(d.conn(), &props, &["Allow", "Deny"]);
    let allowed = answer == Some(0);
    if let Some(choice) = answer {
        let mut st = d.state();
        if let Some(c) = st.colls.get_mut(coll) {
            if let Some(k) = c.open_mut() {
                remember(k, app, choice == 0);
                if let Err(e) = c.save() {
                    eprintln!("[prism-secretd] saving an access answer: {e}");
                }
            }
        }
    }
    let waiting = ASKING.lock().unwrap_or_else(|e| e.into_inner()).as_mut().and_then(|m| m.remove(&key)).unwrap_or_default();
    for w in waiting {
        let _ = w.send(allowed);
    }
    allowed
}

/// Settle access to `items` (collection, id) for `app`: asks once per collection that needs
/// it. Returns the items it may use.
pub async fn settle(d: &std::sync::Arc<Daemon>, app: &App, items: Vec<(String, u64)>) -> Vec<(String, u64)> {
    let mut asks: Vec<String> = Vec::new();
    {
        let st = d.state();
        for (c, i) in &items {
            if check(&st, c, *i, app) == Need::Ask && !asks.contains(c) {
                asks.push(c.clone());
            }
        }
    }
    for c in asks {
        let (d2, a2) = (d.clone(), app.clone());
        blocking::unblock(move || ask(&d2, &c, &a2)).await;
    }
    let st = d.state();
    items.into_iter().filter(|(c, i)| check(&st, c, *i, app) == Need::Ok).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interpreters() {
        assert!(interpreter("python3") && interpreter("python3.13") && interpreter("bash") && interpreter("node"));
        assert!(!interpreter("firefox") && !interpreter("secret-tool"));
    }

    #[test]
    fn this_process() {
        let (id, name) = app_of_pid(std::process::id());
        assert_eq!(id, std::env::current_exe().unwrap().to_string_lossy());
        assert!(!name.is_empty());
    }

    #[test]
    fn a_script_is_named_by_its_path() {
        let dir = std::env::temp_dir().join(format!("prism-access-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let script = dir.join("tool.sh");
        std::fs::write(&script, "sleep 5\n").unwrap();
        let mut c = std::process::Command::new("bash").arg(&script).current_dir(&dir).spawn().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(200));
        let (id, name) = app_of_pid(c.id());
        let _ = c.kill();
        let _ = c.wait();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(id.ends_with(&format!(" {}", script.display())), "{id}");
        assert_eq!(name, "tool.sh");
    }
}
