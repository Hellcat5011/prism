//! New Prism releases (Settings > System > New Prism Releases, `release_notifications`).
//!
//! Asks GitHub for the latest release of Prism's repository (drafts and pre-releases are never
//! "latest") a little after start and then every few hours, and compares its tag with the
//! version prismd was built as. A newer one is announced once (the tag is kept in
//! `$XDG_STATE_HOME/prism/release-notified`); the notification opens the release page.
//! Nothing is downloaded or installed. The request is curl's own, with no user details.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Condvar, Mutex, Once};
use std::time::{Duration, Instant};

use prism_common::Config;

/// owner/name on GitHub.
const REPO: &str = "Hellcat5011/prism";
/// Between checks.
const EVERY: Duration = Duration::from_secs(6 * 3600);
/// After a check that failed (offline, rate limited).
const RETRY: Duration = Duration::from_secs(3600);
/// Before the first check: let the network come up.
const SETTLE: Duration = Duration::from_secs(120);

static WANTED: AtomicBool = AtomicBool::new(false);
static START: Once = Once::new();
/// Set when the switch turns on, so the thread checks without waiting out its interval.
static POKE: (Mutex<bool>, Condvar) = (Mutex::new(false), Condvar::new());

pub fn apply(cfg: &Config) {
    let was = WANTED.swap(cfg.release_notifications, Ordering::SeqCst);
    if !cfg.release_notifications {
        return;
    }
    START.call_once(|| {
        std::thread::Builder::new().name("prism-release".into()).spawn(run).ok();
    });
    if !was {
        let (lock, cv) = &POKE;
        *lock.lock().unwrap() = true;
        cv.notify_one();
    }
}

fn run() {
    std::thread::sleep(SETTLE);
    let mut next = Instant::now();
    loop {
        if WANTED.load(Ordering::SeqCst) && Instant::now() >= next {
            next = Instant::now()
                + match check() {
                    Some(()) => EVERY,
                    None => RETRY,
                };
        }
        let (lock, cv) = &POKE;
        let mut poked = lock.lock().unwrap();
        if !*poked {
            poked = cv.wait_timeout(poked, next.saturating_duration_since(Instant::now()).max(Duration::from_secs(60))).unwrap().0;
        }
        if std::mem::take(&mut *poked) {
            next = Instant::now();
        }
    }
}

/// The latest release: (tag, page). None when GitHub could not be asked.
fn latest() -> Option<(String, String)> {
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let out = std::process::Command::new("curl")
        .args(["-fsSL", "--max-time", "20", "-H", "Accept: application/vnd.github+json", &url])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    parse_release(&out.stdout)
}

fn parse_release(json: &[u8]) -> Option<(String, String)> {
    let v: serde_json::Value = serde_json::from_slice(json).ok()?;
    let tag = v.get("tag_name")?.as_str()?.to_string();
    let page = v
        .get("html_url")
        .and_then(|u| u.as_str())
        .filter(|u| u.starts_with(&format!("https://github.com/{REPO}/")))
        .map(str::to_string)
        .unwrap_or_else(|| format!("https://github.com/{REPO}/releases/tag/{tag}"));
    Some((tag, page))
}

/// "v0.2.6" or "0.2.6" as numbers (a "-rc1" or "+build" suffix ends it).
fn version(s: &str) -> Option<Vec<u64>> {
    let s = s.trim().trim_start_matches(['v', 'V']);
    let core = s.split(['-', '+']).next()?;
    let parts: Option<Vec<u64>> = core.split('.').map(|p| p.parse().ok()).collect();
    parts.filter(|p| !p.is_empty())
}

/// `tag` is a newer version than `current`.
fn newer(tag: &str, current: &str) -> bool {
    match (version(tag), version(current)) {
        (Some(mut a), Some(mut b)) => {
            let n = a.len().max(b.len());
            a.resize(n, 0);
            b.resize(n, 0);
            a > b
        }
        _ => false,
    }
}

fn notified_file() -> PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".local/state"));
    base.join("prism/release-notified")
}

/// One check. Some(()) when GitHub answered.
fn check() -> Option<()> {
    let (tag, page) = latest()?;
    let current = env!("CARGO_PKG_VERSION");
    if !newer(&tag, current) {
        return Some(());
    }
    let file = notified_file();
    if std::fs::read_to_string(&file).is_ok_and(|t| t.trim() == tag) {
        return Some(());
    }
    // Kept before asking: the notification waits for its answer, and each tag is told once.
    if let Some(dir) = file.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(&file, format!("{tag}\n"));
    eprintln!("[prismd] Prism {tag} is available (running {current})");
    std::thread::spawn(move || {
        let Ok(conn) = zbus::blocking::Connection::session() else { return };
        let shown = tag.trim_start_matches(['v', 'V']);
        let body = format!("You have {current}. Open the release page to see what changed and update.");
        let answer = crate::obex::ask_as(&conn, "Prism", &format!("Prism {shown} is available"), &body, "system-software-update", &["default", "Open", "open", "Release Page"], None);
        if matches!(answer.as_deref(), Some("default") | Some("open")) {
            let _ = prism_common::apps::app_command("xdg-open", &[page]).spawn();
        }
    });
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert!(newer("v0.2.6", "0.2.5"));
        assert!(newer("v0.3.0", "0.2.15"));
        assert!(newer("v1.0", "0.9.9"));
        assert!(newer("0.2.5.1", "0.2.5"));
        assert!(!newer("v0.2.5", "0.2.5"));
        assert!(!newer("v0.2.4", "0.2.5"));
        assert!(!newer("v0.2.10", "0.2.10"));
        assert!(!newer("nightly", "0.2.5"));
        assert!(newer("v0.2.6-rc1", "0.2.5"));
    }

    #[test]
    fn release_page() {
        let j = br#"{"tag_name":"v0.2.6","html_url":"https://github.com/Hellcat5011/prism/releases/tag/v0.2.6"}"#;
        assert_eq!(parse_release(j), Some(("v0.2.6".into(), "https://github.com/Hellcat5011/prism/releases/tag/v0.2.6".into())));
        // A page elsewhere is never opened.
        let j = br#"{"tag_name":"v0.2.6","html_url":"https://example.com/x"}"#;
        assert_eq!(parse_release(j).unwrap().1, "https://github.com/Hellcat5011/prism/releases/tag/v0.2.6");
        assert_eq!(parse_release(b"{}"), None);
    }

    /// Asks GitHub for real: `cargo test --release -p prismd release_live -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn release_live() {
        let r = latest();
        println!("latest: {r:?}, running {}", env!("CARGO_PKG_VERSION"));
        assert!(r.is_some());
    }
}
