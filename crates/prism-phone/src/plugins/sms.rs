//! Text messages (`kdeconnect.sms.*`) and the contacts that name them (`kdeconnect.contacts.*`),
//! as the Android app serves them. Nothing is asked for until a client sends `SmsOpen`; from
//! then on the phone also pushes every new or changed message. Kept in memory only (and
//! attachment previews under the runtime directory), dropped on `SmsClose` and disconnect.
//!
//! The phone answers `request_conversations` with one `messages` packet per conversation and
//! `request_conversation` with one packet, newest first. Packets carry no request id, so every
//! message is merged the same way: into the conversation list, and into the open thread.

use crate::core::Core;
use crate::packet::Packet;
use base64::Engine;
use prism_common::phone::{phone_runtime_dir, sms_address_key, SmsAttachment, SmsContact, SmsMessage, SmsState, SmsThread};
use serde_json::{json, Value};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// Messages asked for at a time.
const PAGE: i64 = 40;
/// The conversation list counts as complete after this long without a new one.
const SETTLE: Duration = Duration::from_millis(1500);
/// vCards asked for per packet.
const VCARD_BATCH: usize = 100;
/// Largest attachment sent (base64 in the packet; MMS carriers allow far less anyway).
const MAX_ATTACHMENT: u64 = 8 * 1024 * 1024;

#[derive(Default)]
pub struct SmsCore {
    /// The device being followed; `None` = not followed.
    pub dev: Option<String>,
    pub state: SmsState,
    last_packet: Option<Instant>,
    /// Older messages asked for: (thread, the oldest date we had, count before).
    older: Option<(i64, i64, usize)>,
    contacts_asked: bool,
    dirty: bool,
}

impl SmsCore {
    fn touch(&mut self) {
        self.dirty = true;
    }
}

fn dir() -> PathBuf {
    phone_runtime_dir().join("sms")
}

/// Previews and fetched files of messages: private, so never left behind.
pub fn clear_files() {
    let _ = std::fs::remove_dir_all(dir());
}

pub fn supported(core: &Core, id: &str) -> bool {
    core.devices.get(id).is_some_and(|d| d.view.supports("kdeconnect.sms.request_conversations"))
}

pub fn open(core: &mut Core, id: &str) -> Result<Option<String>, String> {
    if !supported(core, id) {
        return Err("the phone does not offer text messages (allow SMS for KDE Connect on the phone)".into());
    }
    let s = &mut core.plugins.sms;
    if s.dev.as_deref() != Some(id) {
        *s = SmsCore { dev: Some(id.to_string()), ..Default::default() };
        s.state.device = id.to_string();
    }
    s.state.loading = true;
    s.last_packet = Some(Instant::now());
    s.touch();
    let ask_contacts = !s.contacts_asked;
    s.contacts_asked = true;
    core.send(id, Packet::new("kdeconnect.sms.request_conversations", json!({})));
    if ask_contacts && core.devices.get(id).is_some_and(|d| d.view.supports("kdeconnect.contacts.request_all_uids_timestamps")) {
        core.send(id, Packet::new("kdeconnect.contacts.request_all_uids_timestamps", json!({})));
    }
    flush(core);
    Ok(None)
}

pub fn close(core: &mut Core) {
    core.plugins.sms = SmsCore::default();
    clear_files();
}

pub fn on_disconnected(core: &mut Core, id: &str) {
    if core.plugins.sms.dev.as_deref() == Some(id) {
        // Followed again (with a fresh list) when the client asks after the phone returns.
        close(core);
        core.publish_sms_closed();
    }
}

pub fn thread(core: &mut Core, id: &str, thread_id: i64) -> Result<Option<String>, String> {
    if core.plugins.sms.dev.as_deref() != Some(id) {
        open(core, id)?;
    }
    let s = &mut core.plugins.sms;
    let mut t = SmsThread { thread_id, loading: true, more: true, ..Default::default() };
    // Show the latest message straight away.
    if let Some(m) = s.state.conversations.iter().find(|m| m.thread_id == thread_id) {
        t.messages.push(m.clone());
    }
    s.state.thread = Some(t);
    s.older = None;
    s.last_packet = Some(Instant::now());
    s.touch();
    core.send(id, Packet::new("kdeconnect.sms.request_conversation", json!({ "threadID": thread_id, "numberToRequest": PAGE })));
    flush(core);
    Ok(None)
}

pub fn older(core: &mut Core, id: &str) -> Result<Option<String>, String> {
    let s = &mut core.plugins.sms;
    let Some(t) = s.state.thread.as_mut().filter(|t| t.more && !t.loading) else { return Ok(None) };
    let Some(oldest) = t.messages.iter().filter(|m| m.uid >= 0).map(|m| m.date_ms).min() else { return Ok(None) };
    t.loading = true;
    let (tid, n) = (t.thread_id, t.messages.len());
    s.last_packet = Some(Instant::now());
    s.older = Some((tid, oldest, n));
    s.touch();
    core.send(id, Packet::new("kdeconnect.sms.request_conversation", json!({ "threadID": tid, "rangeStartTimestamp": oldest, "numberToRequest": PAGE })));
    flush(core);
    Ok(None)
}

pub fn send(core: &mut Core, id: &str, addresses: Vec<String>, text: String, sub_id: i64, files: Vec<String>) -> Result<Option<String>, String> {
    let addresses: Vec<String> = addresses.into_iter().map(|a| a.trim().to_string()).filter(|a| !a.is_empty()).collect();
    if addresses.is_empty() {
        return Err("no recipient".into());
    }
    if text.trim().is_empty() && files.is_empty() {
        return Err("nothing to send".into());
    }
    let mut attachments = Vec::new();
    for f in &files {
        let p = std::path::Path::new(f);
        let len = std::fs::metadata(p).map_err(|e| format!("{f}: {e}"))?.len();
        if len > MAX_ATTACHMENT {
            return Err(format!("{} is too large to send as a message", p.file_name().unwrap_or_default().to_string_lossy()));
        }
        let bytes = std::fs::read(p).map_err(|e| format!("{f}: {e}"))?;
        attachments.push(json!({
            "fileName": p.file_name().unwrap_or_default().to_string_lossy(),
            "base64EncodedFile": base64::engine::general_purpose::STANDARD.encode(bytes),
            "mimeType": mime_of(p),
        }));
    }
    let mut body = json!({
        "version": 2,
        "sendSms": true,
        "phoneNumber": addresses[0],
        "addresses": addresses.iter().map(|a| json!({ "address": a })).collect::<Vec<_>>(),
        "messageBody": text,
    });
    if !attachments.is_empty() {
        body["attachments"] = Value::Array(attachments);
    }
    if sub_id >= 0 {
        // The app reads "subID"; its documentation says "sub_id".
        body["subID"] = json!(sub_id);
        body["sub_id"] = json!(sub_id);
    }
    core.send(id, Packet::new("kdeconnect.sms.request", body));
    // Shown as sending until the phone reports the message.
    let s = &mut core.plugins.sms;
    if let Some(t) = s.state.thread.as_mut() {
        let key = |v: &[String]| {
            let mut k: Vec<String> = v.iter().map(|a| sms_address_key(a)).collect();
            k.sort();
            k
        };
        if t.messages.iter().any(|m| m.uid >= 0 && key(&m.addresses) == key(&addresses)) {
            t.messages.push(SmsMessage { uid: -1, thread_id: t.thread_id, addresses, body: text, date_ms: crate::identity::unix_ms(), kind: 4, read: true, sub_id, attachments: Vec::new() });
            s.touch();
        }
    }
    flush(core);
    Ok(None)
}

pub fn fetch_attachment(core: &mut Core, id: &str, part_id: i64, unique_id: &str) -> Result<Option<String>, String> {
    core.send(id, Packet::new("kdeconnect.sms.request_attachment", json!({ "part_id": part_id, "unique_identifier": unique_id })));
    Ok(None)
}

pub fn handle(core: &mut Core, id: &str, p: &Packet) {
    if core.plugins.sms.dev.as_deref() != Some(id) {
        return;
    }
    match p.kind.as_str() {
        "kdeconnect.sms.messages" => {
            let msgs: Vec<SmsMessage> = p.body.get("messages").and_then(Value::as_array).map(|a| a.iter().filter_map(parse_message).collect()).unwrap_or_default();
            merge(&mut core.plugins.sms, msgs);
        }
        "kdeconnect.sms.attachment_file" => attachment_file(core, id, p),
        "kdeconnect.contacts.response_uids_timestamps" => {
            let uids: Vec<String> = p.body.get("uids").and_then(Value::as_array).map(|a| a.iter().filter_map(|v| v.as_str().map(String::from)).collect()).unwrap_or_default();
            for chunk in uids.chunks(VCARD_BATCH) {
                core.send(id, Packet::new("kdeconnect.contacts.request_vcards_by_uid", json!({ "uids": chunk })));
            }
        }
        "kdeconnect.contacts.response_vcards" => {
            let s = &mut core.plugins.sms;
            for uid in p.body.get("uids").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str) {
                if let Some(c) = p.body.get(uid).and_then(Value::as_str).and_then(parse_vcard) {
                    if !s.state.contacts.contains(&c) {
                        s.state.contacts.push(c);
                    }
                }
            }
            s.state.contacts.sort_by_key(|c| c.name.to_lowercase());
            s.touch();
        }
        _ => {}
    }
    flush(core);
}

pub fn tick(core: &mut Core) {
    let s = &mut core.plugins.sms;
    if s.state.loading && s.last_packet.is_some_and(|t| t.elapsed() >= SETTLE) {
        s.state.loading = false;
        s.touch();
    }
    // A thread request the phone never answered (no permission, old app).
    if let Some(t) = s.state.thread.as_mut().filter(|t| t.loading) {
        if s.last_packet.is_some_and(|l| l.elapsed() >= Duration::from_secs(10)) {
            t.loading = false;
            t.more = false;
            s.older = None;
            s.touch();
        }
    }
    flush(core);
}

fn flush(core: &mut Core) {
    if std::mem::take(&mut core.plugins.sms.dirty) {
        core.publish_sms();
    }
}

fn same(a: &SmsMessage, b: &SmsMessage) -> bool {
    a.uid == b.uid && a.date_ms == b.date_ms
}

fn merge(s: &mut SmsCore, msgs: Vec<SmsMessage>) {
    s.last_packet = Some(Instant::now());
    if msgs.is_empty() {
        return;
    }
    s.touch();
    for m in &msgs {
        // Conversation list: the newest message of each thread.
        match s.state.conversations.iter_mut().find(|c| c.thread_id == m.thread_id) {
            Some(c) if c.date_ms > m.date_ms => {}
            Some(c) => *c = keep_files(m.clone(), c),
            None => s.state.conversations.push(m.clone()),
        }
    }
    s.state.conversations.sort_by_key(|m| std::cmp::Reverse(m.date_ms));
    let Some(t) = s.state.thread.as_mut() else { return };
    let mine: Vec<&SmsMessage> = msgs.iter().filter(|m| m.thread_id == t.thread_id).collect();
    if mine.is_empty() {
        return;
    }
    let before = t.messages.len();
    for m in &mine {
        // A message sent from here: the phone's copy replaces the "sending" one.
        if m.outgoing() {
            if let Some(i) = t.messages.iter().position(|x| x.uid < 0 && x.body == m.body) {
                t.messages.remove(i);
            }
        }
        match t.messages.iter_mut().find(|x| same(x, m)) {
            Some(x) => *x = keep_files((*m).clone(), x),
            None => t.messages.push((*m).clone()),
        }
    }
    t.messages.sort_by_key(|m| (m.uid < 0, m.date_ms));
    let added = t.messages.len().saturating_sub(before);
    match s.older {
        Some((tid, oldest, _)) if tid == t.thread_id && mine.iter().any(|m| m.date_ms <= oldest) => {
            // The answer to "older": nothing new means the start of the conversation.
            s.older = None;
            t.loading = false;
            if added == 0 || mine.len() < PAGE as usize {
                t.more = false;
            }
        }
        _ if t.loading && s.older.is_none() => {
            // The first page.
            t.loading = false;
            if mine.len() < PAGE as usize {
                t.more = false;
            }
        }
        _ => {}
    }
}

/// A new copy of a message keeps the files already fetched for it.
fn keep_files(mut m: SmsMessage, old: &SmsMessage) -> SmsMessage {
    for a in &mut m.attachments {
        if let Some(o) = old.attachments.iter().find(|o| o.part_id == a.part_id) {
            if a.file_path.is_none() {
                a.file_path = o.file_path.clone();
            }
        }
    }
    m
}

fn safe(s: &str) -> String {
    s.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '.' || *c == '-' || *c == '_').take(80).collect::<String>().trim_start_matches('.').to_string()
}

fn parse_message(v: &Value) -> Option<SmsMessage> {
    let i = |k: &str| v.get(k).and_then(Value::as_i64);
    let thread_id = i("thread_id")?;
    let uid = i("_id")?;
    let addresses = v.get("addresses").and_then(Value::as_array).map(|a| a.iter().filter_map(|x| x.get("address").and_then(Value::as_str).map(String::from)).collect()).unwrap_or_default();
    let attachments = v
        .get("attachments")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|x| {
                    let part_id = x.get("part_id").and_then(Value::as_i64)?;
                    let unique_id = x.get("unique_identifier").and_then(Value::as_str).unwrap_or_default().to_string();
                    let mime = x.get("mime_type").and_then(Value::as_str).unwrap_or_default().to_string();
                    let thumb_path = x.get("encoded_thumbnail").and_then(Value::as_str).and_then(|b| save_thumb(part_id, b));
                    Some(SmsAttachment { part_id, mime, unique_id, thumb_path, file_path: None })
                })
                .collect()
        })
        .unwrap_or_default();
    Some(SmsMessage {
        uid,
        thread_id,
        addresses,
        body: v.get("body").and_then(Value::as_str).unwrap_or_default().to_string(),
        date_ms: i("date").unwrap_or(0),
        kind: i("type").unwrap_or(1) as i32,
        read: i("read").unwrap_or(1) != 0,
        sub_id: i("sub_id").unwrap_or(-1),
        attachments,
    })
}

fn save_thumb(part_id: i64, b64: &str) -> Option<String> {
    let path = dir().join(format!("thumb-{part_id}"));
    if !path.exists() {
        let bytes = base64::engine::general_purpose::STANDARD.decode(b64.trim()).ok()?;
        std::fs::create_dir_all(dir()).ok()?;
        std::fs::write(&path, bytes).ok()?;
    }
    Some(path.to_string_lossy().into_owned())
}

fn attachment_file(core: &mut Core, id: &str, p: &Packet) {
    let (Some(port), Some(shared)) = (p.payload_port(), core.shared()) else { return };
    let name = safe(p.str("filename").unwrap_or("attachment"));
    let size = p.payload_size.unwrap_or(-1);
    if size > 64 * 1024 * 1024 {
        return;
    }
    let id = id.to_string();
    std::thread::spawn(move || {
        let _ = std::fs::create_dir_all(dir());
        let path = dir().join(if name.is_empty() { "attachment".into() } else { name.clone() });
        let tmp = path.with_extension("part");
        let Ok(mut f) = std::fs::File::create(&tmp) else { return };
        if crate::payload::download(&shared, &id, port, size, &mut f, |_| true).is_err() || std::fs::rename(&tmp, &path).is_err() {
            let _ = std::fs::remove_file(&tmp);
            return;
        }
        let path = path.to_string_lossy().into_owned();
        let mut core = shared.lock().unwrap();
        let s = &mut core.plugins.sms;
        // The phone names the file by the attachment's unique identifier.
        let mut set = |m: &mut SmsMessage| {
            for a in m.attachments.iter_mut().filter(|a| safe(&a.unique_id) == name) {
                a.file_path = Some(path.clone());
            }
        };
        s.state.conversations.iter_mut().for_each(&mut set);
        if let Some(t) = s.state.thread.as_mut() {
            t.messages.iter_mut().for_each(&mut set);
        }
        s.touch();
        flush(&mut core);
    });
}

fn mime_of(p: &std::path::Path) -> &'static str {
    match p.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).as_deref() {
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("png") => "image/png",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("mp4") => "video/mp4",
        Some("3gp") => "video/3gpp",
        Some("mp3") => "audio/mpeg",
        Some("ogg") => "audio/ogg",
        Some("vcf") => "text/x-vcard",
        Some("txt") => "text/plain",
        _ => "application/octet-stream",
    }
}

/// Name and numbers of one vCard (folded lines joined; FN, else N).
fn parse_vcard(text: &str) -> Option<SmsContact> {
    let mut lines: Vec<String> = Vec::new();
    for l in text.lines() {
        match (l.strip_prefix(' ').or_else(|| l.strip_prefix('\t')), lines.last_mut()) {
            (Some(cont), Some(last)) => last.push_str(cont),
            _ => lines.push(l.trim_end_matches('\r').to_string()),
        }
    }
    let (mut name, mut n_name, mut numbers) = (String::new(), String::new(), Vec::new());
    for l in &lines {
        let Some((key, value)) = l.split_once(':') else { continue };
        let prop = key.split(';').next().unwrap_or_default().to_ascii_uppercase();
        let prop = prop.rsplit('.').next().unwrap_or_default();
        let value = unescape(value);
        match prop {
            "FN" if !value.trim().is_empty() => name = value.trim().to_string(),
            "N" => n_name = value.split(';').take(3).filter(|p| !p.is_empty()).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join(" "),
            "TEL" => {
                let v = value.trim().trim_start_matches("tel:").to_string();
                if !v.is_empty() && !numbers.contains(&v) {
                    numbers.push(v);
                }
            }
            _ => {}
        }
    }
    if name.is_empty() {
        name = n_name;
    }
    (!name.is_empty() && !numbers.is_empty()).then_some(SmsContact { name, numbers })
}

fn unescape(v: &str) -> String {
    v.replace("\\,", ",").replace("\\;", ";").replace("\\n", " ").replace("\\\\", "\\")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn msg(uid: i64, thread: i64, date: i64, kind: i32, body: &str) -> SmsMessage {
        SmsMessage { uid, thread_id: thread, addresses: vec!["555".into()], body: body.into(), date_ms: date, kind, read: true, sub_id: -1, attachments: Vec::new() }
    }

    #[test]
    fn parses_the_apps_message_json() {
        let v: Value = serde_json::from_str(r#"{"addresses":[{"address":"+15550102000"}],"body":"hi","date":1700000000000,"type":1,"read":0,"thread_id":7,"_id":42,"sub_id":1,"event":1}"#).unwrap();
        let m = parse_message(&v).unwrap();
        assert_eq!((m.uid, m.thread_id, m.kind, m.read, m.sub_id), (42, 7, 1, false, 1));
        assert_eq!(m.addresses, ["+15550102000"]);
    }

    #[test]
    fn conversations_keep_the_newest_and_threads_merge_pages() {
        let mut s = SmsCore::default();
        merge(&mut s, vec![msg(1, 7, 100, 1, "a")]);
        merge(&mut s, vec![msg(5, 8, 300, 2, "b")]);
        merge(&mut s, vec![msg(2, 7, 200, 1, "c")]);
        assert_eq!(s.state.conversations.iter().map(|m| m.uid).collect::<Vec<_>>(), [5, 2]);

        s.state.thread = Some(SmsThread { thread_id: 7, loading: true, more: true, ..Default::default() });
        merge(&mut s, vec![msg(2, 7, 200, 1, "c"), msg(1, 7, 100, 1, "a")]);
        let t = s.state.thread.as_ref().unwrap();
        assert_eq!(t.messages.iter().map(|m| m.uid).collect::<Vec<_>>(), [1, 2]);
        assert!(!t.loading && !t.more, "a short first page is the whole conversation");

        // A sent message replaces its "sending" copy.
        s.state.thread.as_mut().unwrap().messages.push(msg(-1, 7, 250, 4, "yo"));
        merge(&mut s, vec![msg(3, 7, 260, 2, "yo")]);
        let t = s.state.thread.as_ref().unwrap();
        assert_eq!(t.messages.iter().map(|m| m.uid).collect::<Vec<_>>(), [1, 2, 3]);
    }

    #[test]
    fn older_page_without_news_ends_the_conversation() {
        let mut s = SmsCore::default();
        s.state.thread = Some(SmsThread { thread_id: 7, messages: vec![msg(2, 7, 200, 1, "c")], loading: true, more: true });
        s.older = Some((7, 200, 1));
        merge(&mut s, vec![msg(2, 7, 200, 1, "c")]);
        let t = s.state.thread.as_ref().unwrap();
        assert!(!t.loading && !t.more);
    }

    #[test]
    fn vcards_give_names_and_numbers() {
        let c = parse_vcard("BEGIN:VCARD\r\nVERSION:2.1\r\nN:Doe;Jane;;;\r\nFN:Jane Doe\r\nTEL;CELL:+1 555-010-2000\r\nTEL;HOME:555 0103\r\nX-KDECONNECT-ID-DEV-abc:12\r\nEND:VCARD").unwrap();
        assert_eq!(c.name, "Jane Doe");
        assert_eq!(c.numbers, ["+1 555-010-2000", "555 0103"]);
        let c = parse_vcard("BEGIN:VCARD\nN:Roe;Rick;;;\nitem1.TEL:12345\nEND:VCARD").unwrap();
        assert_eq!(c.name, "Rick Roe");
        assert!(parse_vcard("BEGIN:VCARD\nFN:Nobody\nEND:VCARD").is_none());
    }
}
