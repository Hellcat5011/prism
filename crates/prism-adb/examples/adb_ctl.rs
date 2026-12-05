//! Try prism-adb against a real phone:
//!   adb_ctl find                      phones on USB and Wireless debugging (mDNS)
//!   adb_ctl pair <ip:port> <code>     pair with "Pair device with pairing code"
//!   adb_ctl shell <ip:port|usb> <cmd> run a command

use prism_adb::{key, mdns, usb, AdbKey, Connection};
use std::time::Duration;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let key = AdbKey::load_or_create(&key::data_dir()).unwrap_or_else(|e| fail(&e));
    match args.first().map(String::as_str) {
        Some("find") => {
            for p in usb::list() {
                println!("usb  {} {}", p.serial, p.name);
            }
            for f in mdns::browse(&[mdns::CONNECT, mdns::PAIRING], Duration::from_secs(4), |_| false).unwrap_or_else(|e| fail(&e)) {
                println!("wifi {} {} {}", f.kind, f.name, f.addr);
            }
        }
        Some("pair") if args.len() == 3 => {
            let addr = args[1].parse().unwrap_or_else(|_| fail("address as ip:port"));
            match prism_adb::pair::pair(&key, addr, &args[2]) {
                Ok(guid) => println!("paired: {guid}"),
                Err(e) => fail(&e),
            }
        }
        Some("shell") if args.len() >= 3 => {
            let prompt = || eprintln!("allow debugging on the phone…");
            let conn = if args[1] == "usb" {
                let p = usb::list().into_iter().next().unwrap_or_else(|| fail("no phone on USB"));
                let t = usb::UsbTransport::open(&p).unwrap_or_else(|e| fail(&e));
                Connection::connect(&key, Box::new(t), prompt)
            } else {
                Connection::connect_tcp(&key, args[1].parse().unwrap_or_else(|_| fail("address as ip:port")), prompt)
            }
            .unwrap_or_else(|e| fail(&e));
            eprintln!("connected: {} ({})", conn.info.model, conn.info.device);
            print!("{}", conn.shell(&args[2..].join(" ")).unwrap_or_else(|e| fail(&e)));
            conn.close();
        }
        _ => fail("usage: adb_ctl find | pair <ip:port> <code> | shell <ip:port|usb> <cmd>"),
    }
}

fn fail(msg: &str) -> ! {
    eprintln!("{msg}");
    std::process::exit(1)
}
