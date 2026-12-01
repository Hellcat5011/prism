//! Prism's keyring daemon (org.freedesktop.secrets). See `prism_secret::daemon`.
//!
//! `--status`: who provides the keyring, and whether Prism's is switched on.
//! `--switch-off [--copy-back]`: undo Settings' "Use Prism's Keyring" (the uninstaller runs it),
//! copying the passwords back into gnome-keyring when asked.
//! `--login-unlock` / `--change-password`: run by pam_prism_keyring.so as the user, with the
//! login password (or "old\0new") on stdin.
//! `--access` / `--forget-access <app id>`: the apps with a remembered answer for the default
//! keyring (id, allow/deny, name; tab-separated), and forgetting one (Settings does the same).
//!
//! org.prism.Secret answers only Prism's own programs, prism-secretd among them, so these run
//! through it rather than through any other tool.

use std::io::Read;
use std::time::{Duration, Instant};

use prism_secret::secmem::SecureVec;
use prism_secret::setup::{self, Provider};

/// At most this much is read from stdin (the PAM module never sends more).
const MAX_INPUT: usize = 2 * 4096 + 1;

fn read_stdin() -> SecureVec {
    let mut buf = SecureVec::from_slice(&[0u8; MAX_INPUT + 1]);
    let mut n = 0;
    let mut stdin = std::io::stdin().lock();
    while n < buf.len() {
        match stdin.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
    if n > MAX_INPUT {
        n = 0;
    }
    buf.truncate(n);
    buf
}

/// The user's bus, once the session has one (at login it may come a little after PAM).
fn session_bus(limit: Duration) -> Option<zbus::blocking::Connection> {
    let t = Instant::now();
    loop {
        if let Ok(c) = zbus::blocking::Connection::session() {
            return Some(c);
        }
        if t.elapsed() > limit {
            return None;
        }
        std::thread::sleep(Duration::from_millis(250));
    }
}

/// prism-secretd on `conn` (started through D-Bus activation when needed); None when another
/// keyring provides the service, or none came.
fn prism_on(conn: &zbus::blocking::Connection, limit: Duration) -> bool {
    let _ = conn.call_method(Some("org.freedesktop.secrets"), "/org/freedesktop/secrets", Some("org.freedesktop.DBus.Peer"), "Ping", &());
    let t = Instant::now();
    loop {
        match setup::provider(conn) {
            Provider::Prism => return true,
            Provider::Other(_) | Provider::GnomeKeyring(_) => return false,
            Provider::Nothing if t.elapsed() > limit => return false,
            Provider::Nothing => std::thread::sleep(Duration::from_millis(200)),
        }
    }
}

fn login_unlock() -> i32 {
    let pw = read_stdin();
    if pw.is_empty() {
        return 2;
    }
    let Some(conn) = session_bus(Duration::from_secs(60)) else { return 3 };
    if !prism_on(&conn, Duration::from_secs(30)) {
        return 4;
    }
    match prism_secret::client::unlock_all_with_password(&conn, &pw) {
        Ok(true) => 0,
        Ok(false) => 5,
        Err(_) => 6,
    }
}

/// The login password changed: the running keyring re-wraps its collections; without one,
/// the files are changed directly.
fn change_password() -> i32 {
    let input = read_stdin();
    let Some(cut) = input.iter().position(|b| *b == 0) else { return 2 };
    let old = SecureVec::from_slice(&input[..cut]);
    let new = SecureVec::from_slice(&input[cut + 1..]);
    drop(input);
    if old.is_empty() || new.is_empty() {
        return 2;
    }
    if let Some(conn) = session_bus(Duration::from_secs(2)) {
        match setup::provider(&conn) {
            Provider::Prism => return match prism_secret::client::change_password(&conn, &old, &new) {
                Ok(_) => 0,
                Err(_) => 6,
            },
            Provider::Nothing => {}
            // Another keyring runs: Prism's files are not in use; change them anyway below.
            _ => {}
        }
    }
    let n = prism_secret::store::change_password_in_files(&prism_secret::daemon::default_dir(), &old, &new);
    if n > 0 { 0 } else { 5 }
}

const DEFAULT: &str = "/org/freedesktop/secrets/aliases/default";

fn access(forget: Option<&str>) -> i32 {
    let conn = match zbus::blocking::Connection::session() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("prism-secretd: {e}");
            return 1;
        }
    };
    let path = zbus::zvariant::OwnedObjectPath::try_from(DEFAULT).expect("path");
    let r = match forget {
        None => conn
            .call_method(Some("org.freedesktop.secrets"), "/org/freedesktop/secrets", Some("org.prism.Secret"), "ListAccess", &(path,))
            .and_then(|m| m.body().deserialize::<Vec<(String, String, bool)>>())
            .map(|list| {
                for (id, name, allowed) in list {
                    println!("{id}\t{}\t{name}", if allowed { "allow" } else { "deny" });
                }
            }),
        Some(id) => conn
            .call_method(Some("org.freedesktop.secrets"), "/org/freedesktop/secrets", Some("org.prism.Secret"), "ForgetAccess", &(path, id))
            .and_then(|m| m.body().deserialize::<bool>())
            .map(|b| println!("{}", if b { "forgotten" } else { "no answer for it" })),
    };
    match r {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("prism-secretd: {e}");
            1
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None => std::process::exit(prism_secret::daemon::run()),
        Some("--login-unlock") => {
            prism_secret::secmem::harden_process();
            std::process::exit(login_unlock());
        }
        Some("--change-password") => {
            prism_secret::secmem::harden_process();
            std::process::exit(change_password());
        }
        Some("--access") => std::process::exit(access(None)),
        Some("--forget-access") => match args.get(1) {
            Some(id) => std::process::exit(access(Some(id))),
            None => {
                eprintln!("prism-secretd: --forget-access <app id>");
                std::process::exit(2);
            }
        },
        Some("--status") => {
            let on = setup::is_on();
            let who = zbus::blocking::Connection::session().map(|c| setup::provider(&c).describe()).unwrap_or_else(|e| format!("unknown ({e})"));
            println!("switched on: {}\nkeyring: {who}", if on { "yes" } else { "no" });
        }
        Some("--switch-off") => {
            let copy = args.iter().any(|a| a == "--copy-back");
            let result = setup::Env::real().and_then(|env| {
                let snap = if copy { Some(setup::snapshot_for_off(&env)?) } else { None };
                setup::switch_off(&env, snap.as_ref())
            });
            match result {
                Ok(r) => {
                    println!("Prism's keyring is off.");
                    if copy {
                        println!("{} password(s) copied back.", r.items);
                    }
                    for n in r.notes {
                        println!("{n}");
                    }
                }
                Err(e) => {
                    eprintln!("prism-secretd: {e}");
                    std::process::exit(1);
                }
            }
        }
        Some(a) => {
            eprintln!("prism-secretd: unknown option {a} (--status, --access, --forget-access <app id>, --switch-off [--copy-back])");
            std::process::exit(2);
        }
    }
}
