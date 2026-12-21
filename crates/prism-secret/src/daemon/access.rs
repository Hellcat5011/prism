//! Which app may read which secrets.
//!
//! An app is named by its process: "flatpak:<app id>" for a Flatpak, else its executable's
//! path (with the script for an interpreter or runtime: "/usr/bin/python3 /home/me/tool.py",
//! "/usr/lib/electron34/electron /usr/lib/element/app.asar"). A process whose executable
//! cannot be read (one that made itself non-dumpable) is "unidentified": the name it gives
//! itself is shown as such, never trusted, and an answer for it lasts only as long as its bus
//! connection (its id carries the connection's unique name). Prism's own programs that use
//! the keyring (`TRUSTED`) are trusted: by their executable (beside prism-secretd, or root's in
//! /usr/bin), or, as they are non-dumpable (prism-lock, prism-ui and the PAM helper keep
//! passwords), by their name, and in both cases only outside any sandbox (`sandboxed`). A
//! sandboxed app cannot leave its sandbox to claim a Prism name; an unsandboxed program of the
//! user's could, but it can read the keyring files and guess at them directly anyway. An app reads
//! the items it created without asking; for others' items the user is asked once per app and
//! collection, and the answer (allow or deny) is kept in the collection itself (meta
//! "app-access", encrypted like the secrets). Closing the card denies this once and asks again
//! next time.
//!
//! `settle` asks; the decision is `permit`, made under the same state lock as the read or
//! change it allows, so a collection that unlocks in between is never read unchecked.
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
const INTERPRETERS: [&str; 20] = [
    "python", "python2", "python3", "pypy", "pypy3", "perl", "ruby", "node", "bash", "sh", "dash", "zsh", "fish", "lua", "php",
    // Runtimes many apps share (Arch's Electron apps all run /usr/lib/electronNN/electron).
    "electron", "gjs", "gjs-console", "java", "qml",
];
/// Prism's programs that use the keyring: prism-lock (unlocks with the screen), prism-ui
/// (Settings: app access, calendar feeds), prismd (reads the calendar feeds), prism-secretd
/// (the PAM helper).
pub const TRUSTED: [&str; 4] = ["prism-lock", "prism-ui", "prismd", "prism-secretd"];
/// The id prefix of a process whose executable could not be read.
pub const UNIDENTIFIED: &str = "unidentified:";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct App {
    pub id: String,
    pub name: String,
    pub trusted: bool,
}

impl App {
    /// A caller whose process could not be found: unidentified, for this connection only.
    pub fn unknown(sender: &str) -> App {
        App { id: format!("{UNIDENTIFIED}?@{sender}"), name: "An unidentified program".into(), trusted: false }
    }

    /// Answers for it are kept in the keyring (not for an unidentified process).
    pub fn persists(&self) -> bool {
        !self.id.starts_with(UNIDENTIFIED)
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
        // Not readable: a non-dumpable process (or another user's). Its comm is whatever it
        // set, so it names nothing: shown in quotes, and the caller makes the id per
        // connection.
        let comm: String = std::fs::read_to_string(format!("{proc}/comm")).unwrap_or_default().trim().chars().filter(|c| !c.is_control()).collect();
        return (format!("{UNIDENTIFIED}{comm}"), format!("An unidentified program calling itself “{comm}”"));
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

/// Prism's own programs (`TRUSTED`): next to prism-secretd, or root's in root's /usr/bin or
/// /usr/local/bin (the package's, when prism-secretd runs from elsewhere), or on NixOS the one
/// the system profile links to.
fn trusted(id: &str) -> bool {
    let p = Path::new(id);
    if !p.file_name().and_then(|n| n.to_str()).is_some_and(|n| TRUSTED.contains(&n)) {
        return false;
    }
    let Some(dir) = p.parent() else { return false };
    let here = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf));
    if here.as_deref() == Some(dir) {
        return true;
    }
    let root_owned = |p: &Path| std::fs::symlink_metadata(p).is_ok_and(|m| std::os::unix::fs::MetadataExt::uid(&m) == 0);
    if (dir == Path::new("/usr/bin") || dir == Path::new("/usr/local/bin")) && root_owned(dir) && root_owned(p) {
        return true;
    }
    // NixOS: the program the system profile (root's) links to, in the read-only store. Only that
    // exact file: anyone can add other files to the store.
    let name = p.file_name().unwrap_or_default();
    ["/run/current-system/sw/bin"].iter().any(|d| {
        std::fs::canonicalize(Path::new(d).join(name)).is_ok_and(|real| real == p && real.starts_with("/nix/store/") && root_owned(&real))
    })
}

/// Process `pid` runs in a sandbox: a PID namespace below prism-secretd's (Flatpak, bubblewrap,
/// containers) or a Flatpak or Snap app's cgroup. Both are readable for a non-dumpable process
/// and cannot be left from inside.
fn sandboxed(pid: u32) -> bool {
    let depth = |p: &str| -> Option<usize> {
        let status = std::fs::read_to_string(format!("/proc/{p}/status")).ok()?;
        status.lines().find_map(|l| l.strip_prefix("NSpid:")).map(|v| v.split_whitespace().count())
    };
    let Some(theirs) = depth(&pid.to_string()) else { return true };
    if depth("self").is_none_or(|ours| theirs > ours) {
        return true;
    }
    let cgroup = std::fs::read_to_string(format!("/proc/{pid}/cgroup")).unwrap_or_default();
    cgroup.lines().any(|l| l.contains("/app-flatpak-") || l.contains("/snap."))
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
            if let Some(comm) = id.strip_prefix(UNIDENTIFIED) {
                let trusted = TRUSTED.contains(&comm) && !sandboxed(pid);
                App { id: format!("{id}@{sender}"), name, trusted }
            } else {
                App { trusted: trusted(&id) && !sandboxed(pid), id, name }
            }
        }
        None => App::unknown(sender),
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

pub fn owner(k: &Keyring, item: u64) -> Option<String> {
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
    /// The collection is locked (or gone): nothing to decide until it opens.
    Locked,
}

/// May `app` use item `item` of collection `coll`?
pub fn check(st: &State, coll: &str, item: u64, app: &App) -> Need {
    let Some(k) = st.colls.get(coll).and_then(|c| c.open()) else { return Need::Locked };
    if app.trusted || coll == SESSION_COLLECTION {
        return Need::Ok;
    }
    if owner(k, item).as_deref() == Some(app.id.as_str()) {
        return Need::Ok;
    }
    let answer = if app.persists() { remembered(k, &app.id) } else { st.transient.get(&(coll.to_string(), app.id.clone())).copied() };
    match answer {
        Some(true) => Need::Ok,
        Some(false) => Need::Denied,
        None => Need::Ask,
    }
}

/// The decision itself, made under the lock the caller then reads or changes the item with:
/// Ok only for `Need::Ok`.
pub fn permit(st: &State, coll: &str, item: u64, app: &App) -> Result<(), PermitError> {
    match check(st, coll, item, app) {
        Need::Ok => Ok(()),
        Need::Locked => Err(PermitError::Locked),
        Need::Denied | Need::Ask => Err(PermitError::Denied),
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum PermitError {
    Locked,
    Denied,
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
        if !app.persists() {
            // Kept for this connection only (dropped when it leaves the bus).
            st.transient.insert((coll.to_string(), app.id.clone()), choice == 0);
        } else if let Some(c) = st.colls.get_mut(coll) {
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

/// Ask the user, once per collection, about the `items` (collection, id) `app` may not use
/// yet. Decides nothing: the caller then checks each item with `permit` under the lock it
/// reads or changes the item with.
pub async fn settle(d: &std::sync::Arc<Daemon>, app: &App, items: &[(String, u64)]) {
    let mut asks: Vec<String> = Vec::new();
    {
        let st = d.state();
        for (c, i) in items {
            if check(&st, c, *i, app) == Need::Ask && !asks.contains(c) {
                asks.push(c.clone());
            }
        }
    }
    for c in asks {
        let (d2, a2) = (d.clone(), app.clone());
        blocking::unblock(move || ask(&d2, &c, &a2)).await;
    }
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
