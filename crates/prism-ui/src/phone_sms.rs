//! Text messages in the Phone card: the conversation list (search), one conversation (bubbles,
//! pictures, older messages as you scroll up, a reply field with attachments) and a new message
//! to a contact or number. The messages come from prism-phoned's SMS plugin through
//! `phone_client::sms()`; the card asks for them with `SmsOpen` and lets them go on close.

use super::*;
use prism_common::phone::{sms_address_key, sms_name, SmsMessage, SmsState};

pub(super) const ICON_MSG: &str = "M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z";
const ICON_PEN: &str = "M12 20h9M16.5 3.5a2.12 2.12 0 0 1 3 3L7 19l-4 1 1-4z";
const ICON_CLIPPY: &str = "m21.44 11.05-9.19 9.19a6 6 0 0 1-8.49-8.49l8.57-8.57A4 4 0 1 1 18 8.84l-8.59 8.57a2 2 0 0 1-2.83-2.83l8.49-8.48";
const ICON_SEARCH: &str = "M11 19a8 8 0 1 0 0-16 8 8 0 0 0 0 16zM21 21l-4.35-4.35";

const ROW_H: f64 = 64.0;
const BUBBLE_FONT: &str = "Inter, Sans 14px";
const PIC: f64 = 150.0;
const COMPOSER_H: f64 = 44.0;

/// Local time parts of Unix milliseconds: (year, day of year, hour, minute, weekday, day, month).
fn local(ms: i64) -> (i32, i32, i32, i32, i32, i32, i32) {
    let t = (ms / 1000) as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe { libc::localtime_r(&t, &mut tm) };
    (tm.tm_year, tm.tm_yday, tm.tm_hour, tm.tm_min, tm.tm_wday, tm.tm_mday, tm.tm_mon)
}

const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/// "14:05" today, "Mon" this week, else "12 Dec" (with the year when not this year).
fn short_time(ms: i64) -> String {
    let (y, yd, h, m, wd, d, mo) = local(ms);
    let (ny, nyd, ..) = local(now_ms());
    if (y, yd) == (ny, nyd) {
        format!("{h:02}:{m:02}")
    } else if y == ny && nyd - yd < 7 && nyd >= yd {
        DAYS[wd as usize % 7].to_string()
    } else if y == ny {
        format!("{d} {}", MONTHS[mo as usize % 12])
    } else {
        format!("{d} {} {}", MONTHS[mo as usize % 12], 1900 + y)
    }
}

fn day_label(ms: i64) -> String {
    let (y, yd, _, _, wd, d, mo) = local(ms);
    let (ny, nyd, ..) = local(now_ms());
    if (y, yd) == (ny, nyd) {
        "Today".into()
    } else if (y == ny && nyd - yd == 1) || (y + 1 == ny && nyd == 0 && yd >= 364) {
        "Yesterday".into()
    } else if y == ny {
        format!("{} {d} {}", DAYS[wd as usize % 7], MONTHS[mo as usize % 12])
    } else {
        format!("{d} {} {}", MONTHS[mo as usize % 12], 1900 + y)
    }
}

fn same_day(a: i64, b: i64) -> bool {
    let (x, y) = (local(a), local(b));
    (x.0, x.1) == (y.0, y.1)
}

/// Names of the other people in a conversation.
pub(super) fn title_of(sms: &SmsState, addresses: &[String]) -> String {
    if addresses.is_empty() {
        return "Unknown".into();
    }
    addresses.iter().map(|a| sms_name(&sms.contacts, a)).collect::<Vec<_>>().join(", ")
}

fn initial(name: &str) -> String {
    name.chars().find(|c| c.is_alphanumeric()).map(|c| c.to_uppercase().collect()).unwrap_or_else(|| "#".into())
}

/// Same people, in any order and number format.
fn same_people(a: &[String], b: &[String]) -> bool {
    let key = |v: &[String]| {
        let mut k: Vec<String> = v.iter().map(|x| sms_address_key(x)).collect();
        k.sort();
        k.dedup();
        k
    };
    key(a) == key(b)
}

fn draw_cover_soon(cr: *mut Cairo, path: &str, x: f64, y: f64, w: f64, h: f64, r: f64) -> bool {
    let Some(img) = cb::cached_image_cover_soon(path, w.round() as i32, h.round() as i32) else { return false };
    let (iw, ih) = cb::image_size(img);
    unsafe {
        cb::cairo_save(cr);
        cb::rounded_rect_path(cr, x, y, w, h, r);
        cb::cairo_clip(cr);
        cb::paint_cached(cr, img, x + (w - iw) / 2.0, y + (h - ih) / 2.0);
        cb::cairo_restore(cr);
    }
    true
}

fn avatar(cr: *mut Cairo, cx: f64, cy: f64, r: f64, name: &str, style: &Style) {
    cb::fill_circle(cr, cx, cy, r, alpha(style.accent, 0.30));
    let font = format!("Inter, Sans Bold {}px", (r * 0.85).round());
    let t = initial(name);
    let (tw, th) = cb::measure_pango_text(cr, &t, &font, 1000, Some(1));
    cb::draw_pango_text(cr, cx - tw as f64 / 2.0, cy - th as f64 / 2.0, &t, &font, style.fg, None);
}

/// A message's bubble layout: (bubble height, text height, show time below).
struct Laid {
    day: Option<String>,
    sender: Option<String>,
    text_h: f64,
    text_w: f64,
    pics: usize,
    time: bool,
    h: f64,
}

impl PhoneView {
    pub(super) fn sms_open(&mut self) {
        self.page = Page::Sms;
        self.scroll.reset(0.0);
        self.sms_search = Query::default();
        if !self.sms_opened {
            self.sms_opened = true;
            let dev = self.device().map(|d| d.id.clone());
            self.cmd(PhoneCommand::SmsOpen { device: dev });
        }
    }

    pub(super) fn sms_thread(&mut self, thread_id: i64) {
        self.page = Page::SmsThread;
        self.sms_new = None;
        self.sms_thread_id = Some(thread_id);
        self.sms_files.clear();
        self.sms_older_asked = 0;
        self.scroll.reset(0.0);
        let dev = self.device().map(|d| d.id.clone());
        self.cmd(PhoneCommand::SmsThread { device: dev, thread_id });
    }

    /// A new message to these addresses (an existing conversation with them opens instead).
    pub(super) fn sms_compose(&mut self, addresses: Vec<String>) {
        if let Some(c) = self.sms.as_ref().and_then(|s| s.conversations.iter().find(|m| same_people(&m.addresses, &addresses))) {
            let tid = c.thread_id;
            return self.sms_thread(tid);
        }
        self.page = Page::SmsThread;
        self.sms_thread_id = None;
        self.sms_new = Some(addresses);
        self.sms_files.clear();
        self.scroll.reset(0.0);
    }

    pub(super) fn sms_send(&mut self) {
        let text = self.sms_text.text.trim().to_string();
        if text.is_empty() && self.sms_files.is_empty() {
            return;
        }
        let (addresses, sub_id) = if let Some(a) = &self.sms_new {
            (a.clone(), -1)
        } else {
            let Some(t) = self.sms.as_ref().and_then(|s| s.thread.as_ref()) else { return };
            // Reply from the SIM the conversation last used.
            let last = t.messages.iter().rev().find(|m| m.uid >= 0);
            let addresses = last.map(|m| m.addresses.clone()).unwrap_or_default();
            (addresses, last.map(|m| m.sub_id).unwrap_or(-1))
        };
        if addresses.is_empty() {
            return;
        }
        let dev = self.device().map(|d| d.id.clone());
        let attachments = std::mem::take(&mut self.sms_files);
        self.cmd(PhoneCommand::SmsSend { device: dev, addresses, text, sub_id, attachments });
        self.sms_text = Query::default();
        self.scroll.to(0.0);
    }

    pub(super) fn sms_attach(&mut self) {
        let (waker, tx) = (self.waker.clone(), self.sms_picked.0.clone());
        std::thread::spawn(move || match crate::portal::pick_files("Attach to message") {
            Ok(files) => {
                let _ = tx.send(files.iter().map(|p| p.to_string_lossy().into_owned()).collect());
                waker.wake();
            }
            Err(e) => eprintln!("[prism-ui] file picker: {e}"),
        });
    }

    pub(super) fn sms_open_file(&mut self, part_id: i64, unique_id: String, path: Option<String>) {
        match path {
            Some(p) => {
                if let Ok(mut c) = prism_common::apps::app_command("xdg-open", &[p]).spawn() {
                    std::thread::spawn(move || c.wait());
                }
            }
            None => {
                // Opened when it arrives.
                self.sms_want_file = Some(part_id);
                let dev = self.device().map(|d| d.id.clone());
                self.cmd(PhoneCommand::SmsAttachment { device: dev, part_id, unique_id });
            }
        }
    }

    /// Called when new SMS state arrives.
    pub(super) fn sms_changed(&mut self) {
        let Some(sms) = self.sms.clone() else { return };
        // A file asked to be opened has arrived.
        if let Some(pid) = self.sms_want_file {
            let path = sms.thread.iter().flat_map(|t| t.messages.iter()).flat_map(|m| m.attachments.iter()).find(|a| a.part_id == pid).and_then(|a| a.file_path.clone());
            if let Some(p) = path {
                self.sms_want_file = None;
                self.sms_open_file(pid, String::new(), Some(p));
            }
        }
        // A new message's conversation now exists: show it.
        if self.page == Page::SmsThread && self.sms_thread_id.is_none() {
            if let Some(a) = &self.sms_new {
                if let Some(tid) = sms.conversations.iter().find(|m| same_people(&m.addresses, a)).map(|m| m.thread_id) {
                    self.sms_thread(tid);
                }
            }
        }
    }

    fn sms_header(&mut self, cr: *mut Cairo, c: Rect, style: &Style, title: &str, sub: Option<&str>) {
        let x = c.x + PAD;
        self.icon_button(cr, x, c.y + PAD, 36.0, ICON_BACK, Act::Back, style, true);
        let tw = (c.w - 2.0 * PAD - 100.0) as i32;
        match sub {
            Some(s) => {
                cb::draw_pango_text(cr, x + 48.0, c.y + PAD - 1.0, title, "Inter, Sans Bold 16px", style.fg, Some(tw));
                cb::draw_pango_text(cr, x + 48.0, c.y + PAD + 19.0, s, "Inter, Sans 12px", alpha(style.fg, 0.62), Some(tw));
            }
            None => {
                cb::draw_pango_text(cr, x + 48.0, c.y + PAD + 6.0, title, "Inter, Sans Bold 18px", style.fg, Some(tw));
            }
        }
    }

    fn field(&self, cr: *mut Cairo, r: Rect, q: &Query, placeholder: &str, icon: Option<&str>, style: &Style) {
        cb::fill_rounded_rect(cr, r.x, r.y, r.w, r.h, r.h / 2.0, alpha(style.fg, 0.08));
        let mut tx = r.x + 16.0;
        if let Some(i) = icon {
            svg::draw_path(cr, i, r.x + 13.0, r.y + (r.h - 16.0) / 2.0, 16.0, alpha(style.fg, 0.55), Some(2.0));
            tx = r.x + 38.0;
        }
        draw_query(cr, q, placeholder, tx, r.y, r.x + r.w - tx - 14.0, r.h, "Inter, Sans 14px", style.fg, alpha(style.fg, 0.5));
    }

    /// The conversation list.
    pub(super) fn draw_sms_list(&mut self, cr: *mut Cairo, c: Rect, style: &Style, d: &PhoneDevice) {
        let (x, w) = (c.x + PAD, c.w - 2.0 * PAD);
        let muted = alpha(style.fg, 0.62);
        self.sms_header(cr, c, style, "Messages", None);
        self.icon_button(cr, c.x + c.w - PAD - 36.0, c.y + PAD, 36.0, ICON_PEN, Act::SmsNew, style, d.reachable);
        let sr = Rect { x, y: c.y + PAD + 50.0, w, h: 38.0 };
        let q = self.sms_search.clone();
        self.field(cr, sr, &q, "Search", Some(ICON_SEARCH), style);
        let top = sr.y + sr.h + 12.0;
        let bottom = c.y + c.h - PAD;
        let Some(sms) = self.sms.clone() else {
            let msg = if d.reachable { "Asking the phone…" } else { "The phone is not connected." };
            cb::draw_pango_text(cr, x, top + 10.0, msg, "Inter, Sans 14px", muted, Some(w as i32));
            return;
        };
        let needle = self.sms_search.text.trim().to_lowercase();
        let rows: Vec<(String, SmsMessage)> = sms
            .conversations
            .iter()
            .map(|m| (title_of(&sms, &m.addresses), m.clone()))
            .filter(|(name, m)| needle.is_empty() || name.to_lowercase().contains(&needle) || m.body.to_lowercase().contains(&needle) || m.addresses.iter().any(|a| a.contains(&needle)))
            .collect();
        if rows.is_empty() {
            let msg = if sms.loading {
                "Loading conversations…"
            } else if !needle.is_empty() {
                "No conversation matches."
            } else {
                "No messages. If this stays empty, allow SMS for KDE Connect on the phone."
            };
            cb::draw_pango_text_wrapped(cr, x, top + 10.0, msg, "Inter, Sans 14px", muted, w as i32, Some(3));
            return;
        }
        unsafe {
            cb::cairo_save(cr);
            cb::cairo_rectangle(cr, c.x, top, c.w, bottom - top);
            cb::cairo_clip(cr);
        }
        let scroll = self.scroll.pos();
        let mut y = top - scroll;
        for (name, m) in &rows {
            if y + ROW_H >= top && y <= bottom {
                let act = Act::SmsThread(m.thread_id);
                let r = Rect { x: x - 8.0, y, w: w + 16.0, h: ROW_H - 4.0 };
                if self.hovered(&act) {
                    cb::fill_rounded_rect(cr, r.x, r.y, r.w, r.h, 14.0, alpha(style.fg, 0.08));
                }
                avatar(cr, x + 22.0, y + 30.0, 21.0, name, style);
                let unread = !m.read && m.kind == 1;
                let tx = x + 56.0;
                let time = short_time(m.date_ms);
                let (tw, _) = cb::measure_pango_text(cr, &time, "Inter, Sans 11px", 1000, Some(1));
                cb::draw_pango_text(cr, x + w - tw as f64, y + 12.0, &time, "Inter, Sans 11px", if unread { style.accent } else { muted }, None);
                let nw = (w - 56.0 - tw as f64 - 10.0) as i32;
                cb::draw_pango_text(cr, tx, y + 9.0, name, if unread { "Inter, Sans Bold 14px" } else { "Inter, Sans Semi-Bold 14px" }, style.fg, Some(nw));
                let mut snippet = if m.body.is_empty() && !m.attachments.is_empty() { "Picture".to_string() } else { m.body.replace('\n', " ") };
                if m.outgoing() {
                    snippet = format!("You: {snippet}");
                }
                let sw = (w - 56.0 - if unread { 22.0 } else { 0.0 }) as i32;
                cb::draw_pango_text(cr, tx, y + 31.0, &snippet, "Inter, Sans 13px", if unread { alpha(style.fg, 0.9) } else { muted }, Some(sw));
                if unread {
                    cb::fill_circle(cr, x + w - 5.0, y + 39.0, 4.5, style.accent);
                }
                if y >= top - ROW_H / 2.0 {
                    self.hit(Rect { x: r.x, y: r.y.max(top), w: r.w, h: (r.y + r.h).min(bottom) - r.y.max(top) }, act);
                }
            }
            y += ROW_H;
        }
        if sms.loading {
            cb::draw_pango_text(cr, x, y + 6.0, "Loading…", "Inter, Sans 12px", muted, None);
            y += 28.0;
        }
        self.scroll.set_max(y + scroll - top - (bottom - top), style);
        unsafe { cb::cairo_restore(cr) };
    }

    /// Recipient search for a new message.
    pub(super) fn draw_sms_new(&mut self, cr: *mut Cairo, c: Rect, style: &Style) {
        let (x, w) = (c.x + PAD, c.w - 2.0 * PAD);
        let muted = alpha(style.fg, 0.62);
        self.sms_header(cr, c, style, "New Message", None);
        let fr = Rect { x, y: c.y + PAD + 50.0, w, h: 38.0 };
        let q = self.sms_to.clone();
        self.field(cr, fr, &q, "Name or number", None, style);
        let top = fr.y + fr.h + 12.0;
        let bottom = c.y + c.h - PAD;
        let rows = self.sms_new_rows();
        if rows.is_empty() {
            let msg = if self.sms.as_ref().is_some_and(|s| s.contacts.is_empty()) {
                "Type a number. Contacts show here once the phone shares them (allow Contacts for KDE Connect)."
            } else {
                "No contact matches. Type a number."
            };
            cb::draw_pango_text_wrapped(cr, x, top + 10.0, msg, "Inter, Sans 14px", muted, w as i32, Some(3));
            return;
        }
        unsafe {
            cb::cairo_save(cr);
            cb::cairo_rectangle(cr, c.x, top, c.w, bottom - top);
            cb::cairo_clip(cr);
        }
        let scroll = self.scroll.pos();
        let mut y = top - scroll;
        for (i, (name, number)) in rows.iter().enumerate() {
            if y + 56.0 >= top && y <= bottom {
                let act = Act::SmsPick(number.clone());
                let r = Rect { x: x - 8.0, y, w: w + 16.0, h: 52.0 };
                if self.hovered(&act) || (i == 0 && self.hover.is_none()) {
                    cb::fill_rounded_rect(cr, r.x, r.y, r.w, r.h, 14.0, alpha(style.fg, 0.08));
                }
                avatar(cr, x + 18.0, y + 26.0, 17.0, name, style);
                cb::draw_pango_text(cr, x + 48.0, y + 7.0, name, "Inter, Sans Semi-Bold 14px", style.fg, Some((w - 48.0) as i32));
                cb::draw_pango_text(cr, x + 48.0, y + 27.0, number, "Inter, Sans 12px", muted, Some((w - 48.0) as i32));
                self.hit(Rect { x: r.x, y: r.y.max(top), w: r.w, h: (r.y + r.h).min(bottom) - r.y.max(top) }, act);
            }
            y += 56.0;
        }
        self.scroll.set_max(y + scroll - top - (bottom - top), style);
        unsafe { cb::cairo_restore(cr) };
    }

    /// (name, number) rows for the recipient field: a typed number first, then contacts.
    pub(super) fn sms_new_rows(&self) -> Vec<(String, String)> {
        let q = self.sms_to.text.trim().to_lowercase();
        let mut rows = Vec::new();
        let digits = q.chars().filter(|c| c.is_ascii_digit()).count();
        if digits >= 3 && q.chars().all(|c| c.is_ascii_digit() || " +-()".contains(c)) {
            rows.push((format!("Send to {}", self.sms_to.text.trim()), self.sms_to.text.trim().to_string()));
        }
        if let Some(sms) = &self.sms {
            let qd: String = q.chars().filter(|c| c.is_ascii_digit()).collect();
            for ct in &sms.contacts {
                let name_hit = q.is_empty() || ct.name.to_lowercase().contains(&q);
                for n in &ct.numbers {
                    let num_hit = !qd.is_empty() && n.chars().filter(|c| c.is_ascii_digit()).collect::<String>().contains(&qd);
                    if name_hit || num_hit {
                        rows.push((ct.name.clone(), n.clone()));
                    }
                }
                if rows.len() >= 200 {
                    break;
                }
            }
        }
        rows
    }

    fn lay(&self, cr: *mut Cairo, sms: &SmsState, msgs: &[SmsMessage], i: usize, max_w: f64) -> Laid {
        let m = &msgs[i];
        let prev = i.checked_sub(1).map(|p| &msgs[p]);
        let next = msgs.get(i + 1);
        let day = (prev.is_none_or(|p| !same_day(p.date_ms, m.date_ms))).then(|| day_label(m.date_ms));
        let group = m.addresses.len() > 1;
        let sender = (group && !m.outgoing() && (day.is_some() || prev.is_none_or(|p| p.outgoing() || p.addresses.first() != m.addresses.first())))
            .then(|| m.addresses.first().map(|a| sms_name(&sms.contacts, a)).unwrap_or_default());
        let (text_w, text_h) = if m.body.is_empty() {
            (0.0, 0.0)
        } else {
            let (tw, th) = cb::measure_pango_text(cr, &m.body, BUBBLE_FONT, (max_w - 24.0) as i32, None);
            (tw as f64, th as f64)
        };
        let pics = m.attachments.len();
        let time = next.is_none_or(|n| n.outgoing() != m.outgoing() || n.date_ms - m.date_ms > 10 * 60 * 1000 || !same_day(n.date_ms, m.date_ms)) || m.uid < 0 || m.kind == 5;
        let mut h = 0.0;
        if day.is_some() {
            h += 34.0;
        }
        if sender.is_some() {
            h += 18.0;
        }
        h += pics as f64 * (PIC + 4.0);
        if text_h > 0.0 {
            h += text_h + 16.0;
        }
        if time {
            h += 18.0;
        }
        h += 4.0;
        Laid { day, sender, text_h, text_w, pics, time, h }
    }

    /// One conversation (or a new message: `sms_new`).
    pub(super) fn draw_sms_thread(&mut self, cr: *mut Cairo, c: Rect, style: &Style, d: &PhoneDevice) {
        let (x, w) = (c.x + PAD, c.w - 2.0 * PAD);
        let muted = alpha(style.fg, 0.62);
        let sms = self.sms.clone().unwrap_or_default();
        let thread = sms.thread.clone().filter(|t| Some(t.thread_id) == self.sms_thread_id);
        let msgs: Vec<SmsMessage> = thread.as_ref().map(|t| t.messages.clone()).unwrap_or_default();
        let people: Vec<String> = match &self.sms_new {
            Some(a) => a.clone(),
            None => msgs.iter().rev().find(|m| m.uid >= 0).or(msgs.last()).map(|m| m.addresses.clone()).unwrap_or_default(),
        };
        let title = title_of(&sms, &people);
        let numbers = people.join(", ");
        self.sms_header(cr, c, style, &title, (numbers != title).then_some(numbers.as_str()));

        // Composer.
        let mut bottom = c.y + c.h - PAD - COMPOSER_H;
        let cy = bottom + 2.0;
        self.icon_button(cr, x, cy + 2.0, 38.0, ICON_CLIPPY, Act::SmsAttach, style, d.reachable);
        let fr = Rect { x: x + 46.0, y: cy, w: w - 46.0 - 48.0, h: 42.0 };
        let q = self.sms_text.clone();
        self.field(cr, fr, &q, if d.reachable { "Text message" } else { "The phone is not connected" }, None, style);
        let can_send = d.reachable && (!self.sms_text.text.trim().is_empty() || !self.sms_files.is_empty());
        let sx = x + w - 40.0;
        let hov = can_send && self.hovered(&Act::SmsSend);
        cb::fill_circle(cr, sx + 20.0, cy + 21.0, 20.0, alpha(style.accent, if can_send { if hov { 1.0 } else { 0.85 } } else { 0.25 }));
        svg::draw_path(cr, ICON_SEND, sx + 10.0, cy + 11.0, 20.0, (0.08, 0.08, 0.1, if can_send { 1.0 } else { 0.5 }), Some(2.0));
        if can_send {
            self.hit(Rect { x: sx, y: cy, w: 40.0, h: 42.0 }, Act::SmsSend);
        }
        // Attachments waiting to go.
        if !self.sms_files.is_empty() {
            bottom -= 38.0;
            let mut bx = x;
            for (i, f) in self.sms_files.clone().iter().enumerate() {
                let name = std::path::Path::new(f).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let label = format!("{name}  ✕");
                let (tw, _) = cb::measure_pango_text(cr, &label, "Inter, Sans 12px", 1000, Some(1));
                let cw = (tw as f64 + 20.0).min(x + w - bx);
                if cw < 40.0 {
                    break;
                }
                let act = Act::SmsUnattach(i);
                cb::fill_rounded_rect(cr, bx, bottom + 4.0, cw, 28.0, 14.0, alpha(style.fg, if self.hovered(&act) { 0.16 } else { 0.08 }));
                cb::draw_pango_text(cr, bx + 10.0, bottom + 10.0, &label, "Inter, Sans 12px", style.fg, Some((cw - 20.0) as i32));
                self.hit(Rect { x: bx, y: bottom + 4.0, w: cw, h: 28.0 }, act);
                bx += cw + 6.0;
            }
        }
        bottom -= 8.0;
        let top = c.y + PAD + 50.0;

        if msgs.is_empty() {
            let msg = if self.sms_new.is_some() {
                "New conversation"
            } else if thread.as_ref().is_none_or(|t| t.loading) {
                "Loading…"
            } else {
                "No messages."
            };
            let (tw, _) = cb::measure_pango_text(cr, msg, "Inter, Sans 13px", 1000, Some(1));
            cb::draw_pango_text(cr, c.x + (c.w - tw as f64) / 2.0, bottom - 30.0, msg, "Inter, Sans 13px", muted, None);
            return;
        }
        let max_w = (w * 0.76).round();
        let laid: Vec<Laid> = (0..msgs.len()).map(|i| self.lay(cr, &sms, &msgs, i, max_w)).collect();
        let more = thread.as_ref().is_some_and(|t| t.more);
        let loading = thread.as_ref().is_some_and(|t| t.loading);
        let head = if more || loading { 30.0 } else { 6.0 };
        let total: f64 = head + laid.iter().map(|l| l.h).sum::<f64>();
        let view = bottom - top;
        self.scroll.set_max((total - view).max(0.0), style);
        // Anchored at the bottom: the scroll position is the distance up from the newest.
        let pos = self.scroll.pos();
        // Older messages near the top: ask for them (once per page).
        if more && !loading && pos >= self.scroll_max_hint(total, view) - 60.0 && self.sms_older_asked != msgs.len() {
            self.sms_older_asked = msgs.len();
            let dev = self.device().map(|d| d.id.clone());
            self.cmd(PhoneCommand::SmsOlder { device: dev });
        }
        unsafe {
            cb::cairo_save(cr);
            cb::cairo_rectangle(cr, c.x, top, c.w, view);
            cb::cairo_clip(cr);
        }
        let mut y = if total < view { top } else { bottom - total + pos };
        if loading {
            let t = "Loading…";
            let (tw, _) = cb::measure_pango_text(cr, t, "Inter, Sans 12px", 1000, Some(1));
            cb::draw_pango_text(cr, c.x + (c.w - tw as f64) / 2.0, y + 6.0, t, "Inter, Sans 12px", muted, None);
        }
        y += head;
        for (m, l) in msgs.iter().zip(laid.iter()) {
            if y + l.h < top || y > bottom {
                y += l.h;
                continue;
            }
            let mut yy = y;
            if let Some(dl) = &l.day {
                let (tw, _) = cb::measure_pango_text(cr, dl, "Inter, Sans Semi-Bold 11px", 1000, Some(1));
                cb::draw_pango_text(cr, c.x + (c.w - tw as f64) / 2.0, yy + 10.0, dl, "Inter, Sans Semi-Bold 11px", muted, None);
                yy += 34.0;
            }
            if let Some(s) = &l.sender {
                cb::draw_pango_text(cr, x + 12.0, yy, s, "Inter, Sans Semi-Bold 11px", alpha(style.accent, 0.9), Some((max_w - 12.0) as i32));
                yy += 18.0;
            }
            let out = m.outgoing();
            let pending = m.uid < 0;
            for a in m.attachments.iter().take(l.pics) {
                let px = if out { x + w - PIC } else { x };
                let act = Act::SmsFile(a.part_id, a.unique_id.clone(), a.file_path.clone());
                let shown = a.thumb_path.as_deref().is_some_and(|p| draw_cover_soon(cr, p, px, yy, PIC, PIC, 16.0));
                if !shown {
                    cb::fill_rounded_rect(cr, px, yy, PIC, PIC, 16.0, alpha(style.fg, 0.08));
                    let label = if a.mime.starts_with("image/") { "Picture" } else if a.mime.starts_with("video/") { "Video" } else { "File" };
                    cb::draw_pango_text(cr, px + 14.0, yy + PIC - 30.0, label, "Inter, Sans 12px", muted, None);
                }
                if self.hovered(&act) {
                    cb::fill_rounded_rect(cr, px, yy, PIC, PIC, 16.0, alpha(style.fg, 0.10));
                }
                if self.sms_want_file == Some(a.part_id) {
                    cb::draw_pango_text(cr, px + 14.0, yy + 12.0, "Opening…", "Inter, Sans Semi-Bold 12px", style.fg, None);
                }
                if yy >= top && yy + PIC <= bottom {
                    self.hit(Rect { x: px, y: yy, w: PIC, h: PIC }, act);
                }
                yy += PIC + 4.0;
            }
            if l.text_h > 0.0 {
                let bw = l.text_w + 24.0;
                let bh = l.text_h + 16.0;
                let bx = if out { x + w - bw } else { x };
                let (bg, fg) = if out {
                    (alpha(style.accent, if pending { 0.5 } else { 0.9 }), (0.08, 0.08, 0.1, 1.0))
                } else {
                    (alpha(style.fg, 0.10), style.fg)
                };
                cb::fill_rounded_rect(cr, bx, yy, bw, bh, 16.0_f64.min(bh / 2.0), bg);
                cb::draw_pango_text_wrapped(cr, bx + 12.0, yy + 8.0, &m.body, BUBBLE_FONT, fg, (max_w - 24.0) as i32, None);
                yy += bh;
            }
            if l.time {
                let t = match m.kind {
                    _ if pending => "Sending…".to_string(),
                    5 => "Not sent".to_string(),
                    4 | 6 => format!("Sending… {}", short_time(m.date_ms)),
                    _ => short_time(m.date_ms),
                };
                let col = if m.kind == 5 { (0.95, 0.45, 0.45, 1.0) } else { muted };
                let (tw, _) = cb::measure_pango_text(cr, &t, "Inter, Sans 11px", 1000, Some(1));
                let tx = if out { x + w - tw as f64 - 4.0 } else { x + 4.0 };
                cb::draw_pango_text(cr, tx, yy + 2.0, &t, "Inter, Sans 11px", col, None);
            }
            y += l.h;
        }
        unsafe { cb::cairo_restore(cr) };
    }

    fn scroll_max_hint(&self, total: f64, view: f64) -> f64 {
        (total - view).max(0.0)
    }
}
