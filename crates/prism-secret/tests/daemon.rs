//! prism-secretd on a private bus: its own dbus-daemon (no service activation, so nothing else
//! can start), its own HOME, a scripted prompter in place of prism-ui, and the real libsecret
//! client `secret-tool`. Never touches the login session's bus or keyring.

use std::collections::{HashMap, VecDeque};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use prism_secret::dh::{Dh, Group};
use zbus::blocking::Connection;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

const SVC: &str = "org.freedesktop.secrets";
const SP: &str = "/org/freedesktop/secrets";
const SI: &str = "org.freedesktop.Secret.Service";

type WireSecret = (OwnedObjectPath, Vec<u8>, Vec<u8>, String);

// ── Harness ─────────────────────────────────────────────────────────────

struct Sandbox {
    root: PathBuf,
    addr: String,
    bus: Child,
    daemon: Option<Child>,
    prompter: Arc<Mutex<Script>>,
    _prompter_conn: Option<Connection>,
}

#[derive(Default)]
struct Script {
    /// Seconds to wait before answering (a user typing slowly).
    delay: u64,
    /// Answers in order: Some(password) or None to dismiss.
    passwords: VecDeque<Option<String>>,
    confirms: VecDeque<bool>,
    /// The properties of every question asked.
    asked: Vec<HashMap<String, String>>,
    /// Ids closed with Done.
    done: Vec<String>,
}

struct Prompter(Arc<Mutex<Script>>);

#[zbus::interface(name = "org.prism.SecretPrompter")]
impl Prompter {
    fn ask_password(&self, props: HashMap<String, String>, public: Vec<u8>) -> (bool, Vec<u8>, Vec<u8>, Vec<u8>) {
        let delay = self.0.lock().unwrap().delay;
        std::thread::sleep(Duration::from_secs(delay));
        let mut s = self.0.lock().unwrap();
        s.asked.push(props);
        match s.passwords.pop_front().flatten() {
            Some(pw) => {
                let dh = Dh::new(Group::Modp1536);
                let key = dh.derive(&public).expect("daemon public key");
                let (iv, ct) = key.encrypt(pw.as_bytes());
                (false, dh.public(), iv.to_vec(), ct)
            }
            None => (true, Vec::new(), Vec::new(), Vec::new()),
        }
    }

    fn done(&self, id: String) {
        self.0.lock().unwrap().done.push(id);
    }

    fn confirm(&self, props: HashMap<String, String>) -> bool {
        let mut s = self.0.lock().unwrap();
        s.asked.push(props);
        s.confirms.pop_front().unwrap_or(false)
    }
}

impl Sandbox {
    fn new(name: &str) -> Sandbox {
        Sandbox::with_prompter(name, true)
    }

    fn with_prompter(name: &str, prompter: bool) -> Sandbox {
        let root = std::env::temp_dir().join(format!("prism-secretd-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("home")).unwrap();
        // A bus with no service directories: nothing can be started by activation.
        let conf = root.join("bus.conf");
        std::fs::write(
            &conf,
            format!(
                "<!DOCTYPE busconfig PUBLIC \"-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN\" \"http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd\">\n\
                 <busconfig><type>session</type><listen>unix:dir={}</listen>\
                 <policy context=\"default\"><allow send_destination=\"*\" eavesdrop=\"true\"/><allow eavesdrop=\"true\"/><allow own=\"*\"/></policy></busconfig>",
                root.display()
            ),
        )
        .unwrap();
        let mut bus = Command::new("dbus-daemon")
            .args(["--nofork", "--print-address=1", "--nopidfile", &format!("--config-file={}", conf.display())])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("dbus-daemon");
        let mut addr = String::new();
        {
            use std::io::BufRead;
            let out = bus.stdout.take().unwrap();
            std::io::BufReader::new(out).read_line(&mut addr).unwrap();
        }
        let addr = addr.trim().to_string();
        assert!(addr.starts_with("unix:"), "bus address {addr}");
        let script = Arc::new(Mutex::new(Script::default()));
        let mut sb = Sandbox { root, addr, bus, daemon: None, prompter: script.clone(), _prompter_conn: None };
        if prompter {
            let c = zbus::blocking::connection::Builder::address(sb.addr.as_str())
                .unwrap()
                .serve_at("/org/prism/SecretPrompter", Prompter(script))
                .unwrap()
                .name("org.prism.SecretPrompter")
                .unwrap()
                .build()
                .unwrap();
            sb._prompter_conn = Some(c);
        }
        sb
    }

    fn data(&self) -> PathBuf {
        self.root.join("home/.local/share/prism/keyring")
    }

    fn env(&self, c: &mut Command) {
        c.env("DBUS_SESSION_BUS_ADDRESS", &self.addr).env("HOME", self.root.join("home")).env_remove("XDG_DATA_HOME");
    }

    fn start(&mut self) {
        let mut c = Command::new(env!("CARGO_BIN_EXE_prism-secretd"));
        self.env(&mut c);
        let log = std::fs::File::create(self.root.join("daemon.log")).unwrap();
        c.stdout(Stdio::null()).stderr(log);
        self.daemon = Some(c.spawn().unwrap());
        let conn = self.conn();
        let t = Instant::now();
        while !has_owner(&conn, SVC) {
            assert!(t.elapsed() < Duration::from_secs(10), "prism-secretd did not start: {}", self.log());
            if let Some(Ok(Some(st))) = self.daemon.as_mut().map(|d| d.try_wait()) {
                panic!("prism-secretd exited with {st}: {}", self.log());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn stop(&mut self) {
        if let Some(mut d) = self.daemon.take() {
            let _ = d.kill();
            let _ = d.wait();
        }
        let conn = self.conn();
        let t = Instant::now();
        while has_owner(&conn, SVC) && t.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn alive(&mut self) -> bool {
        matches!(self.daemon.as_mut().map(|d| d.try_wait()), Some(Ok(None)))
    }

    fn pid(&self) -> u32 {
        self.daemon.as_ref().unwrap().id()
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.root.join("daemon.log")).unwrap_or_default()
    }

    fn conn(&self) -> Connection {
        zbus::blocking::connection::Builder::address(self.addr.as_str()).unwrap().build().unwrap()
    }

    fn passwords(&self, answers: &[Option<&str>]) {
        self.prompter.lock().unwrap().passwords.extend(answers.iter().map(|a| a.map(str::to_string)));
    }

    fn confirms(&self, answers: &[bool]) {
        self.prompter.lock().unwrap().confirms.extend(answers);
    }

    fn asked(&self) -> Vec<HashMap<String, String>> {
        self.prompter.lock().unwrap().asked.clone()
    }

    /// Run secret-tool; (success, stdout).
    fn tool(&self, args: &[&str], stdin: Option<&str>) -> (bool, String) {
        let mut c = Command::new("secret-tool");
        self.env(&mut c);
        c.args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = c.spawn().expect("secret-tool");
        {
            let mut i = child.stdin.take().unwrap();
            if let Some(s) = stdin {
                i.write_all(s.as_bytes()).unwrap();
            }
        }
        let out = wait_timeout(child, Duration::from_secs(30));
        (out.status.success(), String::from_utf8_lossy(&out.stdout).to_string())
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        if let Some(mut d) = self.daemon.take() {
            let _ = d.kill();
            let _ = d.wait();
        }
        let _ = self.bus.kill();
        let _ = self.bus.wait();
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn wait_timeout(mut child: Child, limit: Duration) -> std::process::Output {
    let t = Instant::now();
    loop {
        if child.try_wait().unwrap().is_some() {
            return child.wait_with_output().unwrap();
        }
        if t.elapsed() > limit {
            let _ = child.kill();
            panic!("client hung for {limit:?}");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn has_owner(conn: &Connection, name: &str) -> bool {
    conn.call_method(Some("org.freedesktop.DBus"), "/org/freedesktop/DBus", Some("org.freedesktop.DBus"), "NameHasOwner", &(name,))
        .ok()
        .and_then(|r| r.body().deserialize::<bool>().ok())
        .unwrap_or(false)
}

fn call<B: serde::Serialize + zbus::zvariant::DynamicType, R: for<'a> serde::Deserialize<'a> + zbus::zvariant::Type>(
    conn: &Connection,
    path: &str,
    iface: &str,
    method: &str,
    body: &B,
) -> zbus::Result<R> {
    conn.call_method(Some(SVC), path, Some(iface), method, body)?.body().deserialize::<R>()
}

fn prop<T: TryFrom<OwnedValue>>(conn: &Connection, path: &str, iface: &str, name: &str) -> T
where
    T::Error: std::fmt::Debug,
{
    let v: OwnedValue = call(conn, path, "org.freedesktop.DBus.Properties", "Get", &(iface, name)).unwrap();
    T::try_from(v).unwrap()
}

fn plain_session(conn: &Connection) -> OwnedObjectPath {
    let (_, path): (OwnedValue, OwnedObjectPath) = call(conn, SP, SI, "OpenSession", &("plain", Value::from(""))).unwrap();
    path
}

/// Run a prompt from `conn` and wait for its Completed: (dismissed, result).
fn run_prompt(conn: &Connection, prompt: &OwnedObjectPath) -> (bool, OwnedValue) {
    let rule = zbus::MatchRule::builder().msg_type(zbus::message::Type::Signal).path(prompt.as_str()).unwrap().member("Completed").unwrap().build();
    let mut it = zbus::blocking::MessageIterator::for_match_rule(rule, conn, Some(4)).unwrap();
    let _: () = call(conn, prompt.as_str(), "org.freedesktop.Secret.Prompt", "Prompt", &("",)).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        if let Some(Ok(m)) = it.next() {
            let _ = tx.send(m.body().deserialize::<(bool, OwnedValue)>().unwrap());
        }
    });
    rx.recv_timeout(Duration::from_secs(30)).expect("Completed within 30 s")
}

fn attrs(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

/// A sandbox whose default keyring "login" (password "pw") holds one secret-tool item.
fn with_login(name: &str) -> Sandbox {
    let mut sb = Sandbox::new(name);
    sb.start();
    sb.passwords(&[Some("pw")]);
    let (ok, _) = sb.tool(&["store", "--label=Test item", "service", "test", "user", "me"], Some("s3cret"));
    assert!(ok, "store failed: {}", sb.log());
    sb
}

// ── Tests ───────────────────────────────────────────────────────────────

#[test]
fn secret_tool_first_store_creates_login() {
    let sb = with_login("first");
    let asked = sb.asked();
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0].get("new").map(String::as_str), Some("true"), "a new keyring asks for a new password");
    assert!(sb.data().join("login.pkr").exists());
    assert_eq!(std::fs::read_to_string(sb.data().join("aliases")).unwrap(), "default login\n");
    let (ok, out) = sb.tool(&["lookup", "service", "test", "user", "me"], None);
    assert!(ok);
    assert_eq!(out, "s3cret");
    // The secret is not readable in the file.
    let raw = std::fs::read(sb.data().join("login.pkr")).unwrap();
    assert!(!raw.windows(6).any(|w| w == b"s3cret"));
    assert!(!raw.windows(9).any(|w| w == b"Test item"));
}

#[test]
fn secret_tool_search_replace_clear() {
    let sb = with_login("tool");
    let (ok, _) = sb.tool(&["store", "--label=Second", "service", "test", "user", "you"], Some("two"));
    assert!(ok);
    // Same attributes replace the item.
    let (ok, _) = sb.tool(&["store", "--label=Test item", "service", "test", "user", "me"], Some("changed"));
    assert!(ok);
    let (_, out) = sb.tool(&["lookup", "service", "test", "user", "me"], None);
    assert_eq!(out, "changed");
    let (ok, out) = sb.tool(&["search", "--all", "service", "test"], None);
    assert!(ok);
    assert_eq!(out.matches("label = ").count(), 2, "{out}");
    assert!(out.contains("secret = changed") && out.contains("secret = two"), "secret-tool reads each item's secret: {out}");
    let (ok, _) = sb.tool(&["clear", "service", "test", "user", "me"], None);
    assert!(ok);
    let (ok, _) = sb.tool(&["lookup", "service", "test", "user", "me"], None);
    assert!(!ok, "cleared item still found");
    let (_, out) = sb.tool(&["lookup", "service", "test", "user", "you"], None);
    assert_eq!(out, "two");
}

#[test]
fn locked_lookup_asks_and_retries_wrong_password() {
    let sb = with_login("unlock");
    let conn = sb.conn();
    let (locked, _): (Vec<OwnedObjectPath>, OwnedObjectPath) = call(&conn, SP, SI, "Lock", &(vec![OwnedObjectPath::try_from("/org/freedesktop/secrets/aliases/default").unwrap()],)).unwrap();
    assert_eq!(locked.len(), 1);
    assert!(prop::<bool>(&conn, "/org/freedesktop/secrets/collection/login", "org.freedesktop.Secret.Collection", "Locked"));
    sb.passwords(&[Some("wrong"), Some("pw")]);
    let (ok, out) = sb.tool(&["lookup", "service", "test", "user", "me"], None);
    assert!(ok, "lookup after unlock: {}", sb.log());
    assert_eq!(out, "s3cret");
    let asked = sb.asked();
    assert_eq!(asked.len(), 3);
    assert!(!asked[1].contains_key("warning"));
    assert_eq!(asked[2].get("warning").map(String::as_str), Some("The password was incorrect"));
    // The retry is asked on the same card (same id), which is closed once it opens.
    assert_eq!(asked[1].get("id"), asked[2].get("id"));
    assert!(asked[1].get("id").is_some_and(|i| sb.prompter.lock().unwrap().done.contains(i)));
}

#[test]
fn dismissed_unlock_fails_cleanly() {
    let sb = with_login("dismiss");
    let conn = sb.conn();
    let _: (Vec<OwnedObjectPath>, OwnedObjectPath) = call(&conn, SP, SI, "Lock", &(vec![OwnedObjectPath::try_from("/org/freedesktop/secrets/collection/login").unwrap()],)).unwrap();
    sb.passwords(&[None]);
    let (ok, out) = sb.tool(&["lookup", "service", "test", "user", "me"], None);
    assert!(!ok && out.is_empty());
    assert!(prop::<bool>(&conn, "/org/freedesktop/secrets/collection/login", "org.freedesktop.Secret.Collection", "Locked"));
}

#[test]
fn no_prompter_means_dismissed_not_a_hang() {
    let mut sb = Sandbox::with_prompter("noprompter", false);
    sb.start();
    let (ok, _) = sb.tool(&["store", "--label=x", "a", "b"], Some("v"));
    assert!(!ok);
    assert!(sb.alive());
}

#[test]
fn restart_keeps_items_locked_and_searchable() {
    let mut sb = with_login("restart");
    sb.stop();
    sb.start();
    let conn = sb.conn();
    let (unlocked, locked): (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>) = call(&conn, SP, SI, "SearchItems", &(attrs(&[("service", "test")]),)).unwrap();
    assert!(unlocked.is_empty());
    assert_eq!(locked.len(), 1, "the locked index answers searches");
    let (_, locked): (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>) = call(&conn, SP, SI, "SearchItems", &(attrs(&[("service", "other")]),)).unwrap();
    assert!(locked.is_empty());
    // Locked items show no label or attributes.
    let item = "/org/freedesktop/secrets/collection/login/1";
    assert_eq!(prop::<String>(&conn, item, "org.freedesktop.Secret.Item", "Label"), "");
    assert!(prop::<bool>(&conn, item, "org.freedesktop.Secret.Item", "Locked"));
    sb.passwords(&[Some("pw")]);
    let (_, out) = sb.tool(&["lookup", "service", "test", "user", "me"], None);
    assert_eq!(out, "s3cret");
    assert_eq!(prop::<String>(&conn, item, "org.freedesktop.Secret.Item", "Label"), "Test item");
}

#[test]
fn dh_and_plain_sessions() {
    let sb = with_login("sessions");
    let conn = sb.conn();
    // DH session: the secret comes back encrypted and decrypts to the stored value.
    let dh = Dh::new(Group::Ietf1024);
    let (out, session): (OwnedValue, OwnedObjectPath) = call(&conn, SP, SI, "OpenSession", &("dh-ietf1024-sha256-aes128-cbc-pkcs7", Value::from(dh.public()))).unwrap();
    let key = dh.derive(&Vec::<u8>::try_from(out).unwrap()).unwrap();
    let item = "/org/freedesktop/secrets/collection/login/1";
    let (s,): (WireSecret,) = call(&conn, item, "org.freedesktop.Secret.Item", "GetSecret", &(session.clone(),)).unwrap();
    assert_ne!(s.2, b"s3cret");
    assert_eq!(&*key.decrypt(&s.1, &s.2).unwrap(), b"s3cret");
    // SetSecret through the DH session.
    let (iv, ct) = key.encrypt(b"via dh");
    let _: () = call(&conn, item, "org.freedesktop.Secret.Item", "SetSecret", &((session.clone(), iv.to_vec(), ct, "text/plain"),)).unwrap();
    let (_, out) = sb.tool(&["lookup", "service", "test", "user", "me"], None);
    assert_eq!(out, "via dh");
    // Unknown algorithm, bad public keys.
    assert!(call::<_, (OwnedValue, OwnedObjectPath)>(&conn, SP, SI, "OpenSession", &("rot13", Value::from(""))).is_err());
    assert!(call::<_, (OwnedValue, OwnedObjectPath)>(&conn, SP, SI, "OpenSession", &("dh-ietf1024-sha256-aes128-cbc-pkcs7", Value::from(vec![1u8]))).is_err());
    assert!(call::<_, (OwnedValue, OwnedObjectPath)>(&conn, SP, SI, "OpenSession", &("dh-ietf1024-sha256-aes128-cbc-pkcs7", Value::from("text"))).is_err());
    // A secret that does not decrypt is refused, not stored.
    assert!(call::<_, ()>(&conn, item, "org.freedesktop.Secret.Item", "SetSecret", &((session, vec![0u8; 16], vec![1u8; 16], "text/plain"),)).is_err());
    let (_, out) = sb.tool(&["lookup", "service", "test", "user", "me"], None);
    assert_eq!(out, "via dh");
}

#[test]
fn sessions_belong_to_their_caller() {
    let sb = with_login("owners");
    let a = sb.conn();
    let b = sb.conn();
    let session = plain_session(&a);
    let item = OwnedObjectPath::try_from("/org/freedesktop/secrets/collection/login/1").unwrap();
    let (s,): (WireSecret,) = call(&a, item.as_str(), "org.freedesktop.Secret.Item", "GetSecret", &(session.clone(),)).unwrap();
    assert_eq!(s.2, b"s3cret");
    // Another client cannot use it.
    let e = call::<_, (WireSecret,)>(&b, item.as_str(), "org.freedesktop.Secret.Item", "GetSecret", &(session.clone(),)).unwrap_err();
    assert!(e.to_string().contains("NoSession"), "{e}");
    let got: HashMap<OwnedObjectPath, WireSecret> = call(&b, SP, SI, "GetSecrets", &(vec![item.clone()], session.clone())).unwrap_or_default();
    assert!(got.is_empty());
    assert!(call::<_, ()>(&b, session.as_str(), "org.freedesktop.Secret.Session", "Close", &()).is_err());
    // The owner leaving the bus ends the session.
    drop(a);
    std::thread::sleep(Duration::from_millis(300));
    let c = sb.conn();
    assert!(call::<_, ()>(&c, session.as_str(), "org.freedesktop.Secret.Session", "Close", &()).is_err());
}

/// The client behaviour that crashes gnome-keyring: OpenSession, then gone before the reply.
#[test]
fn clients_leaving_mid_call_never_crash_it() {
    let mut sb = with_login("race");
    let mut kids = Vec::new();
    for _ in 0..8 {
        let addr = sb.addr.clone();
        kids.push(std::thread::spawn(move || {
            for i in 0..150 {
                let mut c = Command::new("busctl");
                c.arg(format!("--address={addr}")).args(["call"]);
                if i % 2 == 0 {
                    c.arg("--expect-reply=no");
                } else {
                    c.arg("--timeout=0.001");
                }
                c.args([SVC, SP, SI, "OpenSession", "sv", "plain", "s", ""]).stdout(Stdio::null()).stderr(Stdio::null());
                let _ = c.status();
                let mut c = Command::new("busctl");
                c.arg(format!("--address={addr}")).args(["call", "--expect-reply=no", SVC, SP, SI, "SearchItems", "a{ss}", "0"]).stdout(Stdio::null()).stderr(Stdio::null());
                let _ = c.status();
            }
        }));
    }
    for k in kids {
        k.join().unwrap();
    }
    assert!(sb.alive(), "prism-secretd died: {}", sb.log());
    let (ok, out) = sb.tool(&["lookup", "service", "test", "user", "me"], None);
    assert!(ok && out == "s3cret");
}

#[test]
fn another_keyring_is_left_alone() {
    let mut sb = Sandbox::new("taken");
    let other = zbus::blocking::connection::Builder::address(sb.addr.as_str()).unwrap().name(SVC).unwrap().build().unwrap();
    let mut c = Command::new(env!("CARGO_BIN_EXE_prism-secretd"));
    sb.env(&mut c);
    let st = c.stdout(Stdio::null()).stderr(Stdio::null()).status().unwrap();
    assert_eq!(st.code(), Some(3), "must exit 3 when the name is taken");
    drop(other);
    // And a second prism-secretd does not replace the first.
    sb.start();
    let mut c = Command::new(env!("CARGO_BIN_EXE_prism-secretd"));
    sb.env(&mut c);
    assert_eq!(c.stdout(Stdio::null()).stderr(Stdio::null()).status().unwrap().code(), Some(3));
    assert!(sb.alive());
}

#[test]
fn collections_aliases_and_properties() {
    let sb = with_login("colls");
    let conn = sb.conn();
    // A second collection through CreateCollection (asks a new password).
    sb.passwords(&[Some("work-pw")]);
    let props: HashMap<&str, Value> = HashMap::from([("org.freedesktop.Secret.Collection.Label", Value::from("Work Stuff"))]);
    let (path, prompt): (OwnedObjectPath, OwnedObjectPath) = call(&conn, SP, SI, "CreateCollection", &(props, "")).unwrap();
    assert_eq!(path.as_str(), "/");
    let (dismissed, result) = run_prompt(&conn, &prompt);
    assert!(!dismissed);
    let work = OwnedObjectPath::try_from(result).unwrap();
    assert_eq!(work.as_str(), "/org/freedesktop/secrets/collection/work_stuff");
    assert_eq!(prop::<String>(&conn, work.as_str(), "org.freedesktop.Secret.Collection", "Label"), "Work Stuff");
    let all: Vec<OwnedObjectPath> = prop(&conn, SP, SI, "Collections");
    assert_eq!(all.len(), 3, "login, session, work_stuff: {all:?}");
    // Alias it, read it back, through the alias path too.
    let _: () = call(&conn, SP, SI, "SetAlias", &("work", work.clone())).unwrap();
    let back: OwnedObjectPath = call(&conn, SP, SI, "ReadAlias", &("work",)).unwrap();
    assert_eq!(back, work);
    assert_eq!(prop::<String>(&conn, "/org/freedesktop/secrets/aliases/work", "org.freedesktop.Secret.Collection", "Label"), "Work Stuff");
    let none: OwnedObjectPath = call(&conn, SP, SI, "ReadAlias", &("nothing",)).unwrap();
    assert_eq!(none.as_str(), "/");
    // CreateCollection with an existing alias returns it, no prompt.
    let (path, prompt): (OwnedObjectPath, OwnedObjectPath) = call(&conn, SP, SI, "CreateCollection", &(HashMap::<&str, Value>::new(), "work")).unwrap();
    assert_eq!((path, prompt.as_str()), (work.clone(), "/"));
    // Rename it.
    let _: () = conn
        .call_method(Some(SVC), work.as_str(), Some("org.freedesktop.DBus.Properties"), "Set", &("org.freedesktop.Secret.Collection", "Label", Value::from("Job")))
        .unwrap()
        .body()
        .deserialize()
        .unwrap();
    assert_eq!(prop::<String>(&conn, work.as_str(), "org.freedesktop.Secret.Collection", "Label"), "Job");
    // An item through CreateItem, then delete it.
    let session = plain_session(&conn);
    let props: HashMap<&str, Value> = HashMap::from([
        ("org.freedesktop.Secret.Item.Label", Value::from("vpn")),
        ("org.freedesktop.Secret.Item.Attributes", Value::from(attrs(&[("k", "v")]))),
    ]);
    let (item, _): (OwnedObjectPath, OwnedObjectPath) = call(&conn, work.as_str(), "org.freedesktop.Secret.Collection", "CreateItem", &(props, (session.clone(), Vec::<u8>::new(), b"vpn-pass".to_vec(), "text/plain"), false)).unwrap();
    let items: Vec<OwnedObjectPath> = prop(&conn, work.as_str(), "org.freedesktop.Secret.Collection", "Items");
    assert_eq!(items, vec![item.clone()]);
    let attrs_back: HashMap<String, String> = prop(&conn, item.as_str(), "org.freedesktop.Secret.Item", "Attributes");
    assert_eq!(attrs_back, attrs(&[("k", "v")]));
    let _: OwnedObjectPath = call(&conn, item.as_str(), "org.freedesktop.Secret.Item", "Delete", &()).unwrap();
    let items: Vec<OwnedObjectPath> = prop(&conn, work.as_str(), "org.freedesktop.Secret.Collection", "Items");
    assert!(items.is_empty());
    // Delete the collection: confirmed through the prompter; the file is set aside.
    sb.confirms(&[true]);
    let prompt: OwnedObjectPath = call(&conn, work.as_str(), "org.freedesktop.Secret.Collection", "Delete", &()).unwrap();
    let (dismissed, _) = run_prompt(&conn, &prompt);
    assert!(!dismissed);
    let all: Vec<OwnedObjectPath> = prop(&conn, SP, SI, "Collections");
    assert_eq!(all.len(), 2);
    assert!(!sb.data().join("work_stuff.pkr").exists());
    assert!(std::fs::read_dir(sb.data()).unwrap().flatten().any(|e| e.file_name().to_string_lossy().starts_with("work_stuff.pkr.deleted-")));
}

#[test]
fn session_collection_is_memory_only() {
    let sb = with_login("sesscoll");
    let (ok, _) = sb.tool(&["store", "--collection=/org/freedesktop/secrets/aliases/session", "--label=tmp", "temp", "1"], Some("gone later"));
    assert!(ok);
    let (_, out) = sb.tool(&["lookup", "temp", "1"], None);
    assert_eq!(out, "gone later");
    assert!(!sb.data().join("session.pkr").exists());
}

#[test]
fn unlock_with_password_for_the_lock_screen() {
    let sb = with_login("pwunlock");
    let conn = sb.conn();
    let login = OwnedObjectPath::try_from("/org/freedesktop/secrets/collection/login").unwrap();
    let _: (Vec<OwnedObjectPath>, OwnedObjectPath) = call(&conn, SP, SI, "Lock", &(vec![login.clone()],)).unwrap();
    let session = plain_session(&conn);
    let ok: bool = call(&conn, SP, "org.prism.Secret", "UnlockWithPassword", &(login.clone(), (session.clone(), Vec::<u8>::new(), b"nope".to_vec(), "text/plain"))).unwrap();
    assert!(!ok);
    assert!(prop::<bool>(&conn, login.as_str(), "org.freedesktop.Secret.Collection", "Locked"));
    let ok: bool = call(&conn, SP, "org.prism.Secret", "UnlockWithPassword", &(login.clone(), (session, Vec::<u8>::new(), b"pw".to_vec(), "text/plain"))).unwrap();
    assert!(ok);
    assert!(!prop::<bool>(&conn, login.as_str(), "org.freedesktop.Secret.Collection", "Locked"));
    assert_eq!(sb.asked().len(), 1, "no prompt for a password given directly");
}

#[test]
fn secret_portal_gives_each_app_its_own_key() {
    let sb = with_login("portal");
    let conn = sb.conn();
    let get = |app: &str| -> Vec<u8> {
        let (r, mut w) = std::io::pipe().unwrap();
        let fd = zbus::zvariant::OwnedFd::from(std::os::fd::OwnedFd::from(w.try_clone().unwrap()));
        drop(w.flush());
        let (code, _): (u32, HashMap<String, OwnedValue>) = conn
            .call_method(Some("org.freedesktop.impl.portal.desktop.prism.secret"), "/org/freedesktop/portal/desktop", Some("org.freedesktop.impl.portal.Secret"), "RetrieveSecret", &(OwnedObjectPath::try_from("/r/1").unwrap(), app, fd, HashMap::<&str, Value>::new()))
            .unwrap()
            .body()
            .deserialize()
            .unwrap();
        assert_eq!(code, 0);
        drop(w);
        let mut b = Vec::new();
        std::io::Read::read_to_end(&mut { r }, &mut b).unwrap();
        b
    };
    let a = get("org.example.A");
    assert_eq!(a.len(), 64);
    assert_eq!(get("org.example.A"), a);
    let b = get("org.example.B");
    assert_eq!(b.len(), 64);
    assert_ne!(a, b);
}

#[test]
fn hardened_process() {
    let mut sb = with_login("hardened");
    let pid = sb.pid();
    // Not dumpable: /proc/<pid>/environ is root's, not ours.
    assert!(std::fs::read(format!("/proc/{pid}/environ")).is_err(), "the daemon is dumpable");
    let status = std::fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
    let locked_kb: u64 = status.lines().find_map(|l| l.strip_prefix("VmLck:")).map(|v| v.trim().trim_end_matches(" kB").trim().parse().unwrap()).unwrap();
    assert!(locked_kb > 0, "no memory locked: {status}");
    let mode = |p: &Path| std::os::unix::fs::PermissionsExt::mode(&std::fs::metadata(p).unwrap().permissions()) & 0o777;
    assert_eq!(mode(&sb.data()), 0o700);
    assert_eq!(mode(&sb.data().join("login.pkr")), 0o600);
    assert!(sb.alive());
}

#[test]
fn damaged_file_falls_back_to_backup() {
    let mut sb = with_login("damaged");
    // A second save so a backup exists.
    let (ok, _) = sb.tool(&["store", "--label=Second", "service", "test", "user", "you"], Some("two"));
    assert!(ok);
    sb.stop();
    let f = sb.data().join("login.pkr");
    let mut b = std::fs::read(&f).unwrap();
    let n = b.len();
    b[n - 5] ^= 0xff;
    std::fs::write(&f, b).unwrap();
    sb.start();
    sb.passwords(&[Some("pw")]);
    let (ok, out) = sb.tool(&["lookup", "service", "test", "user", "me"], None);
    assert!(ok, "{}", sb.log());
    assert_eq!(out, "s3cret");
    assert!(sb.log().contains("restored its backup"), "{}", sb.log());
    assert!(std::fs::read_dir(sb.data()).unwrap().flatten().any(|e| e.file_name().to_string_lossy().starts_with("login.pkr.damaged-")));
}

#[test]
fn many_clients_at_once() {
    let sb = Arc::new(with_login("parallel"));
    let mut ts = Vec::new();
    for t in 0..8 {
        let sb = sb.clone();
        ts.push(std::thread::spawn(move || {
            for i in 0..10 {
                let k = format!("{t}-{i}");
                let (ok, _) = sb.tool(&["store", "--label=p", "par", &k], Some(&k));
                assert!(ok);
                let (ok, out) = sb.tool(&["lookup", "par", &k], None);
                assert!(ok && out == k, "{k}: {out}");
            }
        }));
    }
    for t in ts {
        t.join().unwrap();
    }
    let (_, out) = sb.tool(&["search", "--all", "par", "0-0"], None);
    let conn = sb.conn();
    let (u, _): (Vec<OwnedObjectPath>, Vec<OwnedObjectPath>) = call(&conn, SP, SI, "SearchItems", &(attrs(&[("par", "0-0")]),)).unwrap();
    assert_eq!(u.len(), 1);
    // (secret-tool prints attributes on stderr; read them over the bus.)
    let a: HashMap<String, String> = prop(&conn, u[0].as_str(), "org.freedesktop.Secret.Item", "Attributes");
    assert_eq!(a, attrs(&[("par", "0-0")]));
    assert!(out.contains("secret = 0-0"), "{out}");
    let items: Vec<OwnedObjectPath> = prop(&conn, "/org/freedesktop/secrets/collection/login", "org.freedesktop.Secret.Collection", "Items");
    assert_eq!(items.len(), 81, "every item stored once, beside the first one");
}

/// A user who takes 35 s to type: no D-Bus timeout on the way (dbus-daemon here).
#[test]
#[ignore]
fn slow_answer() {
    let mut sb = Sandbox::new("slow");
    sb.start();
    sb.prompter.lock().unwrap().delay = 35;
    sb.passwords(&[Some("pw")]);
    let mut c = Command::new("secret-tool");
    sb.env(&mut c);
    let mut child = c.args(["store", "--label=x", "a", "b"]).stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(b"v").unwrap();
    let out = wait_timeout(child, Duration::from_secs(60));
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
}
