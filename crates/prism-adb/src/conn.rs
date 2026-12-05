//! An ADB connection: handshake (CNXN, AUTH with our key, STLS for Wireless debugging), then
//! streams multiplexed over it. One reader thread hands each stream its data; writes take a
//! lock on the transport. A stream sends one WRTE at a time and waits for the phone's OKAY
//! (the classic flow control; we do not offer delayed acks).

use crate::key::AdbKey;
use crate::message::*;
use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{channel, sync_channel, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// What we offer in CNXN. Plain "shell:" (no shell_v2) keeps output raw.
const BANNER: &[u8] = b"host::features=cmd,stat_v2,ls_v2,fixed_push_mkdir\0";
/// How long the phone gets to show and answer "Allow USB debugging?".
const AUTH_WAIT: Duration = Duration::from_secs(60);

pub type Reader = Box<dyn Read + Send>;
pub type Writer = Box<dyn Write + Send>;

/// Something that can be opened again as a reader/writer pair (TCP, a TLS bridge, USB).
pub trait Transport {
    fn split(self: Box<Self>) -> io::Result<(Reader, Writer)>;
}

impl Transport for TcpStream {
    fn split(self: Box<Self>) -> io::Result<(Reader, Writer)> {
        Ok((Box::new(self.try_clone()?), Box::new(*self)))
    }
}

impl Transport for std::os::unix::net::UnixStream {
    fn split(self: Box<Self>) -> io::Result<(Reader, Writer)> {
        Ok((Box::new(self.try_clone()?), Box::new(*self)))
    }
}

#[derive(Clone, Debug, Default)]
pub struct DeviceInfo {
    /// ro.product.model, ro.product.device, ro.product.name from the banner.
    pub model: String,
    pub device: String,
    pub product: String,
    pub features: Vec<String>,
}

enum Ev {
    Data(Vec<u8>),
    Closed,
}

struct Slot {
    data: Sender<Ev>,
    /// OKAYs from the phone: the first carries its stream id.
    ack: SyncSender<u32>,
}

struct Inner {
    writer: Mutex<Writer>,
    streams: Mutex<HashMap<u32, Slot>>,
    next_id: AtomicU32,
    max_data: usize,
    dead: AtomicBool,
}

impl Inner {
    fn send(&self, m: Message) -> io::Result<()> {
        if self.dead.load(Ordering::Relaxed) {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "adb: disconnected"));
        }
        m.write_to(&mut **self.writer.lock().unwrap())
    }
}

#[derive(Clone)]
pub struct Connection {
    inner: Arc<Inner>,
    pub info: DeviceInfo,
}

enum Hello {
    Ready(Reader, Writer, u32, Vec<u8>),
    /// The phone wants TLS (Wireless debugging).
    Tls(Reader, Writer),
}

/// CNXN and AUTH. `tls_done` means we are already inside TLS (no AUTH there).
fn hello(mut r: Reader, mut w: Writer, key: &AdbKey, mut on_prompt: impl FnMut()) -> io::Result<Hello> {
    Message::new(A_CNXN, VERSION, MAX_PAYLOAD, BANNER.to_vec()).write_to(&mut *w)?;
    let mut signed = false;
    loop {
        let m = Message::read_from(&mut *r)?;
        match m.cmd {
            A_CNXN => return Ok(Hello::Ready(r, w, m.arg1, m.data)),
            A_STLS => {
                Message::new(A_STLS, STLS_VERSION, 0, Vec::new()).write_to(&mut *w)?;
                return Ok(Hello::Tls(r, w));
            }
            A_AUTH if m.arg0 == AUTH_TOKEN => {
                if !signed {
                    signed = true;
                    let sig = key.sign_token(&m.data).map_err(io::Error::other)?;
                    Message::new(A_AUTH, AUTH_SIGNATURE, 0, sig).write_to(&mut *w)?;
                } else {
                    // Not known yet: offer the key; the phone asks the user.
                    let mut pk = key.public_key_string().into_bytes();
                    pk.push(0);
                    Message::new(A_AUTH, AUTH_RSAPUBLICKEY, 0, pk).write_to(&mut *w)?;
                    on_prompt();
                }
            }
            other => return Err(io::Error::new(io::ErrorKind::InvalidData, format!("adb: unexpected {} during the handshake", name(other)))),
        }
    }
}

fn parse_banner(data: &[u8]) -> DeviceInfo {
    let s = String::from_utf8_lossy(data);
    let s = s.trim_end_matches('\0');
    let props = s.split_once("::").map(|(_, p)| p).unwrap_or("");
    let mut info = DeviceInfo::default();
    for kv in props.split(';') {
        match kv.split_once('=') {
            Some(("ro.product.model", v)) => info.model = v.to_string(),
            Some(("ro.product.device", v)) => info.device = v.to_string(),
            Some(("ro.product.name", v)) => info.product = v.to_string(),
            Some(("features", v)) => info.features = v.split(',').map(String::from).collect(),
            _ => {}
        }
    }
    info
}

impl Connection {
    /// Connect over TCP: Wireless debugging (TLS, needs pairing first) or `adb tcpip`.
    pub fn connect_tcp(key: &AdbKey, addr: SocketAddr, on_prompt: impl FnMut()) -> Result<Connection, String> {
        let tcp = TcpStream::connect_timeout(&addr, Duration::from_secs(5)).map_err(|e| format!("cannot reach {addr}: {e}"))?;
        tcp.set_nodelay(true).ok();
        // Handshake reads time out; streams later block as long as they need.
        tcp.set_read_timeout(Some(AUTH_WAIT)).ok();
        let tls_tcp = tcp.try_clone().map_err(|e| e.to_string())?;
        let (r, w) = Box::new(tcp).split().map_err(|e| e.to_string())?;
        match hello(r, w, key, on_prompt).map_err(|e| format!("{addr}: {e}"))? {
            Hello::Ready(r, w, max, banner) => {
                tls_tcp.set_read_timeout(None).ok();
                Ok(Connection::start(r, w, max, &banner))
            }
            Hello::Tls(r, w) => {
                drop((r, w));
                let (conn, tcp) = crate::tls::handshake(crate::tls::client_config(key)?, tls_tcp).map_err(|e| {
                    format!("{addr}: TLS: {e} (pair this computer in Wireless debugging first)")
                })?;
                tcp.set_read_timeout(None).ok();
                let plain = crate::tls::bridge(conn, tcp).map_err(|e| e.to_string())?;
                plain.set_read_timeout(Some(AUTH_WAIT)).ok();
                let keep = plain.try_clone().map_err(|e| e.to_string())?;
                let (r, w) = Box::new(plain).split().map_err(|e| e.to_string())?;
                // Inside TLS the phone sends CNXN straight away (our key was checked).
                let mut r = r;
                let m = Message::read_from(&mut *r).map_err(|e| format!("{addr}: {e} (the phone did not accept this computer's key; pair again)"))?;
                if m.cmd != A_CNXN {
                    return Err(format!("{addr}: unexpected {} after TLS", name(m.cmd)));
                }
                keep.set_read_timeout(None).ok();
                Ok(Connection::start(r, w, m.arg1, &m.data))
            }
        }
    }

    /// Connect over any transport that does the plain protocol (USB).
    pub fn connect(key: &AdbKey, t: Box<dyn Transport>, on_prompt: impl FnMut()) -> Result<Connection, String> {
        let (r, w) = t.split().map_err(|e| e.to_string())?;
        match hello(r, w, key, on_prompt).map_err(|e| e.to_string())? {
            Hello::Ready(r, w, max, banner) => Ok(Connection::start(r, w, max, &banner)),
            Hello::Tls(..) => Err("adb: TLS over this transport is not supported".into()),
        }
    }

    fn start(r: Reader, w: Writer, max_data: u32, banner: &[u8]) -> Connection {
        let inner = Arc::new(Inner {
            writer: Mutex::new(w),
            streams: Mutex::new(HashMap::new()),
            next_id: AtomicU32::new(1),
            max_data: (max_data as usize).clamp(4096, MAX_PAYLOAD as usize),
            dead: AtomicBool::new(false),
        });
        let reader = inner.clone();
        std::thread::Builder::new().name("prism-adb-read".into()).spawn(move || read_loop(reader, r)).expect("adb reader thread");
        Connection { inner, info: parse_banner(banner) }
    }

    pub fn alive(&self) -> bool {
        !self.inner.dead.load(Ordering::Relaxed)
    }

    /// Open a service ("shell:...", "sync:", "localabstract:name", ...).
    pub fn open(&self, service: &str) -> Result<Stream, String> {
        let local = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        let (data_tx, data_rx) = channel();
        let (ack_tx, ack_rx) = sync_channel(4);
        self.inner.streams.lock().unwrap().insert(local, Slot { data: data_tx, ack: ack_tx });
        let mut s = service.as_bytes().to_vec();
        s.push(0);
        if let Err(e) = self.inner.send(Message::new(A_OPEN, local, 0, s)) {
            self.inner.streams.lock().unwrap().remove(&local);
            return Err(e.to_string());
        }
        match ack_rx.recv_timeout(Duration::from_secs(10)) {
            Ok(remote) if remote != 0 => Ok(Stream { conn: self.inner.clone(), local, remote, data: data_rx, ack: Arc::new(Mutex::new(ack_rx)), buf: Vec::new(), pos: 0, eof: false }),
            _ => {
                self.inner.streams.lock().unwrap().remove(&local);
                Err(format!("adb: the phone refused {service}"))
            }
        }
    }

    /// Run a command and return its output (stdout and stderr together).
    pub fn shell(&self, cmd: &str) -> Result<String, String> {
        let mut s = self.open(&format!("shell:{cmd}"))?;
        let mut out = Vec::new();
        s.read_to_end(&mut out).map_err(|e| e.to_string())?;
        Ok(String::from_utf8_lossy(&out).into_owned())
    }

    /// Copy `data` to `path` on the phone (sync protocol v1).
    pub fn push(&self, data: &[u8], path: &str, mode: u32) -> Result<(), String> {
        let mut s = self.open("sync:")?;
        let spec = format!("{path},{mode}");
        let mut req = b"SEND".to_vec();
        req.extend_from_slice(&(spec.len() as u32).to_le_bytes());
        req.extend_from_slice(spec.as_bytes());
        s.write_all(&req).map_err(|e| e.to_string())?;
        for chunk in data.chunks(64 * 1024) {
            let mut d = b"DATA".to_vec();
            d.extend_from_slice(&(chunk.len() as u32).to_le_bytes());
            d.extend_from_slice(chunk);
            s.write_all(&d).map_err(|e| e.to_string())?;
        }
        let mtime = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as u32).unwrap_or(0);
        let mut done = b"DONE".to_vec();
        done.extend_from_slice(&mtime.to_le_bytes());
        s.write_all(&done).map_err(|e| e.to_string())?;
        let mut h = [0u8; 8];
        s.read_exact(&mut h).map_err(|e| format!("adb push: {e}"))?;
        let len = u32::from_le_bytes(h[4..8].try_into().unwrap()) as usize;
        let result = match &h[0..4] {
            b"OKAY" => Ok(()),
            b"FAIL" => {
                let mut msg = vec![0u8; len.min(4096)];
                let _ = s.read_exact(&mut msg);
                Err(format!("adb push: {}", String::from_utf8_lossy(&msg)))
            }
            _ => Err("adb push: unexpected answer".into()),
        };
        let mut quit = b"QUIT".to_vec();
        quit.extend_from_slice(&0u32.to_le_bytes());
        let _ = s.write_all(&quit);
        result
    }

    /// Close every stream and the transport.
    pub fn close(&self) {
        self.inner.dead.store(true, Ordering::Relaxed);
        let mut w = self.inner.writer.lock().unwrap();
        let _ = w.flush();
        // Dropping the slots wakes every reader with EOF.
        self.inner.streams.lock().unwrap().clear();
        *w = Box::new(io::sink());
    }
}

fn read_loop(inner: Arc<Inner>, mut r: Reader) {
    loop {
        let m = match Message::read_from(&mut *r) {
            Ok(m) => m,
            Err(e) => {
                if !inner.dead.load(Ordering::Relaxed) {
                    eprintln!("[prism-adb] connection ended: {e}");
                }
                break;
            }
        };
        let (remote, local) = (m.arg0, m.arg1);
        match m.cmd {
            A_OKAY => {
                if let Some(s) = inner.streams.lock().unwrap().get(&local) {
                    let _ = s.ack.try_send(remote);
                }
            }
            A_WRTE => {
                let known = inner.streams.lock().unwrap().get(&local).map(|s| s.data.send(Ev::Data(m.data)).is_ok());
                match known {
                    Some(true) => {
                        let _ = inner.send(Message::new(A_OKAY, local, remote, Vec::new()));
                    }
                    _ => {
                        let _ = inner.send(Message::new(A_CLSE, local, remote, Vec::new()));
                    }
                }
            }
            A_CLSE => {
                if let Some(s) = inner.streams.lock().unwrap().remove(&local) {
                    let _ = s.data.send(Ev::Closed);
                    // A refused OPEN: wake the opener.
                    let _ = s.ack.try_send(0);
                }
            }
            A_AUTH | A_CNXN => {}
            other => eprintln!("[prism-adb] ignoring {}", name(other)),
        }
    }
    inner.dead.store(true, Ordering::Relaxed);
    for (_, s) in inner.streams.lock().unwrap().drain() {
        let _ = s.data.send(Ev::Closed);
        let _ = s.ack.try_send(0);
    }
}

/// One ADB stream: `Read` gives the phone's data, `Write` sends (waiting for each OKAY).
pub struct Stream {
    conn: Arc<Inner>,
    local: u32,
    remote: u32,
    data: Receiver<Ev>,
    ack: Arc<Mutex<Receiver<u32>>>,
    buf: Vec<u8>,
    pos: usize,
    eof: bool,
}

/// The sending half of a split stream.
pub struct StreamWriter {
    conn: Arc<Inner>,
    local: u32,
    remote: u32,
    ack: Arc<Mutex<Receiver<u32>>>,
}

impl Stream {
    /// Separate halves for a reading thread and a writing one.
    pub fn split(self) -> (Stream, StreamWriter) {
        let w = StreamWriter { conn: self.conn.clone(), local: self.local, remote: self.remote, ack: self.ack.clone() };
        (self, w)
    }

    /// Read with a deadline: Ok(0) at end of stream, TimedOut when nothing came.
    pub fn read_timeout(&mut self, out: &mut [u8], timeout: Duration) -> io::Result<usize> {
        if self.pos >= self.buf.len() && !self.eof {
            match self.data.recv_timeout(timeout) {
                Ok(Ev::Data(d)) => {
                    self.buf = d;
                    self.pos = 0;
                }
                Ok(Ev::Closed) | Err(RecvTimeoutError::Disconnected) => self.eof = true,
                Err(RecvTimeoutError::Timeout) => return Err(io::Error::new(io::ErrorKind::TimedOut, "adb: no data")),
            }
        }
        Ok(self.take(out))
    }

    fn take(&mut self, out: &mut [u8]) -> usize {
        if self.eof && self.pos >= self.buf.len() {
            return 0;
        }
        let n = out.len().min(self.buf.len() - self.pos);
        out[..n].copy_from_slice(&self.buf[self.pos..self.pos + n]);
        self.pos += n;
        n
    }
}

fn write_stream(conn: &Inner, local: u32, remote: u32, ack: &Mutex<Receiver<u32>>, data: &[u8]) -> io::Result<()> {
    let ack = ack.lock().unwrap();
    for chunk in data.chunks(conn.max_data) {
        conn.send(Message::new(A_WRTE, local, remote, chunk.to_vec()))?;
        match ack.recv() {
            Ok(r) if r != 0 => {}
            _ => return Err(io::Error::new(io::ErrorKind::BrokenPipe, "adb: stream closed")),
        }
    }
    Ok(())
}

impl Read for Stream {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if self.pos >= self.buf.len() && !self.eof {
            match self.data.recv() {
                Ok(Ev::Data(d)) => {
                    self.buf = d;
                    self.pos = 0;
                }
                Ok(Ev::Closed) | Err(_) => self.eof = true,
            }
        }
        Ok(self.take(out))
    }
}

impl Write for Stream {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        write_stream(&self.conn, self.local, self.remote, &self.ack, data)?;
        Ok(data.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Write for StreamWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        write_stream(&self.conn, self.local, self.remote, &self.ack, data)?;
        Ok(data.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        if self.conn.streams.lock().unwrap().remove(&self.local).is_some() {
            let _ = self.conn.send(Message::new(A_CLSE, self.local, self.remote, Vec::new()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn banner() {
        let i = parse_banner(b"device::ro.product.name=e3q;ro.product.model=SM-S938B;ro.product.device=e3q;features=shell_v2,cmd\0");
        assert_eq!(i.model, "SM-S938B");
        assert_eq!(i.device, "e3q");
        assert_eq!(i.features, vec!["shell_v2", "cmd"]);
    }
}
