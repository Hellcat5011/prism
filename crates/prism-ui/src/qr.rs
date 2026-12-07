//! QR codes: the QR card (`UiCommand::Qr`, `UiCommand::WifiQr`, `prism-ctl qr`) shows text,
//! the clipboard's text or the connected Wi-Fi network (name and password in the
//! `WIFI:` form phone cameras join from) as a QR code. Copy Image puts it on the clipboard as
//! PNG. The clipboard and NetworkManager are read on a worker thread.

use std::collections::HashMap;
use std::sync::mpsc::{channel, Receiver};
use std::sync::Mutex;

use prism_common::Theme;

use crate::cairo_backend::{self as cb, Cairo};
use crate::desktop::layout::Rect;
use crate::launcher::{ENTER, ESC};
use crate::ui::Style;
use crate::uikit::{self, ButtonKind, Palette};
use crate::view::{CardView, Effect};
use crate::waker::Waker;

pub const CARD_W: f64 = 460.0;
pub const CARD_H: f64 = 640.0;
const PAD: f64 = 24.0;
/// Light modules around the code (the standard asks for 4).
const QUIET: usize = 4;

/// What the next QR card shows.
#[derive(Clone, Debug)]
pub enum Source {
    /// This text, under this title; empty text: the clipboard's text.
    Text { title: String, text: String },
    /// The connected Wi-Fi network.
    Wifi,
}

static PENDING: Mutex<Option<Source>> = Mutex::new(None);

pub fn set_pending(s: Source) {
    *PENDING.lock().unwrap() = Some(s);
}

/// The modules of a QR code, row by row (`true` = dark).
#[derive(Clone, Debug, PartialEq)]
pub struct Matrix {
    pub width: usize,
    pub dark: Vec<bool>,
}

impl Matrix {
    pub fn get(&self, x: usize, y: usize) -> bool {
        self.dark[y * self.width + x]
    }
}

/// Encode `text` (byte mode, error correction M: a fair amount of damage is tolerated and
/// codes stay small).
pub fn encode(text: &str) -> Result<Matrix, String> {
    let code = qrcode::QrCode::with_error_correction_level(text.as_bytes(), qrcode::EcLevel::M).map_err(|e| match e {
        qrcode::types::QrError::DataTooLong => "Too long for a QR code".to_string(),
        e => e.to_string(),
    })?;
    Ok(Matrix { width: code.width(), dark: code.to_colors().into_iter().map(|c| c == qrcode::Color::Dark).collect() })
}

/// The `WIFI:` text phone cameras join a network from.
pub fn wifi_payload(ssid: &str, password: Option<&str>, security: &str, hidden: bool) -> String {
    let esc = |s: &str| {
        let mut o = String::with_capacity(s.len());
        for c in s.chars() {
            if matches!(c, '\\' | ';' | ',' | ':' | '"') {
                o.push('\\');
            }
            o.push(c);
        }
        o
    };
    let mut s = format!("WIFI:T:{security};S:{};", esc(ssid));
    if let Some(p) = password.filter(|p| !p.is_empty()) {
        s.push_str(&format!("P:{};", esc(p)));
    }
    if hidden {
        s.push_str("H:true;");
    }
    s.push(';');
    s
}

/// Draw `m` as a square of side `size` at (x, y): light background with the quiet zone,
/// modules on whole pixels so they stay sharp.
pub fn draw(cr: *mut Cairo, m: &Matrix, x: f64, y: f64, size: f64) {
    let n = m.width + 2 * QUIET;
    let module = (size / n as f64).floor().max(1.0);
    let side = module * n as f64;
    let (ox, oy) = ((x + (size - side) / 2.0).round(), (y + (size - side) / 2.0).round());
    cb::fill_rounded_rect(cr, ox, oy, side, side, module * 2.0, (1.0, 1.0, 1.0, 1.0));
    unsafe {
        cb::cairo_save(cr);
        cb::cairo_new_path(cr);
        for yy in 0..m.width {
            for xx in 0..m.width {
                if m.get(xx, yy) {
                    cb::cairo_rectangle(cr, ox + (xx + QUIET) as f64 * module, oy + (yy + QUIET) as f64 * module, module, module);
                }
            }
        }
        cb::cairo_set_source_rgba(cr, 0.0, 0.0, 0.0, 1.0);
        cb::cairo_fill(cr);
        cb::cairo_restore(cr);
    }
}

/// `m` as PNG bytes, `module` pixels a module.
pub fn png(m: &Matrix, module: usize) -> Result<Vec<u8>, String> {
    let side = ((m.width + 2 * QUIET) * module) as i32;
    let path = prism_common::runtime::dir().join(format!("prism-qr-{}.png", std::process::id()));
    unsafe {
        let surf = cb::cairo_image_surface_create(cb::CAIRO_FORMAT_ARGB32, side, side);
        let cr = cb::cairo_create(surf);
        cb::cairo_set_source_rgba(cr, 1.0, 1.0, 1.0, 1.0);
        cb::cairo_paint(cr);
        cb::cairo_destroy(cr);
        let cr = cb::cairo_create(surf);
        cb::cairo_new_path(cr);
        for yy in 0..m.width {
            for xx in 0..m.width {
                if m.get(xx, yy) {
                    cb::cairo_rectangle(cr, ((xx + QUIET) * module) as f64, ((yy + QUIET) * module) as f64, module as f64, module as f64);
                }
            }
        }
        cb::cairo_set_source_rgba(cr, 0.0, 0.0, 0.0, 1.0);
        cb::cairo_fill(cr);
        cb::cairo_destroy(cr);
        let c = std::ffi::CString::new(path.to_string_lossy().as_bytes()).map_err(|e| e.to_string())?;
        let r = cb::cairo_surface_write_to_png(surf, c.as_ptr());
        cb::cairo_surface_destroy(surf);
        if r != 0 {
            return Err(format!("cairo status {r}"));
        }
    }
    let bytes = std::fs::read(&path).map_err(|e| e.to_string());
    let _ = std::fs::remove_file(&path);
    bytes
}

/// The connected Wi-Fi network as NetworkManager has it.
#[derive(Clone, Debug, Default)]
pub struct Wifi {
    pub ssid: String,
    pub password: Option<String>,
    /// WPA, WEP or nopass (the `T:` of the payload).
    pub security: String,
    pub hidden: bool,
}

/// Read the active Wi-Fi connection and its password from NetworkManager (system bus;
/// GetSecrets may be refused, then the code carries no password and says so).
pub fn active_wifi() -> Result<Wifi, String> {
    use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};
    type Props = HashMap<String, OwnedValue>;
    const NM: &str = "org.freedesktop.NetworkManager";
    let conn = zbus::blocking::Connection::system().map_err(|e| format!("system bus: {e}"))?;
    let prop = |path: &str, iface: &str, name: &str| -> Option<OwnedValue> {
        let m = conn.call_method(Some(NM), path, Some("org.freedesktop.DBus.Properties"), "Get", &(iface, name)).ok()?;
        m.body().deserialize::<OwnedValue>().ok()
    };
    let actives: Vec<OwnedObjectPath> = prop("/org/freedesktop/NetworkManager", NM, "ActiveConnections").and_then(|v| Vec::<OwnedObjectPath>::try_from(v).ok()).unwrap_or_default();
    let settings_path = actives
        .iter()
        .find_map(|a| {
            let kind = prop(a.as_str(), "org.freedesktop.NetworkManager.Connection.Active", "Type").and_then(|v| String::try_from(v).ok())?;
            (kind == "802-11-wireless").then(|| prop(a.as_str(), "org.freedesktop.NetworkManager.Connection.Active", "Connection").and_then(|v| OwnedObjectPath::try_from(v).ok()))?
        })
        .ok_or("Not connected to a Wi-Fi network")?;
    const SC: &str = "org.freedesktop.NetworkManager.Settings.Connection";
    let m = conn.call_method(Some(NM), settings_path.as_str(), Some(SC), "GetSettings", &()).map_err(|e| e.to_string())?;
    let settings: HashMap<String, Props> = m.body().deserialize().map_err(|e| e.to_string())?;
    let s = |group: &str, key: &str| -> Option<String> { settings.get(group)?.get(key).and_then(|v| String::try_from(v.try_clone().ok()?).ok()) };
    let wireless = settings.get("802-11-wireless");
    let ssid = wireless
        .and_then(|w| w.get("ssid"))
        .map(|v| match &**v {
            Value::Array(a) => a.iter().filter_map(|x| u8::try_from(x).ok()).collect::<Vec<u8>>(),
            _ => Vec::new(),
        })
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default();
    let hidden = wireless.and_then(|w| w.get("hidden")).and_then(|v| bool::try_from(v.try_clone().ok()?).ok()).unwrap_or(false);
    let key_mgmt = s("802-11-wireless-security", "key-mgmt").unwrap_or_default();
    let security = match key_mgmt.as_str() {
        "" | "owe" => "nopass",
        "none" | "ieee8021x" => "WEP",
        // wpa-psk, sae (WPA3): phones read both as WPA.
        _ => "WPA",
    };
    if key_mgmt.starts_with("wpa-eap") {
        return Err(format!("{ssid} uses enterprise sign-in, which a QR code cannot carry"));
    }
    let password = if security == "nopass" {
        None
    } else {
        let m = conn.call_method(Some(NM), settings_path.as_str(), Some(SC), "GetSecrets", &("802-11-wireless-security",)).map_err(|e| format!("NetworkManager did not give the password: {e}"))?;
        let secrets: HashMap<String, Props> = m.body().deserialize().map_err(|e| e.to_string())?;
        let get = |k: &str| secrets.get("802-11-wireless-security")?.get(k).and_then(|v| String::try_from(v.try_clone().ok()?).ok());
        let p = if security == "WEP" { get("wep-key0") } else { get("psk") };
        Some(p.ok_or("NetworkManager has no saved password for this network")?)
    };
    Ok(Wifi { ssid, password, security: security.into(), hidden })
}

enum Msg {
    Ready { title: String, subtitle: String, payload: String, wifi: Option<Wifi> },
    Failed(String),
}

pub struct QrView {
    rx: Receiver<Msg>,
    title: String,
    subtitle: String,
    payload: String,
    wifi: Option<Wifi>,
    matrix: Option<Result<Matrix, String>>,
    show_password: bool,
    status: Option<String>,
    copy_btn: Rect,
    close_btn: Rect,
    reveal_btn: Rect,
    pointer: (f64, f64),
}

impl QrView {
    pub fn new(waker: Waker) -> Self {
        let src = PENDING.lock().unwrap().take().unwrap_or(Source::Text { title: "Clipboard".into(), text: String::new() });
        let (tx, rx) = channel();
        let title = match &src {
            Source::Text { title, .. } => title.clone(),
            Source::Wifi => "Share Wi-Fi".into(),
        };
        std::thread::spawn(move || {
            let msg = match src {
                Source::Wifi => match active_wifi() {
                    Ok(w) => Msg::Ready {
                        title: "Share Wi-Fi".into(),
                        subtitle: "Scan with a phone camera to join".into(),
                        payload: wifi_payload(&w.ssid, w.password.as_deref(), &w.security, w.hidden),
                        wifi: Some(w),
                    },
                    Err(e) => Msg::Failed(e),
                },
                Source::Text { title, text } if text.is_empty() => match prism_common::wlclip::paste_text().map(|t| t.trim().to_string()).filter(|t| !t.is_empty()) {
                    Some(t) => Msg::Ready { title, subtitle: "From the clipboard".into(), payload: t, wifi: None },
                    None => Msg::Failed("The clipboard holds no text".into()),
                },
                Source::Text { title, text } => Msg::Ready { title, subtitle: String::new(), payload: text, wifi: None },
            };
            let _ = tx.send(msg);
            waker.wake();
        });
        QrView {
            rx,
            title,
            subtitle: String::new(),
            payload: String::new(),
            wifi: None,
            matrix: None,
            show_password: false,
            status: None,
            copy_btn: Rect::default(),
            close_btn: Rect::default(),
            reveal_btn: Rect::default(),
            pointer: (0.0, 0.0),
        }
    }

    fn copy_image(&mut self) {
        let Some(Ok(m)) = &self.matrix else { return };
        match png(m, 12) {
            Ok(bytes) => {
                prism_common::wlclip::copy(&["image/png"], bytes, true);
                self.status = Some("Copied the QR code".into());
            }
            Err(e) => self.status = Some(format!("Could not copy: {e}")),
        }
    }

    fn palette(style: &Style, theme: &Theme) -> Palette {
        Palette {
            fg: style.fg,
            accent: style.accent,
            card: style.card_bg,
            on_accent: cb::hex_to_rgba(&theme.on_primary, 1.0),
            outline: cb::hex_to_rgba(&theme.outline_variant, 1.0),
            error: cb::hex_to_rgba(&theme.error, 1.0),
            family: style.font_family.clone(),
        }
    }
}

impl CardView for QrView {
    fn draw(&mut self, cr: *mut Cairo, card: Rect, style: &Style, theme: &Theme) {
        crate::ui::card_surface(cr, card.x, card.y, card.w, card.h, style);
        let p = Self::palette(style, theme);
        let fg = style.fg;
        let dim = (fg.0, fg.1, fg.2, 0.65);
        let x = card.x + PAD;
        let w = card.w - 2.0 * PAD;
        let mut y = card.y + PAD;
        cb::draw_pango_text(cr, x, y, &self.title, &format!("{} Bold 18px", p.family), fg, Some(w as i32));
        if !self.subtitle.is_empty() {
            cb::draw_pango_text(cr, x, y + 26.0, &self.subtitle, &format!("{} 12px", p.family), dim, Some(w as i32));
        }
        y += 56.0;

        // The code, or why there is none.
        let by = card.y + card.h - PAD - 44.0;
        let info_h = if self.wifi.is_some() { 56.0 } else { 44.0 };
        let size = w.min(by - 16.0 - info_h - 12.0 - y);
        let qx = x + (w - size) / 2.0;
        match &self.matrix {
            Some(Ok(m)) => draw(cr, m, qx, y, size),
            other => {
                cb::fill_rounded_rect(cr, qx, y, size, size, 14.0, (fg.0, fg.1, fg.2, 0.06));
                let (msg, c) = match other {
                    Some(Err(e)) => (e.as_str(), p.error),
                    _ => ("Reading\u{2026}", dim),
                };
                let f = format!("{} 13px", p.family);
                let (tw, th) = cb::measure_pango_text(cr, msg, &f, (size - 40.0) as i32, Some(4));
                cb::draw_pango_text_wrapped(cr, qx + (size - tw as f64) / 2.0, y + (size - th as f64) / 2.0, msg, &f, c, (size - 40.0) as i32, Some(4));
            }
        }
        y += size + 12.0;

        // What the code holds.
        self.reveal_btn = Rect::default();
        if let Some(wf) = &self.wifi {
            let f = format!("{} 13px", p.family);
            let fb = format!("{} Semi-Bold 13px", p.family);
            cb::draw_pango_text(cr, x, y, "Network", &f, dim, None);
            cb::draw_pango_text(cr, x + 90.0, y, &wf.ssid, &fb, fg, Some((w - 90.0) as i32));
            let pw = match &wf.password {
                None => "No password".to_string(),
                Some(pw) if self.show_password => pw.clone(),
                Some(pw) => "\u{2022}".repeat(pw.chars().count().min(16)),
            };
            cb::draw_pango_text(cr, x, y + 24.0, "Password", &f, dim, None);
            let reveal_w = if wf.password.is_some() { 64.0 } else { 0.0 };
            cb::draw_pango_text(cr, x + 90.0, y + 24.0, &pw, &fb, fg, Some((w - 90.0 - reveal_w - 8.0) as i32));
            if wf.password.is_some() {
                self.reveal_btn = Rect { x: x + w - reveal_w, y: y + 20.0, w: reveal_w, h: 26.0 };
                let hov = if self.reveal_btn.contains(self.pointer.0, self.pointer.1) { 1.0 } else { 0.0 };
                uikit::button(cr, self.reveal_btn, if self.show_password { "Hide" } else { "Show" }, ButtonKind::Outline, hov, true, &p);
            }
        } else if !self.payload.is_empty() {
            cb::draw_pango_text_wrapped(cr, x, y, &self.payload, &format!("{} 12px", p.family), dim, w as i32, Some(2));
        }

        // Buttons.
        let ok = matches!(self.matrix, Some(Ok(_)));
        self.close_btn = Rect { x: x + w - 110.0, y: by, w: 110.0, h: 44.0 };
        self.copy_btn = Rect { x: self.close_btn.x - 12.0 - 140.0, y: by, w: 140.0, h: 44.0 };
        let hov = |r: Rect| if r.contains(self.pointer.0, self.pointer.1) { 1.0 } else { 0.0 };
        uikit::button(cr, self.copy_btn, "Copy Image", ButtonKind::Outline, hov(self.copy_btn), ok, &p);
        uikit::button(cr, self.close_btn, "Close", ButtonKind::Primary, hov(self.close_btn), true, &p);
        if let Some(s) = &self.status {
            cb::draw_pango_text(cr, x, by + 13.0, s, &format!("{} 12px", p.family), dim, Some((self.copy_btn.x - x - 12.0) as i32));
        }
    }

    fn motion(&mut self, x: f64, y: f64) -> bool {
        self.pointer = (x, y);
        true
    }

    fn clickable(&self) -> bool {
        let (x, y) = self.pointer;
        self.copy_btn.contains(x, y) || self.close_btn.contains(x, y) || self.reveal_btn.contains(x, y)
    }

    fn click(&mut self, x: f64, y: f64, _shift: bool) -> Effect {
        if self.close_btn.contains(x, y) {
            return Effect::Close;
        }
        if self.copy_btn.contains(x, y) {
            self.copy_image();
            return Effect::Redraw;
        }
        if self.reveal_btn.contains(x, y) {
            self.show_password = !self.show_password;
            return Effect::Redraw;
        }
        Effect::None
    }

    fn key(&mut self, special: u32, typed: Option<char>, _shift: bool, ctrl: bool) -> Effect {
        match (special, typed) {
            (ESC, _) | (ENTER, _) => Effect::Close,
            (_, Some('c' | 'C')) if ctrl => {
                self.copy_image();
                Effect::Redraw
            }
            _ => Effect::None,
        }
    }

    fn poll(&mut self) -> bool {
        let mut changed = false;
        while let Ok(m) = self.rx.try_recv() {
            changed = true;
            match m {
                Msg::Ready { title, subtitle, payload, wifi } => {
                    self.matrix = Some(encode(&payload));
                    (self.title, self.subtitle, self.payload, self.wifi) = (title, subtitle, payload, wifi);
                }
                Msg::Failed(e) => self.matrix = Some(Err(e)),
            }
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wifi_payload_escapes() {
        assert_eq!(wifi_payload("My;Net", Some("p:a\"ss"), "WPA", false), "WIFI:T:WPA;S:My\\;Net;P:p\\:a\\\"ss;;");
        assert_eq!(wifi_payload("Open", None, "nopass", true), "WIFI:T:nopass;S:Open;H:true;;");
    }

    #[test]
    fn encodes_and_refuses_too_long() {
        let m = encode("https://example.com").unwrap();
        assert_eq!(m.dark.len(), m.width * m.width);
        assert!(m.width >= 21);
        assert!(encode(&"x".repeat(5000)).is_err());
    }

    /// Writes a code as PNG and reads it back with zbarimg (when installed).
    #[test]
    fn zbar_reads_it_back() {
        if std::process::Command::new("zbarimg").arg("--version").output().is_err() {
            return;
        }
        let text = wifi_payload("Prism Test", Some("secret;pass"), "WPA", false);
        let bytes = png(&encode(&text).unwrap(), 8).unwrap();
        let dir = std::env::temp_dir().join(format!("prism-qr-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("code.png");
        std::fs::write(&f, bytes).unwrap();
        let out = std::process::Command::new("zbarimg").args(["-q", "--raw"]).arg(&f).output().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim_end(), text);
    }
}
