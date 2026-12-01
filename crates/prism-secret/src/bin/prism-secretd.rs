//! Prism's keyring daemon (org.freedesktop.secrets). See `prism_secret::daemon`.
//!
//! `--status`: who provides the keyring, and whether Prism's is switched on.
//! `--switch-off [--copy-back]`: undo Settings' "Use Prism's Keyring" (the uninstaller runs it),
//! copying the passwords back into gnome-keyring when asked.

use prism_secret::setup;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None => std::process::exit(prism_secret::daemon::run()),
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
            eprintln!("prism-secretd: unknown option {a} (--status, --switch-off [--copy-back])");
            std::process::exit(2);
        }
    }
}
