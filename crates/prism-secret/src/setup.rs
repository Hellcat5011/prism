//! Switching a user to Prism's keyring and back (Settings > System > Use Prism's Keyring).
//!
//! On: every collection of the running keyring (gnome-keyring) is read over the bus (a DH
//! session; locked ones are unlocked through their own prompt) and written to Prism's files
//! with the password the user chose; then prism-secretd gets its user unit, D-Bus activation
//! (in ~/.local/share/dbus-1/services, which comes before the system's) and the Secret portal,
//! gnome-keyring's units are stopped and masked, and prism-secretd is started. Off undoes exactly
//! what the state file (`$XDG_STATE_HOME/prism/keyring-switch`) recorded, and can copy the
//! passwords back into gnome-keyring first. Prism's keyring files stay where they are.
//!
//! Any other keyring (KeePassXC, KWallet...) is never touched: switching on refuses while it
//! owns org.freedesktop.secrets.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use zbus::blocking::Connection;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

use crate::dh::{AesKey, Dh, Group};
use crate::secmem::SecureVec;
use crate::store::{self, Keyring, LockedKeyring, Params};

const SVC: &str = "org.freedesktop.secrets";
const SP: &str = "/org/freedesktop/secrets";
const SI: &str = "org.freedesktop.Secret.Service";
const UNIT: &str = "prism-secretd.service";
const GNOME_UNITS: [&str; 2] = ["gnome-keyring-daemon.socket", "gnome-keyring-daemon.service"];
const PORTAL_NAME: &str = "org.freedesktop.impl.portal.desktop.prism.secret";
const MARK: &str = "# prism-keyring:";
const OFF: &str = "#prism-keyring-off# ";

/// Who provides org.freedesktop.secrets now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Provider {
    Nothing,
    Prism,
    GnomeKeyring(u32),
    Other(String),
}

impl Provider {
    pub fn describe(&self) -> String {
        match self {
            Provider::Nothing => "no keyring is running".into(),
            Provider::Prism => "Prism's keyring".into(),
            Provider::GnomeKeyring(_) => "gnome-keyring".into(),
            Provider::Other(n) => n.clone(),
        }
    }
}

/// Who owns org.freedesktop.secrets.
///
/// Prism's keyring is told by its name (`comm`: readable even for a process that is not
/// dumpable, as prism-secretd is, but any process can set it) and, where the user's systemd
/// knows prism-secretd.service, by being that unit's main process: the lock screen and the PAM
/// helper send the login password to it, so a program that only calls itself prism-secretd
/// must not pass.
pub fn provider(conn: &Connection) -> Provider {
    let dbus = |m: &str| conn.call_method(Some("org.freedesktop.DBus"), "/org/freedesktop/DBus", Some("org.freedesktop.DBus"), m, &(SVC,));
    let Ok(pid) = dbus("GetConnectionUnixProcessID").and_then(|r| r.body().deserialize::<u32>()) else { return Provider::Nothing };
    let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default().trim().to_string();
    // NixOS runs it through a wrapper: ".gnome-keyring-daemon-wrapped" (comm ".gnome-keyring-").
    if comm.trim_start_matches('.').starts_with("gnome-keyring") {
        Provider::GnomeKeyring(pid)
    } else if comm == "prism-secretd" {
        match unit_main_pid(conn) {
            // No unit (no systemd, or not switched on through it): the name is all there is.
            None => Provider::Prism,
            Some(main) if main == pid => Provider::Prism,
            Some(_) => Provider::Other(format!("a program calling itself prism-secretd (pid {pid}) that is not {UNIT}")),
        }
    } else {
        let exe = std::fs::read_link(format!("/proc/{pid}/exe")).ok().and_then(|p| p.file_name().map(|n| n.to_string_lossy().to_string()));
        Provider::Other(exe.unwrap_or(comm))
    }
}

/// The main process of the user's prism-secretd.service (0 while it is not running), or None
/// when the user's systemd is not on this bus or has no such unit.
fn unit_main_pid(conn: &Connection) -> Option<u32> {
    const SD: &str = "org.freedesktop.systemd1";
    let unit: OwnedObjectPath = conn
        .call_method(Some(SD), "/org/freedesktop/systemd1", Some("org.freedesktop.systemd1.Manager"), "LoadUnit", &(UNIT,))
        .ok()?
        .body()
        .deserialize()
        .ok()?;
    let prop = |iface: &str, name: &str| -> Option<OwnedValue> {
        conn.call_method(Some(SD), unit.as_str(), Some("org.freedesktop.DBus.Properties"), "Get", &(iface, name)).ok()?.body().deserialize().ok()
    };
    let state = prop("org.freedesktop.systemd1.Unit", "LoadState").and_then(|v| String::try_from(v).ok())?;
    if state != "loaded" {
        return None;
    }
    prop("org.freedesktop.systemd1.Service", "MainPID").and_then(|v| u32::try_from(v).ok())
}

// ── Reading and writing a keyring over the bus ──────────────────────────

pub struct SnapItem {
    pub label: String,
    pub attributes: BTreeMap<String, String>,
    pub content_type: String,
    pub secret: SecureVec,
    pub created: u64,
    pub modified: u64,
}

pub struct SnapColl {
    pub label: String,
    pub created: u64,
    /// The collection the "default" alias points at.
    pub default: bool,
    pub items: Vec<SnapItem>,
}

#[derive(Default)]
pub struct Snapshot {
    pub collections: Vec<SnapColl>,
}

impl Snapshot {
    pub fn items(&self) -> usize {
        self.collections.iter().map(|c| c.items.len()).sum()
    }
}

fn call<B, R>(conn: &Connection, path: &str, iface: &str, method: &str, body: &B) -> Result<R, String>
where
    B: serde::Serialize + zbus::zvariant::DynamicType,
    R: for<'a> serde::Deserialize<'a> + zbus::zvariant::Type,
{
    conn.call_method(Some(SVC), path, Some(iface), method, body).and_then(|m| m.body().deserialize::<R>()).map_err(|e| format!("{method}: {e}"))
}

fn get<T: TryFrom<OwnedValue>>(conn: &Connection, path: &str, iface: &str, name: &str) -> Result<T, String> {
    let v: OwnedValue = call(conn, path, "org.freedesktop.DBus.Properties", "Get", &(iface, name))?;
    T::try_from(v).map_err(|_| format!("{name} has an unexpected type"))
}

/// An encrypted session with the running keyring.
fn open_session(conn: &Connection) -> Result<(OwnedObjectPath, AesKey), String> {
    let dh = Dh::new(Group::Ietf1024);
    let (out, path): (OwnedValue, OwnedObjectPath) = call(conn, SP, SI, "OpenSession", &("dh-ietf1024-sha256-aes128-cbc-pkcs7", Value::from(dh.public())))?;
    let peer: Vec<u8> = Vec::try_from(out).map_err(|_| "the keyring answered the key exchange oddly".to_string())?;
    let key = dh.derive(&peer).ok_or("the keyring's public key is not usable")?;
    Ok((path, key))
}

/// Run a prompt and wait (up to `limit`) for it. True when it completed, false when dismissed.
fn prompt(conn: &Connection, path: &OwnedObjectPath, limit: Duration) -> Result<bool, String> {
    if path.as_str() == "/" {
        return Ok(true);
    }
    let rule = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .path(path.as_str())
        .and_then(|b| b.member("Completed"))
        .map_err(|e| e.to_string())?
        .build();
    let mut it = zbus::blocking::MessageIterator::for_match_rule(rule, conn, Some(4)).map_err(|e| e.to_string())?;
    let _: () = call(conn, path.as_str(), "org.freedesktop.Secret.Prompt", "Prompt", &("",))?;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        if let Some(Ok(m)) = it.next() {
            let _ = tx.send(m.body().deserialize::<(bool, OwnedValue)>().map(|(d, _)| !d).unwrap_or(false));
        }
    });
    rx.recv_timeout(limit).map_err(|_| "nobody answered the keyring's prompt".to_string())
}

/// Unlock collection `path` through the keyring's own prompt; true when it is unlocked.
pub fn unlock(conn: &Connection, path: &OwnedObjectPath, limit: Duration) -> Result<bool, String> {
    if !get::<bool>(conn, path.as_str(), "org.freedesktop.Secret.Collection", "Locked")? {
        return Ok(true);
    }
    let (_, p): (Vec<OwnedObjectPath>, OwnedObjectPath) = call(conn, SP, SI, "Unlock", &(vec![path.clone()],))?;
    if !prompt(conn, &p, limit)? {
        return Ok(false);
    }
    Ok(!get::<bool>(conn, path.as_str(), "org.freedesktop.Secret.Collection", "Locked")?)
}

/// Every item of every collection (but the session one) of the running keyring. Locked
/// collections are unlocked through the keyring's own prompt; one left locked is an error.
pub fn read_all(conn: &Connection, prompt_limit: Duration) -> Result<Snapshot, String> {
    let (session, key) = open_session(conn)?;
    let default: OwnedObjectPath = call(conn, SP, SI, "ReadAlias", &("default",))?;
    let colls: Vec<OwnedObjectPath> = get(conn, SP, SI, "Collections")?;
    let mut snap = Snapshot::default();
    for c in colls {
        if c.as_str().ends_with("/session") {
            continue;
        }
        let label: String = get(conn, c.as_str(), "org.freedesktop.Secret.Collection", "Label").unwrap_or_default();
        if !unlock(conn, &c, prompt_limit)? {
            return Err(format!("the keyring “{label}” stayed locked"));
        }
        let created: u64 = get(conn, c.as_str(), "org.freedesktop.Secret.Collection", "Created").unwrap_or(0);
        let items: Vec<OwnedObjectPath> = get(conn, c.as_str(), "org.freedesktop.Secret.Collection", "Items")?;
        let secrets: HashMap<OwnedObjectPath, (OwnedObjectPath, Vec<u8>, Vec<u8>, String)> = call(conn, SP, SI, "GetSecrets", &(items.clone(), session.clone()))?;
        let mut out = Vec::with_capacity(items.len());
        for i in items {
            let Some(s) = secrets.get(&i) else { return Err(format!("the keyring did not give the secret of {i}")) };
            let secret = key.decrypt(&s.1, &s.2).ok_or_else(|| format!("the secret of {i} did not decrypt"))?;
            let p = |n: &str| get::<OwnedValue>(conn, i.as_str(), "org.freedesktop.Secret.Item", n);
            let attributes: HashMap<String, String> = p("Attributes").and_then(|v| HashMap::try_from(v).map_err(|_| "attributes".to_string()))?;
            out.push(SnapItem {
                label: p("Label").ok().and_then(|v| String::try_from(v).ok()).unwrap_or_default(),
                attributes: attributes.into_iter().collect(),
                content_type: s.3.clone(),
                secret,
                created: p("Created").ok().and_then(|v| u64::try_from(v).ok()).unwrap_or(0),
                modified: p("Modified").ok().and_then(|v| u64::try_from(v).ok()).unwrap_or(0),
            });
        }
        snap.collections.push(SnapColl { label, created, default: c == default, items: out });
    }
    let _: Result<(), String> = call(conn, session.as_str(), "org.freedesktop.Secret.Session", "Close", &());
    Ok(snap)
}

/// Store every item of `snap` in the running keyring's default collection (made through its
/// prompt when missing), replacing items with the same attributes. Returns how many.
pub fn write_all(conn: &Connection, snap: &Snapshot, prompt_limit: Duration) -> Result<usize, String> {
    if snap.items() == 0 {
        return Ok(0);
    }
    let mut default: OwnedObjectPath = call(conn, SP, SI, "ReadAlias", &("default",))?;
    if default.as_str() == "/" {
        let props: HashMap<&str, Value> = HashMap::from([("org.freedesktop.Secret.Collection.Label", Value::from("Login"))]);
        let (path, p): (OwnedObjectPath, OwnedObjectPath) = call(conn, SP, SI, "CreateCollection", &(props, "default"))?;
        if path.as_str() == "/" && !prompt(conn, &p, prompt_limit)? {
            return Err("the keyring was not created".into());
        }
        default = call(conn, SP, SI, "ReadAlias", &("default",))?;
        if default.as_str() == "/" {
            return Err("the keyring has no default collection".into());
        }
    }
    if !unlock(conn, &default, prompt_limit)? {
        return Err("the keyring stayed locked".into());
    }
    let (session, key) = open_session(conn)?;
    let mut n = 0;
    for c in &snap.collections {
        for i in &c.items {
            let (iv, ct) = key.encrypt(&i.secret);
            let attrs: HashMap<&str, &str> = i.attributes.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
            let props: HashMap<&str, Value> =
                HashMap::from([("org.freedesktop.Secret.Item.Label", Value::from(i.label.as_str())), ("org.freedesktop.Secret.Item.Attributes", Value::from(attrs))]);
            let _: (OwnedObjectPath, OwnedObjectPath) =
                call(conn, default.as_str(), "org.freedesktop.Secret.Collection", "CreateItem", &(props, (session.clone(), iv.to_vec(), ct, i.content_type.as_str()), true))?;
            n += 1;
        }
    }
    let _: Result<(), String> = call(conn, session.as_str(), "org.freedesktop.Secret.Session", "Close", &());
    Ok(n)
}

// ── Writing Prism's files ───────────────────────────────────────────────

fn file_name(label: &str, taken: &HashSet<String>) -> String {
    let mut base: String = label.chars().map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '_' }).collect();
    if base.is_empty() || base == "session" {
        base = "collection".into();
    }
    let mut name = base.clone();
    let mut n = 1;
    while taken.contains(&name) {
        n += 1;
        name = format!("{base}{n}");
    }
    name
}

/// Write `snap` into Prism's keyring files in `dir`, all protected by `password`. The default
/// collection becomes "login". A keyring Prism already has there (switched on before) is
/// opened with the same password and the items are merged into it (the newer of two items
/// with the same attributes wins). Returns the number of items written.
pub fn write_files(dir: &Path, snap: &Snapshot, password: &[u8], params: Params) -> Result<usize, String> {
    let mut taken: HashSet<String> = HashSet::new();
    let mut plan: Vec<(String, &SnapColl)> = Vec::new();
    if let Some(d) = snap.collections.iter().find(|c| c.default) {
        taken.insert("login".into());
        plan.push(("login".into(), d));
    }
    for c in snap.collections.iter().filter(|c| !c.default) {
        let n = file_name(&c.label, &taken);
        taken.insert(n.clone());
        plan.push((n, c));
    }
    if plan.is_empty() {
        // Nothing to bring: an empty login keyring, so apps have somewhere to store.
        plan.push(("login".into(), &EMPTY_LOGIN));
    }
    // Open (or make) every keyring first, so a wrong password changes nothing.
    let mut out: Vec<(PathBuf, Keyring)> = Vec::new();
    for (name, c) in &plan {
        let path = dir.join(format!("{name}.pkr"));
        let k = if path.exists() {
            LockedKeyring::read(&path).and_then(|l| l.unlock(password)).map_err(|e| match e {
                store::Error::WrongPassword => format!("Prism already has a keyring “{name}” with a different password"),
                e => format!("{}: {e}", path.display()),
            })?
        } else {
            let label = if c.label.is_empty() { "Login" } else { c.label.as_str() };
            let created = if c.created > 0 { c.created } else { store::now() };
            Keyring::create(label, password, params, created).map_err(|e| e.to_string())?
        };
        out.push((path, k));
    }
    let mut n = 0;
    for ((_, c), (_, k)) in plan.iter().zip(out.iter_mut()) {
        for i in &c.items {
            let now = if i.modified > 0 { i.modified } else { store::now() };
            let col = &mut k.collection;
            // As prism-secretd stores items: the schema is always an attribute.
            let mut attrs = i.attributes.clone();
            attrs.entry(store::SCHEMA_ATTR.to_string()).or_insert_with(|| store::GENERIC_SCHEMA.to_string());
            match col.items.iter().position(|x| store::same_item(&x.attributes, &attrs)) {
                Some(at) if col.items[at].modified > i.modified => {}
                Some(at) => {
                    let x = &mut col.items[at];
                    x.label = i.label.clone();
                    x.secret = i.secret.clone();
                    x.content_type = i.content_type.clone();
                    x.modified = now;
                }
                None => {
                    let id = col.add(&i.label, attrs, &i.content_type, i.secret.clone(), now);
                    if let Some(x) = col.get_mut(id) {
                        x.created = if i.created > 0 { i.created } else { now };
                    }
                }
            }
            n += 1;
        }
    }
    for (path, k) in &out {
        k.save(path).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    let aliases = dir.join("aliases");
    if !aliases.exists() {
        store::write_atomic(&aliases, b"default login\n").map_err(|e| e.to_string())?;
    }
    Ok(n)
}

static EMPTY_LOGIN: SnapColl = SnapColl { label: String::new(), created: 0, default: true, items: Vec::new() };

// ── The switch ──────────────────────────────────────────────────────────

/// `systemctl --user <args>`: stdout, or Err(stderr) when it fails.
pub type Systemctl = Box<dyn Fn(&[&str]) -> Result<String, String> + Send + Sync>;

/// Where things go and how systemd is reached (tests pass a fake systemctl and temp folders).
pub struct Env {
    pub conn: Connection,
    pub config_home: PathBuf,
    pub data_home: PathBuf,
    pub state_home: PathBuf,
    /// prism-secretd's path.
    pub bin: PathBuf,
    /// Lower-case desktop names (XDG_CURRENT_DESKTOP).
    pub desktops: Vec<String>,
    pub systemctl: Systemctl,
    pub params: Params,
    pub prompt_limit: Duration,
}

fn xdg(var: &str, fallback: &str) -> PathBuf {
    std::env::var_os(var).filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(|| {
        std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/")).join(fallback)
    })
}

/// prism-secretd next to the running program, else on PATH. On NixOS the running program is in
/// the store, whose path changes with every rebuild (and is collected later), so the unit gets
/// the system profile's stable link when it leads to the same program.
pub fn find_bin() -> Option<PathBuf> {
    let stable = PathBuf::from("/run/current-system/sw/bin/prism-secretd");
    let exe_dir = std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf));
    if exe_dir.as_deref().is_some_and(|d| d.starts_with("/nix/store")) && stable.exists() {
        return Some(stable);
    }
    let here = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join("prism-secretd"))).filter(|p| p.exists());
    here.or_else(|| std::env::var_os("PATH").and_then(|p| std::env::split_paths(&p).map(|d| d.join("prism-secretd")).find(|p| p.exists())))
}

impl Env {
    pub fn real() -> Result<Env, String> {
        let conn = Connection::session().map_err(|e| e.to_string())?;
        let bin = find_bin().ok_or("prism-secretd is not installed")?;
        let desktops = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default().split(':').filter(|s| !s.is_empty()).map(|s| s.to_lowercase()).collect();
        Ok(Env {
            conn,
            config_home: xdg("XDG_CONFIG_HOME", ".config"),
            data_home: xdg("XDG_DATA_HOME", ".local/share"),
            state_home: xdg("XDG_STATE_HOME", ".local/state"),
            bin,
            desktops,
            systemctl: Box::new(|args: &[&str]| {
                // PRISM_SECRET_SYSTEMCTL: a stand-in for `systemctl --user`, for testing in a nested
                // session without reaching the real user manager.
                let mut cmd = match std::env::var_os("PRISM_SECRET_SYSTEMCTL").filter(|v| !v.is_empty()) {
                    Some(p) => std::process::Command::new(p),
                    None => {
                        let mut c = std::process::Command::new("systemctl");
                        c.arg("--user");
                        c
                    }
                };
                let out = cmd.args(args).output().map_err(|e| e.to_string())?;
                if out.status.success() {
                    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
                } else {
                    Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
                }
            }),
            params: Params::DEFAULT,
            prompt_limit: Duration::from_secs(300),
        })
    }

    pub fn keyring_dir(&self) -> PathBuf {
        self.data_home.join("prism/keyring")
    }

    fn state_file(&self) -> PathBuf {
        self.state_home.join("prism/keyring-switch")
    }

    fn unit_file(&self) -> PathBuf {
        self.config_home.join("systemd/user").join(UNIT)
    }

    fn dbus_file(&self, name: &str) -> PathBuf {
        self.data_home.join("dbus-1/services").join(format!("{name}.service"))
    }

    fn portal_file(&self) -> PathBuf {
        self.data_home.join("xdg-desktop-portal/portals/prism-secret.portal")
    }

    fn portals_confs(&self) -> Vec<PathBuf> {
        let dir = self.config_home.join("xdg-desktop-portal");
        let mut v: Vec<PathBuf> = std::fs::read_dir(&dir)
            .map(|rd| rd.flatten().map(|e| e.path()).filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.ends_with("portals.conf"))).collect())
            .unwrap_or_default();
        v.sort();
        v
    }

    /// Switched on (by the state file).
    pub fn is_on(&self) -> bool {
        self.state_file().exists()
    }

    /// A test run (PRISM_SECRET_SYSTEMCTL set): nothing outside the user's folders is changed.
    pub fn testing() -> bool {
        std::env::var_os("PRISM_SECRET_SYSTEMCTL").is_some_and(|v| !v.is_empty())
    }

    /// Marks that switching on removed Prism's keyring lines from greetd's PAM service, so
    /// switching off puts them back.
    pub fn greeter_note(&self) -> PathBuf {
        self.state_home.join("prism/keyring-switch-greeter")
    }
}

/// Switched on, from the environment's state folder (no bus needed).
pub fn is_on() -> bool {
    xdg("XDG_STATE_HOME", ".local/state").join("prism/keyring-switch").exists()
}

/// What a switch did, for the user.
#[derive(Default, Debug)]
pub struct Report {
    pub items: usize,
    /// PAM files that still start gnome-keyring at login (not Prism's to change).
    pub pam_files: Vec<PathBuf>,
    pub notes: Vec<String>,
}

/// The state file's lines, in the order the changes were made.
#[derive(Default)]
struct Changes(Vec<(String, String)>);

impl Changes {
    fn add(&mut self, kind: &str, what: impl Into<String>) {
        self.0.push((kind.to_string(), what.into()));
    }

    fn save(&self, path: &Path) -> Result<(), String> {
        let text: String = self.0.iter().map(|(k, v)| format!("{k} {v}\n")).collect();
        store::write_atomic(path, text.as_bytes()).map_err(|e| e.to_string())
    }

    fn load(path: &Path) -> Changes {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        Changes(text.lines().filter_map(|l| l.split_once(' ').map(|(k, v)| (k.to_string(), v.to_string()))).collect())
    }
}

fn write_new(path: &Path, text: &str, ch: &mut Changes) -> Result<(), String> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
    }
    std::fs::write(path, text).map_err(|e| format!("{}: {e}", path.display()))?;
    ch.add("file", path.display().to_string());
    Ok(())
}

fn unit_text(bin: &Path) -> String {
    format!(
        "# Written by Prism (Settings > System > Use Prism's Keyring); removed when turned off.\n\
         [Unit]\n\
         Description=Prism keyring (Secret Service)\n\
         Documentation=https://github.com/Hellcat5011/prism\n\
         \n\
         [Service]\n\
         Type=dbus\n\
         BusName=org.freedesktop.secrets\n\
         ExecStart={}\n\
         Restart=on-failure\n\
         RestartSec=1s\n\
         # 3: another keyring owns the name; do not fight it.\n\
         RestartPreventExitStatus=3\n\
         UMask=0077\n\
         NoNewPrivileges=yes\n\
         LockPersonality=yes\n\
         RestrictRealtime=yes\n\
         MemoryDenyWriteExecute=yes\n\
         RestrictAddressFamilies=AF_UNIX\n\
         SystemCallArchitectures=native\n\
         \n\
         [Install]\n\
         WantedBy=default.target\n",
        bin.display()
    )
}

fn dbus_text(name: &str, bin: &Path) -> String {
    format!("# Written by Prism; removed when Prism's keyring is turned off.\n[D-BUS Service]\nName={name}\nExec={}\nSystemdService={UNIT}\n", bin.display())
}

fn portal_text(desktops: &[String]) -> String {
    let mut use_in: Vec<String> = vec!["mango".into(), "niri".into(), "Hyprland".into()];
    for d in desktops {
        if !use_in.iter().any(|u| u.eq_ignore_ascii_case(d)) {
            use_in.push(d.clone());
        }
    }
    format!("[portal]\nDBusName={PORTAL_NAME}\nInterfaces=org.freedesktop.impl.portal.Secret;\nUseIn={};\n", use_in.join(";"))
}

/// Point the Secret portal at Prism in every portals.conf there is (one is made when none is).
/// `text` (a portals.conf) choosing Prism's Secret portal: other Secret lines turned off, its line
/// first under [preferred] (a [preferred] section added when there is none).
fn with_prism_secret(text: &str) -> String {
    let mut out = String::new();
    let mut added = false;
    for line in text.lines() {
        if line.trim_start().starts_with("org.freedesktop.impl.portal.Secret") {
            out.push_str(OFF);
            out.push_str(line);
            out.push('\n');
            continue;
        }
        out.push_str(line);
        out.push('\n');
        if !added && line.trim() == "[preferred]" {
            out.push_str(&format!("{MARK} Prism's keyring (removed when it is turned off)\norg.freedesktop.impl.portal.Secret=prism-secret\n"));
            added = true;
        }
    }
    if !added {
        out.push_str(&format!("[preferred]\n{MARK} Prism's keyring (removed when it is turned off)\norg.freedesktop.impl.portal.Secret=prism-secret\n"));
    }
    out
}

/// The system's portals.conf that applies now (`<desktop>-portals.conf` before `portals.conf`, in
/// XDG_CONFIG_DIRS, then the data folders): (file name, text). xdg-desktop-portal reads only the
/// first file it finds, so a user file must carry the system's choices too.
fn system_portals_conf(desktops: &[String]) -> Option<(String, String)> {
    let env_dirs = |var: &str, fallback: &str| -> Vec<PathBuf> {
        let v = std::env::var(var).ok().filter(|v| !v.is_empty()).unwrap_or_else(|| fallback.to_string());
        v.split(':').filter(|d| !d.is_empty()).map(PathBuf::from).collect()
    };
    let mut dirs: Vec<PathBuf> = env_dirs("XDG_CONFIG_DIRS", "/etc/xdg").into_iter().map(|d| d.join("xdg-desktop-portal")).collect();
    dirs.push(PathBuf::from("/etc/xdg-desktop-portal"));
    dirs.extend(env_dirs("XDG_DATA_DIRS", "/usr/local/share:/usr/share").into_iter().map(|d| d.join("xdg-desktop-portal")));
    let mut names: Vec<String> = desktops.iter().map(|d| format!("{d}-portals.conf")).collect();
    names.push("portals.conf".into());
    dirs.iter().find_map(|d| names.iter().find_map(|n| std::fs::read_to_string(d.join(n)).ok().map(|t| (n.clone(), t))))
}

fn portals_on(env: &Env, ch: &mut Changes) -> Result<(), String> {
    let confs = env.portals_confs();
    if confs.is_empty() {
        // A copy of the system's file with Prism's line (only Prism's line would hide the system's
        // default and per-portal choices).
        // (Not in a test run: the host's files would decide the result.)
        let system = if Env::testing() { None } else { system_portals_conf(&env.desktops) };
        let (name, text) = system.unwrap_or_else(|| ("portals.conf".into(), String::new()));
        let p = env.config_home.join("xdg-desktop-portal").join(name);
        let body = format!("{MARK} made by Prism for its keyring (a copy of the system's, with its line); removed when it is turned off.\n{}", with_prism_secret(&text));
        return write_new(&p, &body, ch);
    }
    for p in confs {
        let text = std::fs::read_to_string(&p).map_err(|e| format!("{}: {e}", p.display()))?;
        std::fs::write(&p, with_prism_secret(&text)).map_err(|e| format!("{}: {e}", p.display()))?;
        ch.add("portals", p.display().to_string());
    }
    Ok(())
}

fn portals_off(p: &Path) {
    let Ok(text) = std::fs::read_to_string(p) else { return };
    let mut out = String::new();
    let mut skip_next = false;
    for line in text.lines() {
        if skip_next {
            skip_next = false;
            if line.trim_start().starts_with("org.freedesktop.impl.portal.Secret=prism-secret") {
                continue;
            }
        }
        if line.starts_with(MARK) {
            skip_next = true;
            continue;
        }
        out.push_str(line.strip_prefix(OFF).unwrap_or(line));
        out.push('\n');
    }
    let _ = std::fs::write(p, out);
}

/// /etc/pam.d files that start gnome-keyring at login (outside Prism's own marked lines).
pub fn pam_files_with_gnome_keyring() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Ok(rd) = std::fs::read_dir("/etc/pam.d") {
        for e in rd.flatten() {
            let text = std::fs::read_to_string(e.path()).unwrap_or_default();
            // Lines Prism added (each after a "# prism: keyring" line) are Prism's to change.
            let mut marked = false;
            let found = text.lines().any(|l| {
                let hit = !marked && l.contains("pam_gnome_keyring") && !l.trim_start().starts_with('#');
                marked = l == "# prism: keyring";
                hit
            });
            if found {
                v.push(e.path());
            }
        }
    }
    v.sort();
    v
}

fn wait_for(conn: &Connection, want: impl Fn(&Provider) -> bool, limit: Duration) -> Provider {
    let t = Instant::now();
    loop {
        let p = provider(conn);
        if want(&p) || t.elapsed() > limit {
            return p;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// How many items the running keyring would bring (for the question before switching).
pub fn preview(env: &Env) -> Result<(Provider, Option<Snapshot>), String> {
    match provider(&env.conn) {
        Provider::Other(n) => Err(format!(
            "{n} provides your keyring now. Prism leaves it alone: turn off its Secret Service integration first if you want Prism's keyring."
        )),
        Provider::Prism => Ok((Provider::Prism, None)),
        Provider::Nothing => Ok((Provider::Nothing, Some(Snapshot::default()))),
        p @ Provider::GnomeKeyring(_) => {
            let snap = read_all(&env.conn, env.prompt_limit)?;
            Ok((p, Some(snap)))
        }
    }
}

/// Switch on with `snap` (from `preview`) and the new keyring's `password`. On failure every
/// change made is undone.
pub fn switch_on(env: &Env, snap: &Snapshot, password: &[u8]) -> Result<Report, String> {
    if env.is_on() {
        return Err("Prism's keyring is already on".into());
    }
    let before = provider(&env.conn);
    if let Provider::Other(n) = &before {
        return Err(format!("{n} provides your keyring now; Prism leaves it alone"));
    }
    let mut report = Report { items: write_files(&env.keyring_dir(), snap, password, env.params)?, ..Default::default() };
    let mut ch = Changes::default();
    let result = (|| -> Result<(), String> {
        write_new(&env.unit_file(), &unit_text(&env.bin), &mut ch)?;
        write_new(&env.dbus_file(SVC), &dbus_text(SVC, &env.bin), &mut ch)?;
        write_new(&env.dbus_file(PORTAL_NAME), &dbus_text(PORTAL_NAME, &env.bin), &mut ch)?;
        write_new(&env.portal_file(), &portal_text(&env.desktops), &mut ch)?;
        portals_on(env, &mut ch)?;
        ch.save(&env.state_file())?;
        // gnome-keyring: stop and mask its units (remembering which ran).
        for u in GNOME_UNITS {
            let active = (env.systemctl)(&["is-active", u]).is_ok();
            if (env.systemctl)(&["mask", u]).is_ok() {
                ch.add(if active { "masked-active" } else { "masked" }, u);
            }
            let _ = (env.systemctl)(&["stop", u]);
        }
        ch.save(&env.state_file())?;
        // One started outside systemd (by PAM) is ended too. There can be more than one (NixOS:
        // PAM's `--login` daemon and a D-Bus activated one): when another takes the name over,
        // it is ended as well.
        for _ in 0..3 {
            let Provider::GnomeKeyring(pid) = provider(&env.conn) else { break };
            unsafe { libc::kill(pid as i32, libc::SIGTERM) };
            wait_for(&env.conn, |p| *p != Provider::GnomeKeyring(pid), Duration::from_secs(5));
        }
        let _ = (env.systemctl)(&["daemon-reload"]);
        (env.systemctl)(&["enable", "--now", UNIT]).map_err(|e| format!("starting prism-secretd: {e}"))?;
        ch.add("enabled", UNIT);
        ch.save(&env.state_file())?;
        match wait_for(&env.conn, |p| *p == Provider::Prism, Duration::from_secs(10)) {
            Provider::Prism => Ok(()),
            other => Err(format!("prism-secretd did not take over ({} provides the keyring)", other.describe())),
        }
    })();
    if let Err(e) = result {
        undo(env, &Changes::load(&env.state_file()));
        forget_state(env);
        return Err(e);
    }
    let _ = (env.systemctl)(&["try-restart", "xdg-desktop-portal.service"]);
    report.pam_files = pam_files_with_gnome_keyring();
    Ok(report)
}

fn forget_state(env: &Env) {
    let f = env.state_file();
    let _ = std::fs::remove_file(&f);
    let _ = std::fs::remove_file(store::backup_path(&f));
}

/// Remove `dir` and its parents up to `stop` while they are empty (folders the switch made).
fn remove_empty(dir: &Path, stop: &Path) {
    let mut d = Some(dir);
    while let Some(x) = d.filter(|x| x.starts_with(stop) && *x != stop) {
        if std::fs::remove_dir(x).is_err() {
            break;
        }
        d = x.parent();
    }
}

/// Undo `ch` in reverse order.
fn undo(env: &Env, ch: &Changes) {
    for (kind, what) in ch.0.iter().rev() {
        match kind.as_str() {
            "enabled" => {
                let _ = (env.systemctl)(&["disable", "--now", what]);
            }
            "masked" | "masked-active" => {
                let _ = (env.systemctl)(&["unmask", what]);
            }
            "file" => {
                let p = Path::new(what);
                let _ = std::fs::remove_file(p);
                if let Some(d) = p.parent() {
                    remove_empty(d, &env.config_home);
                    remove_empty(d, &env.data_home);
                }
            }
            "portals" => portals_off(Path::new(what)),
            _ => {}
        }
    }
    let _ = (env.systemctl)(&["daemon-reload"]);
    for (kind, what) in &ch.0 {
        if kind == "masked-active" {
            let _ = (env.systemctl)(&["start", what]);
        }
    }
}

/// Read Prism's keyring now, for copying back when switching off (asks to unlock it).
pub fn snapshot_for_off(env: &Env) -> Result<Snapshot, String> {
    match provider(&env.conn) {
        Provider::Prism => read_all(&env.conn, env.prompt_limit),
        p => Err(format!("{} provides the keyring, not Prism", p.describe())),
    }
}

/// Switch off: undo every recorded change, then put `copy_back` into the keyring that comes back
/// (gnome-keyring, started through its own D-Bus activation).
pub fn switch_off(env: &Env, copy_back: Option<&Snapshot>) -> Result<Report, String> {
    if !env.is_on() {
        return Err("Prism's keyring is not on".into());
    }
    undo(env, &Changes::load(&env.state_file()));
    forget_state(env);
    let _ = (env.systemctl)(&["try-restart", "xdg-desktop-portal.service"]);
    let mut report = Report::default();
    if let Some(snap) = copy_back.filter(|s| s.items() > 0) {
        // Calling the name starts the other keyring through D-Bus activation.
        let _ = env.conn.call_method(Some(SVC), SP, Some("org.freedesktop.DBus.Peer"), "Ping", &());
        match wait_for(&env.conn, |p| matches!(p, Provider::GnomeKeyring(_) | Provider::Other(_)), Duration::from_secs(10)) {
            Provider::Nothing | Provider::Prism => report.notes.push("No other keyring started, so nothing was copied back.".into()),
            _ => report.items = write_all(&env.conn, snap, env.prompt_limit)?,
        }
    }
    report.notes.push(format!("Prism's keyring files stay in {}.", env.keyring_dir().display()));
    Ok(report)
}
