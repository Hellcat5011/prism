//! The private-bus sandbox shared by the daemon and setup tests.
#![allow(dead_code)]

use std::collections::{HashMap, VecDeque};
use std::io::Write;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use prism_secret::dh::{Dh, Group};
use zbus::blocking::Connection;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

pub const SVC: &str = "org.freedesktop.secrets";
pub const SP: &str = "/org/freedesktop/secrets";
pub const SI: &str = "org.freedesktop.Secret.Service";

pub type WireSecret = (OwnedObjectPath, Vec<u8>, Vec<u8>, String);

// ── Harness ─────────────────────────────────────────────────────────────

pub struct Sandbox {
    pub root: PathBuf,
    pub addr: String,
    bus: Child,
    pub daemon: Option<Child>,
    pub prompter: Arc<Mutex<Script>>,
    _prompter_conn: Option<Connection>,
}

#[derive(Default)]
pub struct Script {
    /// Seconds to wait before answering (a user typing slowly).
    pub delay: u64,
    /// Answers in order: Some(password) or None to dismiss.
    pub passwords: VecDeque<Option<String>>,
    pub confirms: VecDeque<bool>,
    /// The properties of every question asked.
    pub asked: Vec<HashMap<String, String>>,
    /// Ids closed with Done.
    pub done: Vec<String>,
    /// Answers to access questions (index, -1 closed); "Allow" (0) when none are queued.
    pub choose: VecDeque<i32>,
    /// The access questions asked.
    pub access_asked: Vec<HashMap<String, String>>,
    /// Seconds to wait before answering an access question.
    pub choose_delay: u64,
    /// Password questions with an id wait until Done(id), then answer "closed".
    pub hold: bool,
}

fn answer_password(script: &Arc<Mutex<Script>>, props: HashMap<String, String>, public: Vec<u8>) -> (bool, Vec<u8>, Vec<u8>, Vec<u8>) {
    let (delay, hold) = {
        let s = script.lock().unwrap();
        (s.delay, s.hold)
    };
    if hold {
        if let Some(id) = props.get("id").cloned() {
            script.lock().unwrap().asked.push(props);
            let t = Instant::now();
            while !script.lock().unwrap().done.contains(&id) && t.elapsed() < Duration::from_secs(20) {
                std::thread::sleep(Duration::from_millis(20));
            }
            return (true, Vec::new(), Vec::new(), Vec::new());
        }
    }
    std::thread::sleep(Duration::from_secs(delay));
    let mut s = script.lock().unwrap();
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

struct Prompter(Arc<Mutex<Script>>);

#[zbus::interface(name = "org.prism.SecretPrompter")]
impl Prompter {
    pub async fn ask_password(&self, props: HashMap<String, String>, public: Vec<u8>) -> (bool, Vec<u8>, Vec<u8>, Vec<u8>) {
        let script = self.0.clone();
        blocking::unblock(move || answer_password(&script, props, public)).await
    }

    pub fn choose(&self, props: HashMap<String, String>, choices: Vec<String>) -> i32 {
        assert_eq!(choices, vec!["Allow".to_string(), "Deny".to_string()]);
        let delay = self.0.lock().unwrap().choose_delay;
        std::thread::sleep(Duration::from_secs(delay));
        let mut s = self.0.lock().unwrap();
        s.access_asked.push(props);
        s.choose.pop_front().unwrap_or(0)
    }

    pub fn done(&self, id: String) {
        self.0.lock().unwrap().done.push(id);
    }

    pub fn confirm(&self, props: HashMap<String, String>) -> bool {
        let mut s = self.0.lock().unwrap();
        s.asked.push(props);
        s.confirms.pop_front().unwrap_or(false)
    }
}

impl Sandbox {
    pub fn new(name: &str) -> Sandbox {
        Sandbox::with_prompter(name, true)
    }

    pub fn with_prompter(name: &str, prompter: bool) -> Sandbox {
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

    pub fn data(&self) -> PathBuf {
        self.root.join("home/.local/share/prism/keyring")
    }

    pub fn env(&self, c: &mut Command) {
        c.env("DBUS_SESSION_BUS_ADDRESS", &self.addr).env("HOME", self.root.join("home")).env_remove("XDG_DATA_HOME");
        // The one extra path the portal backend answers (a copy of busctl, see the portal test).
        c.env("PRISM_SECRET_TEST_PORTAL", self.root.join("xdg-desktop-portal"));
    }

    pub fn start(&mut self) {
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

    pub fn stop(&mut self) {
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

    pub fn alive(&mut self) -> bool {
        matches!(self.daemon.as_mut().map(|d| d.try_wait()), Some(Ok(None)))
    }

    pub fn pid(&self) -> u32 {
        self.daemon.as_ref().unwrap().id()
    }

    pub fn log(&self) -> String {
        std::fs::read_to_string(self.root.join("daemon.log")).unwrap_or_default()
    }

    pub fn conn(&self) -> Connection {
        zbus::blocking::connection::Builder::address(self.addr.as_str()).unwrap().build().unwrap()
    }

    pub fn passwords(&self, answers: &[Option<&str>]) {
        self.prompter.lock().unwrap().passwords.extend(answers.iter().map(|a| a.map(str::to_string)));
    }

    pub fn confirms(&self, answers: &[bool]) {
        self.prompter.lock().unwrap().confirms.extend(answers);
    }

    pub fn access_asked(&self) -> Vec<HashMap<String, String>> {
        self.prompter.lock().unwrap().access_asked.clone()
    }

    pub fn chooses(&self, answers: &[i32]) {
        self.prompter.lock().unwrap().choose.extend(answers);
    }

    pub fn asked(&self) -> Vec<HashMap<String, String>> {
        self.prompter.lock().unwrap().asked.clone()
    }

    /// Run secret-tool; (success, stdout).
    pub fn tool(&self, args: &[&str], stdin: Option<&str>) -> (bool, String) {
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

impl Sandbox {
    /// Run prism-secretd (a trusted caller of org.prism.Secret) with `args`; (exit code, stdout).
    pub fn secretd(&self, args: &[&str], stdin: Option<&[u8]>) -> (i32, String) {
        let mut c = Command::new(env!("CARGO_BIN_EXE_prism-secretd"));
        self.env(&mut c);
        c.args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = c.spawn().expect("prism-secretd");
        {
            let mut i = child.stdin.take().unwrap();
            if let Some(s) = stdin {
                i.write_all(s).unwrap();
            }
        }
        let out = wait_timeout(child, Duration::from_secs(30));
        (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).to_string())
    }

    /// Unlock every collection with `pw` as the lock screen and the PAM helper do (through
    /// `prism-secretd --login-unlock`). True when none is left locked.
    pub fn unlock_with(&self, pw: &[u8]) -> bool {
        match self.secretd(&["--login-unlock"], Some(pw)) {
            (0, _) => true,
            (5, _) => false,
            (code, out) => panic!("prism-secretd --login-unlock exited with {code}: {out} {}", self.log()),
        }
    }

    /// The remembered access answers for the default keyring: (id, allowed, name).
    pub fn access_list(&self) -> Vec<(String, bool, String)> {
        let (code, out) = self.secretd(&["--access"], None);
        assert_eq!(code, 0, "prism-secretd --access: {out}");
        out.lines()
            .filter_map(|l| {
                let mut f = l.splitn(3, '\t');
                Some((f.next()?.to_string(), f.next()? == "allow", f.next().unwrap_or("").to_string()))
            })
            .collect()
    }

    pub fn forget_access(&self, id: &str) -> bool {
        let (code, out) = self.secretd(&["--forget-access", id], None);
        assert_eq!(code, 0, "prism-secretd --forget-access: {out}");
        out.trim() == "forgotten"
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

pub fn wait_timeout(mut child: Child, limit: Duration) -> std::process::Output {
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

pub fn has_owner(conn: &Connection, name: &str) -> bool {
    conn.call_method(Some("org.freedesktop.DBus"), "/org/freedesktop/DBus", Some("org.freedesktop.DBus"), "NameHasOwner", &(name,))
        .ok()
        .and_then(|r| r.body().deserialize::<bool>().ok())
        .unwrap_or(false)
}

pub fn call<B: serde::Serialize + zbus::zvariant::DynamicType, R: for<'a> serde::Deserialize<'a> + zbus::zvariant::Type>(
    conn: &Connection,
    path: &str,
    iface: &str,
    method: &str,
    body: &B,
) -> zbus::Result<R> {
    conn.call_method(Some(SVC), path, Some(iface), method, body)?.body().deserialize::<R>()
}

pub fn prop<T: TryFrom<OwnedValue>>(conn: &Connection, path: &str, iface: &str, name: &str) -> T
where
    T::Error: std::fmt::Debug,
{
    let v: OwnedValue = call(conn, path, "org.freedesktop.DBus.Properties", "Get", &(iface, name)).unwrap();
    T::try_from(v).unwrap()
}

pub fn plain_session(conn: &Connection) -> OwnedObjectPath {
    let (_, path): (OwnedValue, OwnedObjectPath) = call(conn, SP, SI, "OpenSession", &("plain", Value::from(""))).unwrap();
    path
}

/// Run a prompt from `conn` and wait for its Completed: (dismissed, result).
pub fn run_prompt(conn: &Connection, prompt: &OwnedObjectPath) -> (bool, OwnedValue) {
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

pub fn attrs(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

/// A sandbox whose default keyring "login" (password "pw") holds one secret-tool item.
pub fn with_login(name: &str) -> Sandbox {
    let mut sb = Sandbox::new(name);
    sb.start();
    sb.passwords(&[Some("pw")]);
    let (ok, _) = sb.tool(&["store", "--label=Test item", "service", "test", "user", "me"], Some("s3cret"));
    assert!(ok, "store failed: {}", sb.log());
    sb
}

