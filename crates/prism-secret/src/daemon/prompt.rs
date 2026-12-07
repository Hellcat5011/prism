//! Secret Service prompts (unlock, new collection, delete collection) and the bus-name watcher
//! that drops a departed client's sessions and prompts.

use std::sync::Arc;

use zbus::message::Header;
use zbus::zvariant::{OwnedObjectPath, Value};

use super::objects::{announce_lock_state, CollObj, Error, ItemObj};
use super::*;
use crate::secmem::SecureVec;

/// How long after Prompt() (or Dismiss()) its Completed may be sent at the earliest.
const REPLY_FIRST: std::time::Duration = std::time::Duration::from_millis(150);

pub enum Job {
    Unlock { colls: Vec<String>, objects: Vec<OwnedObjectPath> },
    Create { label: String, alias: String },
    Delete { coll: String },
}

pub struct Pending {
    pub owner: String,
    /// Taken when Prompt() starts it.
    pub job: Option<Job>,
    /// The result sent when it is dismissed (libsecret checks its type even then).
    pub empty: fn() -> Value<'static>,
}

impl Job {
    fn empty(&self) -> fn() -> Value<'static> {
        match self {
            Job::Unlock { .. } => || Value::from(Vec::<OwnedObjectPath>::new()),
            Job::Create { .. } => || Value::from(root()),
            Job::Delete { .. } => || Value::from(""),
        }
    }
}

pub async fn create(d: &Arc<Daemon>, conn: &zbus::Connection, owner: &str, job: Job) -> Result<OwnedObjectPath, Error> {
    let path = {
        let mut st = d.state();
        let path = format!("{PROMPT_PREFIX}{}", st.next_id());
        let empty = job.empty();
        st.prompts.insert(path.clone(), Pending { owner: owner.to_string(), job: Some(job), empty });
        path
    };
    conn.object_server().at(path.as_str(), PromptObj { d: d.clone(), path: path.clone() }).await?;
    Ok(opath(&path))
}

pub struct PromptObj {
    d: Arc<Daemon>,
    path: String,
}

#[zbus::interface(name = "org.freedesktop.Secret.Prompt")]
impl PromptObj {
    async fn prompt(&self, window_id: String, #[zbus(header)] hdr: Header<'_>) -> Result<(), Error> {
        let _ = window_id;
        let caller = hdr.sender().map(|s| s.to_string()).unwrap_or_default();
        let job = {
            let mut st = self.d.state();
            let p = st.prompts.get_mut(&self.path).filter(|p| p.owner == caller).ok_or_else(|| Error::NoSuchObject("no such prompt for this caller".into()))?;
            p.job.take().ok_or_else(|| Error::NoSuchObject("the prompt is already running".into()))?
        };
        let d = self.d.clone();
        let path = self.path.clone();
        let started = std::time::Instant::now();
        std::thread::Builder::new()
            .name("prism-secret-prompt".into())
            .spawn(move || {
                let (dismissed, result) = run(&d, job);
                // libsecret ignores a Completed that arrives before Prompt()'s reply; a prompt
                // answered at once (no prompter, dismissed) must not overtake it.
                if let Some(wait) = REPLY_FIRST.checked_sub(started.elapsed()) {
                    std::thread::sleep(wait);
                }
                finish(&d, &path, dismissed, result);
            })
            .map_err(|e| Error::ZBus(zbus::Error::Failure(e.to_string())))?;
        Ok(())
    }

    async fn dismiss(&self, #[zbus(header)] hdr: Header<'_>) -> Result<(), Error> {
        let caller = hdr.sender().map(|s| s.to_string()).unwrap_or_default();
        if !self.d.state().prompts.get(&self.path).is_some_and(|p| p.owner == caller) {
            return Err(Error::NoSuchObject("no such prompt for this caller".into()));
        }
        let d = self.d.clone();
        let path = self.path.clone();
        // From a thread, after the reply: finishing removes this object.
        std::thread::spawn(move || {
            std::thread::sleep(REPLY_FIRST);
            finish(&d, &path, true, None)
        });
        Ok(())
    }

    #[zbus(signal)]
    async fn completed(emitter: &zbus::object_server::SignalEmitter<'_>, dismissed: bool, result: Value<'_>) -> zbus::Result<()>;
}

/// Send Completed once and drop the prompt (dismissed: the job's empty result).
fn finish(d: &Daemon, path: &str, dismissed: bool, result: Option<Value<'_>>) {
    let Some(p) = d.state().prompts.remove(path) else { return };
    let result = match result {
        Some(r) if !dismissed => r,
        _ => (p.empty)(),
    };
    let conn = d.conn();
    let _ = conn.emit_signal(None::<&str>, path, "org.freedesktop.Secret.Prompt", "Completed", &(dismissed, result));
    let _ = conn.object_server().remove::<PromptObj, _>(path);
}

/// Do a prompt's work: (dismissed, result; None when dismissed).
pub fn run(d: &Arc<Daemon>, job: Job) -> (bool, Option<Value<'static>>) {
    match job {
        Job::Unlock { colls, objects } => {
            for name in &colls {
                if !unlock_asking(d, name) {
                    return (true, None);
                }
            }
            let st = d.state();
            let unlocked: Vec<OwnedObjectPath> = objects.into_iter().filter(|o| st.resolve(o.as_str()).is_some_and(|(n, _)| !st.colls[&n].locked())).collect();
            (false, Some(Value::from(unlocked)))
        }
        Job::Create { label, alias } => match create_asking(d, &label, &alias) {
            Some(name) => (false, Some(Value::from(opath(&coll_path(&name))))),
            None => (true, None),
        },
        Job::Delete { coll } => {
            let (label, file) = {
                let st = d.state();
                let c = st.colls.get(&coll);
                (c.map(|c| c.label()).unwrap_or_default(), c.and_then(|c| c.file.as_ref()).map(|f| f.display().to_string()).unwrap_or_default())
            };
            // Says what happens: the file is set aside (still locked with its password), not
            // destroyed, so a mistaken delete can be undone.
            let props = [
                ("title", "Delete keyring".to_string()),
                ("message", format!("Delete the keyring “{label}”?")),
                ("description", format!("Apps no longer see its passwords. Its file is kept aside, still locked with its password, as {file}.deleted-<time>; remove that file to delete it for good.")),
                ("continue", "Delete".to_string()),
            ];
            if !ask::confirm(d.conn(), &props) {
                return (true, None);
            }
            delete(d, &coll);
            (false, Some(Value::from("")))
        }
    }
}

/// Ask for `name`'s password until it opens or the user gives up. True when unlocked.
pub fn unlock_asking(d: &Daemon, name: &str) -> bool {
    let mut warning = String::new();
    let id = format!("unlock-{name}-{}", d.state().next_id());
    let mut asked = false;
    loop {
        let label = match d.state().colls.get(name) {
            Some(c) if !c.locked() => {
                if asked {
                    ask::done(d.conn(), &id);
                }
                return true;
            }
            Some(c) => c.label(),
            None => return false,
        };
        let props = [
            ("title", "Unlock keyring".to_string()),
            ("message", "Authentication required".to_string()),
            ("description", format!("An application wants access to the keyring “{label}”, but it is locked.")),
            ("warning", warning.clone()),
            ("continue", "Unlock".to_string()),
            ("id", id.clone()),
        ];
        asked = true;
        d.state().unlock_cards.entry(name.to_string()).or_default().push(id.clone());
        let answer = ask::password(d.conn(), &props, false);
        {
            let mut st = d.state();
            if let Some(ids) = st.unlock_cards.get_mut(name) {
                ids.retain(|i| *i != id);
                if ids.is_empty() {
                    st.unlock_cards.remove(name);
                }
            }
        }
        match answer {
            // Closed: by the user, or because the keyring opened meanwhile (the lock screen).
            ask::Answer::Dismissed => return d.state().colls.get(name).is_some_and(|c| !c.locked()),
            ask::Answer::Secret(pw) => {
                if try_unlock(d, name, &pw) {
                    ask::done(d.conn(), &id);
                    return true;
                }
                warning = "The password was incorrect".into();
            }
        }
    }
}

/// Unlock `name` with `pw` (Argon2 runs without the state lock). Falls back to the backup when
/// the file turns out damaged, keeping the damaged one aside.
pub fn try_unlock(d: &Daemon, name: &str, pw: &[u8]) -> bool {
    let (bytes, file) = {
        let st = d.state();
        let Some(c) = st.colls.get(name) else { return false };
        match &c.data {
            Data::Open(_) => return true,
            Data::Locked(l) => (l.bytes().to_vec(), c.file.clone()),
        }
    };
    let opened = match LockedKeyring::parse(bytes).and_then(|l| l.unlock(pw)) {
        Ok(k) => Some((k, false)),
        Err(store::Error::Corrupt) => {
            let bak = file.as_deref().map(store::backup_path);
            match bak.as_deref().map(LockedKeyring::read).and_then(Result::ok).map(|l| l.unlock(pw)) {
                Some(Ok(k)) => {
                    eprintln!("[prism-secretd] {name}: the keyring file is damaged; restored its backup");
                    Some((k, true))
                }
                _ => {
                    eprintln!("[prism-secretd] {name}: the keyring file is damaged and has no usable backup");
                    None
                }
            }
        }
        Err(_) => None,
    };
    let Some((k, restored)) = opened else { return false };
    {
        let mut st = d.state();
        let Some(c) = st.colls.get_mut(name) else { return false };
        if c.locked() {
            c.data = Data::Open(k);
            if restored {
                if let Some(f) = &c.file {
                    let mut aside = f.as_os_str().to_owned();
                    aside.push(format!(".damaged-{}", store::now()));
                    let _ = std::fs::rename(f, aside);
                }
                if let Err(e) = c.save() {
                    eprintln!("[prism-secretd] {name}: saving the restored keyring: {e}");
                }
            }
        }
    }
    announce_lock_state(d, name, false);
    // Unlock cards still open or queued for it (other apps', or behind the lock screen) have
    // nothing left to ask.
    let cards = d.state().unlock_cards.get(name).cloned().unwrap_or_default();
    for id in cards {
        ask::done(d.conn(), &id);
    }
    true
}

/// Ask for a new password and create a collection. Returns its name.
pub fn create_asking(d: &Arc<Daemon>, label: &str, alias: &str) -> Option<String> {
    let shown = if label.is_empty() { "Login" } else { label };
    let props = [
        ("title", "New keyring".to_string()),
        ("message", format!("Choose a password for the new keyring “{shown}”")),
        (
            "description",
            "An application wants to store passwords in a new keyring. The password you choose here unlocks it.".to_string(),
        ),
        ("new", "true".to_string()),
        ("continue", "Create".to_string()),
        ("id", format!("create-{}", d.state().next_id())),
    ];
    let pw = match ask::password(d.conn(), &props, true) {
        ask::Answer::Secret(pw) => pw,
        ask::Answer::Dismissed => return None,
    };
    let made = create_with_password(d, shown, alias, &pw);
    ask::done(d.conn(), &props[5].1);
    made
}

pub fn create_with_password(d: &Arc<Daemon>, label: &str, alias: &str, pw: &SecureVec) -> Option<String> {
    let k = match Keyring::create(label, pw, d.params, store::now()) {
        Ok(k) => k,
        Err(e) => {
            eprintln!("[prism-secretd] creating a keyring: {e}");
            return None;
        }
    };
    let name = {
        let mut st = d.state();
        let name = if alias == "default" && !st.colls.contains_key("login") { "login".to_string() } else { component(label, &st.colls) };
        let file = d.dir.join(format!("{name}.pkr"));
        let c = Coll { file: Some(file), data: Data::Open(k) };
        if let Err(e) = c.save() {
            eprintln!("[prism-secretd] saving the new keyring: {e}");
            return None;
        }
        st.colls.insert(name.clone(), c);
        if !alias.is_empty() && alias != SESSION_COLLECTION {
            st.aliases.insert(alias.to_string(), name.clone());
            if let Err(e) = d.save_aliases(&st) {
                eprintln!("[prism-secretd] saving aliases: {e}");
            }
        }
        name
    };
    let conn = d.conn();
    let server = conn.object_server();
    let _ = server.at(coll_path(&name), CollObj::named(d, &name));
    if !alias.is_empty() && alias != SESSION_COLLECTION {
        let _ = server.remove::<CollObj, _>(format!("{ALIAS_PREFIX}{alias}"));
        let _ = server.at(format!("{ALIAS_PREFIX}{alias}"), CollObj::alias(d, alias));
    }
    signal(conn, SERVICE_PATH, IFACE_SERVICE, "CollectionCreated", &coll_path(&name));
    let all: Vec<OwnedObjectPath> = d.state().colls.keys().map(|n| opath(&coll_path(n))).collect();
    props_changed(conn, SERVICE_PATH, IFACE_SERVICE, vec![("Collections", Value::from(all))]);
    Some(name)
}

/// Remove a collection: its file is set aside (`.deleted-<time>`), never overwritten.
fn delete(d: &Daemon, name: &str) {
    let (ids, aliases) = {
        let mut st = d.state();
        let Some(c) = st.colls.remove(name) else { return };
        if let Some(f) = &c.file {
            let mut aside = f.as_os_str().to_owned();
            aside.push(format!(".deleted-{}", store::now()));
            let _ = std::fs::rename(f, aside);
            let _ = std::fs::remove_file(store::backup_path(f));
        }
        let aliases: Vec<String> = st.aliases.iter().filter(|(_, n)| *n == name).map(|(a, _)| a.clone()).collect();
        for a in &aliases {
            st.aliases.remove(a);
        }
        let _ = d.save_aliases(&st);
        (c.ids(), aliases)
    };
    let conn = d.conn();
    let server = conn.object_server();
    for id in ids {
        let _ = server.remove::<ItemObj, _>(item_path(name, id));
    }
    let _ = server.remove::<CollObj, _>(coll_path(name));
    for a in aliases {
        let _ = server.remove::<CollObj, _>(format!("{ALIAS_PREFIX}{a}"));
    }
    signal(conn, SERVICE_PATH, IFACE_SERVICE, "CollectionDeleted", &coll_path(name));
    let all: Vec<OwnedObjectPath> = d.state().colls.keys().map(|n| opath(&coll_path(n))).collect();
    props_changed(conn, SERVICE_PATH, IFACE_SERVICE, vec![("Collections", Value::from(all))]);
}

/// Drop the sessions and prompts of clients that leave the bus.
pub fn watch_owners(d: Arc<Daemon>) {
    std::thread::Builder::new()
        .name("prism-secret-owners".into())
        .spawn(move || {
            let conn = d.conn().clone();
            let rule = zbus::MatchRule::builder()
                .msg_type(zbus::message::Type::Signal)
                .sender("org.freedesktop.DBus")
                .and_then(|b| b.interface("org.freedesktop.DBus"))
                .and_then(|b| b.member("NameOwnerChanged"))
                .map(|b| b.build());
            let Ok(rule) = rule else { return };
            let Ok(it) = zbus::blocking::MessageIterator::for_match_rule(rule, &conn, Some(256)) else {
                eprintln!("[prism-secretd] cannot follow clients leaving the bus");
                return;
            };
            for msg in it.flatten() {
                let Ok((name, _old, new)) = msg.body().deserialize::<(String, String, String)>() else { continue };
                if !new.is_empty() || !name.starts_with(':') {
                    continue;
                }
                let (sessions, prompts) = {
                    let mut st = d.state();
                    let sessions: Vec<String> = st.sessions.iter().filter(|(_, s)| s.owner == name).map(|(p, _)| p.clone()).collect();
                    for s in &sessions {
                        st.sessions.remove(s);
                    }
                    let prompts: Vec<String> = st.prompts.iter().filter(|(_, p)| p.owner == name).map(|(p, _)| p.clone()).collect();
                    st.apps.remove(&name);
                    let tail = format!("@{name}");
                    st.transient.retain(|(_, app), _| !app.ends_with(&tail));
                    (sessions, prompts)
                };
                for s in sessions {
                    let _ = conn.object_server().remove::<objects::SessionObj, _>(s.as_str());
                }
                for p in prompts {
                    finish(&d, &p, true, None);
                }
            }
        })
        .ok();
}

/// Re-wrap every saved collection that opens with `old` under `new` (Argon2 runs without the
/// state lock). A collection that changed meanwhile is read again (at most three times, then
/// left as it is). Returns how many changed.
pub fn change_password(d: &Daemon, old: &[u8], new: &[u8]) -> u32 {
    let names: Vec<String> = d.state().colls.iter().filter(|(_, c)| c.file.is_some()).map(|(n, _)| n.clone()).collect();
    let mut changed = 0;
    for name in names {
        for _attempt in 0..3 {
            match change_one(d, &name, old, new) {
                Change::Done => {
                    changed += 1;
                    break;
                }
                Change::Skip => break,
                Change::Retry => continue,
            }
        }
    }
    eprintln!("[prism-secretd] login password changed: {changed} keyring(s) follow it");
    changed
}

enum Change {
    Done,
    /// Does not open with the old password, or could not be saved.
    Skip,
    /// Locked or unlocked meanwhile: what was re-keyed may be older than what it holds now.
    Retry,
}

fn change_one(d: &Daemon, name: &str, old: &[u8], new: &[u8]) -> Change {
    // The current bytes, whether open or locked: opened with the old password here.
    let (bytes, was_open) = {
        let st = d.state();
        let Some(c) = st.colls.get(name) else { return Change::Skip };
        match &c.data {
            Data::Open(k) => match k.to_bytes() {
                Ok(b) => (b, true),
                Err(_) => return Change::Skip,
            },
            Data::Locked(l) => (l.bytes().to_vec(), false),
        }
    };
    let Ok(mut k) = LockedKeyring::parse(bytes.clone()).and_then(|l| l.unlock(old)) else { return Change::Skip };
    if k.change_password(new, d.params).is_err() {
        return Change::Skip;
    }
    let mut st = d.state();
    let Some(c) = st.colls.get_mut(name) else { return Change::Skip };
    let Some(file) = c.file.clone() else { return Change::Skip };
    match &mut c.data {
        // Still open: keep what it holds now (it may have changed while Argon2 ran) and take
        // over only the new keys.
        Data::Open(cur) if was_open => {
            let before = cur.keys_snapshot();
            cur.take_keys_from(&k);
            if let Err(e) = cur.save_replacing_backup(&file) {
                eprintln!("[prism-secretd] {name}: saving the new password: {e}");
                cur.restore_keys(before);
                return Change::Skip;
            }
            Change::Done
        }
        // Still locked with the same bytes: what was re-keyed is what it holds.
        Data::Locked(l) if !was_open && l.bytes() == bytes.as_slice() => {
            let locked = match k.to_bytes().and_then(LockedKeyring::parse) {
                Ok(l) => l,
                Err(e) => {
                    eprintln!("[prism-secretd] {name}: {e}");
                    return Change::Skip;
                }
            };
            if let Err(e) = store::write_atomic(&file, locked.bytes()) {
                eprintln!("[prism-secretd] {name}: saving the new password: {e}");
                return Change::Skip;
            }
            store::retire_backup(&file);
            c.data = Data::Locked(locked);
            Change::Done
        }
        _ => Change::Retry,
    }
}
