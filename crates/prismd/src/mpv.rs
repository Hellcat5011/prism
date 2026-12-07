//! MPRIS bridge for mpv (replaces the mpv-mpris plugin): every running mpv is served as
//! `org.mpris.MediaPlayer2.mpv.instance<pid>` while `mpv_mpris_enabled` is on, so media keys,
//! the desktop media widget and phone sync can control it like any other player.
//!
//! mpv has no MPRIS of its own. prismd writes a small Lua script
//! (`deploy/mpv/prism-mpris.lua`) into mpv's scripts folder; it makes each mpv open its JSON IPC
//! on `$XDG_RUNTIME_DIR/prism-mpv/<pid>.sock` (or names the user's own `input-ipc-server` in
//! `<pid>.ipc`). The watcher here follows that folder and runs one thread, one IPC connection
//! and one bus connection per mpv, so one stuck player never holds up another. When mpv-mpris
//! is installed (its `mpris.so` in a scripts folder) Prism leaves mpv to it: the script is
//! removed and nothing is served, so no player shows up twice.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use prism_common::Config;
use serde_json::{json, Value as Json};
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{ObjectPath, OwnedValue, Value};

const PATH: &str = "/org/mpris/MediaPlayer2";
const SCRIPT: &str = include_str!("../../../deploy/mpv/prism-mpris.lua");
/// The script's first line: a file that starts with it is Prism's to replace or remove.
const MARK: &str = "-- prism-mpris:";
const SCRIPT_NAME: &str = "prism-mpris.lua";

// ── Files: the script, the socket folder, mpv-mpris ──────────────────────

fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default()
}

fn config_home() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME").filter(|d| !d.is_empty()).map(PathBuf::from).unwrap_or_else(|| home().join(".config"))
}

/// mpv's own config folder (`MPV_HOME` when set, as mpv does).
fn mpv_home() -> PathBuf {
    std::env::var_os("MPV_HOME").filter(|d| !d.is_empty()).map(PathBuf::from).unwrap_or_else(|| config_home().join("mpv"))
}

/// Where prismd writes the script.
pub fn script_path() -> PathBuf {
    mpv_home().join("scripts").join(SCRIPT_NAME)
}

/// The folder mpv's sockets go in.
fn sock_dir() -> PathBuf {
    prism_common::runtime::dir().join("prism-mpv")
}

/// mpv-mpris's plugin, when it is installed: Arch and Fedora put it in /etc/mpv/scripts,
/// Debian in /usr/lib/mpv-mpris (linked from /etc/mpv/scripts), a user copy sits in mpv's
/// own scripts folder.
pub fn mpv_mpris_plugin() -> Option<PathBuf> {
    let dirs = [mpv_home().join("scripts"), "/etc/mpv/scripts".into(), "/usr/local/etc/mpv/scripts".into(), "/usr/share/mpv/scripts".into(), "/usr/lib/mpv-mpris".into()];
    dirs.iter().flat_map(|d| std::fs::read_dir(d).into_iter().flatten().flatten()).map(|e| e.path()).find(|p| {
        let n = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
        n.starts_with("mpris") && n.ends_with(".so")
    })
}

/// mpv is on PATH.
fn mpv_installed() -> bool {
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join("mpv").is_file()))
}

/// Write the script unless it is already there as it should be. A file of the same name
/// that is not Prism's is left alone.
fn install_script() {
    let path = script_path();
    match std::fs::read_to_string(&path) {
        Ok(s) if s == SCRIPT => return,
        Ok(s) if !s.starts_with(MARK) => {
            eprintln!("[prismd/mpv] {} is not Prism's; leaving it", path.display());
            return;
        }
        _ => {}
    }
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let tmp = path.with_extension("lua.part");
    match std::fs::write(&tmp, SCRIPT).and_then(|_| std::fs::rename(&tmp, &path)) {
        Ok(()) => eprintln!("[prismd/mpv] wrote {} (mpv media controls)", path.display()),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            eprintln!("[prismd/mpv] cannot write {}: {e}", path.display());
        }
    }
}

/// Remove the script, only when it is Prism's.
fn remove_script() {
    let path = script_path();
    if std::fs::read_to_string(&path).is_ok_and(|s| s.starts_with(MARK)) && std::fs::remove_file(&path).is_ok() {
        eprintln!("[prismd/mpv] removed {}", path.display());
    }
}

// ── Supervisor ───────────────────────────────────────────────────────────

static WANTED: AtomicBool = AtomicBool::new(false);
static SUPERVISOR: std::sync::Once = std::sync::Once::new();
/// What was last said about mpv-mpris (logged on changes only).
static TOLD: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Serve mpv while `mpv_mpris_enabled` is on and mpv-mpris is not installed.
pub fn apply(cfg: &Config) {
    let plugin = if cfg.mpv_mpris_enabled { mpv_mpris_plugin() } else { None };
    {
        let mut told = TOLD.lock().unwrap();
        if *told != plugin {
            if let Some(p) = &plugin {
                eprintln!("[prismd/mpv] mpv-mpris is installed ({}); mpv's media controls are left to it", p.display());
            }
            *told = plugin.clone();
        }
    }
    // Without mpv there is nothing to write into its folder.
    let want = cfg.mpv_mpris_enabled && plugin.is_none() && mpv_installed();
    WANTED.store(want, Ordering::SeqCst);
    if cfg.mpv_mpris_enabled {
        // Also while mpv-mpris is installed: it checks again, and takes over once it is gone.
        SUPERVISOR.call_once(|| {
            std::thread::Builder::new().name("prism-mpv".into()).spawn(watch).ok();
        });
    }
    if !want {
        remove_script();
        return;
    }
    let dir = sock_dir();
    let _ = std::fs::DirBuilder::new().mode(0o700).create(&dir);
    let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
    install_script();
}

/// A process with this pid exists.
fn alive(pid: i32) -> bool {
    pid > 0 && (unsafe { libc::kill(pid, 0) } == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM))
}

/// `<pid>.sock` or `<pid>.ipc` (a file naming the user's own socket): (pid, socket).
fn entry(path: &Path) -> Option<(i32, PathBuf)> {
    let stem = path.file_stem()?.to_str()?;
    let pid: i32 = stem.parse().ok()?;
    match path.extension()?.to_str()? {
        "sock" => Some((pid, path.to_path_buf())),
        "ipc" => {
            let named = std::fs::read_to_string(path).ok()?;
            let named = named.trim();
            let sock = match named.strip_prefix("~/") {
                Some(rest) => home().join(rest),
                None => PathBuf::from(named),
            };
            sock.is_absolute().then_some((pid, sock))
        }
        _ => None,
    }
}

/// Follow the socket folder: a new mpv gets its own bridge thread; files of mpv processes
/// that are gone are removed.
fn watch() {
    let dir = sock_dir();
    let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) };
    let mut watching = false;
    let running: Arc<Mutex<HashSet<i32>>> = Arc::new(Mutex::new(HashSet::new()));
    // Files that could not be connected to, by modification time (tried again once changed).
    let mut failed: HashMap<PathBuf, Option<SystemTime>> = HashMap::new();
    let mut last_plugin_check = Instant::now();
    let mut buf = [0u8; 4096];
    loop {
        // mpv-mpris installed or removed while Prism runs: leave mpv to it, or take over.
        if last_plugin_check.elapsed() > Duration::from_secs(30) {
            last_plugin_check = Instant::now();
            apply(&Config::load());
        }
        if WANTED.load(Ordering::SeqCst) {
            if !watching && fd >= 0 {
                if let Ok(c) = std::ffi::CString::new(dir.as_os_str().as_encoded_bytes()) {
                    watching = unsafe { libc::inotify_add_watch(fd, c.as_ptr(), libc::IN_CREATE | libc::IN_MOVED_TO | libc::IN_CLOSE_WRITE) } >= 0;
                }
            }
            for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
                let path = e.path();
                let Some((pid, sock)) = entry(&path) else { continue };
                if running.lock().unwrap().contains(&pid) {
                    continue;
                }
                if !alive(pid) {
                    let _ = std::fs::remove_file(&path);
                    failed.remove(&path);
                    continue;
                }
                let mtime = e.metadata().ok().and_then(|m| m.modified().ok());
                if failed.get(&path) == Some(&mtime) {
                    continue;
                }
                failed.insert(path.clone(), mtime);
                running.lock().unwrap().insert(pid);
                let running = Arc::clone(&running);
                std::thread::Builder::new()
                    .name("prism-mpv-player".into())
                    .spawn(move || {
                        let served = serve(pid, &sock);
                        if let Err(e) = &served {
                            eprintln!("[prismd/mpv] mpv {pid}: {e}");
                        }
                        running.lock().unwrap().remove(&pid);
                        if !alive(pid) {
                            let _ = std::fs::remove_file(&path);
                        }
                    })
                    .ok();
            }
            failed.retain(|p, _| p.exists());
        }
        // Woken by a new file, else once a second (pause on/off, gone processes).
        let mut pfd = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        if fd >= 0 {
            unsafe { libc::poll(&mut pfd, 1, 1000) };
            while unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) } > 0 {}
        } else {
            std::thread::sleep(Duration::from_secs(1));
        }
    }
}

// ── State ────────────────────────────────────────────────────────────────

#[derive(Default)]
struct State {
    pause: bool,
    idle: bool,
    path: String,
    working_dir: String,
    title: String,
    meta: HashMap<String, String>,
    duration_us: i64,
    seekable: bool,
    volume: Option<f64>,
    speed: f64,
    loop_file: bool,
    loop_playlist: bool,
    shuffle: bool,
    playlist_pos: i64,
    playlist_count: i64,
    /// The current file has a cover picture inside (mpv shows it as an album-art track).
    embedded_art: bool,
    art: Option<String>,
    /// Bumped for every file mpv starts (the MPRIS track id).
    track: u64,
    /// Position at `at`, in microseconds.
    elapsed_us: i64,
    at: Option<Instant>,
}

impl State {
    fn status(&self) -> &'static str {
        if self.idle || self.path.is_empty() {
            "Stopped"
        } else if self.pause {
            "Paused"
        } else {
            "Playing"
        }
    }

    fn position(&self) -> i64 {
        let extra = match (self.status(), self.at) {
            ("Playing", Some(at)) => (at.elapsed().as_micros() as f64 * self.speed.max(0.0)) as i64,
            _ => 0,
        };
        let p = self.elapsed_us + extra;
        if self.duration_us > 0 {
            p.min(self.duration_us)
        } else {
            p
        }
    }

    fn track_path(&self) -> String {
        if self.path.is_empty() {
            "/org/mpris/MediaPlayer2/TrackList/NoTrack".into()
        } else {
            format!("/org/prism/mpv/track/{}", self.track)
        }
    }

    fn meta_get(&self, keys: &[&str]) -> Option<String> {
        keys.iter().find_map(|k| self.meta.iter().find(|(m, _)| m.eq_ignore_ascii_case(k)).map(|(_, v)| v.clone())).filter(|v| !v.is_empty())
    }

    /// The played file as an absolute path, when it is a local file.
    fn local_file(&self) -> Option<PathBuf> {
        let p = self.path.strip_prefix("file://").unwrap_or(&self.path);
        if p.is_empty() || p.contains("://") {
            return None;
        }
        let p = Path::new(p);
        Some(if p.is_absolute() { p.to_path_buf() } else { Path::new(&self.working_dir).join(p) })
    }

    fn url(&self) -> String {
        match self.local_file() {
            Some(f) => format!("file://{}", f.display()),
            None => self.path.clone(),
        }
    }
}

/// A YouTube video's id from its address.
fn youtube_id(url: &str) -> Option<String> {
    let rest = url.split("://").nth(1)?;
    let (host, path) = rest.split_once('/')?;
    let host = host.trim_start_matches("www.").trim_start_matches("m.").trim_start_matches("music.");
    let id = match host {
        "youtu.be" => path.split(['?', '&', '#']).next()?,
        "youtube.com" => match path.strip_prefix("watch?") {
            Some(q) => q.split('&').find_map(|kv| kv.strip_prefix("v="))?,
            None => path.strip_prefix("shorts/").or_else(|| path.strip_prefix("live/"))?.split(['?', '&', '#', '/']).next()?,
        },
        _ => return None,
    };
    (!id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')).then(|| id.to_string())
}

/// A cover picture beside a local file (cover.jpg, folder.png, ...).
fn sidecar_art(file: &Path) -> Option<PathBuf> {
    const NAMES: [&str; 5] = ["cover", "folder", "front", "album", "albumart"];
    const EXTS: [&str; 4] = ["jpg", "jpeg", "png", "webp"];
    let dir = file.parent()?;
    std::fs::read_dir(dir).ok()?.flatten().map(|e| e.path()).find(|p| {
        let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_ascii_lowercase();
        let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("").to_ascii_lowercase();
        NAMES.contains(&stem.as_str()) && EXTS.contains(&ext.as_str())
    })
}

fn art_dir() -> PathBuf {
    prism_common::runtime::dir().join("prism-mpv-art")
}

/// The cover inside `file`, extracted once with ffmpeg into the runtime folder.
fn embedded_art(file: &Path) -> Option<String> {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    file.hash(&mut h);
    let dir = art_dir();
    let _ = prism_common::clipboard::private_dir(&dir);
    let out = dir.join(format!("{:016x}.jpg", h.finish()));
    let none = dir.join(format!("{:016x}.none", h.finish()));
    if out.exists() {
        return Some(format!("file://{}", out.display()));
    }
    if none.exists() {
        return None;
    }
    let tmp = dir.join(format!("{:016x}.part.jpg", h.finish()));
    let ok = std::process::Command::new("ffmpeg")
        .args(["-nostdin", "-loglevel", "error", "-y", "-i"])
        .arg(file)
        .args(["-an", "-map", "0:v:0", "-frames:v", "1", "-vf", "scale='min(600,iw)':-2"])
        .arg(&tmp)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if ok && std::fs::rename(&tmp, &out).is_ok() {
        return Some(format!("file://{}", out.display()));
    }
    let _ = std::fs::remove_file(&tmp);
    let _ = std::fs::write(&none, b"");
    None
}

// ── IPC ──────────────────────────────────────────────────────────────────

/// Writes commands to one mpv. A dead mpv makes every call fail, never wait.
struct Mpv {
    w: Mutex<UnixStream>,
}

impl Mpv {
    fn send(&self, cmd: Json) -> Result<(), String> {
        let mut line = serde_json::to_vec(&json!({ "command": cmd })).map_err(|e| e.to_string())?;
        line.push(b'\n');
        self.w.lock().unwrap().write_all(&line).map_err(|e| e.to_string())
    }

    fn run(&self, cmd: Json) -> zbus::fdo::Result<()> {
        self.send(cmd).map_err(|e| zbus::fdo::Error::Failed(format!("mpv: {e}")))
    }
}

/// Properties followed, by observe id.
const OBSERVED: [&str; 16] = [
    "pause",
    "idle-active",
    "path",
    "media-title",
    "metadata",
    "duration",
    "seekable",
    "volume",
    "speed",
    "loop-file",
    "loop-playlist",
    "shuffle",
    "playlist-pos",
    "playlist-count",
    "current-tracks/video",
    "working-directory",
];
/// request_id of `get_property time-pos`.
const TIME_POS: i64 = 1000;

fn connect(sock: &Path) -> Result<UnixStream, String> {
    // The file can show up a moment before mpv listens on it.
    let t = Instant::now();
    loop {
        match UnixStream::connect(sock) {
            Ok(s) => return Ok(s),
            Err(e) if t.elapsed() > Duration::from_secs(3) => return Err(format!("{}: {e}", sock.display())),
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    }
}

// ── D-Bus ────────────────────────────────────────────────────────────────

struct Root {
    mpv: Arc<Mpv>,
}

#[zbus::interface(name = "org.mpris.MediaPlayer2")]
impl Root {
    fn raise(&self) {}

    fn quit(&self) -> zbus::fdo::Result<()> {
        self.mpv.run(json!(["quit"]))
    }

    #[zbus(property)]
    fn can_quit(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn can_raise(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn has_track_list(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn identity(&self) -> String {
        "mpv Media Player".into()
    }

    #[zbus(property)]
    fn desktop_entry(&self) -> String {
        "mpv".into()
    }

    #[zbus(property)]
    fn supported_uri_schemes(&self) -> Vec<String> {
        ["file", "http", "https", "ytdl"].map(String::from).to_vec()
    }

    #[zbus(property)]
    fn supported_mime_types(&self) -> Vec<String> {
        Vec::new()
    }
}

struct Player {
    state: Arc<Mutex<State>>,
    mpv: Arc<Mpv>,
}

fn ov(v: Value<'_>) -> OwnedValue {
    OwnedValue::try_from(v).expect("plain value")
}

#[zbus::interface(name = "org.mpris.MediaPlayer2.Player")]
impl Player {
    fn next(&self) -> zbus::fdo::Result<()> {
        self.mpv.run(json!(["playlist-next"]))
    }

    fn previous(&self) -> zbus::fdo::Result<()> {
        self.mpv.run(json!(["playlist-prev"]))
    }

    fn pause(&self) -> zbus::fdo::Result<()> {
        self.mpv.run(json!(["set_property", "pause", true]))
    }

    fn play(&self) -> zbus::fdo::Result<()> {
        self.mpv.run(json!(["set_property", "pause", false]))
    }

    fn play_pause(&self) -> zbus::fdo::Result<()> {
        self.mpv.run(json!(["cycle", "pause"]))
    }

    fn stop(&self) -> zbus::fdo::Result<()> {
        self.mpv.run(json!(["stop"]))
    }

    fn seek(&self, offset: i64) -> zbus::fdo::Result<()> {
        self.mpv.run(json!(["seek", offset as f64 / 1e6, "relative+exact"]))
    }

    fn set_position(&self, track_id: ObjectPath<'_>, position: i64) -> zbus::fdo::Result<()> {
        let (id, len) = {
            let s = self.state.lock().unwrap();
            (s.track_path(), s.duration_us)
        };
        if track_id.as_str() != id || position < 0 || (len > 0 && position > len) {
            return Ok(());
        }
        self.mpv.run(json!(["seek", position as f64 / 1e6, "absolute+exact"]))
    }

    fn open_uri(&self, uri: String) -> zbus::fdo::Result<()> {
        self.mpv.run(json!(["loadfile", uri]))
    }

    #[zbus(signal)]
    async fn seeked(emitter: &SignalEmitter<'_>, position: i64) -> zbus::Result<()>;

    #[zbus(property)]
    fn playback_status(&self) -> String {
        self.state.lock().unwrap().status().into()
    }

    #[zbus(property)]
    fn loop_status(&self) -> String {
        let s = self.state.lock().unwrap();
        if s.loop_file {
            "Track"
        } else if s.loop_playlist {
            "Playlist"
        } else {
            "None"
        }
        .into()
    }

    #[zbus(property)]
    fn set_loop_status(&mut self, v: String) -> zbus::fdo::Result<()> {
        let (file, list) = match v.as_str() {
            "Track" => ("inf", "no"),
            "Playlist" => ("no", "inf"),
            _ => ("no", "no"),
        };
        self.mpv.run(json!(["set_property", "loop-file", file]))?;
        self.mpv.run(json!(["set_property", "loop-playlist", list]))
    }

    #[zbus(property)]
    fn shuffle(&self) -> bool {
        self.state.lock().unwrap().shuffle
    }

    #[zbus(property)]
    fn set_shuffle(&mut self, v: bool) -> zbus::fdo::Result<()> {
        // The option only says how a playlist loads; the commands reorder the one playing.
        self.mpv.run(json!(["set_property", "shuffle", v]))?;
        self.mpv.run(json!([if v { "playlist-shuffle" } else { "playlist-unshuffle" }]))
    }

    #[zbus(property)]
    fn rate(&self) -> f64 {
        self.state.lock().unwrap().speed
    }

    #[zbus(property)]
    fn set_rate(&mut self, v: f64) -> zbus::fdo::Result<()> {
        if v <= 0.0 {
            return self.pause();
        }
        self.mpv.run(json!(["set_property", "speed", v.clamp(0.01, 100.0)]))
    }

    #[zbus(property)]
    fn minimum_rate(&self) -> f64 {
        0.01
    }

    #[zbus(property)]
    fn maximum_rate(&self) -> f64 {
        100.0
    }

    #[zbus(property)]
    fn metadata(&self) -> HashMap<String, OwnedValue> {
        let s = self.state.lock().unwrap();
        let mut m = HashMap::new();
        if let Ok(p) = ObjectPath::try_from(s.track_path()) {
            m.insert("mpris:trackid".into(), ov(Value::from(p)));
        }
        if s.path.is_empty() {
            return m;
        }
        let title = s.meta_get(&["title"]).unwrap_or_else(|| s.title.clone());
        m.insert("xesam:title".into(), ov(Value::from(title)));
        m.insert("xesam:url".into(), ov(Value::from(s.url())));
        if s.duration_us > 0 {
            m.insert("mpris:length".into(), ov(Value::from(s.duration_us)));
        }
        if let Some(a) = s.meta_get(&["artist", "uploader", "channel"]) {
            m.insert("xesam:artist".into(), ov(Value::from(vec![a])));
        }
        if let Some(a) = s.meta_get(&["album"]) {
            m.insert("xesam:album".into(), ov(Value::from(a)));
        }
        if let Some(a) = s.meta_get(&["album_artist", "albumartist"]) {
            m.insert("xesam:albumArtist".into(), ov(Value::from(vec![a])));
        }
        if let Some(n) = s.meta_get(&["track"]).and_then(|t| t.split('/').next()?.trim().parse::<i32>().ok()) {
            m.insert("xesam:trackNumber".into(), ov(Value::from(n)));
        }
        if let Some(a) = &s.art {
            m.insert("mpris:artUrl".into(), ov(Value::from(a.clone())));
        }
        m
    }

    #[zbus(property)]
    fn volume(&self) -> f64 {
        self.state.lock().unwrap().volume.unwrap_or(1.0)
    }

    #[zbus(property)]
    fn set_volume(&mut self, v: f64) -> zbus::fdo::Result<()> {
        self.mpv.run(json!(["set_property", "volume", (v.max(0.0) * 100.0).round()]))
    }

    #[zbus(property(emits_changed_signal = "false"))]
    fn position(&self) -> i64 {
        self.state.lock().unwrap().position()
    }

    #[zbus(property)]
    fn can_go_next(&self) -> bool {
        let s = self.state.lock().unwrap();
        s.playlist_pos + 1 < s.playlist_count || (s.loop_playlist && s.playlist_count > 1)
    }

    #[zbus(property)]
    fn can_go_previous(&self) -> bool {
        let s = self.state.lock().unwrap();
        s.playlist_pos > 0 || (s.loop_playlist && s.playlist_count > 1)
    }

    #[zbus(property)]
    fn can_play(&self) -> bool {
        !self.state.lock().unwrap().path.is_empty()
    }

    #[zbus(property)]
    fn can_pause(&self) -> bool {
        !self.state.lock().unwrap().path.is_empty()
    }

    #[zbus(property)]
    fn can_seek(&self) -> bool {
        self.state.lock().unwrap().seekable
    }

    #[zbus(property)]
    fn can_control(&self) -> bool {
        true
    }
}

// ── One mpv ──────────────────────────────────────────────────────────────

/// What a change means for the bus.
#[derive(Default)]
struct Dirty {
    status: bool,
    metadata: bool,
    volume: bool,
    rate: bool,
    loop_status: bool,
    shuffle: bool,
    nav: bool,
    /// Ask mpv where it is (after a seek, a pause, a new file).
    ask_pos: bool,
    /// Look for the cover again.
    art: bool,
}

fn as_str(v: &Json) -> String {
    v.as_str().unwrap_or("").to_string()
}

/// mpv's loop options are "no", "inf", a count, or a boolean.
fn looping(v: &Json) -> bool {
    match v {
        Json::Bool(b) => *b,
        Json::String(s) => s != "no",
        Json::Number(n) => n.as_i64().unwrap_or(0) != 0,
        _ => false,
    }
}

fn property_change(s: &mut State, name: &str, v: &Json, d: &mut Dirty) {
    match name {
        "pause" => {
            // Keep the position where playing stopped (or started).
            s.elapsed_us = s.position();
            s.at = Some(Instant::now());
            s.pause = v.as_bool().unwrap_or(false);
            d.status = true;
            d.ask_pos = true;
        }
        "idle-active" => {
            s.idle = v.as_bool().unwrap_or(false);
            d.status = true;
        }
        "path" => {
            s.path = as_str(v);
            s.art = None;
            d.status = true;
            d.metadata = true;
            d.nav = true;
            d.art = true;
        }
        "media-title" => {
            s.title = as_str(v);
            d.metadata = true;
        }
        "metadata" => {
            s.meta = v.as_object().map(|o| o.iter().map(|(k, v)| (k.clone(), v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string()))).collect()).unwrap_or_default();
            d.metadata = true;
        }
        "duration" => {
            s.duration_us = v.as_f64().map(|d| (d * 1e6) as i64).unwrap_or(0);
            d.metadata = true;
        }
        "seekable" => {
            s.seekable = v.as_bool().unwrap_or(false);
            d.nav = true;
        }
        "volume" => {
            s.volume = v.as_f64().map(|v| v / 100.0);
            d.volume = true;
        }
        "speed" => {
            s.elapsed_us = s.position();
            s.at = Some(Instant::now());
            s.speed = v.as_f64().unwrap_or(1.0);
            d.rate = true;
        }
        "loop-file" => {
            s.loop_file = looping(v);
            d.loop_status = true;
        }
        "loop-playlist" => {
            s.loop_playlist = looping(v);
            d.loop_status = true;
            d.nav = true;
        }
        "shuffle" => {
            s.shuffle = v.as_bool().unwrap_or(false);
            d.shuffle = true;
        }
        "playlist-pos" => {
            s.playlist_pos = v.as_i64().unwrap_or(-1);
            d.nav = true;
        }
        "playlist-count" => {
            s.playlist_count = v.as_i64().unwrap_or(0);
            d.nav = true;
        }
        "current-tracks/video" => {
            let art = v.get("albumart").and_then(Json::as_bool).unwrap_or(false);
            if art != s.embedded_art {
                s.embedded_art = art;
                d.art = true;
            }
        }
        "working-directory" => s.working_dir = as_str(v),
        _ => {}
    }
}

/// Bridge one mpv until it quits or the bridge is turned off. Dropping the bus connection
/// releases its name.
fn serve(pid: i32, sock: &Path) -> Result<(), String> {
    let stream = connect(sock)?;
    stream.set_read_timeout(Some(Duration::from_secs(1))).map_err(|e| e.to_string())?;
    let mpv = Arc::new(Mpv { w: Mutex::new(stream.try_clone().map_err(|e| e.to_string())?) });
    for (i, name) in OBSERVED.iter().enumerate() {
        mpv.send(json!(["observe_property", i + 1, name]))?;
    }
    let state = Arc::new(Mutex::new(State { speed: 1.0, ..State::default() }));
    let name = format!("org.mpris.MediaPlayer2.mpv.instance{pid}");
    let conn = zbus::blocking::connection::Builder::session()
        .and_then(|b| b.name(name.as_str()))
        .and_then(|b| b.serve_at(PATH, Root { mpv: Arc::clone(&mpv) }))
        .and_then(|b| b.serve_at(PATH, Player { state: Arc::clone(&state), mpv: Arc::clone(&mpv) }))
        .and_then(|b| b.build())
        .map_err(|e| format!("D-Bus {name}: {e}"))?;
    eprintln!("[prismd/mpv] serving {name}");
    let iface = conn.object_server().interface::<_, Player>(PATH).map_err(|e| e.to_string())?;
    let announce_art = {
        let conn = conn.clone();
        move || {
            if let Ok(iface) = conn.object_server().interface::<_, Player>(PATH) {
                let _ = zbus::block_on(iface.get().metadata_changed(iface.signal_emitter()));
            }
        }
    };

    let mut r = BufReader::new(stream);
    let mut line = String::new();
    loop {
        if !WANTED.load(Ordering::SeqCst) {
            return Ok(());
        }
        match r.read_line(&mut line) {
            Ok(0) => return Ok(()), // mpv quit
            Ok(_) => {}
            Err(e) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => continue,
            Err(e) => return Err(e.to_string()),
        }
        let msg: Json = match serde_json::from_str(line.trim_end()) {
            Ok(m) => m,
            Err(_) => {
                line.clear();
                continue;
            }
        };
        line.clear();
        let mut d = Dirty::default();
        let mut pos_answer = None;
        {
            let mut s = state.lock().unwrap();
            match msg.get("event").and_then(Json::as_str) {
                Some("property-change") => {
                    let name = msg.get("name").and_then(Json::as_str).unwrap_or("");
                    property_change(&mut s, name, msg.get("data").unwrap_or(&Json::Null), &mut d);
                }
                Some("start-file") => {
                    s.track += 1;
                    s.elapsed_us = 0;
                    s.at = Some(Instant::now());
                    d.metadata = true;
                }
                Some("playback-restart") => d.ask_pos = true,
                Some(_) => {}
                None if msg.get("request_id").and_then(Json::as_i64) == Some(TIME_POS) => {
                    if let Some(p) = msg.get("data").and_then(Json::as_f64) {
                        let p = (p * 1e6) as i64;
                        let jumped = (p - s.position()).abs() > 1_500_000;
                        s.elapsed_us = p;
                        s.at = Some(Instant::now());
                        pos_answer = Some((p, jumped));
                    }
                }
                None => {}
            }
        }
        if d.ask_pos {
            let mut req = serde_json::to_vec(&json!({ "command": ["get_property", "time-pos"], "request_id": TIME_POS })).unwrap_or_default();
            req.push(b'\n');
            let _ = mpv.w.lock().unwrap().write_all(&req);
        }
        if d.art {
            let (file, url, embedded) = {
                let s = state.lock().unwrap();
                (s.local_file(), s.path.clone(), s.embedded_art)
            };
            let quick = match &file {
                Some(f) => sidecar_art(f).map(|p| format!("file://{}", p.display())),
                None => youtube_id(&url).map(|id| format!("https://i.ytimg.com/vi/{id}/hqdefault.jpg")),
            };
            if quick.is_some() {
                state.lock().unwrap().art = quick;
                d.metadata = true;
            } else if let (Some(f), true) = (file, embedded) {
                // ffmpeg off this thread; announced when found, if the file still plays.
                let state = Arc::clone(&state);
                let announce = announce_art.clone();
                std::thread::spawn(move || {
                    let art = embedded_art(&f);
                    let mut s = state.lock().unwrap();
                    if art.is_some() && s.local_file().as_deref() == Some(f.as_path()) && s.art != art {
                        s.art = art;
                        drop(s);
                        announce();
                    }
                });
            }
        }
        zbus::block_on(async {
            let p = iface.get();
            let e = iface.signal_emitter();
            if d.status {
                let _ = p.playback_status_changed(e).await;
                let _ = p.can_play_changed(e).await;
                let _ = p.can_pause_changed(e).await;
            }
            if d.metadata {
                let _ = p.metadata_changed(e).await;
            }
            if d.volume {
                let _ = p.volume_changed(e).await;
            }
            if d.rate {
                let _ = p.rate_changed(e).await;
            }
            if d.loop_status {
                let _ = p.loop_status_changed(e).await;
            }
            if d.shuffle {
                let _ = p.shuffle_changed(e).await;
            }
            if d.nav {
                let _ = p.can_go_next_changed(e).await;
                let _ = p.can_go_previous_changed(e).await;
                let _ = p.can_seek_changed(e).await;
            }
            if let Some((pos, jumped)) = pos_answer {
                if jumped {
                    let _ = Player::seeked(e, pos).await;
                }
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn youtube_ids() {
        assert_eq!(youtube_id("https://www.youtube.com/watch?v=dQw4w9WgXcQ&t=1").as_deref(), Some("dQw4w9WgXcQ"));
        assert_eq!(youtube_id("https://youtu.be/dQw4w9WgXcQ?si=x").as_deref(), Some("dQw4w9WgXcQ"));
        assert_eq!(youtube_id("https://music.youtube.com/watch?list=a&v=abc_-1").as_deref(), Some("abc_-1"));
        assert_eq!(youtube_id("https://youtube.com/shorts/abc123").as_deref(), Some("abc123"));
        assert_eq!(youtube_id("https://example.com/watch?v=abc"), None);
        assert_eq!(youtube_id("/home/me/a.mp3"), None);
    }

    #[test]
    fn script_is_marked() {
        assert!(SCRIPT.starts_with(MARK));
    }

    #[test]
    fn entries() {
        assert_eq!(entry(Path::new("/r/prism-mpv/123.sock")), Some((123, PathBuf::from("/r/prism-mpv/123.sock"))));
        assert_eq!(entry(Path::new("/r/prism-mpv/abc.sock")), None);
        assert_eq!(entry(Path::new("/r/prism-mpv/123.part")), None);
    }

    #[test]
    fn position_runs_only_while_playing() {
        let mut s = State { path: "a.mp3".into(), speed: 1.0, elapsed_us: 5_000_000, at: Some(Instant::now() - Duration::from_secs(2)), duration_us: 60_000_000, ..State::default() };
        assert!((s.position() - 7_000_000).abs() < 200_000);
        s.pause = true;
        assert_eq!(s.position(), 5_000_000);
        s.pause = false;
        s.speed = 2.0;
        assert!((s.position() - 9_000_000).abs() < 400_000);
    }
}
