//! Push scrcpy-server, start it and read the start of the video stream:
//!   scrcpy_probe <ip:port|usb>

use prism_adb::{key, usb, AdbKey, Connection};
use std::io::Read;
use std::time::Duration;

const SERVER: &[u8] = include_bytes!("../../../assets/scrcpy/scrcpy-server-v5.0.1");

fn main() {
    let target = std::env::args().nth(1).expect("ip:port or usb");
    let key = AdbKey::load_or_create(&key::data_dir()).unwrap();
    let conn = if target == "usb" {
        let p = usb::list().into_iter().next().expect("no phone on USB");
        Connection::connect(&key, Box::new(usb::UsbTransport::open(&p).unwrap()), || eprintln!("allow on the phone"))
    } else {
        Connection::connect_tcp(&key, target.parse().unwrap(), || eprintln!("allow on the phone"))
    }
    .unwrap();
    conn.push(SERVER, "/data/local/tmp/prism-scrcpy.jar", 0o644).unwrap();
    eprintln!("pushed");
    let scid = 0x1234_5678u32;
    let cmd = format!("CLASSPATH=/data/local/tmp/prism-scrcpy.jar app_process / com.genymobile.scrcpy.Server 5.0.1 scid={scid:08x} log_level=info tunnel_forward=true audio=false control=false cleanup=true max_size=1280");
    let mut shell = conn.open(&format!("shell:{cmd}")).unwrap();
    let mut video = None;
    for _ in 0..50 {
        std::thread::sleep(Duration::from_millis(100));
        if let Ok(s) = conn.open(&format!("localabstract:scrcpy_{scid:08x}")) {
            video = Some(s);
            break;
        }
    }
    let mut v = video.expect("server did not listen");
    let mut b = [0u8; 1];
    let n = v.read(&mut b).unwrap();
    eprintln!("dummy: {n} byte(s)");
    let mut name = [0u8; 64];
    v.read_exact(&mut name).unwrap();
    eprintln!("device: {}", String::from_utf8_lossy(&name).trim_end_matches('\0'));
    let mut id = [0u8; 4];
    v.read_exact(&mut id).unwrap();
    eprintln!("codec: {:?}", String::from_utf8_lossy(&id));
    let mut total = 0usize;
    for _ in 0..30 {
        let mut h = [0u8; 12];
        v.read_exact(&mut h).unwrap();
        if h[0] & 0x80 != 0 {
            eprintln!("session {}x{}", u32::from_be_bytes(h[4..8].try_into().unwrap()), u32::from_be_bytes(h[8..12].try_into().unwrap()));
            continue;
        }
        let pts = u64::from_be_bytes(h[0..8].try_into().unwrap());
        let len = u32::from_be_bytes(h[8..12].try_into().unwrap()) as usize;
        let mut p = vec![0u8; len];
        v.read_exact(&mut p).unwrap();
        total += len;
        eprintln!("packet {len} B config={} key={}", pts >> 62 & 1, pts >> 61 & 1);
    }
    eprintln!("{total} bytes");
    drop(v);
    let mut log = vec![0u8; 4096];
    if let Ok(n) = shell.read_timeout(&mut log, Duration::from_millis(500)) {
        eprintln!("server: {}", String::from_utf8_lossy(&log[..n]));
    }
    conn.close();
}
