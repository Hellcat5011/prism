//! GNOME Online Accounts after a keyring restart.
//!
//! goa-daemon reads account tokens through libsecret, which keeps its Secret Service session
//! for the life of the process. When gnome-keyring-daemon dies and systemd restarts it, that
//! session is gone: every token read fails ("Failed to retrieve credentials from the
//! keyring"), GOA marks its accounts as needing sign-in, and signing in again does not help
//! because it goes through the same dead session. This watcher follows the owner of
//! org.freedesktop.secrets; when a new keyring takes over from an old one, it waits until the
//! default collection is unlocked and then restarts goa-daemon (D-Bus activation starts a
//! fresh one) and asks each account for its credentials again.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use zbus::blocking::{Connection, MessageIterator, Proxy};
use zbus::message::Type as MsgType;
use zbus::zvariant::{OwnedObjectPath, OwnedValue};
use zbus::MatchRule;

const SECRETS: &str = "org.freedesktop.secrets";
const GOA: &str = "org.gnome.OnlineAccounts";
const GOA_PATH: &str = "/org/gnome/OnlineAccounts";
/// How long to wait for the new keyring to be unlocked before giving up on this restart.
const UNLOCK_WAIT: Duration = Duration::from_secs(30 * 60);

pub fn start() {
    std::thread::Builder::new().name("prism-goa-watch".into()).spawn(supervise).ok();
}

fn supervise() {
    let mut logged = false;
    loop {
        if let Err(e) = watch() {
            if !logged {
                eprintln!("[prismd/goa] {e}; retrying");
                logged = true;
            }
        }
        std::thread::sleep(Duration::from_secs(10));
    }
}

fn watch() -> Result<(), String> {
    let e = |e: zbus::Error| e.to_string();
    let conn = Connection::session().map_err(e)?;
    let rule = MatchRule::builder()
        .msg_type(MsgType::Signal)
        .sender("org.freedesktop.DBus")
        .map_err(e)?
        .interface("org.freedesktop.DBus")
        .map_err(e)?
        .member("NameOwnerChanged")
        .map_err(e)?
        .arg(0, SECRETS)
        .map_err(e)?
        .build();
    let signals = MessageIterator::for_match_rule(rule, &conn, Some(16)).map_err(e)?;
    // A keyring that comes back after one we saw (owner replaced, or gone and back).
    let mut had_owner = name_has_owner(&conn, SECRETS);
    for msg in signals {
        let msg = msg.map_err(e)?;
        let Ok((_, old, new)) = msg.body().deserialize::<(String, String, String)>() else { continue };
        if !old.is_empty() {
            had_owner = true;
        }
        if new.is_empty() || !had_owner {
            continue;
        }
        eprintln!("[prismd/goa] the keyring restarted; GNOME Online Accounts will be restarted once it is unlocked");
        let conn = conn.clone();
        std::thread::spawn(move || {
            if let Err(err) = refresh_goa(&conn, &new) {
                eprintln!("[prismd/goa] {err}");
            }
        });
    }
    Err("bus signals ended".into())
}

fn name_has_owner(conn: &Connection, name: &str) -> bool {
    conn.call_method(Some("org.freedesktop.DBus"), "/org/freedesktop/DBus", Some("org.freedesktop.DBus"), "NameHasOwner", &(name,))
        .ok()
        .and_then(|r| r.body().deserialize::<bool>().ok())
        .unwrap_or(false)
}

/// Whether the keyring's default collection is unlocked (read without opening a session).
fn keyring_unlocked(conn: &Connection) -> Option<bool> {
    let reply = conn.call_method(Some(SECRETS), "/org/freedesktop/secrets", Some("org.freedesktop.Secret.Service"), "ReadAlias", &("default",)).ok()?;
    let path: OwnedObjectPath = reply.body().deserialize().ok()?;
    if path.as_str() == "/" {
        return None;
    }
    let p = Proxy::new(conn, SECRETS, path.as_str().to_string(), "org.freedesktop.Secret.Collection").ok()?;
    p.get_property::<bool>("Locked").ok().map(|l| !l)
}

fn refresh_goa(conn: &Connection, keyring_owner: &str) -> Result<(), String> {
    let e = |e: zbus::Error| e.to_string();
    let since = Instant::now();
    loop {
        if keyring_unlocked(conn) == Some(true) {
            break;
        }
        if since.elapsed() > UNLOCK_WAIT {
            return Err("the keyring stayed locked; GNOME Online Accounts not restarted".into());
        }
        std::thread::sleep(Duration::from_secs(5));
    }
    // Only for the keyring that started this (another restart meanwhile starts its own).
    let owner = conn
        .call_method(Some("org.freedesktop.DBus"), "/org/freedesktop/DBus", Some("org.freedesktop.DBus"), "GetNameOwner", &(SECRETS,))
        .ok()
        .and_then(|r| r.body().deserialize::<String>().ok());
    if owner.as_deref() != Some(keyring_owner) {
        return Ok(());
    }
    if !name_has_owner(conn, GOA) {
        // Not running: it starts with a fresh keyring session when something needs it.
        return Ok(());
    }
    let pid: u32 = conn
        .call_method(Some("org.freedesktop.DBus"), "/org/freedesktop/DBus", Some("org.freedesktop.DBus"), "GetConnectionUnixProcessID", &(GOA,))
        .map_err(e)?
        .body()
        .deserialize()
        .map_err(e)?;
    let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
    if comm.trim() != "goa-daemon" {
        return Err(format!("{GOA} is served by '{}', not goa-daemon; left alone", comm.trim()));
    }
    unsafe { libc::kill(pid as i32, libc::SIGTERM) };
    let t = Instant::now();
    while name_has_owner(conn, GOA) && t.elapsed() < Duration::from_secs(5) {
        std::thread::sleep(Duration::from_millis(100));
    }
    // Activates a new goa-daemon, then has every account fetch its token again.
    let reply = conn
        .call_method(Some(GOA), GOA_PATH, Some("org.freedesktop.DBus.ObjectManager"), "GetManagedObjects", &())
        .map_err(e)?;
    let objects: HashMap<OwnedObjectPath, HashMap<String, HashMap<String, OwnedValue>>> = reply.body().deserialize().map_err(e)?;
    let mut ok = 0;
    let mut total = 0;
    for (path, ifaces) in &objects {
        if !ifaces.contains_key("org.gnome.OnlineAccounts.Account") {
            continue;
        }
        total += 1;
        if conn.call_method(Some(GOA), path.as_str(), Some("org.gnome.OnlineAccounts.Account"), "EnsureCredentials", &()).is_ok() {
            ok += 1;
        }
    }
    eprintln!("[prismd/goa] restarted goa-daemon; {ok} of {total} accounts signed in");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn goa_pid(conn: &Connection) -> Option<u32> {
        conn.call_method(Some("org.freedesktop.DBus"), "/org/freedesktop/DBus", Some("org.freedesktop.DBus"), "GetConnectionUnixProcessID", &(GOA,))
            .ok()?
            .body()
            .deserialize()
            .ok()
    }

    /// Run only on a private bus with its own keyring, never the session bus:
    /// `dbus-run-session -- cargo test --release -p prismd goa_watch_live -- --ignored --nocapture`
    /// with HOME and XDG_RUNTIME_DIR pointing at empty directories and a gnome-keyring-daemon
    /// started there with `--unlock` and the password `pw`. Kills that keyring, starts a new one
    /// and expects a new goa-daemon.
    #[test]
    #[ignore]
    fn goa_watch_live() {
        // Kills the bus's keyring: refuse the login session's bus.
        let bus = std::env::var("DBUS_SESSION_BUS_ADDRESS").unwrap_or_default();
        assert!(!bus.is_empty() && !bus.contains("/run/user/"), "run under dbus-run-session, not on the session bus ({bus})");
        let conn = Connection::session().unwrap();
        conn.call_method(Some(GOA), GOA_PATH, Some("org.freedesktop.DBus.ObjectManager"), "GetManagedObjects", &()).unwrap();
        let before = goa_pid(&conn).expect("goa-daemon");
        start();
        std::thread::sleep(Duration::from_millis(500));
        let kr: u32 = conn
            .call_method(Some("org.freedesktop.DBus"), "/org/freedesktop/DBus", Some("org.freedesktop.DBus"), "GetConnectionUnixProcessID", &(SECRETS,))
            .unwrap()
            .body()
            .deserialize()
            .unwrap();
        unsafe { libc::kill(kr as i32, libc::SIGKILL) };
        std::thread::sleep(Duration::from_millis(300));
        // Its own runtime directory: the killed daemon's control socket is still in the old one.
        let run = format!("{}/second", std::env::var("XDG_RUNTIME_DIR").unwrap());
        std::fs::create_dir_all(&run).unwrap();
        // A new keyring, as systemd would start (unlocked here, as after typing the password).
        let mut child = std::process::Command::new("gnome-keyring-daemon")
            .args(["--foreground", "--components=secrets", "--unlock"])
            .env("XDG_RUNTIME_DIR", &run)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        use std::io::Write;
        child.stdin.take().unwrap().write_all(b"pw\n").unwrap();
        let t = Instant::now();
        let after = loop {
            std::thread::sleep(Duration::from_millis(500));
            match goa_pid(&conn) {
                Some(p) if p != before => break p,
                _ if t.elapsed() > Duration::from_secs(20) => panic!("goa-daemon was not restarted"),
                _ => {}
            }
        };
        eprintln!("goa-daemon {before} -> {after}");
        let _ = child.kill();
        let _ = child.wait();
    }
}
