//! Manual checks against the keyring (also used by the PAM stage B container):
//! `keyring_ctl lock` | `unlock` (password on stdin; through `prism-secretd --login-unlock`,
//! since only Prism's own programs may unlock with a password) | `status` | `locked` (the login keyring:
//! "locked"/"unlocked") | `create` (a login keyring with one item, password on stdin, in the
//! default folder) | `verify` (whether the password on stdin opens the files: "opens"/"no").

use std::collections::BTreeMap;
use std::io::Read;

fn stdin() -> String {
    let mut pw = String::new();
    std::io::stdin().read_to_string(&mut pw).unwrap();
    pw.trim_end_matches('\n').to_string()
}

fn main() {
    let cmd = std::env::args().nth(1).unwrap_or_default();
    let dir = prism_secret::daemon::default_dir();
    match cmd.as_str() {
        "create" => {
            let pw = stdin();
            let mut k = prism_secret::store::Keyring::create("Login", pw.as_bytes(), prism_secret::store::Params::DEFAULT, prism_secret::store::now()).unwrap();
            let attrs = BTreeMap::from([("service".to_string(), "stageb".to_string())]);
            k.collection.add("Stage B", attrs, "text/plain", prism_secret::secmem::SecureVec::from_slice(b"stageb-secret"), prism_secret::store::now());
            k.save(&dir.join("login.pkr")).unwrap();
            prism_secret::store::write_atomic(&dir.join("aliases"), b"default login\n").unwrap();
            println!("created");
        }
        "verify" => {
            let pw = stdin();
            let ok = prism_secret::store::LockedKeyring::read(&dir.join("login.pkr")).and_then(|l| l.unlock(pw.as_bytes())).is_ok();
            println!("{}", if ok { "opens" } else { "no" });
        }
        _ => {
            let conn = zbus::blocking::Connection::session().expect("session bus");
            match cmd.as_str() {
                "lock" => println!("{:?}", prism_secret::client::lock_all(&conn)),
                "unlock" => {
                    // The prism-secretd built beside this example (target/release), else the installed one.
                    let built = std::env::current_exe().ok().and_then(|p| Some(p.parent()?.parent()?.join("prism-secretd"))).filter(|p| p.exists());
                    let bin = built.or_else(prism_secret::setup::find_bin).expect("prism-secretd not found");
                    let mut child = std::process::Command::new(bin).arg("--login-unlock").stdin(std::process::Stdio::piped()).spawn().expect("prism-secretd");
                    std::io::Write::write_all(&mut child.stdin.take().expect("stdin"), stdin().as_bytes()).expect("password");
                    let code = child.wait().expect("prism-secretd").code();
                    println!("{}", if code == Some(0) { "unlocked" } else { "not unlocked" });
                }
                "locked" => {
                    let v: zbus::zvariant::OwnedValue = conn
                        .call_method(Some("org.freedesktop.secrets"), "/org/freedesktop/secrets/collection/login", Some("org.freedesktop.DBus.Properties"), "Get", &("org.freedesktop.Secret.Collection", "Locked"))
                        .and_then(|m| m.body().deserialize())
                        .expect("the login keyring");
                    println!("{}", if bool::try_from(v).unwrap_or(true) { "locked" } else { "unlocked" });
                }
                _ => println!("provider: {}", prism_secret::setup::provider(&conn).describe()),
            }
        }
    }
}
