//! Reaching the phone and starting scrcpy-server on it: USB first, else Wireless debugging
//! (a paired phone found over mDNS, else its last address). The server is pushed to
//! /data/local/tmp on every start (cheap, and always the version we speak), started through
//! `shell:` and reached through ADB streams to its abstract socket: video, audio, control
//! in that order. Closing the shell stream stops the server, which restores what it changed
//! (`cleanup=true`).

use crate::devices::{self, Paired};
use prism_adb::{mdns, usb, AdbKey, Connection, Stream};
use std::io::Read;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

pub const SERVER: &[u8] = include_bytes!("../../../assets/scrcpy/scrcpy-server-v5.0.1");
pub const SERVER_VERSION: &str = "5.0.1";
const SERVER_PATH: &str = "/data/local/tmp/prism-scrcpy.jar";

#[derive(Clone, Debug)]
pub enum Target {
    /// USB if a phone is plugged in, else a paired phone over Wi-Fi.
    Auto,
    Usb,
    Addr(SocketAddr),
    /// A paired phone's GUID.
    Guid(String),
}

impl Target {
    pub fn parse(s: &str) -> Target {
        match s {
            "" | "auto" => Target::Auto,
            "usb" => Target::Usb,
            s => s.parse().map(Target::Addr).unwrap_or_else(|_| Target::Guid(s.to_string())),
        }
    }
}

pub struct Options {
    pub max_size: u32,
    pub bit_rate: u32,
    pub max_fps: u32,
    pub audio: bool,
    pub screen_off: bool,
}

pub struct Session {
    pub conn: Connection,
    /// Device name the server reports ("SM-S938B").
    pub name: String,
    pub video: Stream,
    pub audio: Option<Stream>,
    pub control: Stream,
    /// The server's stdout/stderr; it ends when the server does.
    pub shell: Stream,
}

pub fn connect(key: &AdbKey, target: &Target, prompt: impl FnMut() + Clone) -> Result<(Connection, String), String> {
    let usb_first = || -> Option<Result<(Connection, String), String>> {
        let phone = usb::list().into_iter().next()?;
        Some(usb::UsbTransport::open(&phone).and_then(|t| Connection::connect(key, Box::new(t), prompt.clone())).map(|c| (c, "USB".to_string())))
    };
    match target {
        Target::Usb => usb_first().unwrap_or_else(|| Err("no phone with USB debugging is plugged in".into())),
        Target::Addr(a) => Connection::connect_tcp(key, *a, prompt.clone()).map(|c| (c, a.to_string())),
        Target::Auto | Target::Guid(_) => {
            if matches!(target, Target::Auto) {
                if let Some(r) = usb_first() {
                    return r;
                }
            }
            let paired = devices::load();
            let wanted: Vec<String> = match target {
                Target::Guid(g) => vec![g.clone()],
                _ => paired.iter().map(|p| p.guid.clone()).collect(),
            };
            if wanted.is_empty() {
                return Err("no phone is paired: pair one in the Phone card first (Wireless debugging), or plug it in with USB debugging on".into());
            }
            let found = mdns::browse(&[mdns::CONNECT], Duration::from_secs(6), |f| f.iter().any(|x| wanted.contains(&x.name))).unwrap_or_default();
            let mut tries: Vec<(String, SocketAddr)> = found.iter().filter(|f| wanted.contains(&f.name)).map(|f| (f.name.clone(), f.addr)).collect();
            for p in paired.iter().filter(|p| wanted.contains(&p.guid)) {
                if let Ok(a) = p.last_addr.parse::<SocketAddr>() {
                    if !tries.iter().any(|(_, t)| *t == a) {
                        tries.push((p.guid.clone(), a));
                    }
                }
            }
            if tries.is_empty() {
                return Err("the phone is not on the network: turn on Wireless debugging (same Wi-Fi), or plug it in".into());
            }
            // Not announced over mDNS: Wireless debugging is off (Samsung turns it off on lock)
            // and the remembered address is stale, its port changes each time it comes back.
            let announced = found.iter().any(|f| wanted.contains(&f.name));
            let mut last = String::new();
            for (guid, addr) in tries {
                match Connection::connect_tcp(key, addr, prompt.clone()) {
                    Ok(c) => {
                        devices::remember(Paired { guid, model: c.info.model.clone(), last_addr: addr.to_string() });
                        return Ok((c, addr.to_string()));
                    }
                    Err(e) => last = e,
                }
            }
            if announced {
                Err(last)
            } else {
                Err(format!("cannot find the phone: turn on Wireless debugging in its Developer options (same Wi-Fi), or plug it in with USB debugging on ({last})"))
            }
        }
    }
}

pub fn start(conn: Connection, opts: &Options) -> Result<Session, String> {
    conn.push(SERVER, SERVER_PATH, 0o644)?;
    let scid: u32 = rand_u32() & 0x7fff_ffff;
    let mut args = vec![
        format!("scid={scid:08x}"),
        "log_level=info".into(),
        "tunnel_forward=true".into(),
        "video_codec=h264".into(),
        format!("video_bit_rate={}", opts.bit_rate),
        format!("max_fps={}", opts.max_fps),
        "clipboard_autosync=true".into(),
        "cleanup=true".into(),
        "stay_awake=true".into(),
    ];
    if opts.max_size > 0 {
        args.push(format!("max_size={}", opts.max_size));
    }
    if opts.audio {
        // Raw PCM: no decoder needed, and ~1.5 Mbit/s is nothing next to the video.
        args.push("audio_codec=raw".into());
    } else {
        args.push("audio=false".into());
    }
    let cmd = format!("CLASSPATH={SERVER_PATH} app_process / com.genymobile.scrcpy.Server {SERVER_VERSION} {}", args.join(" "));
    let mut shell = conn.open(&format!("shell:{cmd}"))?;

    // The server listens once it has started (app_process takes a moment).
    let socket = format!("localabstract:scrcpy_{scid:08x}");
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut video = loop {
        match conn.open(&socket) {
            Ok(s) => break s,
            Err(e) => {
                if Instant::now() > deadline {
                    let mut log = vec![0u8; 4096];
                    let n = shell.read_timeout(&mut log, Duration::from_millis(200)).unwrap_or(0);
                    return Err(format!("the mirror server did not start: {e} {}", String::from_utf8_lossy(&log[..n]).trim()));
                }
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    };
    let audio = if opts.audio { Some(conn.open(&socket)?) } else { None };
    let control = conn.open(&socket)?;
    // The first socket starts with a dummy byte, then the device name (64 bytes).
    let mut b = [0u8; 1];
    video.read_exact(&mut b).map_err(|e| format!("mirror server: {e}"))?;
    let mut name = [0u8; 64];
    video.read_exact(&mut name).map_err(|e| format!("mirror server: {e}"))?;
    let name = String::from_utf8_lossy(&name).trim_end_matches('\0').to_string();
    eprintln!("[prism-mirror] mirror server running on {name}");
    Ok(Session { conn, name, video, audio, control, shell })
}

fn rand_u32() -> u32 {
    let mut b = [0u8; 4];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        let _ = f.read_exact(&mut b);
    }
    u32::from_le_bytes(b)
}

/// One packet: a session header (top bit set: the stream restarts, e.g. on rotation) or
/// media (a config packet carries codec setup such as SPS/PPS).
pub enum Packet {
    Session,
    Media { pts: u64, config: bool, data: Vec<u8> },
}

pub fn read_packet(s: &mut Stream) -> std::io::Result<Packet> {
    let mut h = [0u8; 12];
    s.read_exact(&mut h)?;
    if h[0] & 0x80 != 0 {
        return Ok(Packet::Session);
    }
    let pts_flags = u64::from_be_bytes(h[0..8].try_into().unwrap());
    let len = u32::from_be_bytes(h[8..12].try_into().unwrap()) as usize;
    if len > 32 * 1024 * 1024 {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "mirror: packet too large"));
    }
    let mut data = vec![0u8; len];
    s.read_exact(&mut data)?;
    Ok(Packet::Media { pts: pts_flags & ((1 << 61) - 1), config: pts_flags & (1 << 62) != 0, data })
}

/// The 4-byte codec id at the start of a video or audio stream: 0 = the phone turned the
/// stream off (no audio capture), 1 = the server failed.
pub fn read_codec(s: &mut Stream) -> std::io::Result<u32> {
    let mut b = [0u8; 4];
    s.read_exact(&mut b)?;
    Ok(u32::from_be_bytes(b))
}
