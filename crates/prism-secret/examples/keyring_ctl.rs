//! Manual checks against the running keyring: `keyring_ctl lock`, `keyring_ctl unlock` (the
//! password on stdin), `keyring_ctl status`.

use std::io::Read;

fn main() {
    let conn = zbus::blocking::Connection::session().expect("session bus");
    match std::env::args().nth(1).as_deref() {
        Some("lock") => println!("{:?}", prism_secret::client::lock_all(&conn)),
        Some("unlock") => {
            let mut pw = String::new();
            std::io::stdin().read_to_string(&mut pw).unwrap();
            println!("{:?}", prism_secret::client::unlock_all_with_password(&conn, pw.trim_end_matches('\n').as_bytes()));
        }
        _ => println!("provider: {}", prism_secret::setup::provider(&conn).describe()),
    }
}
