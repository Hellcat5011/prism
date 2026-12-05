//! The Phone card's side of phone mirroring: everything ADB runs in `prism-mirror`
//! (`--find`, `--pair`, `--forget` answer with one JSON line; without arguments it opens
//! the mirror window), so prism-ui never links the ADB client. State is kept here across
//! card openings; worker threads update it and wake the card.

use crate::waker::Waker;
use serde_json::Value;
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Paired {
    pub guid: String,
    pub model: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct MirrorState {
    pub paired: Vec<Paired>,
    pub usb: Vec<String>,
    /// Phones announcing "Pair device with pairing code" (address).
    pub pairing: Vec<String>,
    /// Paired phones with Wireless debugging on right now.
    pub online: Vec<String>,
    pub searched: bool,
    /// What is under way ("Pairing…", "Starting the mirror…").
    pub busy: Option<String>,
    pub error: Option<String>,
    pub notice: Option<String>,
    pub running: bool,
}

static STATE: OnceLock<Mutex<MirrorState>> = OnceLock::new();
static GENERATION: AtomicU64 = AtomicU64::new(0);

fn state() -> &'static Mutex<MirrorState> {
    STATE.get_or_init(Default::default)
}

pub fn snapshot() -> MirrorState {
    state().lock().unwrap().clone()
}

pub fn generation() -> u64 {
    GENERATION.load(Ordering::Relaxed)
}

fn update(waker: &Waker, f: impl FnOnce(&mut MirrorState)) {
    f(&mut state().lock().unwrap());
    GENERATION.fetch_add(1, Ordering::Relaxed);
    waker.wake();
}

fn binary() -> std::path::PathBuf {
    std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join("prism-mirror"))).filter(|p| p.exists()).unwrap_or_else(|| "prism-mirror".into())
}

fn run_json(args: &[&str]) -> Result<Value, String> {
    let out = Command::new(binary()).args(args).stdin(Stdio::null()).stderr(Stdio::piped()).output().map_err(|e| format!("prism-mirror: {e}"))?;
    let line = String::from_utf8_lossy(&out.stdout);
    serde_json::from_str(line.trim()).map_err(|_| {
        let err = String::from_utf8_lossy(&out.stderr);
        err.lines().last().map(|l| l.trim_start_matches("[prism-mirror] ").to_string()).unwrap_or_else(|| "prism-mirror failed".into())
    })
}

/// Look for phones (USB, paired ones online, ones waiting to pair). Takes ~3 s.
pub fn find(waker: &Waker) {
    if state().lock().unwrap().busy.is_some() {
        return;
    }
    update(waker, |s| s.busy = Some("Looking for the phone…".into()));
    let waker = waker.clone();
    std::thread::spawn(move || {
        let r = run_json(&["--find"]);
        update(&waker, |s| {
            s.busy = None;
            s.searched = true;
            match r {
                Ok(v) => apply_find(s, &v),
                Err(e) => s.error = Some(e),
            }
        });
    });
}

fn apply_find(s: &mut MirrorState, v: &Value) {
    let arr = |k: &str| v.get(k).and_then(Value::as_array).cloned().unwrap_or_default();
    let get = |o: &Value, k: &str| o.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
    s.paired = arr("paired").iter().map(|p| Paired { guid: get(p, "guid"), model: get(p, "model") }).collect();
    s.usb = arr("usb").iter().map(|p| { let n = get(p, "name"); if n.is_empty() { get(p, "serial") } else { n } }).collect();
    let net = arr("network");
    s.pairing = net.iter().filter(|n| n.get("pairing").and_then(Value::as_bool) == Some(true)).map(|n| get(n, "addr")).collect();
    s.online = net.iter().filter(|n| n.get("paired").and_then(Value::as_bool) == Some(true)).map(|n| get(n, "name")).collect();
}

pub fn pair(addr: String, code: String, waker: &Waker) {
    update(waker, |s| {
        s.busy = Some("Pairing…".into());
        s.error = None;
        s.notice = None;
    });
    let waker = waker.clone();
    std::thread::spawn(move || {
        let r = run_json(&["--pair", addr.trim(), code.trim()]);
        let ok = matches!(&r, Ok(v) if v.get("ok").and_then(Value::as_bool) == Some(true));
        update(&waker, |s| {
            s.busy = None;
            match &r {
                Ok(v) if ok => {
                    s.notice = Some("Paired. You can close the pairing screen on the phone.".into());
                    let _ = v;
                }
                Ok(v) => s.error = Some(v.get("error").and_then(Value::as_str).unwrap_or("pairing failed").to_string()),
                Err(e) => s.error = Some(e.clone()),
            }
        });
        if ok {
            find(&waker);
        }
    });
}

pub fn forget(guid: String, waker: &Waker) {
    let waker = waker.clone();
    std::thread::spawn(move || {
        let _ = run_json(&["--forget", &guid]);
        update(&waker, |s| s.paired.retain(|p| p.guid != guid));
    });
}

/// Open the mirror window. The card shows progress until the window is up, and the
/// error if it fails.
pub fn start(waker: &Waker) {
    {
        let s = state().lock().unwrap();
        if s.running || s.busy.is_some() {
            return;
        }
    }
    update(waker, |s| {
        s.busy = Some("Starting the mirror…".into());
        s.error = None;
        s.notice = None;
    });
    let bin = binary().to_string_lossy().into_owned();
    let mut cmd = prism_common::apps::app_command(&bin, &[]);
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
    let waker = waker.clone();
    std::thread::spawn(move || {
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                update(&waker, |s| {
                    s.busy = None;
                    s.error = Some(format!("prism-mirror: {e}"));
                });
                return;
            }
        };
        let mut last = String::new();
        if let Some(err) = child.stderr.take() {
            for line in BufReader::new(err).lines().map_while(Result::ok) {
                eprintln!("{line}");
                if line.contains("allow USB debugging") {
                    update(&waker, |s| s.busy = Some("Allow USB debugging on the phone…".into()));
                } else if line.contains("window shown") {
                    update(&waker, |s| {
                        s.busy = None;
                        s.running = true;
                    });
                }
                if line.starts_with("[prism-mirror]") {
                    last = line.trim_start_matches("[prism-mirror] ").to_string();
                }
            }
        }
        let ok = child.wait().is_ok_and(|s| s.success());
        update(&waker, |s| {
            s.busy = None;
            s.running = false;
            if !ok {
                s.error = Some(if last.is_empty() { "the mirror stopped".into() } else { last });
            }
        });
    });
}
