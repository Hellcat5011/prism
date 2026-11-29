//! Lyrics for the playing track (Media Player widget, Karaoke and Ambient styles).
//!
//! Looked for in order: an `.lrc` file beside the track (same name, or the same name with the
//! audio extension kept: `song.flac.lrc`), lyrics stored in the file's tags (read with ffprobe),
//! the cache in `~/.cache/prism/lyrics/`, then, only with `lyrics_online`, lrclib.net (the title,
//! artist, album and length are sent; the address goes to curl as arguments, which hold nothing
//! private). Found lyrics are cached; a miss is remembered for a week. Synced (LRC) lyrics carry
//! a time per line; plain ones have none and the widget scrolls them with the track.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::waker::Waker;

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Lyrics {
    /// Lines with their start in seconds; for plain lyrics every time is 0.
    pub lines: Vec<(f64, String)>,
    pub synced: bool,
}

impl Lyrics {
    /// The line being sung at `pos` seconds (synced), or the line as far through the text as
    /// `pos` is through the track (plain). None before the first line starts.
    pub fn line_at(&self, pos: f64, length: f64) -> Option<usize> {
        if self.lines.is_empty() {
            return None;
        }
        if !self.synced {
            if length <= 0.0 {
                return Some(0);
            }
            return Some((((pos / length) * self.lines.len() as f64) as usize).min(self.lines.len() - 1));
        }
        // A hair early, so the line is up as the singer starts it.
        let t = pos + 0.15;
        self.lines.iter().rposition(|(s, _)| *s <= t)
    }

    /// Seconds until the next line starts (synced lyrics).
    pub fn next_change(&self, pos: f64) -> Option<f64> {
        if !self.synced {
            return None;
        }
        let t = pos + 0.15;
        self.lines.iter().find(|(s, _)| *s > t).map(|(s, _)| s - t)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Status {
    Looking,
    Found(Arc<Lyrics>),
    Missing,
}

/// What identifies a track to look for.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Track {
    pub title: String,
    pub artist: String,
    pub album: String,
    pub length: f64,
    pub url: String,
}

impl Track {
    fn key(&self, online: bool) -> String {
        format!("{}\u{1}{}\u{1}{}\u{1}{:.0}\u{1}{}\u{1}{online}", self.artist, self.title, self.album, self.length, self.url)
    }
}

struct State {
    key: String,
    status: Status,
    generation: u64,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);

/// Lyrics of `track`, starting the search when the track is new (the waker redraws when it
/// ends). None while nothing is asked.
pub fn lyrics_for(track: &Track, online: bool, waker: &Waker) -> Status {
    let key = track.key(online);
    let mut st = STATE.lock().unwrap();
    if let Some(s) = st.as_ref().filter(|s| s.key == key) {
        return s.status.clone();
    }
    let generation = st.as_ref().map_or(0, |s| s.generation) + 1;
    *st = Some(State { key: key.clone(), status: Status::Looking, generation });
    drop(st);
    let (track, waker) = (track.clone(), waker.clone());
    std::thread::Builder::new()
        .name("prism-lyrics".into())
        .spawn(move || {
            let found = find(&track, online);
            let mut st = STATE.lock().unwrap();
            if let Some(s) = st.as_mut().filter(|s| s.key == key) {
                s.status = match found {
                    Some(l) => Status::Found(Arc::new(l)),
                    None => Status::Missing,
                };
                s.generation += 1;
                drop(st);
                waker.wake();
            }
        })
        .ok();
    Status::Looking
}

/// The last result without asking for anything.
pub fn current() -> Option<Status> {
    STATE.lock().unwrap().as_ref().map(|s| s.status.clone())
}

/// Changes when a search finished.
pub fn generation() -> u64 {
    STATE.lock().unwrap().as_ref().map_or(0, |s| s.generation)
}

fn find(track: &Track, online: bool) -> Option<Lyrics> {
    if track.title.trim().is_empty() {
        return None;
    }
    let file = local_file(&track.url);
    if let Some(f) = &file {
        if let Some(l) = beside(f).or_else(|| embedded(f)) {
            return Some(l);
        }
    }
    let cache = cache_dir().map(|d| d.join(format!("{:016x}", fnv(&format!("{}\u{1}{}\u{1}{:.0}", track.artist.to_lowercase(), track.title.to_lowercase(), track.length)))));
    if let Some(c) = &cache {
        if let Ok(text) = std::fs::read_to_string(c.with_extension("lrc")) {
            return parse(&text);
        }
        let missed = std::fs::metadata(c.with_extension("none")).and_then(|m| m.modified()).ok();
        if missed.is_some_and(|t| t.elapsed().map(|e| e.as_secs() < 7 * 86_400).unwrap_or(false)) {
            return None;
        }
    }
    if !online {
        return None;
    }
    let text = lrclib(track);
    if let Some(c) = &cache {
        let _ = std::fs::create_dir_all(c.parent().unwrap_or(Path::new("/")));
        match &text {
            Some(t) => {
                let _ = std::fs::write(c.with_extension("lrc"), t);
            }
            None => {
                let _ = std::fs::write(c.with_extension("none"), "");
            }
        }
    }
    text.as_deref().and_then(parse)
}

fn cache_dir() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))?;
    Some(base.join("prism").join("lyrics"))
}

fn fnv(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x0100_0000_01b3))
}

/// file:///home/... (percent-encoded) to a path.
fn local_file(url: &str) -> Option<PathBuf> {
    let rest = url.strip_prefix("file://")?;
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(b) = u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).ok()?, 16) {
                out.push(b);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    let p = PathBuf::from(String::from_utf8(out).ok()?);
    p.is_file().then_some(p)
}

fn beside(file: &Path) -> Option<Lyrics> {
    let mut with_ext = file.as_os_str().to_owned();
    with_ext.push(".lrc");
    [file.with_extension("lrc"), PathBuf::from(with_ext)].iter().find_map(|p| std::fs::read_to_string(p).ok()).and_then(|t| parse(&t))
}

/// Lyrics in the file's tags (ID3 USLT/SYLT as "lyrics", Vorbis LYRICS / SYNCEDLYRICS, ...).
fn embedded(file: &Path) -> Option<Lyrics> {
    let out = std::process::Command::new("ffprobe")
        .args(["-v", "quiet", "-print_format", "json", "-show_entries", "format_tags:stream_tags", "--"])
        .arg(file)
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    let mut tags: Vec<&serde_json::Map<String, serde_json::Value>> = Vec::new();
    if let Some(t) = v.pointer("/format/tags").and_then(|t| t.as_object()) {
        tags.push(t);
    }
    if let Some(streams) = v.get("streams").and_then(|s| s.as_array()) {
        tags.extend(streams.iter().filter_map(|s| s.get("tags").and_then(|t| t.as_object())));
    }
    // Synced first, then any key that holds lyrics.
    let pick = |want: &dyn Fn(&str) -> bool| tags.iter().flat_map(|t| t.iter()).find(|(k, v)| want(&k.to_lowercase()) && v.as_str().is_some_and(|s| !s.trim().is_empty())).and_then(|(_, v)| v.as_str().map(str::to_string));
    let text = pick(&|k| k.contains("syncedlyrics") && !k.contains("unsynced")).or_else(|| pick(&|k| k.contains("lyrics")))?;
    parse(&text)
}

/// lrclib.net: the exact track (title, artist, album, length), else the best search hit.
fn lrclib(track: &Track) -> Option<String> {
    let get = |path: &str, params: &[(&str, String)]| -> Option<serde_json::Value> {
        let mut cmd = std::process::Command::new("curl");
        cmd.args(["-s", "-f", "--max-time", "10", "-G", "-A", "Prism shell lyrics (https://lrclib.net)"]);
        for (k, v) in params {
            cmd.arg("--data-urlencode").arg(format!("{k}={v}"));
        }
        cmd.arg(format!("https://lrclib.net{path}"));
        let out = cmd.stdin(std::process::Stdio::null()).output().ok()?;
        serde_json::from_slice(&out.stdout).ok()
    };
    let text_of = |v: &serde_json::Value| -> Option<String> {
        if v.get("instrumental").and_then(|i| i.as_bool()) == Some(true) {
            return Some("[00:00.00]\u{266a}".into());
        }
        v.get("syncedLyrics").and_then(|s| s.as_str()).filter(|s| !s.trim().is_empty()).or_else(|| v.get("plainLyrics").and_then(|s| s.as_str()).filter(|s| !s.trim().is_empty())).map(str::to_string)
    };
    if track.length > 0.0 {
        let mut params = vec![("track_name", track.title.clone()), ("artist_name", track.artist.clone()), ("duration", format!("{:.0}", track.length))];
        if !track.album.is_empty() {
            params.push(("album_name", track.album.clone()));
        }
        if let Some(t) = get("/api/get", &params).as_ref().and_then(text_of) {
            return Some(t);
        }
    }
    let hits = get("/api/search", &[("track_name", track.title.clone()), ("artist_name", track.artist.clone())])?;
    let hits = hits.as_array()?;
    // The closest length, synced lyrics preferred.
    let score = |h: &serde_json::Value| {
        let d = h.get("duration").and_then(|d| d.as_f64()).map_or(30.0, |d| (d - track.length).abs().min(30.0));
        let synced = h.get("syncedLyrics").and_then(|s| s.as_str()).is_some_and(|s| !s.is_empty());
        d + if synced { 0.0 } else { 5.0 }
    };
    let best = hits.iter().filter(|h| track.length <= 0.0 || score(h) < 20.0).min_by(|a, b| score(a).total_cmp(&score(b)))?;
    text_of(best)
}

/// LRC ("[01:02.34]words", several stamps a line, [offset:+/-ms]) or plain text.
pub fn parse(text: &str) -> Option<Lyrics> {
    let mut offset = 0.0;
    let mut timed: Vec<(f64, String)> = Vec::new();
    let mut plain: Vec<String> = Vec::new();
    for raw in text.lines() {
        let mut line = raw.trim();
        let mut stamps = Vec::new();
        while let Some(rest) = line.strip_prefix('[') {
            let Some(end) = rest.find(']') else { break };
            let tag = &rest[..end];
            if let Some(v) = tag.strip_prefix("offset:") {
                offset = v.trim().parse::<f64>().unwrap_or(0.0) / 1000.0;
            } else if let Some(t) = stamp(tag) {
                stamps.push(t);
            }
            line = rest[end + 1..].trim();
        }
        // Word timings of enhanced LRC (<00:01.20>) are dropped.
        let words: String = strip_word_stamps(line);
        if stamps.is_empty() {
            if !raw.trim_start().starts_with('[') {
                plain.push(words);
            }
        } else {
            timed.extend(stamps.into_iter().map(|t| (t, words.clone())));
        }
    }
    if !timed.is_empty() {
        timed.sort_by(|a, b| a.0.total_cmp(&b.0));
        for t in &mut timed {
            t.0 = (t.0 - offset).max(0.0);
        }
        return Some(Lyrics { lines: timed, synced: true });
    }
    while plain.last().is_some_and(|l| l.is_empty()) {
        plain.pop();
    }
    let first = plain.iter().position(|l| !l.is_empty())?;
    Some(Lyrics { lines: plain[first..].iter().map(|l| (0.0, l.clone())).collect(), synced: false })
}

/// "01:02.34" or "1:02" to seconds.
fn stamp(tag: &str) -> Option<f64> {
    let (m, s) = tag.split_once(':')?;
    let m: f64 = m.trim().parse().ok()?;
    let s: f64 = s.trim().replace(':', ".").parse().ok()?;
    (m >= 0.0 && (0.0..60.0).contains(&s)).then_some(m * 60.0 + s)
}

fn strip_word_stamps(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('<') {
        match rest[i..].find('>') {
            Some(j) if stamp(&rest[i + 1..i + j]).is_some() => {
                out.push_str(&rest[..i]);
                rest = &rest[i + j + 1..];
            }
            _ => {
                out.push_str(&rest[..=i]);
                rest = &rest[i + 1..];
            }
        }
    }
    out.push_str(rest);
    out.trim().to_string()
}

/// Made-up lyrics for Settings' previews.
pub fn sample() -> Lyrics {
    let words = ["Neon rivers under the glass", "we were counting all the stars", "every light a little ours", "hold the night and let it pass"];
    Lyrics { lines: words.iter().enumerate().map(|(i, w)| (i as f64 * 4.0, w.to_string())).collect(), synced: true }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lrc() {
        let l = parse("[ar:Someone]\n[offset:500]\n[00:01.00]One\n[00:05.50][01:00.00]Two <00:06.00>words\n\n[00:03.00]\n").unwrap();
        assert!(l.synced);
        let t: Vec<(f64, &str)> = l.lines.iter().map(|(t, s)| (*t, s.as_str())).collect();
        assert_eq!(t, vec![(0.5, "One"), (2.5, ""), (5.0, "Two words"), (59.5, "Two words")]);
        assert_eq!(l.line_at(0.0, 0.0), None);
        assert_eq!(l.line_at(0.4, 0.0), Some(0));
        assert_eq!(l.line_at(3.0, 0.0), Some(1));
        assert!((l.next_change(3.0).unwrap() - 1.85).abs() < 1e-9);
    }

    #[test]
    fn plain() {
        let l = parse("\nFirst\nSecond\n\nThird\n\n").unwrap();
        assert!(!l.synced);
        assert_eq!(l.lines.len(), 4);
        assert_eq!(l.line_at(50.0, 100.0), Some(2));
        assert!(parse("[ar:x]\n\n").is_none());
    }

    /// Asks lrclib.net for a well-known song:
    /// `cargo test --release -p prism-ui lrclib_live -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn lrclib_live() {
        let t = Track { title: "Bohemian Rhapsody".into(), artist: "Queen".into(), album: "A Night at the Opera".into(), length: 355.0, url: String::new() };
        let text = lrclib(&t).expect("no answer from lrclib.net");
        let l = parse(&text).expect("unreadable lyrics");
        println!("{} lines, synced {}; first: {:?}", l.lines.len(), l.synced, l.lines.first());
        assert!(l.lines.len() > 10);
    }

    #[test]
    fn file_urls() {
        assert_eq!(local_file("http://x/y.mp3"), None);
        // An existing file with an encoded space.
        let dir = std::env::temp_dir().join(format!("prism lyrics {}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("a b.flac");
        std::fs::write(&f, "").unwrap();
        let url = format!("file://{}", f.to_string_lossy().replace(' ', "%20"));
        assert_eq!(local_file(&url), Some(f.clone()));
        std::fs::write(dir.join("a b.lrc"), "[00:01.00]Hi").unwrap();
        assert_eq!(beside(&f).map(|l| l.lines.len()), Some(1));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
