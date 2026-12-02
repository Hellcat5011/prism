//! Switching to Prism's keyring and back, on the private bus with a real gnome-keyring. The
//! systemctl used here is fake: it records each call and starts or stops the sandbox's own
//! gnome-keyring and prism-secretd, so the real user manager is never touched.

mod common;

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::*;
use prism_secret::setup::{self, Env, Provider};
use prism_secret::store::Params;

const FAST: Params = Params { memory_kib: 64, passes: 1, lanes: 1 };
const GK_PW: &str = "gnome-pw";

struct Procs {
    gkd: Option<Child>,
    prism: Option<Child>,
    calls: Vec<String>,
    fail_enable: bool,
    runs: u32,
}

fn kill(c: &mut Option<Child>) {
    if let Some(mut c) = c.take() {
        let _ = c.kill();
        let _ = c.wait();
    }
}

/// gnome-keyring on the sandbox bus, unlocked with GK_PW (its own runtime folder each time, as a
/// killed one leaves its control socket behind).
fn start_gkd(addr: &str, root: &Path, runs: &mut u32) -> Child {
    *runs += 1;
    let run = root.join(format!("gkrun{runs}"));
    std::fs::create_dir_all(&run).unwrap();
    std::fs::set_permissions(&run, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    let mut c = Command::new("gnome-keyring-daemon")
        .args(["--foreground", "--components=secrets", "--unlock"])
        .env("DBUS_SESSION_BUS_ADDRESS", addr)
        .env("HOME", root.join("home"))
        .env("XDG_RUNTIME_DIR", &run)
        .env_remove("XDG_DATA_HOME")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("gnome-keyring-daemon");
    use std::io::Write;
    c.stdin.take().unwrap().write_all(format!("{GK_PW}\n").as_bytes()).unwrap();
    c
}

fn start_prism(addr: &str, root: &Path) -> Child {
    Command::new(env!("CARGO_BIN_EXE_prism-secretd"))
        .env("DBUS_SESSION_BUS_ADDRESS", addr)
        .env("HOME", root.join("home"))
        .env_remove("XDG_DATA_HOME")
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(root.join("daemon.log")).unwrap())
        .spawn()
        .unwrap()
}

fn wait_provider(conn: &zbus::blocking::Connection, want: impl Fn(&Provider) -> bool) -> Provider {
    let t = Instant::now();
    loop {
        let p = setup::provider(conn);
        if want(&p) || t.elapsed() > Duration::from_secs(10) {
            return p;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

struct World {
    sb: Sandbox,
    procs: Arc<Mutex<Procs>>,
    env: Env,
}

impl World {
    fn new(name: &str) -> World {
        let sb = Sandbox::new(name);
        let procs = Arc::new(Mutex::new(Procs { gkd: None, prism: None, calls: Vec::new(), fail_enable: false, runs: 0 }));
        {
            let mut p = procs.lock().unwrap();
            let mut runs = p.runs;
            p.gkd = Some(start_gkd(&sb.addr, &sb.root, &mut runs));
            p.runs = runs;
        }
        let conn = sb.conn();
        assert!(matches!(wait_provider(&conn, |p| matches!(p, Provider::GnomeKeyring(_))), Provider::GnomeKeyring(_)), "gnome-keyring did not start");
        let home = sb.root.join("home");
        let (addr, root, pr) = (sb.addr.clone(), sb.root.clone(), procs.clone());
        let systemctl = move |args: &[&str]| -> Result<String, String> {
            let mut p = pr.lock().unwrap();
            p.calls.push(args.join(" "));
            match args {
                ["is-active", u] if u.starts_with("gnome-keyring") => if p.gkd.is_some() { Ok("active".into()) } else { Err("inactive".into()) },
                ["stop", "gnome-keyring-daemon.service"] => {
                    kill(&mut p.gkd);
                    Ok(String::new())
                }
                ["start", "gnome-keyring-daemon.socket"] => {
                    let mut runs = p.runs;
                    p.gkd = Some(start_gkd(&addr, &root, &mut runs));
                    p.runs = runs;
                    Ok(String::new())
                }
                ["enable", "--now", "prism-secretd.service"] => {
                    if p.fail_enable {
                        return Err("Failed to enable unit (test)".into());
                    }
                    p.prism = Some(start_prism(&addr, &root));
                    Ok(String::new())
                }
                ["disable", "--now", "prism-secretd.service"] => {
                    kill(&mut p.prism);
                    Ok(String::new())
                }
                _ => Ok(String::new()),
            }
        };
        let env = Env {
            conn,
            config_home: home.join(".config"),
            data_home: home.join(".local/share"),
            state_home: home.join(".local/state"),
            bin: PathBuf::from(env!("CARGO_BIN_EXE_prism-secretd")),
            desktops: vec!["mango".into()],
            systemctl: Box::new(systemctl),
            params: FAST,
            prompt_limit: Duration::from_secs(20),
        };
        World { sb, procs, env }
    }

    fn calls(&self) -> Vec<String> {
        self.procs.lock().unwrap().calls.clone()
    }

    fn files(&self) -> Vec<PathBuf> {
        let e = &self.env;
        vec![
            e.config_home.join("systemd/user/prism-secretd.service"),
            e.data_home.join("dbus-1/services/org.freedesktop.secrets.service"),
            e.data_home.join("dbus-1/services/org.freedesktop.impl.portal.desktop.prism.secret.service"),
            e.data_home.join("xdg-desktop-portal/portals/prism-secret.portal"),
        ]
    }
}

impl Drop for World {
    fn drop(&mut self) {
        let mut p = self.procs.lock().unwrap();
        kill(&mut p.gkd);
        kill(&mut p.prism);
    }
}

/// secret-tool store/lookup against whatever keyring runs now.
fn store(sb: &Sandbox, attrs: &[&str], value: &str) {
    let mut args = vec!["store", "--label=item"];
    args.extend(attrs);
    let (ok, _) = sb.tool(&args, Some(value));
    assert!(ok, "store {attrs:?}");
}

fn lookup(sb: &Sandbox, attrs: &[&str]) -> Option<String> {
    let mut args = vec!["lookup"];
    args.extend(attrs);
    let (ok, out) = sb.tool(&args, None);
    ok.then_some(out)
}

#[test]
fn gnome_keyring_to_prism_and_back() {
    let w = World::new("roundtrip");
    store(&w.sb, &["app", "mail", "user", "a"], "mail-secret");
    store(&w.sb, &["app", "git", "host", "github.com"], "ghp_token");
    store(&w.sb, &["app", "ünï"], "wörd ✓");

    let (p, snap) = setup::preview(&w.env).unwrap();
    assert!(matches!(p, Provider::GnomeKeyring(_)));
    let snap = snap.unwrap();
    assert_eq!(snap.items(), 3);

    let report = setup::switch_on(&w.env, &snap, b"prism-pw").unwrap();
    assert_eq!(report.items, 3);
    assert_eq!(setup::provider(&w.env.conn), Provider::Prism);
    assert!(w.env.is_on());
    for f in w.files() {
        assert!(f.exists(), "{} missing", f.display());
    }
    let unit = std::fs::read_to_string(&w.files()[0]).unwrap();
    assert!(unit.contains(&format!("ExecStart={}", env!("CARGO_BIN_EXE_prism-secretd"))) && unit.contains("RestartPreventExitStatus=3"));
    // No portals.conf existed: one is made for the Secret portal alone.
    let conf = std::fs::read_to_string(w.env.config_home.join("xdg-desktop-portal/portals.conf")).unwrap();
    assert!(conf.contains("org.freedesktop.impl.portal.Secret=prism-secret"));
    let calls = w.calls();
    for want in ["mask gnome-keyring-daemon.socket", "mask gnome-keyring-daemon.service", "enable --now prism-secretd.service"] {
        assert!(calls.iter().any(|c| c == want), "{want} not in {calls:?}");
    }

    // The passwords are in Prism's keyring (locked at start: the prompt gets the new password).
    w.sb.passwords(&[Some("prism-pw")]);
    assert_eq!(lookup(&w.sb, &["app", "mail", "user", "a"]).as_deref(), Some("mail-secret"));
    assert_eq!(lookup(&w.sb, &["app", "git", "host", "github.com"]).as_deref(), Some("ghp_token"));
    assert_eq!(lookup(&w.sb, &["app", "ünï"]).as_deref(), Some("wörd ✓"));
    // Changed and added while on Prism's keyring.
    store(&w.sb, &["app", "git", "host", "github.com"], "ghp_new");
    store(&w.sb, &["app", "added"], "later");

    // Off, copying back.
    let back = setup::snapshot_for_off(&w.env).unwrap();
    let dump: Vec<String> = back.collections.iter().flat_map(|c| c.items.iter().map(move |i| format!("{}:{}:{:?}", c.label, i.label, i.attributes))).collect();
    assert_eq!(back.items(), 4, "{dump:#?}");
    let report = setup::switch_off(&w.env, Some(&back)).unwrap();
    assert_eq!(report.items, 4);
    assert!(matches!(setup::provider(&w.env.conn), Provider::GnomeKeyring(_)));
    assert!(!w.env.is_on());
    for f in w.files() {
        assert!(!f.exists(), "{} left behind", f.display());
    }
    assert!(!w.env.config_home.join("xdg-desktop-portal/portals.conf").exists());
    assert!(!w.env.config_home.join("xdg-desktop-portal").exists(), "folders the switch made are removed");
    assert!(!w.env.config_home.join("systemd").exists());
    assert!(!w.env.data_home.join("dbus-1").exists());
    assert!(!w.env.state_home.join("prism/keyring-switch.bak").exists());
    let calls = w.calls();
    for want in ["disable --now prism-secretd.service", "unmask gnome-keyring-daemon.socket", "unmask gnome-keyring-daemon.service", "start gnome-keyring-daemon.socket"] {
        assert!(calls.iter().any(|c| c == want), "{want} not in {calls:?}");
    }
    assert_eq!(lookup(&w.sb, &["app", "git", "host", "github.com"]).as_deref(), Some("ghp_new"));
    assert_eq!(lookup(&w.sb, &["app", "added"]).as_deref(), Some("later"));
    assert_eq!(lookup(&w.sb, &["app", "mail", "user", "a"]).as_deref(), Some("mail-secret"));
    // Prism's files stay.
    assert!(w.env.keyring_dir().join("login.pkr").exists());

    // On again: the existing Prism keyring is merged with the same password, a different one is refused.
    let (_, snap) = setup::preview(&w.env).unwrap();
    let snap = snap.unwrap();
    let e = setup::switch_on(&w.env, &snap, b"other-pw").unwrap_err();
    assert!(e.contains("different password"), "{e}");
    assert!(!w.env.is_on());
    assert!(matches!(setup::provider(&w.env.conn), Provider::GnomeKeyring(_)), "a refused switch leaves gnome-keyring running");
    setup::switch_on(&w.env, &snap, b"prism-pw").unwrap();
    assert_eq!(setup::provider(&w.env.conn), Provider::Prism);
}

#[test]
fn failed_start_undoes_everything() {
    let w = World::new("rollback");
    store(&w.sb, &["k", "v"], "kept");
    let conf_dir = w.env.config_home.join("xdg-desktop-portal");
    std::fs::create_dir_all(&conf_dir).unwrap();
    let mine = "[preferred]\ndefault=gtk\norg.freedesktop.impl.portal.Secret=gnome-keyring\n";
    std::fs::write(conf_dir.join("mango-portals.conf"), mine).unwrap();

    let (_, snap) = setup::preview(&w.env).unwrap();
    w.procs.lock().unwrap().fail_enable = true;
    let e = setup::switch_on(&w.env, &snap.unwrap(), b"pw").unwrap_err();
    assert!(e.contains("starting prism-secretd"), "{e}");
    assert!(!w.env.is_on());
    for f in w.files() {
        assert!(!f.exists(), "{} left behind", f.display());
    }
    assert_eq!(std::fs::read_to_string(conf_dir.join("mango-portals.conf")).unwrap(), mine, "the user's portals.conf is restored byte for byte");
    let calls = w.calls();
    assert!(calls.iter().any(|c| c == "unmask gnome-keyring-daemon.service"), "{calls:?}");
    assert!(calls.iter().any(|c| c == "start gnome-keyring-daemon.socket"), "{calls:?}");
    assert!(matches!(wait_provider(&w.env.conn, |p| matches!(p, Provider::GnomeKeyring(_))), Provider::GnomeKeyring(_)));
    assert_eq!(lookup(&w.sb, &["k", "v"]).as_deref(), Some("kept"));
}

#[test]
fn portals_conf_is_edited_and_restored_exactly() {
    let w = World::new("portals");
    let conf_dir = w.env.config_home.join("xdg-desktop-portal");
    std::fs::create_dir_all(&conf_dir).unwrap();
    let mango = "# mine\n[preferred]\ndefault=gtk\norg.freedesktop.impl.portal.Screenshot=prism\n";
    let niri = "[preferred]\ndefault=gnome;gtk\norg.freedesktop.impl.portal.Secret=gnome-keyring\n";
    std::fs::write(conf_dir.join("mango-portals.conf"), mango).unwrap();
    std::fs::write(conf_dir.join("niri-portals.conf"), niri).unwrap();
    let (_, snap) = setup::preview(&w.env).unwrap();
    setup::switch_on(&w.env, &snap.unwrap(), b"pw").unwrap();
    for f in ["mango-portals.conf", "niri-portals.conf"] {
        let t = std::fs::read_to_string(conf_dir.join(f)).unwrap();
        let active: Vec<&str> = t.lines().filter(|l| l.starts_with("org.freedesktop.impl.portal.Secret")).collect();
        assert_eq!(active, vec!["org.freedesktop.impl.portal.Secret=prism-secret"], "{f}: {t}");
    }
    assert!(!conf_dir.join("portals.conf").exists());
    setup::switch_off(&w.env, None).unwrap();
    assert_eq!(std::fs::read_to_string(conf_dir.join("mango-portals.conf")).unwrap(), mango);
    assert_eq!(std::fs::read_to_string(conf_dir.join("niri-portals.conf")).unwrap(), niri);
}

#[test]
fn another_keyring_is_never_touched() {
    let w = World::new("other");
    // Replace gnome-keyring with "some other program" owning the name (this test process).
    kill(&mut w.procs.lock().unwrap().gkd);
    wait_provider(&w.env.conn, |p| *p == Provider::Nothing);
    let _other = zbus::blocking::connection::Builder::address(w.sb.addr.as_str()).unwrap().name("org.freedesktop.secrets").unwrap().build().unwrap();
    let e = setup::preview(&w.env).err().expect("refused");
    assert!(e.contains("leaves it alone"), "{e}");
    let e = setup::switch_on(&w.env, &setup::Snapshot::default(), b"pw").unwrap_err();
    assert!(e.contains("leaves it alone"), "{e}");
    assert!(w.calls().is_empty(), "systemctl was called: {:?}", w.calls());
    assert!(!w.env.keyring_dir().exists(), "files were written");
    assert!(!w.env.is_on());
}

#[test]
fn nothing_running_starts_with_an_empty_login() {
    let w = World::new("empty");
    kill(&mut w.procs.lock().unwrap().gkd);
    wait_provider(&w.env.conn, |p| *p == Provider::Nothing);
    let (p, snap) = setup::preview(&w.env).unwrap();
    assert_eq!(p, Provider::Nothing);
    setup::switch_on(&w.env, &snap.unwrap(), b"pw").unwrap();
    assert!(w.env.keyring_dir().join("login.pkr").exists());
    w.sb.passwords(&[Some("pw")]);
    store(&w.sb, &["first", "1"], "one");
    assert_eq!(lookup(&w.sb, &["first", "1"]).as_deref(), Some("one"));
}
