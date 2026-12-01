//! pam_prism_keyring.so, stage A: the real libpam (pam_start_confdir: service files in a temp
//! folder, never /etc/pam.d), the module's test build (paths from PRISM_PAM_TEST_*), the real
//! prism-secretd on a private bus. As the current user, so the privilege drop itself is covered
//! by stage B (a container with greetd). Every case checks that each PAM call returns at once
//! and never fails the stack.

mod common;

use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, Once};
use std::time::{Duration, Instant};

use common::*;
use zbus::zvariant::OwnedObjectPath;

const PAM_SUCCESS: c_int = 0;
/// No PAM call may take longer (the module never waits for its helper).
const FAST: Duration = Duration::from_millis(300);

#[repr(C)]
struct PamMessage {
    style: c_int,
    msg: *const c_char,
}
#[repr(C)]
struct PamResponse {
    resp: *mut c_char,
    code: c_int,
}
#[repr(C)]
struct PamConv {
    conv: extern "C" fn(c_int, *mut *const PamMessage, *mut *mut PamResponse, *mut c_void) -> c_int,
    data: *mut c_void,
}

#[link(name = "pam")]
unsafe extern "C" {
    fn pam_start_confdir(service: *const c_char, user: *const c_char, conv: *const PamConv, confdir: *const c_char, pamh: *mut *mut c_void) -> c_int;
    fn pam_authenticate(pamh: *mut c_void, flags: c_int) -> c_int;
    fn pam_open_session(pamh: *mut c_void, flags: c_int) -> c_int;
    fn pam_close_session(pamh: *mut c_void, flags: c_int) -> c_int;
    fn pam_chauthtok(pamh: *mut c_void, flags: c_int) -> c_int;
    fn pam_end(pamh: *mut c_void, status: c_int) -> c_int;
}

/// What the conversation answers: "password", "old", "new".
struct Answers {
    password: Vec<u8>,
    old: Vec<u8>,
    new: Vec<u8>,
}

extern "C" fn conv(n: c_int, msgs: *mut *const PamMessage, resp: *mut *mut PamResponse, data: *mut c_void) -> c_int {
    let a = unsafe { &*(data as *const Answers) };
    unsafe {
        let out = libc::calloc(n as usize, std::mem::size_of::<PamResponse>()) as *mut PamResponse;
        for i in 0..n as usize {
            let m = &**msgs.add(i);
            let prompt = CStr::from_ptr(m.msg).to_bytes();
            let v: &[u8] = match prompt {
                b"old" => &a.old,
                b"new" => &a.new,
                _ => &a.password,
            };
            let c = CString::new(v.to_vec()).unwrap();
            (*out.add(i)).resp = libc::strdup(c.as_ptr());
        }
        *resp = out;
    }
    PAM_SUCCESS
}

static BUILD: Once = Once::new();
/// The PAM cases change this process's environment: one at a time.
static SERIAL: Mutex<()> = Mutex::new(());

fn workspace() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..").canonicalize().unwrap()
}

/// (module, password-setting test module), the test build.
fn modules() -> (PathBuf, PathBuf) {
    let target = workspace().join("target/pam-test");
    BUILD.call_once(|| {
        let st = Command::new(env!("CARGO"))
            .args(["build", "--release", "-p", "pam-prism-keyring", "--features", "test-hooks", "--lib", "--examples", "--target-dir"])
            .arg(&target)
            .current_dir(workspace())
            .status()
            .unwrap();
        assert!(st.success(), "building the PAM module");
    });
    (target.join("release/libpam_prism_keyring.so"), target.join("release/examples/libpam_test_authtok.so"))
}

fn me() -> String {
    unsafe {
        let pw = libc::getpwuid(libc::getuid());
        CStr::from_ptr((*pw).pw_name).to_string_lossy().to_string()
    }
}

struct Pam {
    confdir: PathBuf,
}

impl Pam {
    /// A service with the module as greetd would have it (`kind` "optional" or "required").
    fn new(root: &Path, kind: &str) -> Pam {
        let (module, authtok) = modules();
        let confdir = root.join("pam.d");
        std::fs::create_dir_all(&confdir).unwrap();
        let m = module.display();
        let a = authtok.display();
        std::fs::write(
            confdir.join("prism-test"),
            format!(
                "auth required {a}\nauth {kind} {m}\naccount required pam_permit.so\nsession {kind} {m}\nsession required pam_permit.so\npassword required {a}\npassword {kind} {m}\n"
            ),
        )
        .unwrap();
        Pam { confdir }
    }

    fn start(&self, answers: &Answers) -> *mut c_void {
        let c = PamConv { conv, data: answers as *const Answers as *mut c_void };
        let svc = CString::new("prism-test").unwrap();
        let user = CString::new(me()).unwrap();
        let dir = CString::new(self.confdir.to_string_lossy().as_bytes()).unwrap();
        let mut h: *mut c_void = std::ptr::null_mut();
        // libpam copies the conversation struct.
        let rc = unsafe { pam_start_confdir(svc.as_ptr(), user.as_ptr(), &c, dir.as_ptr(), &mut h) };
        assert_eq!(rc, PAM_SUCCESS, "pam_start_confdir");
        h
    }

    /// authenticate + open_session + close_session; each must succeed, fast.
    fn login(&self, password: &[u8]) {
        let a = Answers { password: password.to_vec(), old: Vec::new(), new: Vec::new() };
        let h = self.start(&a);
        for (what, f) in [("authenticate", pam_authenticate as unsafe extern "C" fn(*mut c_void, c_int) -> c_int), ("open_session", pam_open_session), ("close_session", pam_close_session)] {
            let t = Instant::now();
            let rc = unsafe { f(h, 0) };
            assert!(t.elapsed() < FAST, "{what} took {:?}", t.elapsed());
            assert_eq!(rc, PAM_SUCCESS, "{what} failed the stack");
        }
        unsafe { pam_end(h, PAM_SUCCESS) };
    }

    fn change(&self, old: &[u8], new: &[u8]) {
        let a = Answers { password: Vec::new(), old: old.to_vec(), new: new.to_vec() };
        let h = self.start(&a);
        let t = Instant::now();
        let rc = unsafe { pam_chauthtok(h, 0) };
        assert!(t.elapsed() < FAST, "chauthtok took {:?}", t.elapsed());
        assert_eq!(rc, PAM_SUCCESS);
        unsafe { pam_end(h, PAM_SUCCESS) };
    }
}

const LOGIN: &str = "/org/freedesktop/secrets/collection/login";

struct Case {
    sb: Sandbox,
    pam: Pam,
    _lock: std::sync::MutexGuard<'static, ()>,
}

/// A sandbox with a locked "login" keyring (password "pw"), switched on, the module's paths
/// pointing at it.
fn case(name: &str, kind: &str) -> Case {
    let lock = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let sb = with_login(name);
    prism_secret::client::lock_all(&sb.conn()).unwrap();
    let rt = sb.root.join("rt");
    std::fs::create_dir_all(&rt).unwrap();
    let sock = sb.addr.strip_prefix("unix:path=").unwrap().split(',').next().unwrap().to_string();
    std::os::unix::fs::symlink(sock, rt.join("bus")).unwrap();
    let state = sb.root.join("home/.local/state/prism");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(state.join("keyring-switch"), "enabled prism-secretd.service\n").unwrap();
    unsafe {
        std::env::set_var("PRISM_PAM_TEST_HOME", sb.root.join("home"));
        std::env::set_var("PRISM_PAM_TEST_RUNTIME", &rt);
        std::env::set_var("PRISM_PAM_TEST_HELPER", env!("CARGO_BIN_EXE_prism-secretd"));
    }
    let pam = Pam::new(&sb.root, kind);
    Case { sb, pam, _lock: lock }
}

fn locked(sb: &Sandbox) -> bool {
    prop::<bool>(&sb.conn(), LOGIN, "org.freedesktop.Secret.Collection", "Locked")
}

fn wait_unlocked(sb: &Sandbox, limit: Duration) -> bool {
    let t = Instant::now();
    while t.elapsed() < limit {
        if !locked(sb) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

/// The helper processes running (the PAM cases run one at a time).
fn helpers(_sb: &Sandbox) -> Vec<u32> {
    let exe = env!("CARGO_BIN_EXE_prism-secretd").as_bytes();
    let mut v = Vec::new();
    for e in std::fs::read_dir("/proc").unwrap().flatten() {
        let Ok(pid) = e.file_name().to_string_lossy().parse::<u32>() else { continue };
        let cmd = std::fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
        let mut args = cmd.split(|b| *b == 0);
        if args.next() == Some(exe) && matches!(args.next(), Some(b"--login-unlock") | Some(b"--change-password")) {
            v.push(pid);
        }
    }
    v
}

#[test]
fn login_unlocks_the_keyring() {
    let c = case("pam-login", "optional");
    assert!(locked(&c.sb));
    c.pam.login(b"pw");
    assert!(wait_unlocked(&c.sb, Duration::from_secs(10)), "not unlocked: {}", c.sb.log());
    // No card was shown.
    assert_eq!(c.sb.asked().len(), 1, "only the first store's new-keyring question");
}

#[test]
fn a_required_line_never_fails_the_login() {
    // Even written "required", the module never fails the stack (it only returns PAM_IGNORE).
    let c = case("pam-required", "required");
    c.pam.login(b"wrong password");
    c.pam.login(b"pw");
    assert!(wait_unlocked(&c.sb, Duration::from_secs(10)));
}

#[test]
fn a_wrong_password_leaves_it_locked() {
    let mut c = case("pam-wrong", "optional");
    c.pam.login(b"not it");
    std::thread::sleep(Duration::from_secs(3));
    assert!(locked(&c.sb));
    assert!(c.sb.alive());
}

#[test]
fn nothing_happens_unless_switched_on() {
    let c = case("pam-off", "optional");
    std::fs::remove_file(c.sb.root.join("home/.local/state/prism/keyring-switch")).unwrap();
    c.pam.login(b"pw");
    std::thread::sleep(Duration::from_secs(2));
    assert!(locked(&c.sb));
    assert!(helpers(&c.sb).is_empty(), "a helper ran");
}

#[test]
fn odd_passwords_are_safe() {
    let c = case("pam-odd", "optional");
    // Too long (ignored), empty (nothing to keep), bytes that are not UTF-8, almost too long.
    for pw in [vec![b'x'; 5000], Vec::new(), vec![0xff, 0xfe, 0x80, b'a'], vec![b'y'; 4096]] {
        c.pam.login(&pw);
    }
    std::thread::sleep(Duration::from_secs(2));
    assert!(locked(&c.sb));
    c.pam.login(b"pw");
    assert!(wait_unlocked(&c.sb, Duration::from_secs(10)));
}

#[test]
fn missing_helper_or_bus_never_holds_up_the_login() {
    let c = case("pam-missing", "optional");
    unsafe { std::env::set_var("PRISM_PAM_TEST_HELPER", "/nonexistent/prism-secretd") };
    c.pam.login(b"pw");
    assert!(helpers(&c.sb).is_empty());
    // No bus yet: the login returns at once; the helper waits for the bus on its own.
    unsafe { std::env::set_var("PRISM_PAM_TEST_HELPER", env!("CARGO_BIN_EXE_prism-secretd")) };
    std::fs::remove_file(c.sb.root.join("rt/bus")).unwrap();
    c.pam.login(b"pw");
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(helpers(&c.sb).len(), 1, "one helper waiting for the bus");
    // The bus comes: the waiting helper unlocks.
    let sock = c.sb.addr.strip_prefix("unix:path=").unwrap().split(',').next().unwrap().to_string();
    std::os::unix::fs::symlink(sock, c.sb.root.join("rt/bus")).unwrap();
    assert!(wait_unlocked(&c.sb, Duration::from_secs(10)), "the waiting helper did not unlock");
}

#[test]
fn session_without_authentication_does_nothing() {
    let c = case("pam-noauth", "optional");
    let a = Answers { password: b"pw".to_vec(), old: Vec::new(), new: Vec::new() };
    let h = c.pam.start(&a);
    unsafe {
        assert_eq!(pam_open_session(h, 0), PAM_SUCCESS);
        // Twice after one authentication: the password was used once and dropped.
        assert_eq!(pam_close_session(h, 0), PAM_SUCCESS);
        pam_end(h, PAM_SUCCESS);
    }
    std::thread::sleep(Duration::from_secs(2));
    assert!(locked(&c.sb));
    let h = c.pam.start(&a);
    unsafe {
        assert_eq!(pam_authenticate(h, 0), PAM_SUCCESS);
        assert_eq!(pam_open_session(h, 0), PAM_SUCCESS);
        assert_eq!(pam_open_session(h, 0), PAM_SUCCESS);
        pam_end(h, PAM_SUCCESS);
    }
    assert!(wait_unlocked(&c.sb, Duration::from_secs(10)));
}

#[test]
fn logins_from_many_threads_at_once() {
    let c = case("pam-threads", "optional");
    let pam = &c.pam;
    std::thread::scope(|s| {
        for i in 0..8 {
            s.spawn(move || {
                // Some wrong, most right.
                let pw: &[u8] = if i % 3 == 0 { b"bad" } else { b"pw" };
                pam.login(pw);
            });
        }
    });
    assert!(wait_unlocked(&c.sb, Duration::from_secs(15)));
    let mut sb = c.sb;
    assert!(sb.alive());
}

#[test]
fn a_host_that_ignores_sigchld() {
    let c = case("pam-sigchld", "optional");
    let old = unsafe { libc::signal(libc::SIGCHLD, libc::SIG_IGN) };
    c.pam.login(b"pw");
    unsafe { libc::signal(libc::SIGCHLD, old) };
    assert!(wait_unlocked(&c.sb, Duration::from_secs(10)));
}

#[test]
fn password_change_follows_with_the_keyring_running() {
    let c = case("pam-chpw", "optional");
    let conn = c.sb.conn();
    c.pam.change(b"pw", b"new-pw");
    std::thread::sleep(Duration::from_secs(3));
    assert!(locked(&c.sb), "a locked keyring stays locked");
    assert!(!prism_secret::client::unlock_all_with_password(&conn, b"pw").unwrap(), "the old password still opens it");
    assert!(prism_secret::client::unlock_all_with_password(&conn, b"new-pw").unwrap());
    // And again while it is open: still open, items intact.
    c.pam.change(b"new-pw", b"third");
    std::thread::sleep(Duration::from_secs(3));
    assert!(!locked(&c.sb));
    assert_eq!(c.sb.tool(&["lookup", "service", "test", "user", "me"], None).1, "s3cret");
    prism_secret::client::lock_all(&conn).unwrap();
    assert!(prism_secret::client::unlock_all_with_password(&conn, b"third").unwrap());
    // A wrong old password changes nothing.
    c.pam.change(b"wrong", b"fourth");
    std::thread::sleep(Duration::from_secs(2));
    prism_secret::client::lock_all(&conn).unwrap();
    assert!(prism_secret::client::unlock_all_with_password(&conn, b"third").unwrap());
}

#[test]
fn password_change_without_the_keyring_running() {
    let mut c = case("pam-chpw-files", "optional");
    c.sb.stop();
    c.pam.change(b"pw", b"offline-pw");
    let file = c.sb.data().join("login.pkr");
    let t = Instant::now();
    loop {
        let l = prism_secret::store::LockedKeyring::read(&file).unwrap();
        if l.unlock(b"offline-pw").is_ok() {
            break;
        }
        assert!(t.elapsed() < Duration::from_secs(15), "the file was not changed");
        std::thread::sleep(Duration::from_millis(200));
    }
    let l = prism_secret::store::LockedKeyring::read(&file).unwrap();
    assert!(l.unlock(b"pw").is_err());
    let k = l.unlock(b"offline-pw").unwrap();
    assert_eq!(k.collection.items.len(), 1);
    let _ = OwnedObjectPath::try_from("/").unwrap();
}

/// What the helper gets: the password alone on stdin, a short clean environment, no other
/// open file, the user's ids, its own session. A stand-in script records it all.
#[test]
fn the_helper_gets_only_the_password() {
    let c = case("pam-helper", "optional");
    let out = c.sb.root.join("helper-report");
    let script = c.sb.root.join("fake-helper.sh");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\n{{ echo \"mode=$1\"; echo \"uid=$(id -u) gid=$(id -g)\"; echo \"sid=$(ps -o sid= -p $$) pid=$$\"; echo fds:; ls /proc/self/fd; echo env:; env | sort; }} > {o}.tmp\ncat > {o}.stdin\nmv {o}.tmp {o}\n",
            o = out.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    unsafe { std::env::set_var("PRISM_PAM_TEST_HELPER", &script) };
    // A secret-looking variable in the "login" process must not reach the helper.
    unsafe { std::env::set_var("PRISM_TEST_LEAK", "leaked") };
    c.pam.login("pässword\u{1}".as_bytes());
    unsafe { std::env::remove_var("PRISM_TEST_LEAK") };
    let t = Instant::now();
    while !out.exists() {
        assert!(t.elapsed() < Duration::from_secs(5), "the helper did not run");
        std::thread::sleep(Duration::from_millis(20));
    }
    let report = std::fs::read_to_string(&out).unwrap();
    let stdin = std::fs::read(format!("{}.stdin", out.display())).unwrap();
    assert_eq!(stdin, "pässword\u{1}".as_bytes(), "exactly the password, nothing else");
    assert!(report.contains("mode=--login-unlock"), "{report}");
    let uid = unsafe { libc::getuid() };
    assert!(report.contains(&format!("uid={uid} ")), "{report}");
    // Not in the test's session: its own (setsid).
    let me_sid = unsafe { libc::getsid(0) };
    assert!(!report.contains(&format!("sid= {me_sid} ")) && !report.contains(&format!("sid={me_sid} ")), "{report}");
    let env: Vec<&str> = report.split("env:\n").nth(1).unwrap().lines().collect();
    let names: Vec<&str> = env.iter().map(|l| l.split('=').next().unwrap()).filter(|n| !["PWD", "SHLVL", "_", "OLDPWD"].contains(n)).collect();
    assert_eq!(names, vec!["DBUS_SESSION_BUS_ADDRESS", "HOME", "LOGNAME", "PATH", "USER", "XDG_RUNTIME_DIR"], "{report}");
    assert!(!report.contains("leaked"));
    // Open files: 0, 1, 2 and the one ls itself opens to list them.
    let fds: Vec<&str> = report.split("fds:\n").nth(1).unwrap().split("env:").next().unwrap().lines().collect();
    assert!(fds.len() <= 4 && fds.starts_with(&["0", "1", "2"]), "{fds:?}");
}
