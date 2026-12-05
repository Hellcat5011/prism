//! prism-mirror: the phone's screen in a window, controlled from this computer (scrcpy's
//! phone-side server, Prism's own ADB client and window). Started from the Phone card.
//!
//!   prism-mirror [--device auto|usb|<ip:port>|<guid>]   mirror (default: auto)
//!   prism-mirror --pair <ip:port> <code>                 pair over Wireless debugging
//!   prism-mirror --find                                  JSON: USB phones, paired, on the network
//!   prism-mirror --forget <guid>                         forget a paired phone
//!
//! `--pair`, `--find` and `--forget` print one JSON object on stdout for the Phone card.

mod audio;
mod control;
mod devices;
mod keys;
mod session;
mod video;
mod window;

use control::{parse_device_msg, Control, DeviceMsg};
use prism_adb::{key, mdns, usb, AdbKey};
use serde_json::json;
use std::io::Read;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::mpsc::channel;
use std::time::Duration;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let key = match AdbKey::load_or_create(&key::data_dir()) {
        Ok(k) => k,
        Err(e) => fail(&e),
    };
    match args.first().map(String::as_str) {
        Some("--pair") if args.len() == 3 => {
            let out = match args[1].parse() {
                Ok(addr) => match prism_adb::pair::pair(&key, addr, &args[2]) {
                    Ok(guid) => {
                        devices::remember(devices::Paired { guid: guid.clone(), ..Default::default() });
                        json!({ "ok": true, "guid": guid })
                    }
                    Err(e) => json!({ "ok": false, "error": e }),
                },
                Err(_) => json!({ "ok": false, "error": "the address must look like 192.168.1.20:37099" }),
            };
            println!("{out}");
        }
        Some("--find") => {
            let usb: Vec<_> = usb::list().into_iter().map(|p| json!({ "serial": p.serial, "name": p.name })).collect();
            let paired = devices::load();
            let found = mdns::browse(&[mdns::CONNECT, mdns::PAIRING], Duration::from_secs(3), |_| false).unwrap_or_default();
            let net: Vec<_> = found.iter().map(|f| json!({ "name": f.name, "addr": f.addr.to_string(), "pairing": f.kind == mdns::PAIRING, "paired": paired.iter().any(|p| p.guid == f.name) })).collect();
            println!("{}", json!({ "usb": usb, "paired": paired, "network": net }));
        }
        Some("--forget") if args.len() == 2 => {
            devices::forget(&args[1]);
            println!("{}", json!({ "ok": true }));
        }
        Some("--device") if args.len() == 2 => mirror(&key, session::Target::parse(&args[1])),
        None => mirror(&key, session::Target::Auto),
        _ => fail("usage: prism-mirror [--device auto|usb|<ip:port>|<guid>] | --pair <ip:port> <code> | --find | --forget <guid>"),
    }
}

fn fail(msg: &str) -> ! {
    eprintln!("[prism-mirror] {msg}");
    std::process::exit(1)
}

fn mirror(key: &AdbKey, target: session::Target) {
    let cfg = prism_common::Config::load();
    let opts = session::Options {
        max_size: cfg.phone_mirror_max_size,
        bit_rate: cfg.phone_mirror_bitrate_mbps.clamp(1, 64) * 1_000_000,
        max_fps: cfg.phone_mirror_max_fps.clamp(15, 144),
        audio: cfg.phone_mirror_audio,
        screen_off: cfg.phone_mirror_screen_off,
    };
    let (conn, via) = match session::connect(key, &target, || eprintln!("[prism-mirror] allow USB debugging on the phone")) {
        Ok(c) => c,
        Err(e) => fail(&e),
    };
    eprintln!("[prism-mirror] connected to {} over {via}", conn.info.model);
    let s = match session::start(conn, &opts) {
        Ok(s) => s,
        Err(e) => fail(&e),
    };

    // Worker threads wake the window through a pipe.
    let mut p = [0i32; 2];
    if unsafe { libc::pipe2(p.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK) } < 0 {
        fail("pipe");
    }
    let (wake_r, wake_w) = unsafe { (OwnedFd::from_raw_fd(p[0]), OwnedFd::from_raw_fd(p[1])) };
    let wake_w = std::sync::Arc::new(wake_w);
    let wake = move || {
        unsafe { libc::write(wake_w.as_raw_fd(), b"x".as_ptr() as *const libc::c_void, 1) };
    };
    let (ui_tx, ui_rx) = channel::<window::Ui>();

    // Video.
    {
        let (vtx, vrx) = channel();
        let ui = ui_tx.clone();
        let w = wake.clone();
        std::thread::spawn(move || {
            for m in vrx {
                let _ = ui.send(window::Ui::Video(m));
            }
        });
        let video = s.video;
        std::thread::spawn(move || video::run(video, vtx, w));
    }
    // Audio.
    if let Some(a) = s.audio {
        std::thread::spawn(move || audio::run(a));
    }
    // Control: one writer thread (writes wait for the phone's OKAY), one reader for the
    // phone's clipboard.
    let (control, mut control_w) = s.control.split();
    let (ctl_tx, ctl_rx) = channel::<Control>();
    std::thread::spawn(move || {
        use std::io::Write;
        for c in ctl_rx {
            if control_w.write_all(&c.encode()).is_err() {
                break;
            }
        }
    });
    let mut control = control;
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let mut chunk = vec![0u8; 64 * 1024];
        loop {
            let n = match control.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            buf.extend_from_slice(&chunk[..n]);
            loop {
                match parse_device_msg(&buf) {
                    Ok(Some((msg, used))) => {
                        buf.drain(..used);
                        if let DeviceMsg::Clipboard(text) = msg {
                            prism_common::wlclip::copy_text(&text, true);
                        }
                    }
                    Ok(None) => break,
                    Err(e) => {
                        eprintln!("[prism-mirror] control: {e}");
                        return;
                    }
                }
            }
        }
    });
    if opts.screen_off {
        let _ = ctl_tx.send(Control::SetDisplayPower { on: false });
    }
    // The server's log; it ends when the server does.
    {
        let mut shell = s.shell;
        let ui = ui_tx.clone();
        let w = wake.clone();
        std::thread::spawn(move || {
            let mut out = Vec::new();
            let _ = shell.read_to_end(&mut out);
            let log = String::from_utf8_lossy(&out);
            for line in log.lines().filter(|l| !l.trim().is_empty()) {
                eprintln!("[phone] {line}");
            }
            let _ = ui.send(window::Ui::Ended("the mirror server stopped".into()));
            w();
        });
    }

    let title = format!("{} — Phone", s.name);
    let result = window::run(&title, ui_rx, wake_r, ctl_tx);
    s.conn.close();
    match result {
        Ok(reason) => eprintln!("[prism-mirror] {reason}"),
        Err(e) => fail(&e),
    }
}
