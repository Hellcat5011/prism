//! `prism-secretd`: Prism's Secret Service (org.freedesktop.secrets).
//!
//! One collection per file in `$XDG_DATA_HOME/prism/keyring` (`store`), plus the in-memory
//! "session" collection. Objects follow the Secret Service spec: the service at
//! /org/freedesktop/secrets, collections at .../collection/<name> (and at .../aliases/<alias>),
//! items at .../collection/<name>/<id>, sessions and prompts under .../session and .../prompt.
//! Passwords are asked through Prism's prompter (`ask`); the Secret portal backend is `portal`.
//!
//! Method handlers run on zbus's executor and never wait: anything that takes long (asking the
//! user, Argon2) runs on its own thread. The state is one mutex, never held across an await.

mod access;
mod ask;
mod objects;
mod portal;
mod prompt;

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use zbus::zvariant::{OwnedObjectPath, Value};

use crate::dh::AesKey;
use crate::store::{self, Keyring, LockedKeyring, Params};

pub const NAME: &str = "org.freedesktop.secrets";
pub const PORTAL_NAME: &str = "org.freedesktop.impl.portal.desktop.prism.secret";
pub const SERVICE_PATH: &str = "/org/freedesktop/secrets";
pub const COLL_PREFIX: &str = "/org/freedesktop/secrets/collection/";
pub const ALIAS_PREFIX: &str = "/org/freedesktop/secrets/aliases/";
pub const SESSION_PREFIX: &str = "/org/freedesktop/secrets/session/";
pub const PROMPT_PREFIX: &str = "/org/freedesktop/secrets/prompt/";
pub const SESSION_COLLECTION: &str = "session";

pub const IFACE_SERVICE: &str = "org.freedesktop.Secret.Service";
pub const IFACE_COLLECTION: &str = "org.freedesktop.Secret.Collection";
pub const IFACE_ITEM: &str = "org.freedesktop.Secret.Item";

/// Exit status when another program already owns org.freedesktop.secrets.
pub const EXIT_NAME_TAKEN: i32 = 3;

pub enum Data {
    Open(Keyring),
    Locked(LockedKeyring),
}

pub struct Coll {
    /// None for the session collection (memory only).
    pub file: Option<PathBuf>,
    pub data: Data,
}

impl Coll {
    pub fn locked(&self) -> bool {
        matches!(self.data, Data::Locked(_))
    }

    pub fn label(&self) -> String {
        match &self.data {
            Data::Open(k) => k.collection.label.clone(),
            Data::Locked(l) => l.label().to_string(),
        }
    }

    pub fn created(&self) -> u64 {
        match &self.data {
            Data::Open(k) => k.collection.created,
            Data::Locked(l) => l.created(),
        }
    }

    pub fn modified(&self) -> u64 {
        match &self.data {
            Data::Open(k) => k.collection.modified,
            Data::Locked(l) => l.modified(),
        }
    }

    pub fn ids(&self) -> Vec<u64> {
        match &self.data {
            Data::Open(k) => k.collection.items.iter().map(|i| i.id).collect(),
            Data::Locked(l) => l.ids(),
        }
    }

    pub fn search(&self, attrs: &BTreeMap<String, String>) -> Vec<u64> {
        match &self.data {
            Data::Open(k) => k.collection.search(attrs),
            Data::Locked(l) => l.search(attrs),
        }
    }

    pub fn open(&self) -> Option<&Keyring> {
        match &self.data {
            Data::Open(k) => Some(k),
            Data::Locked(_) => None,
        }
    }

    pub fn open_mut(&mut self) -> Option<&mut Keyring> {
        match &mut self.data {
            Data::Open(k) => Some(k),
            Data::Locked(_) => None,
        }
    }

    /// Write an open collection to its file (nothing for the session collection).
    pub fn save(&self) -> Result<(), store::Error> {
        match (&self.file, &self.data) {
            (Some(f), Data::Open(k)) => k.save(f),
            _ => Ok(()),
        }
    }
}

pub struct Session {
    pub owner: String,
    /// None for "plain".
    pub key: Option<AesKey>,
}

pub struct State {
    pub colls: BTreeMap<String, Coll>,
    pub aliases: BTreeMap<String, String>,
    pub sessions: HashMap<String, Session>,
    pub prompts: HashMap<String, prompt::Pending>,
    /// The app behind each bus name seen (until it leaves the bus).
    pub apps: HashMap<String, access::App>,
    /// The unlock cards open (or queued) for each collection, by prompter id: several apps
    /// can ask for the same locked collection at once (while the screen is locked, say), and
    /// every one of their cards closes once it opens.
    pub unlock_cards: HashMap<String, Vec<String>>,
    /// Access answers for unidentified apps, (collection, app id): kept only while their bus
    /// connection lasts (the id ends with "@<unique name>").
    pub transient: HashMap<(String, String), bool>,
    pub counter: u64,
}

impl State {
    pub fn next_id(&mut self) -> u64 {
        self.counter += 1;
        self.counter
    }

    /// The collection a path names (its own path or an alias), and the item id if it is an item.
    pub fn resolve(&self, path: &str) -> Option<(String, Option<u64>)> {
        if let Some(rest) = path.strip_prefix(COLL_PREFIX) {
            let (name, id) = match rest.split_once('/') {
                Some((n, i)) => (n, Some(i.parse::<u64>().ok()?)),
                None => (rest, None),
            };
            let c = self.colls.get(name)?;
            if let Some(id) = id {
                if !c.ids().contains(&id) {
                    return None;
                }
            }
            return Some((name.to_string(), id));
        }
        let alias = path.strip_prefix(ALIAS_PREFIX)?;
        let name = self.alias(alias)?;
        Some((name, None))
    }

    pub fn alias(&self, alias: &str) -> Option<String> {
        if alias == SESSION_COLLECTION {
            return Some(SESSION_COLLECTION.into());
        }
        self.aliases.get(alias).filter(|n| self.colls.contains_key(*n)).cloned()
    }
}

pub struct Daemon {
    pub dir: PathBuf,
    pub params: Params,
    st: Mutex<State>,
    conn: OnceLock<zbus::blocking::Connection>,
}

impl Daemon {
    pub fn state(&self) -> MutexGuard<'_, State> {
        self.st.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn conn(&self) -> &zbus::blocking::Connection {
        self.conn.get().expect("connection set at start")
    }

    pub fn aliases_file(&self) -> PathBuf {
        self.dir.join("aliases")
    }

    pub fn save_aliases(&self, st: &State) -> Result<(), store::Error> {
        let text: String = st.aliases.iter().map(|(a, n)| format!("{a} {n}\n")).collect();
        store::write_atomic(&self.aliases_file(), text.as_bytes())
    }
}

pub fn coll_path(name: &str) -> String {
    format!("{COLL_PREFIX}{name}")
}

pub fn item_path(name: &str, id: u64) -> String {
    format!("{COLL_PREFIX}{name}/{id}")
}

pub fn opath(s: &str) -> OwnedObjectPath {
    OwnedObjectPath::try_from(s.to_string()).expect("paths are built from safe parts")
}

pub fn root() -> OwnedObjectPath {
    opath("/")
}

/// A path component for a new collection labelled `label` ("Work stuff" -> "work_stuff").
pub fn component(label: &str, taken: &BTreeMap<String, Coll>) -> String {
    let mut base: String = label.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '_' }).collect();
    if base.is_empty() || base == SESSION_COLLECTION {
        base = "collection".into();
    }
    let mut name = base.clone();
    let mut n = 1;
    while taken.contains_key(&name) {
        n += 1;
        name = format!("{base}{n}");
    }
    name
}

/// PropertiesChanged for `path` (from any thread).
pub fn props_changed(conn: &zbus::blocking::Connection, path: &str, iface: &str, changed: Vec<(&str, Value<'_>)>) {
    let map: HashMap<&str, Value<'_>> = changed.into_iter().collect();
    let _ = conn.emit_signal(None::<&str>, path, "org.freedesktop.DBus.Properties", "PropertiesChanged", &(iface, map, Vec::<&str>::new()));
}

pub fn signal(conn: &zbus::blocking::Connection, path: &str, iface: &str, member: &str, object: &str) {
    let _ = conn.emit_signal(None::<&str>, path, iface, member, &(opath(object),));
}

/// `$XDG_DATA_HOME/prism/keyring`.
pub fn default_dir() -> PathBuf {
    let base = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(|| {
        let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"));
        home.join(".local/share")
    });
    base.join("prism/keyring")
}

/// Read every `<name>.pkr` (falling back to its `.bak` when it cannot be read).
fn load(dir: &Path) -> (BTreeMap<String, Coll>, BTreeMap<String, String>) {
    let mut colls = BTreeMap::new();
    if let Ok(rd) = std::fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().and_then(|x| x.to_str()) != Some("pkr") {
                continue;
            }
            let Some(name) = p.file_stem().and_then(|s| s.to_str()).map(str::to_string) else { continue };
            if name == SESSION_COLLECTION || name.is_empty() || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') {
                eprintln!("[prism-secretd] skipping {}: not a usable collection name", p.display());
                continue;
            }
            let locked = match LockedKeyring::read(&p) {
                Ok(l) => l,
                Err(e) => match LockedKeyring::read(&store::backup_path(&p)) {
                    Ok(l) => {
                        eprintln!("[prism-secretd] {}: {e}; using its backup", p.display());
                        l
                    }
                    Err(_) => {
                        eprintln!("[prism-secretd] {}: {e}; left alone", p.display());
                        continue;
                    }
                },
            };
            colls.insert(name, Coll { file: Some(p), data: Data::Locked(locked) });
        }
    }
    let mut aliases = BTreeMap::new();
    if let Ok(text) = std::fs::read_to_string(dir.join("aliases")) {
        for l in text.lines() {
            if let Some((a, n)) = l.split_once(' ') {
                aliases.insert(a.to_string(), n.to_string());
            }
        }
    }
    if !aliases.contains_key("default") && colls.contains_key("login") {
        aliases.insert("default".into(), "login".into());
    }
    (colls, aliases)
}

fn session_collection() -> Coll {
    let mut pw = [0u8; 32];
    let _ = getrandom::getrandom(&mut pw);
    let cheap = Params { memory_kib: 64, passes: 1, lanes: 1 };
    let k = Keyring::create("Session", &pw, cheap, store::now()).expect("an in-memory keyring");
    Coll { file: None, data: Data::Open(k) }
}

/// Run until killed. Returns the exit status on failure to start.
pub fn run() -> i32 {
    crate::secmem::harden_process();
    let dir = default_dir();
    let (mut colls, aliases) = load(&dir);
    colls.insert(SESSION_COLLECTION.into(), session_collection());
    let names: Vec<(String, Vec<u64>)> = colls.iter().map(|(n, c)| (n.clone(), c.ids())).collect();
    let alias_names: Vec<String> = aliases.keys().cloned().chain([SESSION_COLLECTION.to_string()]).collect();
    let d = Arc::new(Daemon {
        dir,
        params: Params::DEFAULT,
        st: Mutex::new(State { colls, aliases, sessions: HashMap::new(), prompts: HashMap::new(), apps: HashMap::new(), unlock_cards: HashMap::new(), transient: HashMap::new(), counter: 0 }),
        conn: OnceLock::new(),
    });
    let built = (|| -> zbus::Result<zbus::blocking::Connection> {
        let mut b = zbus::blocking::connection::Builder::session()?
            .serve_at(SERVICE_PATH, objects::ServiceObj { d: d.clone() })?
            .serve_at(SERVICE_PATH, objects::PrismObj { d: d.clone() })?
            .serve_at(portal::PATH, portal::PortalObj { d: d.clone() })?;
        for (name, ids) in &names {
            b = b.serve_at(coll_path(name), objects::CollObj::named(&d, name))?;
            for id in ids {
                b = b.serve_at(item_path(name, *id), objects::ItemObj { d: d.clone(), coll: name.clone(), id: *id })?;
            }
        }
        for a in &alias_names {
            b = b.serve_at(format!("{ALIAS_PREFIX}{a}"), objects::CollObj::alias(&d, a))?;
        }
        b.build()
    })();
    let conn = match built {
        Ok(c) => c,
        Err(e) => {
            eprintln!("[prism-secretd] cannot reach the session bus: {e}");
            return 1;
        }
    };
    let _ = d.conn.set(conn.clone());
    use zbus::fdo::{RequestNameFlags, RequestNameReply};
    match conn.request_name_with_flags(NAME, RequestNameFlags::DoNotQueue.into()) {
        Ok(RequestNameReply::PrimaryOwner) | Ok(RequestNameReply::AlreadyOwner) => {}
        _ => {
            eprintln!("[prism-secretd] another program already provides {NAME}; leaving it alone");
            return EXIT_NAME_TAKEN;
        }
    }
    if conn.request_name_with_flags(PORTAL_NAME, RequestNameFlags::DoNotQueue.into()).is_err() {
        eprintln!("[prism-secretd] could not take {PORTAL_NAME}; the Secret portal is not served");
    }
    {
        let st = d.state();
        let n = st.colls.len() - 1;
        eprintln!("[prism-secretd] serving {n} keyring(s) from {}", d.dir.display());
    }
    if crate::secmem::lock_failures() > 0 {
        eprintln!("[prism-secretd] some secrets could not be locked in memory (RLIMIT_MEMLOCK)");
    }
    prompt::watch_owners(d.clone());
    loop {
        std::thread::park();
    }
}
