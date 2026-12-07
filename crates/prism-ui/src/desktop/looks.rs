// ─────────────────────────────────────────────────────────────────────────
// desktop/looks.rs — the extra styles of the Batteries, Phone, Analog
// Clock and Timer widgets (`WidgetPosition::style`, listed in styles.rs)
//
// Batteries: Pills (a capsule per device filled to its level; the fill's
// edge ripples while charging) and Rings (concentric activity rings with a
// legend). Phone: Orb (a glowing sphere ringed by the battery) and Ticker
// (one line). Analog clock: Orbit (hour, minute and second dots on three
// tracks). Timer: Ring (one large ring, buttons inside) and Bar (a slim
// strip that empties). Like widgets.rs, everything draws in local
// coordinates and returns hit regions.
// ─────────────────────────────────────────────────────────────────────────

use std::f64::consts::{FRAC_PI_2, TAU};
use std::sync::atomic::{AtomicBool, Ordering};

use prism_common::config::WidgetPosition;
use prism_common::ipc::{clock_text, TimerState};
use prism_common::phone::{PhoneDevice, PhoneState};

use super::layout::Rect;
use super::text::{draw_in_box, fit_px, measure, Align, TextStyle};
use super::widgets::{draw_background, ClockHands, Hit, Hits, Look, Rgba, TimerButton};
use crate::cairo_backend::*;
use crate::device_battery::{DeviceBattery, ICON_CHARGING};

/// Whether the moving styles (the Pills' ripple, the Orb's breathing) may move: off with
/// animations off, in game mode and while windows cover the desktop. The desktop sets it.
static MOTION: AtomicBool = AtomicBool::new(true);

pub fn set_motion(on: bool) {
    MOTION.store(on, Ordering::Relaxed);
}

fn motion() -> bool {
    MOTION.load(Ordering::Relaxed)
}

fn alpha(c: Rgba, a: f64) -> Rgba {
    (c.0, c.1, c.2, a)
}

fn set_rgba(cr: *mut Cairo, c: Rgba) {
    unsafe { cairo_set_source_rgba(cr, c.0, c.1, c.2, c.3) }
}

/// Seconds since the epoch with a fraction, for animation phases.
fn wall_secs() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

fn now_ms() -> i64 {
    (wall_secs() * 1000.0) as i64
}

/// An arc stroke from 12 o'clock, clockwise over `frac` of the circle.
fn arc(cr: *mut Cairo, cx: f64, cy: f64, r: f64, frac: f64, width: f64, c: Rgba) {
    if frac <= 0.0 {
        return;
    }
    unsafe {
        cairo_save(cr);
        cairo_set_line_width(cr, width);
        cairo_set_line_cap(cr, 1);
        set_rgba(cr, c);
        cairo_new_path(cr);
        cairo_arc(cr, cx, cy, r, -FRAC_PI_2, -FRAC_PI_2 + frac.min(1.0) * TAU);
        cairo_stroke(cr);
        cairo_restore(cr);
    }
}

fn battery_colour(look: &Look, d: &DeviceBattery) -> Rgba {
    if d.low() {
        look.error
    } else {
        look.primary
    }
}

/// The "no devices" / "UPower is not available" message; true when it was drawn.
fn batteries_empty(cr: *mut Cairo, w: f64, h: f64, family: &str, look: &Look, devices: Option<&[DeviceBattery]>) -> bool {
    match devices {
        Some(d) if !d.is_empty() => false,
        _ => {
            let msg = if devices.is_some() { "No devices reporting battery" } else { "UPower is not available" };
            draw_in_box(cr, msg, &TextStyle { family, px: 14.0, bold: true, color: alpha(look.fg, 0.65) }, 12.0, 0.0, w - 24.0, h, Align::Center);
            true
        }
    }
}

// ── Batteries: Pills ──────────────────────────────────────────────────────

/// Whether the Pills style is animating (a device is charging): the desktop then redraws it a
/// few times a second.
pub fn pills_animate(devices: Option<&[DeviceBattery]>) -> bool {
    devices.is_some_and(|d| d.iter().any(|b| b.charging))
}

pub fn draw_battery_pills(cr: *mut Cairo, w: f64, h: f64, p: &WidgetPosition, look: &Look, devices: Option<&[DeviceBattery]>) -> Hits {
    const PAD: f64 = 12.0;
    const GAP: f64 = 8.0;
    draw_background(cr, w, h, look, p.transparent_bg);
    let family = look.family_for(&p.font_family);
    if batteries_empty(cr, w, h, &family, look, devices) {
        return Hits::new();
    }
    let devices = devices.unwrap_or_default();
    let (iw, ih) = (w - 2.0 * PAD, h - 2.0 * PAD);
    let fit = (((ih + GAP) / (28.0 + GAP)).floor() as usize).max(1);
    let n = devices.len().min(fit);
    let ph = ((ih - GAP * (n - 1) as f64) / n as f64).clamp(28.0, 46.0);
    let top = PAD + (ih - (n as f64 * ph + (n - 1) as f64 * GAP)) / 2.0;
    let phase = if motion() { wall_secs() * 3.0 } else { 0.0 };
    for (k, d) in crate::device_battery::fitting(devices, n).into_iter().enumerate() {
        let r = Rect { x: PAD, y: top + k as f64 * (ph + GAP), w: iw, h: ph };
        draw_pill(cr, r, &family, look, d, phase + k as f64);
    }
    Hits::new()
}

fn draw_pill(cr: *mut Cairo, r: Rect, family: &str, look: &Look, d: &DeviceBattery, phase: f64) {
    let rad = r.h / 2.0;
    let colour = battery_colour(look, d);
    fill_rounded_rect(cr, r.x, r.y, r.w, r.h, rad, alpha(look.fg, 0.10));
    let level = d.percent as f64 / 100.0;
    let edge = r.x + (r.w * level).max(if d.percent > 0 { r.h * 0.6 } else { 0.0 });
    // The fill: clipped to the capsule, its edge a ripple while charging.
    let fill_path = |cr: *mut Cairo| unsafe {
        cairo_new_path(cr);
        cairo_move_to(cr, r.x, r.y);
        let amp = if d.charging && d.percent < 100 { (r.h * 0.09).max(2.0) } else { 0.0 };
        let steps = 16;
        for i in 0..=steps {
            let t = i as f64 / steps as f64;
            let y = r.y + t * r.h;
            cairo_line_to(cr, edge + amp * (t * TAU * 1.2 + phase).sin(), y);
        }
        cairo_line_to(cr, r.x, r.y + r.h);
        cairo_close_path(cr);
    };
    unsafe {
        cairo_save(cr);
        rounded_rect_path(cr, r.x, r.y, r.w, r.h, rad);
        cairo_clip(cr);
        fill_path(cr);
        set_rgba(cr, colour);
        cairo_fill(cr);
        cairo_restore(cr);
    }
    // Text twice: the foreground colour, then the card colour where the fill is under it.
    let ink = alpha(look.background, 1.0);
    let draw_text = |cr: *mut Cairo, c: Rgba| {
        let icon = r.h * 0.5;
        crate::svg::draw_path(cr, d.icon, r.x + rad - icon / 2.0 + 4.0, r.y + (r.h - icon) / 2.0, icon, c, Some(2.0));
        let px = (r.h * 0.36).clamp(11.0, 15.0);
        let pct = format!("{}%", d.percent);
        let pst = TextStyle { family, px, bold: true, color: c };
        let (pw, _) = measure(cr, &pct, &pst);
        let right = r.x + r.w - rad;
        draw_in_box(cr, &pct, &pst, right - pw, r.y, pw + 1.0, r.h, Align::End);
        let mut name_right = right - pw - 8.0;
        if d.charging {
            let b = r.h * 0.42;
            name_right -= b;
            crate::svg::draw_path(cr, ICON_CHARGING, name_right + 2.0, r.y + (r.h - b) / 2.0, b, c, None);
            name_right -= 6.0;
        }
        let nx = r.x + rad + icon / 2.0 + 12.0;
        draw_in_box(cr, &d.name, &TextStyle { family, px, bold: false, color: c }, nx, r.y, (name_right - nx).max(1.0), r.h, Align::Start);
    };
    draw_text(cr, look.fg);
    unsafe {
        cairo_save(cr);
        rounded_rect_path(cr, r.x, r.y, r.w, r.h, rad);
        cairo_clip(cr);
        fill_path(cr);
        cairo_clip(cr);
    }
    draw_text(cr, ink);
    unsafe { cairo_restore(cr) };
}

// ── Batteries: Rings ──────────────────────────────────────────────────────

pub fn draw_battery_rings(cr: *mut Cairo, w: f64, h: f64, p: &WidgetPosition, look: &Look, devices: Option<&[DeviceBattery]>) -> Hits {
    const PAD: f64 = 14.0;
    draw_background(cr, w, h, look, p.transparent_bg);
    let family = look.family_for(&p.font_family);
    if batteries_empty(cr, w, h, &family, look, devices) {
        return Hits::new();
    }
    let devices = devices.unwrap_or_default();
    let shown = crate::device_battery::fitting(devices, 4);
    let size = (h - 2.0 * PAD).min(w - 2.0 * PAD);
    let legend = w - size - 3.0 * PAD >= 110.0;
    let r_out = size / 2.0;
    let (cx, cy) = (if legend { PAD + r_out } else { w / 2.0 }, h / 2.0);
    let n = shown.len() as f64;
    let sw = (r_out * if n > 2.0 { 0.15 } else { 0.2 }).max(4.0);
    let gap = sw * 0.35;
    let colours = [look.primary, look.secondary, alpha(look.fg, 0.85), alpha(look.primary, 0.55)];
    for (k, d) in shown.iter().enumerate() {
        let rr = r_out - sw / 2.0 - k as f64 * (sw + gap);
        if rr <= sw {
            break;
        }
        let c = if d.low() { look.error } else { colours[k] };
        stroke_circle(cr, cx, cy, rr, alpha(c, 0.16), sw);
        arc(cr, cx, cy, rr, d.percent as f64 / 100.0, sw, c);
        if d.charging {
            let b = sw * 0.9;
            crate::svg::draw_path(cr, ICON_CHARGING, cx - b / 2.0, cy - rr - b / 2.0, b, look.background, None);
        }
    }
    // The middle: the first device's icon, and its level when it is the only one.
    let inner = r_out - n * (sw + gap);
    if inner > 14.0 {
        if let Some(d) = shown.first() {
            let i = inner * if shown.len() == 1 { 0.6 } else { 0.9 };
            let iy = if shown.len() == 1 { cy - i * 0.85 } else { cy - i / 2.0 };
            crate::svg::draw_path(cr, d.icon, cx - i / 2.0, iy, i, look.fg, Some(2.0));
            if shown.len() == 1 {
                draw_in_box(cr, &format!("{}%", d.percent), &TextStyle { family: &family, px: (inner * 0.42).clamp(10.0, 22.0), bold: true, color: look.fg }, cx - inner, cy + 2.0, inner * 2.0, inner * 0.6, Align::Center);
            }
        }
    }
    if legend {
        let lx = cx + r_out + PAD + 4.0;
        let lw = w - lx - PAD;
        let row = ((h - 2.0 * PAD) / n).min(34.0);
        let mut y = (h - row * n) / 2.0;
        for (k, d) in shown.iter().enumerate() {
            let c = if d.low() { look.error } else { colours[k] };
            fill_circle(cr, lx + 5.0, y + row / 2.0, 5.0, c);
            let pct = format!("{}%{}", d.percent, if d.charging { " \u{26a1}" } else { "" });
            let pst = TextStyle { family: &family, px: 13.0, bold: true, color: look.fg };
            let (pw, _) = measure(cr, &pct, &pst);
            draw_in_box(cr, &pct, &pst, lx + lw - pw, y, pw + 1.0, row, Align::End);
            draw_in_box(cr, &d.name, &TextStyle { family: &family, px: 13.0, bold: false, color: alpha(look.fg, 0.8) }, lx + 16.0, y, (lw - pw - 24.0).max(1.0), row, Align::Start);
            y += row;
        }
    }
    Hits::new()
}

// ── Phone: Orb and Ticker ─────────────────────────────────────────────────

/// The phone is connected: the Orb breathes (the desktop redraws it a few times a second).
pub fn orb_animates(state: Option<&PhoneState>) -> bool {
    state.and_then(|s| s.primary()).is_some_and(|d| d.reachable)
}

fn no_phone(cr: *mut Cairo, w: f64, h: f64, family: &str, look: &Look, state: Option<&PhoneState>) -> Option<Hits> {
    if state.and_then(|s| s.primary()).is_some() {
        return None;
    }
    let msg = if state.is_none() { "Phone sync is off" } else { "No phone paired" };
    draw_in_box(cr, msg, &TextStyle { family, px: 14.0, bold: true, color: alpha(look.fg, 0.65) }, 0.0, 0.0, w, h, Align::Center);
    Some(vec![(Hit::PhoneCard, Rect { x: 0.0, y: 0.0, w, h })])
}

pub fn draw_phone_orb(cr: *mut Cairo, w: f64, h: f64, p: &WidgetPosition, look: &Look, state: Option<&PhoneState>) -> Hits {
    const PAD: f64 = 14.0;
    draw_background(cr, w, h, look, p.transparent_bg);
    let family = look.family_for(&p.font_family);
    if let Some(hits) = no_phone(cr, w, h, &family, look, state) {
        return hits;
    }
    let d = state.and_then(|s| s.primary()).expect("checked by no_phone");
    let ring_w = 4.0;
    // Smaller than the space allows, so the glow has room to breathe inside the widget.
    let r = (((h - 2.0 * PAD) / 2.0 - ring_w - 4.0) * 0.8).min(w * 0.2).max(14.0);
    let side = w - h - PAD >= 90.0;
    // Centred in a square at the left, so the glow has as much room sideways as up and down.
    let (cx, cy) = (if side { (h / 2.0).min(w / 2.0) } else { w / 2.0 }, h / 2.0);
    // Breathing, over four seconds while connected: the sphere swells by 6% and a pale glow
    // (lightened towards white so it shows on any wallpaper) spreads and brightens.
    let breath = if motion() && d.reachable { 0.5 - 0.5 * (wall_secs() * TAU / 4.0).cos() } else { 0.5 };
    let base = if d.reachable { look.primary } else { alpha(look.fg, 0.35) };
    let ring_out = r + ring_w + 4.0;
    unsafe {
        if d.reachable {
            let glow = (base.0 + (1.0 - base.0) * 0.6, base.1 + (1.0 - base.1) * 0.6, base.2 + (1.0 - base.2) * 0.6);
            let room = cx.min(cy).min(w - cx).min(h - cy) - 1.0;
            let gr = (ring_out + r * (0.2 + 0.55 * breath)).min(room);
            let pat = cairo_pattern_create_radial(cx, cy, r * 0.9, cx, cy, gr);
            cairo_pattern_add_color_stop_rgba(pat, 0.0, glow.0, glow.1, glow.2, 0.2 + 0.5 * breath);
            cairo_pattern_add_color_stop_rgba(pat, 0.5, glow.0, glow.1, glow.2, 0.08 + 0.22 * breath);
            cairo_pattern_add_color_stop_rgba(pat, 1.0, glow.0, glow.1, glow.2, 0.0);
            cairo_set_source(cr, pat);
            cairo_new_path(cr);
            cairo_arc(cr, cx, cy, gr, 0.0, TAU);
            cairo_fill(cr);
            cairo_pattern_destroy(pat);
        }
        let r = r * (0.94 + 0.06 * breath);
        // The sphere: lit from the top left.
        let pat = cairo_pattern_create_radial(cx - r * 0.35, cy - r * 0.4, r * 0.1, cx, cy, r);
        let hi = (base.0 + (1.0 - base.0) * 0.45, base.1 + (1.0 - base.1) * 0.45, base.2 + (1.0 - base.2) * 0.45);
        cairo_pattern_add_color_stop_rgba(pat, 0.0, hi.0, hi.1, hi.2, if d.reachable { 1.0 } else { 0.5 });
        cairo_pattern_add_color_stop_rgba(pat, 1.0, base.0 * 0.75, base.1 * 0.75, base.2 * 0.75, if d.reachable { 1.0 } else { 0.5 });
        cairo_set_source(cr, pat);
        cairo_new_path(cr);
        cairo_arc(cr, cx, cy, r, 0.0, TAU);
        cairo_fill(cr);
        cairo_pattern_destroy(pat);
    }
    let i = r * 0.8;
    crate::svg::draw_path(cr, crate::phone::ICON_PHONE, cx - i / 2.0, cy - i / 2.0, i, alpha(look.background, 0.9), Some(2.0));
    // Battery around it.
    let rr = r + ring_w / 2.0 + 4.0;
    stroke_circle(cr, cx, cy, rr, alpha(look.fg, 0.12), ring_w);
    if let Some(b) = d.battery {
        let c = if b.percent <= 15 && !b.charging { look.error } else { look.fg };
        arc(cr, cx, cy, rr, b.percent as f64 / 100.0, ring_w, c);
    }
    if side {
        let tx = cx + rr + ring_w + PAD;
        let tw = w - tx - PAD;
        let title = TextStyle { family: &family, px: 17.0, bold: true, color: look.fg };
        let line = TextStyle { family: &family, px: 12.5, bold: false, color: alpha(look.fg, 0.7) };
        let mut lines: Vec<(String, &TextStyle)> = vec![(d.name.clone(), &title), (crate::phone::status_line(d), &line)];
        if let Some(m) = d.media.as_ref().filter(|m| !m.title.is_empty()) {
            lines.push((format!("\u{266a} {}", m.title), &line));
        } else if !d.notifications.is_empty() {
            let n = d.notifications.len();
            lines.push((format!("{n} notification{}", if n == 1 { "" } else { "s" }), &line));
        }
        let lh = |st: &TextStyle| st.px * 1.45;
        let total: f64 = lines.iter().map(|(_, st)| lh(st)).sum();
        let mut y = (h - total) / 2.0;
        for (text, st) in &lines {
            draw_in_box(cr, text, st, tx, y, tw, lh(st), Align::Start);
            y += lh(st);
        }
    }
    vec![(Hit::PhoneCard, Rect { x: 0.0, y: 0.0, w, h })]
}

/// "Pixel 8 · 72% ⚡ · 5G · 3 new", or the playing track instead of the count.
fn ticker_parts(d: &PhoneDevice) -> Vec<String> {
    let mut v = vec![d.name.clone()];
    if !d.reachable {
        v.push("Not connected".into());
        return v;
    }
    if let Some(b) = d.battery {
        v.push(format!("{}%{}", b.percent, if b.charging { " \u{26a1}" } else { "" }));
    }
    if let Some(n) = d.network.as_ref().filter(|n| !n.kind.is_empty()) {
        v.push(n.kind.clone());
    }
    if let Some(m) = d.media.as_ref().filter(|m| !m.title.is_empty() && m.playing) {
        v.push(format!("\u{266a} {}", m.title));
    } else if !d.notifications.is_empty() {
        v.push(format!("{} new", d.notifications.len()));
    }
    v
}

pub fn draw_phone_ticker(cr: *mut Cairo, w: f64, h: f64, p: &WidgetPosition, look: &Look, state: Option<&PhoneState>) -> Hits {
    draw_background(cr, w, h, look, p.transparent_bg);
    let family = look.family_for(&p.font_family);
    if let Some(hits) = no_phone(cr, w, h, &family, look, state) {
        return hits;
    }
    let d = state.and_then(|s| s.primary()).expect("checked by no_phone");
    let px = (h * 0.3).clamp(12.0, 18.0);
    let pad = (h * 0.3).clamp(10.0, 18.0);
    // A status dot, then the parts with a separator.
    let dot = px * 0.45;
    let mut x = pad;
    fill_circle(cr, x + dot / 2.0, h / 2.0, dot / 2.0, if d.reachable { look.primary } else { alpha(look.fg, 0.35) });
    x += dot + px * 0.6;
    let i = px * 1.15;
    crate::svg::draw_path(cr, crate::phone::ICON_PHONE, x, (h - i) / 2.0, i, look.fg, Some(2.0));
    x += i + px * 0.5;
    let end = w - pad;
    for (k, part) in ticker_parts(d).iter().enumerate() {
        if x >= end - 10.0 {
            break;
        }
        if k > 0 {
            let st = TextStyle { family: &family, px, bold: false, color: alpha(look.fg, 0.4) };
            let (sw, _) = measure(cr, "\u{00b7}", &st);
            draw_in_box(cr, "\u{00b7}", &st, x + 6.0, 0.0, sw + 1.0, h, Align::Start);
            x += sw + 12.0;
        }
        let st = TextStyle { family: &family, px, bold: k == 0, color: if k == 0 { look.fg } else { alpha(look.fg, 0.8) } };
        let (tw, _) = measure(cr, part, &st);
        let (_, _, used, _) = draw_in_box(cr, part, &st, x, 0.0, tw.min(end - x) + 1.0, h, Align::Start);
        x += used;
    }
    vec![(Hit::PhoneCard, Rect { x: 0.0, y: 0.0, w, h })]
}

// ── Analog clock: Orbit ───────────────────────────────────────────────────

pub fn draw_orbit_clock(cr: *mut Cairo, w: f64, h: f64, p: &WidgetPosition, look: &Look, hands: &ClockHands) {
    let size = w.min(h).max(1.0);
    let r = size / 2.0;
    let (cx, cy) = (w / 2.0, h / 2.0);
    if !p.transparent_bg {
        fill_circle(cr, cx, cy, r, look.card);
    }
    let track = alpha(look.fg, 0.14);
    let lw = (r * 0.012).max(1.0);
    // (track radius, angle, dot radius, colour, sweep from 12 drawn along the track)
    let rings = [
        (r * 0.36, hands.hour, r * 0.105, look.primary, true),
        (r * 0.60, hands.minute, r * 0.075, look.secondary, true),
        (r * 0.84, hands.second, r * 0.045, look.fg, false),
    ];
    for (rr, angle, dot, c, sweep) in rings {
        stroke_circle(cr, cx, cy, rr, track, lw);
        if sweep {
            arc(cr, cx, cy, rr, angle / 360.0, (dot * 0.55).max(1.5), alpha(c, 0.35));
        }
        let a = angle.to_radians();
        let (x, y) = (cx + rr * a.sin(), cy - rr * a.cos());
        // A soft halo, then the planet.
        fill_circle(cr, x, y, dot * 1.7, alpha(c, 0.18));
        fill_circle(cr, x, y, dot, c);
    }
    // The sun.
    fill_circle(cr, cx, cy, r * 0.07, look.primary);
    // Hour marks at the quarters, outside the second track.
    for q in 0..4 {
        let a = q as f64 * FRAC_PI_2;
        fill_circle(cr, cx + r * 0.95 * a.sin(), cy - r * 0.95 * a.cos(), (r * 0.018).max(1.2), alpha(look.fg, 0.45));
    }
}

// ── Timer: Ring and Bar ───────────────────────────────────────────────────

/// What the timer shows: a countdown, else a stopwatch that has counted, else nothing set.
enum Showing {
    /// `phase`: the Pomodoro phase's name when the countdown is one.
    Countdown { left: i64, frac: f64, running: bool, phase: Option<&'static str> },
    Stopwatch { ms: i64, running: bool },
    Idle,
}

fn showing(t: &TimerState) -> Showing {
    let now = now_ms();
    if let Some(left) = t.remaining(now) {
        let frac = if t.total_ms > 0 { (left as f64 / t.total_ms as f64).clamp(0.0, 1.0) } else { 0.0 };
        return Showing::Countdown { left, frac, running: t.end_ms.is_some(), phase: t.pomo.map(|p| p.phase.label()) };
    }
    let ms = t.stopwatch(now);
    if ms > 0 || t.sw_start_ms.is_some() {
        return Showing::Stopwatch { ms, running: t.sw_start_ms.is_some() };
    }
    Showing::Idle
}

/// The buttons for what is showing: (label or icon, is_icon, button).
fn timer_buttons(s: &Showing) -> Vec<(&'static str, bool, TimerButton)> {
    match s {
        Showing::Countdown { running, .. } => vec![
            (if *running { crate::phone::ICON_PAUSE } else { crate::phone::ICON_PLAY }, true, TimerButton::PauseResume),
            ("+1", false, TimerButton::Add),
            ("\u{2715}", false, TimerButton::Cancel),
        ],
        Showing::Stopwatch { running, .. } => vec![
            (if *running { crate::phone::ICON_PAUSE } else { crate::phone::ICON_PLAY }, true, TimerButton::Stopwatch),
            ("\u{21ba}", false, TimerButton::StopwatchReset),
        ],
        Showing::Idle => vec![("5m", false, TimerButton::Preset(300)), ("10m", false, TimerButton::Preset(600)), ("25m", false, TimerButton::Preset(1500))],
    }
}

/// Round chips centred on (`cx`, `cy`), `d` across, side by side.
#[allow(clippy::too_many_arguments)]
fn timer_chips(cr: *mut Cairo, cx: f64, cy: f64, d: f64, family: &str, look: &Look, s: &Showing, hovered: Option<Hit>, hits: &mut Hits) {
    let buttons = timer_buttons(s);
    let n = buttons.len() as f64;
    let gap = d * 0.3;
    let wide = |label: &str, icon: bool| if icon || label.chars().count() <= 2 { d } else { d * 1.35 };
    let total: f64 = buttons.iter().map(|(l, i, _)| wide(l, *i)).sum::<f64>() + gap * (n - 1.0);
    let mut x = cx - total / 2.0;
    for (label, icon, b) in buttons {
        let bw = wide(label, icon);
        let r = Rect { x, y: cy - d / 2.0, w: bw, h: d };
        let hov = hovered == Some(Hit::Timer(b));
        fill_rounded_rect(cr, r.x, r.y, r.w, r.h, d / 2.0, alpha(look.fg, if hov { 0.26 } else { 0.13 }));
        if icon {
            let i = d * 0.42;
            crate::svg::draw_path(cr, label, r.x + (r.w - i) / 2.0, r.y + (r.h - i) / 2.0, i, look.fg, None);
        } else {
            draw_in_box(cr, label, &TextStyle { family, px: (d * 0.38).clamp(10.0, 14.0), bold: true, color: look.fg }, r.x, r.y, r.w, r.h, Align::Center);
        }
        hits.push((Hit::Timer(b), r));
        x += bw + gap;
    }
}

fn timer_text(s: &Showing) -> (String, &'static str) {
    match s {
        Showing::Countdown { left, running, phase, .. } => (clock_text(*left), if !*running { "Paused" } else { phase.unwrap_or("Timer") }),
        Showing::Stopwatch { ms, running } => (clock_text(*ms), if *running { "Stopwatch" } else { "Stopwatch paused" }),
        Showing::Idle => ("00:00".into(), "Start a timer"),
    }
}

pub fn draw_timer_ring(cr: *mut Cairo, w: f64, h: f64, p: &WidgetPosition, look: &Look, t: &TimerState, hovered: Option<Hit>) -> Hits {
    draw_background(cr, w, h, look, p.transparent_bg);
    let family = look.family_for(&p.font_family);
    let s = showing(t);
    let size = w.min(h);
    let (cx, cy) = (w / 2.0, h / 2.0);
    let sw = (size * 0.045).max(4.0);
    let r = size / 2.0 - sw / 2.0 - size * 0.06;
    stroke_circle(cr, cx, cy, r, alpha(look.fg, 0.13), sw);
    match s {
        Showing::Countdown { frac, running, .. } => arc(cr, cx, cy, r, frac, sw, if running { look.primary } else { alpha(look.primary, 0.5) }),
        Showing::Stopwatch { ms, .. } => {
            // The seconds go round as a short comet.
            let a = (ms % 60_000) as f64 / 60_000.0 * TAU - FRAC_PI_2;
            unsafe {
                cairo_save(cr);
                cairo_set_line_width(cr, sw);
                cairo_set_line_cap(cr, 1);
                set_rgba(cr, look.primary);
                cairo_new_path(cr);
                cairo_arc(cr, cx, cy, r, a - 0.35, a);
                cairo_stroke(cr);
                cairo_restore(cr);
            }
        }
        Showing::Idle => {}
    }
    let (text, label) = timer_text(&s);
    let inner = r - sw;
    let st = TextStyle { family: &family, px: inner * 0.5, bold: true, color: if matches!(s, Showing::Idle) { alpha(look.fg, 0.55) } else { look.fg } };
    let px = fit_px(cr, &text, &st, inner * 1.5, inner * 0.55, 12.0);
    draw_in_box(cr, &text, &TextStyle { px, ..st }, cx - inner, cy - inner * 0.42, inner * 2.0, inner * 0.55, Align::Center);
    draw_in_box(cr, label, &TextStyle { family: &family, px: (inner * 0.13).clamp(9.0, 13.0), bold: false, color: alpha(look.fg, 0.6) }, cx - inner, cy - inner * 0.62, inner * 2.0, inner * 0.2, Align::Center);
    let mut hits = Hits::new();
    timer_chips(cr, cx, cy + inner * 0.42, (inner * 0.3).clamp(20.0, 34.0), &family, look, &s, hovered, &mut hits);
    hits
}

pub fn draw_timer_bar(cr: *mut Cairo, w: f64, h: f64, p: &WidgetPosition, look: &Look, t: &TimerState, hovered: Option<Hit>) -> Hits {
    draw_background(cr, w, h, look, p.transparent_bg);
    let family = look.family_for(&p.font_family);
    let s = showing(t);
    let pad = (h * 0.18).clamp(10.0, 18.0);
    let bar_h = (h * 0.06).clamp(3.0, 6.0);
    let body = h - bar_h - pad * 1.5;
    let (text, label) = timer_text(&s);
    let chip = (body * 0.5).clamp(20.0, 30.0);
    let n = timer_buttons(&s).len() as f64;
    let chips_w = n * chip * 1.35 + (n - 1.0) * chip * 0.3;
    let tx = pad;
    let tw = (w - 2.0 * pad - chips_w - pad).max(40.0);
    let st = TextStyle { family: &family, px: body * 0.7, bold: true, color: if matches!(s, Showing::Idle) { alpha(look.fg, 0.55) } else { look.fg } };
    let px = fit_px(cr, &text, &st, tw * 0.7, body * 0.75, 12.0);
    let (_, _, used, _) = draw_in_box(cr, &text, &TextStyle { px, ..st }, tx, pad * 0.5, tw, body, Align::Start);
    draw_in_box(cr, label, &TextStyle { family: &family, px: (body * 0.2).clamp(9.0, 13.0), bold: false, color: alpha(look.fg, 0.6) }, tx + used + 10.0, pad * 0.5, (tw - used - 10.0).max(1.0), body, Align::Start);
    let mut hits = Hits::new();
    timer_chips(cr, w - pad - chips_w / 2.0, pad * 0.5 + body / 2.0, chip, &family, look, &s, hovered, &mut hits);
    // The bar along the bottom: what is left of the countdown, or the stopwatch's minute.
    let by = h - pad - bar_h;
    let bw = w - 2.0 * pad;
    fill_rounded_rect(cr, pad, by, bw, bar_h, bar_h / 2.0, alpha(look.fg, 0.13));
    let frac = match s {
        Showing::Countdown { frac, .. } => frac,
        Showing::Stopwatch { ms, .. } => (ms % 60_000) as f64 / 60_000.0,
        Showing::Idle => 0.0,
    };
    if frac > 0.0 {
        fill_rounded_rect(cr, pad, by, (bw * frac).max(bar_h), bar_h, bar_h / 2.0, look.primary);
    }
    hits
}
