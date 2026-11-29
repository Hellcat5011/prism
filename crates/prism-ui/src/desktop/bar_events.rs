// ─────────────────────────────────────────────────────────────────────────
// desktop/bar_events.rs — volume, brightness and notifications on the bar
//
// Styles other than Classic can show these in their own way instead of the
// OSD and the popups (Settings > Bar > On the Bar): Prism sweeps a beam that
// leaves the message behind it, Halftone pushes in a comic panel, Terminal
// types the message after its prompt and deletes it, Constellation writes
// it in stardust with a shooting star. One event shows at a time; levels
// replace each other in place, messages queue (three or more waiting become
// one "N new notifications"). A side bar shows levels, and for a message
// only a small marker while the popup shows the text.
// ─────────────────────────────────────────────────────────────────────────

use std::collections::VecDeque;
use std::f64::consts::PI;
use std::time::{Duration, Instant};

use crate::cairo_backend::*;
use crate::ui::Style;

use super::bar_looks::{self, Kind, INK, SPECTRUM};
use super::layout::Rect;
use super::text::{draw_in_box, measure, Align, TextStyle};
use super::widgets::{Look, Rgba};

const OPERATOR_ADD: i32 = 12;

const ICON_SPEAKER: &str = "M11 5 6 9H2v6h4l5 4V5Z M15.5 8.5a5 5 0 0 1 0 7 M19 5a10 10 0 0 1 0 14";
const ICON_MUTED: &str = "M11 5 6 9H2v6h4l5 4V5Z M22 9l-6 6 M16 9l6 6";
const ICON_SUN: &str = "M12 8a4 4 0 1 0 0 8a4 4 0 1 0 0-8Z M12 2v2 M12 20v2 M4.9 4.9l1.4 1.4 M17.7 17.7l1.4 1.4 M2 12h2 M20 12h2 M4.9 19.1l1.4-1.4 M17.7 6.3l1.4-1.4";
const ICON_MAIL: &str = "M4 6h16v12H4Z M4 6l8 7 8-7";

/// How long a level stays after its last change, and a message on the bar.
const LEVEL_HOLD: f64 = 1.4;
const MESSAGE_HOLD: f64 = 4.0;
/// A message's time when others are waiting.
const MESSAGE_HOLD_BUSY: f64 = 2.5;
/// A side bar's marker for a message.
const MARKER_HOLD: f64 = 2.5;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Level {
    Volume,
    Brightness,
}

#[derive(Clone, PartialEq, Debug)]
pub enum Content {
    /// 0 to 1 (brightness may go above 1 with DDC boost: drawn full).
    Level(Level, f64),
    Message { summary: String, body: String },
    /// A side bar's sign that a notification came (the popup shows it).
    Marker,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Phase {
    /// Coming in, 0 to 1.
    In(f64),
    Hold,
    /// Going out, 0 to 1.
    Out(f64),
}

struct Current {
    content: Content,
    start: Instant,
    /// Seconds of coming in, holding (from the start, after coming in) and going out.
    dur_in: f64,
    hold: f64,
    dur_out: f64,
}

#[derive(Default)]
pub struct Events {
    current: Option<Current>,
    queue: VecDeque<Content>,
    /// The style the timings were made for.
    kind: Option<Kind>,
    /// Tests: always this event and phase.
    #[cfg(test)]
    pub fixed: Option<(Content, Phase)>,
}

/// Seconds to come in and go out for `content` in `kind`.
fn durations(kind: Kind, content: &Content) -> (f64, f64) {
    match (kind, content) {
        (Kind::Terminal, Content::Message { summary, body }) => {
            let n = (summary.chars().count() + body.chars().count() + 2) as f64;
            ((0.03 * n).min(1.2), (0.015 * n).min(0.6))
        }
        (Kind::Terminal, _) => (0.12, 0.25),
        (_, Content::Marker) => (0.3, 0.3),
        _ => (0.5, 0.45),
    }
}

fn hold_for(content: &Content, busy: bool) -> f64 {
    match content {
        Content::Level(..) => LEVEL_HOLD,
        Content::Marker => MARKER_HOLD,
        Content::Message { .. } if busy => MESSAGE_HOLD_BUSY,
        Content::Message { .. } => MESSAGE_HOLD,
    }
}

pub fn ease(k: f64) -> f64 {
    1.0 - (1.0 - k.clamp(0.0, 1.0)).powi(3)
}

impl Events {
    /// The style the next events are timed for.
    pub fn set_kind(&mut self, kind: Kind) {
        self.kind = Some(kind);
    }

    fn begin(&mut self, content: Content, ui: &Style) {
        let kind = self.kind.unwrap_or(Kind::Prism);
        let (mut a, mut b) = durations(kind, &content);
        if ui.time_scale().is_none() {
            (a, b) = (0.0, 0.0);
        }
        let hold = hold_for(&content, !self.queue.is_empty());
        self.current = Some(Current { content, start: Instant::now(), dur_in: a, hold, dur_out: b });
    }

    /// A volume or brightness change: the level shown updates in place and stays a while.
    pub fn level(&mut self, level: Level, value: f64, ui: &Style) {
        let now = Instant::now();
        if let Some(c) = self.current.as_mut() {
            if let Content::Level(l, v) = &mut c.content {
                let t = now.duration_since(c.start).as_secs_f64();
                // Still coming in or holding: change the value, hold from now.
                if *l == level && t < c.dur_in + c.hold {
                    *v = value;
                    c.hold = (t - c.dur_in).max(0.0) + LEVEL_HOLD;
                    return;
                }
            }
            // A message in the way comes back after the level.
            if let Content::Message { .. } = &c.content {
                let content = c.content.clone();
                self.queue.push_front(content);
            }
        }
        self.begin(Content::Level(level, value), ui);
    }

    /// A notification to show; three or more waiting become one.
    pub fn message(&mut self, content: Content, ui: &Style) {
        if self.current.is_none() {
            self.begin(content, ui);
            return;
        }
        self.queue.push_back(content);
        let waiting = self.queue.iter().filter(|c| matches!(c, Content::Message { .. })).count();
        if waiting >= 3 {
            self.queue.retain(|c| !matches!(c, Content::Message { .. }));
            self.queue.push_back(Content::Message { summary: format!("{waiting} new notifications"), body: String::new() });
        }
        // The one showing makes room sooner.
        if let Some(c) = self.current.as_mut() {
            if matches!(c.content, Content::Message { .. }) {
                c.hold = c.hold.min(MESSAGE_HOLD_BUSY);
            }
        }
    }

    /// What shows now and in which phase, moving on to the next when one has finished. Also
    /// how long until the phase changes (None while it is moving: draw every frame).
    pub fn now(&mut self, kind: Kind, ui: &Style) -> Option<(Content, Phase, Option<Duration>)> {
        self.kind = Some(kind);
        #[cfg(test)]
        if let Some((c, p)) = &self.fixed {
            return Some((c.clone(), *p, None));
        }
        loop {
            let c = self.current.as_ref()?;
            let t = c.start.elapsed().as_secs_f64();
            if t < c.dur_in {
                return Some((c.content.clone(), Phase::In(t / c.dur_in), None));
            }
            let hold_end = c.dur_in + c.hold;
            if t < hold_end {
                return Some((c.content.clone(), Phase::Hold, Some(Duration::from_secs_f64(hold_end - t))));
            }
            if t < hold_end + c.dur_out {
                return Some((c.content.clone(), Phase::Out((t - hold_end) / c.dur_out), None));
            }
            self.current = None;
            let next = self.queue.pop_front()?;
            self.begin(next, ui);
        }
    }
}

// ── How the rest of the bar shows during an event ─────────────────────

/// What of the modules under the event region still shows.
#[derive(Clone, Copy, Debug)]
pub enum Mask {
    Full,
    Hidden,
    /// Only this part.
    Clip(Rect),
    Alpha(f64),
}

/// Where Prism's beam is during a sweep.
fn sweep_at(region: Rect, vertical: bool, k: f64) -> f64 {
    let e = ease(k);
    if vertical { region.y + region.h * e } else { region.x + region.w * e }
}

/// The part of `region` before (`before`) or after position `at` along the bar.
fn part(region: Rect, vertical: bool, at: f64, before: bool) -> Rect {
    match (vertical, before) {
        (false, true) => Rect { w: (at - region.x).max(0.0), ..region },
        (false, false) => Rect { x: at, w: (region.x + region.w - at).max(0.0), ..region },
        (true, true) => Rect { h: (at - region.y).max(0.0), ..region },
        (true, false) => Rect { y: at, h: (region.y + region.h - at).max(0.0), ..region },
    }
}

pub fn mask(kind: Kind, phase: Phase, region: Rect, vertical: bool, covers_modules: bool) -> Mask {
    if !covers_modules {
        return Mask::Full;
    }
    match (kind, phase) {
        (_, Phase::Hold) => Mask::Hidden,
        (Kind::Prism, Phase::In(k)) => Mask::Clip(part(region, vertical, sweep_at(region, vertical, k), false)),
        (Kind::Prism, Phase::Out(k)) => Mask::Clip(part(region, vertical, sweep_at(region, vertical, k), true)),
        (Kind::Constellation, Phase::In(k)) => Mask::Alpha(1.0 - ease(k)),
        (Kind::Constellation, Phase::Out(k)) => Mask::Alpha(ease(k)),
        (Kind::Terminal, _) => Mask::Hidden,
        _ => Mask::Full,
    }
}

// ── Drawing ───────────────────────────────────────────────────────────

fn font<'a>(look: &'a Look, px: f64, bold: bool, color: Rgba) -> TextStyle<'a> {
    TextStyle { family: &look.family, px, bold, color }
}

fn with_alpha(c: Rgba, a: f64) -> Rgba {
    (c.0, c.1, c.2, c.3 * a)
}

fn clip(cr: *mut Cairo, r: Rect) {
    unsafe {
        cairo_rectangle(cr, r.x, r.y, r.w, r.h);
        cairo_clip(cr);
    }
}

fn level_icon(level: Level, value: f64) -> &'static str {
    match level {
        Level::Brightness => ICON_SUN,
        Level::Volume if value <= 0.001 => ICON_MUTED,
        Level::Volume => ICON_SPEAKER,
    }
}

fn message_text(summary: &str, body: &str) -> String {
    let body = body.split_whitespace().collect::<Vec<_>>().join(" ");
    if body.is_empty() { summary.to_string() } else if summary.is_empty() { body } else { format!("{summary}: {body}") }
}

/// Draw the event in `region` (along the bar, across its whole thickness `t`).
#[allow(clippy::too_many_arguments)]
pub fn draw(cr: *mut Cairo, kind: Kind, cfg: &prism_common::config::BarConfig, look: &Look, region: Rect, vertical: bool, content: &Content, phase: Phase) {
    unsafe { cairo_save(cr) };
    clip(cr, region);
    match kind {
        Kind::Prism => prism(cr, look, region, vertical, content, phase),
        Kind::Halftone => halftone(cr, cfg, look, region, vertical, content, phase),
        Kind::Terminal => terminal(cr, look, region, vertical, content, phase),
        Kind::Constellation => constellation(cr, look, region, vertical, content, phase),
        Kind::Classic => {}
    }
    unsafe { cairo_restore(cr) };
}

/// A level's track: `len` long at (x, y) along the bar, filled to `value` with `fill`.
fn track(cr: *mut Cairo, x: f64, y: f64, len: f64, thick: f64, vertical: bool, value: f64, back: Rgba, fill: &dyn Fn(f64, f64, f64, f64)) {
    let v = value.clamp(0.0, 1.0);
    if vertical {
        fill_rounded_rect(cr, x, y, thick, len, thick / 2.0, back);
        fill(x, y + len * (1.0 - v), thick, len * v);
    } else {
        fill_rounded_rect(cr, x, y, len, thick, thick / 2.0, back);
        fill(x, y, len * v, thick);
    }
}

fn spectrum_fill(cr: *mut Cairo, vertical: bool, from: f64, to: f64) -> impl Fn(f64, f64, f64, f64) {
    move |x, y, w, h| {
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        unsafe {
            rounded_rect_path(cr, x, y, w, h, w.min(h) / 2.0);
            let p = if vertical { cairo_pattern_create_linear(0.0, to, 0.0, from) } else { cairo_pattern_create_linear(from, 0.0, to, 0.0) };
            let n = (SPECTRUM.len() - 1) as f64;
            for (i, c) in SPECTRUM.iter().enumerate() {
                cairo_pattern_add_color_stop_rgba(p, i as f64 / n, c.0, c.1, c.2, 0.95);
            }
            cairo_set_source(cr, p);
            cairo_fill(cr);
            cairo_pattern_destroy(p);
        }
    }
}

/// A level laid out along the region: icon, track, number (horizontal) or track and number
/// (vertical). `fill` paints the filled part.
fn level_layout(cr: *mut Cairo, look: &Look, region: Rect, vertical: bool, level: Level, value: f64, back: Rgba, fill: &dyn Fn(f64, f64, f64, f64), text: Rgba) {
    let pct = (value.clamp(0.0, 1.0) * 100.0).round() as i32;
    if vertical {
        let len = (region.h - 40.0).clamp(40.0, 140.0);
        let x = region.x + region.w / 2.0 - 3.0;
        let y = region.y + (region.h - len - 22.0) / 2.0;
        track(cr, x, y, len, 6.0, true, value, back, fill);
        draw_in_box(cr, &pct.to_string(), &font(look, 11.0, true, text), region.x, y + len + 4.0, region.w, 18.0, Align::Center);
    } else {
        let len = (region.w - 110.0).clamp(60.0, 220.0);
        let x0 = region.x + (region.w - (len + 80.0)) / 2.0;
        let cy = region.y + region.h / 2.0;
        crate::svg::draw_path(cr, level_icon(level, value), x0, cy - 9.0, 18.0, text, Some(2.0));
        track(cr, x0 + 30.0, cy - 3.0, len, 6.0, false, value, back, fill);
        draw_in_box(cr, &pct.to_string(), &font(look, 13.0, true, text), x0 + 40.0 + len, region.y, 40.0, region.h, Align::Start);
    }
}

// ── Prism ─────────────────────────────────────────────────────────────

fn prism_beam(cr: *mut Cairo, region: Rect, vertical: bool, at: f64, dir: f64) {
    unsafe {
        cairo_save(cr);
        cairo_set_operator(cr, OPERATOR_ADD);
    }
    for (i, c) in SPECTRUM.iter().enumerate() {
        let off = -dir * (i as f64 + 1.0) * 5.0;
        let (x, y, w, h) = if vertical { (region.x + 2.0, at + off - 7.0, region.w - 4.0, 10.0) } else { (at + off - 7.0, region.y + 3.0, 10.0, region.h - 6.0) };
        fill_rounded_rect(cr, x, y, w, h, 3.0, (c.0, c.1, c.2, 0.5));
    }
    let (x, y, w, h) = if vertical { (region.x + 2.0, at - 2.0, region.w - 4.0, 4.0) } else { (at - 2.0, region.y + 2.0, 4.0, region.h - 4.0) };
    fill_rounded_rect(cr, x, y, w, h, 2.0, (1.0, 1.0, 1.0, 0.95));
    let (cx, cy) = if vertical { (region.x + region.w / 2.0, at) } else { (at, region.y + region.h / 2.0) };
    unsafe {
        cairo_arc(cr, cx, cy, 28.0, 0.0, 2.0 * PI);
        let p = cairo_pattern_create_radial(cx, cy, 0.0, cx, cy, 28.0);
        cairo_pattern_add_color_stop_rgba(p, 0.0, 1.0, 1.0, 1.0, 0.3);
        cairo_pattern_add_color_stop_rgba(p, 1.0, 1.0, 1.0, 1.0, 0.0);
        cairo_set_source(cr, p);
        cairo_fill(cr);
        cairo_pattern_destroy(p);
        cairo_restore(cr);
    }
}

fn prism(cr: *mut Cairo, look: &Look, region: Rect, vertical: bool, content: &Content, phase: Phase) {
    // The event shows behind the first sweep and in front of the second.
    let (shown, beam) = match phase {
        Phase::In(k) => (part(region, vertical, sweep_at(region, vertical, k), true), Some(sweep_at(region, vertical, k))),
        Phase::Hold => (region, None),
        Phase::Out(k) => (part(region, vertical, sweep_at(region, vertical, k), false), Some(sweep_at(region, vertical, k))),
    };
    unsafe { cairo_save(cr) };
    clip(cr, shown);
    match content {
        Content::Level(level, value) => {
            let from = if vertical { region.y } else { region.x };
            let to = if vertical { region.y + region.h } else { region.x + region.w };
            let fill = spectrum_fill(cr, vertical, from, to);
            level_layout(cr, look, region, vertical, *level, *value, with_alpha(look.fg, 0.18), &fill, look.fg);
        }
        Content::Message { summary, body } => {
            draw_in_box(cr, &message_text(summary, body), &font(look, 13.0, false, look.fg), region.x + 12.0, region.y, region.w - 24.0, region.h, Align::Center);
        }
        Content::Marker => {
            let s = 18.0;
            crate::svg::draw_path(cr, ICON_MAIL, region.x + (region.w - s) / 2.0, region.y + (region.h - s) / 2.0, s, look.fg, Some(2.0));
        }
    }
    unsafe { cairo_restore(cr) };
    if let Some(at) = beam {
        prism_beam(cr, region, vertical, at, 1.0);
        crate::ui::keep_animating();
    }
}

// ── Halftone ──────────────────────────────────────────────────────────

const COMIC_YELLOW: Rgba = (1.0, 0.86, 0.3, 1.0);

/// A starburst `r1` (points) / `r2` (dips) around (cx, cy), stretched along the bar.
fn burst(cr: *mut Cairo, cx: f64, cy: f64, r1: f64, r2: f64, n: usize, fill: Rgba) {
    unsafe {
        for k in 0..n * 2 {
            let a = k as f64 * PI / n as f64;
            let r = if k % 2 == 0 { r1 } else { r2 };
            let (x, y) = (cx + a.cos() * r * 1.5, cy + a.sin() * r);
            if k == 0 { cairo_move_to(cr, x, y) } else { cairo_line_to(cr, x, y) }
        }
        cairo_close_path(cr);
        cairo_set_source_rgba(cr, fill.0, fill.1, fill.2, fill.3);
        cairo_fill_preserve(cr);
        cairo_set_source_rgba(cr, INK.0, INK.1, INK.2, 1.0);
        cairo_set_line_width(cr, 2.0);
        cairo_stroke(cr);
    }
}

fn halftone(cr: *mut Cairo, cfg: &prism_common::config::BarConfig, look: &Look, region: Rect, vertical: bool, content: &Content, phase: Phase) {
    // The panel slides in from the far end and leaves past the near one.
    let (len, at) = if vertical { (region.h, region.y) } else { (region.w, region.x) };
    let shift = match phase {
        Phase::In(k) => len * (1.0 - ease(k)),
        Phase::Hold => 0.0,
        Phase::Out(k) => -len * ease(k),
    };
    let p = if vertical { Rect { y: at + shift + 2.0, h: len - 4.0, x: region.x + 4.0, w: region.w - 8.0 } } else { Rect { x: at + shift + 2.0, w: len - 4.0, y: region.y + 4.0, h: region.h - 8.0 } };
    let strong = bar_looks::halftone_strong(look);
    let paper = if matches!(content, Content::Message { .. }) { COMIC_YELLOW } else { look.card };
    unsafe {
        cairo_rectangle(cr, p.x, p.y, p.w, p.h);
        cairo_set_source_rgba(cr, paper.0, paper.1, paper.2, 1.0);
        cairo_fill(cr);
        cairo_rectangle(cr, p.x, p.y, p.w, p.h);
        cairo_set_source_rgba(cr, INK.0, INK.1, INK.2, 1.0);
        cairo_set_line_width(cr, 2.5);
        cairo_stroke(cr);
    }
    let effects = cfg.halftone_effects;
    match content {
        Content::Level(level, value) => {
            let pct = (value.clamp(0.0, 1.0) * 100.0).round() as i32;
            let n = 10;
            let lit = (value.clamp(0.0, 1.0) * n as f64).round() as usize;
            if vertical {
                let block = ((p.h - 30.0) / n as f64).min(12.0);
                let y0 = p.y + (p.h - 24.0 - block * n as f64) / 2.0;
                for i in 0..n {
                    let y = y0 + (n - 1 - i) as f64 * block;
                    let r = Rect { x: p.x + 6.0, y: y + 1.0, w: p.w - 12.0, h: block - 2.0 };
                    fill_rounded_rect(cr, r.x, r.y, r.w, r.h, 0.0, if i < lit { strong } else { look.card });
                    stroke_rounded_rect(cr, r.x, r.y, r.w, r.h, 0.0, INK, 1.4);
                }
                draw_in_box(cr, &pct.to_string(), &font(look, 12.0, true, INK), p.x, y0 + block * n as f64 + 2.0, p.w, 20.0, Align::Center);
            } else {
                let cy = p.y + p.h / 2.0;
                let mut x = p.x + 10.0;
                if effects {
                    burst(cr, x + 28.0, cy, 15.0, 9.0, 9, COMIC_YELLOW);
                    let word = if *level == Level::Volume { "CLICK!" } else { "FLICK!" };
                    draw_in_box(cr, word, &font(look, 9.0, true, strong), x, p.y, 56.0, p.h, Align::Center);
                    x += 64.0;
                } else {
                    crate::svg::draw_path(cr, level_icon(*level, *value), x, cy - 9.0, 18.0, INK, Some(2.0));
                    x += 28.0;
                }
                let block = ((p.x + p.w - x - 50.0) / n as f64).min(22.0);
                for i in 0..n {
                    let r = Rect { x: x + i as f64 * block, y: p.y + 6.0, w: block - 5.0, h: p.h - 12.0 };
                    fill_rounded_rect(cr, r.x, r.y, r.w, r.h, 0.0, if i < lit { strong } else { look.card });
                    stroke_rounded_rect(cr, r.x, r.y, r.w, r.h, 0.0, INK, 1.6);
                }
                draw_in_box(cr, &pct.to_string(), &font(look, 15.0, true, INK), x + n as f64 * block + 2.0, p.y, 44.0, p.h, Align::Start);
            }
        }
        Content::Message { summary, body } => {
            let cy = p.y + p.h / 2.0;
            let r = (p.h / 2.0 - 3.0).max(6.0);
            let initial: String = summary.chars().next().unwrap_or('!').to_uppercase().collect();
            fill_circle(cr, p.x + 8.0 + r, cy, r, strong);
            stroke_circle(cr, p.x + 8.0 + r, cy, r, INK, 2.0);
            draw_in_box(cr, &initial, &font(look, 11.0, true, look.card), p.x + 8.0, p.y, 2.0 * r, p.h, Align::Center);
            // Speech bubble with its tail toward the face.
            let bx = p.x + 2.0 * r + 22.0;
            let tail = if effects { 70.0 } else { 10.0 };
            let bw = (p.x + p.w - bx - tail).max(40.0);
            fill_rounded_rect(cr, bx, p.y + 3.0, bw, p.h - 6.0, (p.h - 6.0) / 2.0, (1.0, 1.0, 1.0, 1.0));
            stroke_rounded_rect(cr, bx, p.y + 3.0, bw, p.h - 6.0, (p.h - 6.0) / 2.0, INK, 2.0);
            unsafe {
                cairo_move_to(cr, bx + 3.0, cy + 1.0);
                cairo_line_to(cr, bx - 9.0, cy + 6.0);
                cairo_line_to(cr, bx + 5.0, cy + 6.0);
                cairo_set_source_rgba(cr, 1.0, 1.0, 1.0, 1.0);
                cairo_fill(cr);
            }
            draw_in_box(cr, &message_text(summary, body).to_uppercase(), &font(look, 11.0, true, INK), bx + 12.0, p.y, bw - 22.0, p.h, Align::Start);
            if effects && phase == Phase::Hold {
                burst(cr, p.x + p.w - 34.0, cy, 14.0, 8.0, 10, COMIC_YELLOW);
                draw_in_box(cr, "POW!", &font(look, 9.0, true, strong), p.x + p.w - 62.0, p.y, 56.0, p.h, Align::Center);
            }
        }
        Content::Marker => {
            let (cx, cy) = (p.x + p.w / 2.0, p.y + p.h / 2.0);
            burst(cr, cx, cy, 11.0, 6.0, 8, COMIC_YELLOW);
            draw_in_box(cr, "!", &font(look, 13.0, true, strong), p.x, p.y, p.w, p.h, Align::Center);
        }
    }
    // Speed lines behind the panel coming in.
    if effects && !vertical && matches!(phase, Phase::In(_)) {
        let x = p.x + p.w + 6.0;
        unsafe {
            for k in 0..5 {
                let y = p.y + 3.0 + k as f64 * (p.h - 6.0) / 4.0;
                cairo_move_to(cr, x + k as f64 * 3.0, y);
                cairo_line_to(cr, x + 34.0 + k as f64 * 4.0, y);
            }
            cairo_set_source_rgba(cr, INK.0, INK.1, INK.2, 1.0);
            cairo_set_line_width(cr, 1.6);
            cairo_stroke(cr);
        }
    }
    if phase != Phase::Hold {
        crate::ui::keep_animating();
    }
}

// ── Terminal ──────────────────────────────────────────────────────────

fn terminal(cr: *mut Cairo, look: &Look, region: Rect, vertical: bool, content: &Content, phase: Phase) {
    let accent = look.primary;
    let fg = look.fg;
    let cy = region.y + region.h / 2.0;
    match content {
        Content::Level(level, value) if vertical => {
            let n = 10;
            let lit = (value.clamp(0.0, 1.0) * n as f64).round() as usize;
            let block = ((region.h - 30.0) / n as f64).min(10.0);
            let y0 = region.y + (region.h - 22.0 - block * n as f64) / 2.0;
            for i in 0..n {
                let y = y0 + (n - 1 - i) as f64 * block;
                fill_rounded_rect(cr, region.x + region.w / 2.0 - 6.0, y + 1.0, 12.0, block - 2.0, 1.0, with_alpha(fg, if i < lit { 0.95 } else { 0.18 }));
            }
            let pct = (value.clamp(0.0, 1.0) * 100.0).round() as i32;
            draw_in_box(cr, &pct.to_string(), &font(look, 11.0, true, fg), region.x, y0 + block * n as f64 + 2.0, region.w, 18.0, Align::Center);
            let _ = level;
        }
        Content::Level(level, value) => {
            let n = 10;
            let lit = (value.clamp(0.0, 1.0) * n as f64).round() as usize;
            let name = if *level == Level::Volume { "vol" } else { "bri" };
            let line = format!("{name} [{}{}] {}%", "\u{2588}".repeat(lit), "\u{2591}".repeat(n - lit), (value.clamp(0.0, 1.0) * 100.0).round() as i32);
            // Deleted from the end while going out.
            let shown = match phase {
                Phase::Out(k) => line.chars().take(((1.0 - k) * line.chars().count() as f64) as usize).collect(),
                _ => line,
            };
            let w = draw_prompt_line(cr, look, region, &shown, accent);
            fill_rounded_rect(cr, region.x + 14.0 + w + 2.0, cy - 8.0, 8.0, 16.0, 1.0, with_alpha(fg, 0.9));
        }
        Content::Message { summary, body } => {
            let text = message_text(summary, body).to_lowercase();
            let n = text.chars().count() as f64;
            let shown: String = match phase {
                Phase::In(k) => text.chars().take((k * n).ceil() as usize).collect(),
                Phase::Hold => text,
                Phase::Out(k) => text.chars().take(((1.0 - k) * n) as usize).collect(),
            };
            let w = draw_prompt_line(cr, look, region, &shown, accent);
            fill_rounded_rect(cr, region.x + 14.0 + w + 2.0, cy - 8.0, 8.0, 16.0, 1.0, with_alpha(fg, 0.9));
        }
        Content::Marker => {
            let alpha = match phase {
                Phase::In(k) => k,
                Phase::Hold => 1.0,
                Phase::Out(k) => 1.0 - k,
            };
            draw_in_box(cr, "\u{2709}", &font(look, 15.0, true, with_alpha(fg, alpha)), region.x, region.y, region.w, region.h, Align::Center);
        }
    }
    if phase != Phase::Hold {
        crate::ui::keep_animating();
    }
}

/// `❯ text` from the region's start, clipped to it; returns the text's width.
fn draw_prompt_line(cr: *mut Cairo, look: &Look, region: Rect, text: &str, accent: Rgba) -> f64 {
    draw_in_box(cr, "\u{276f}", &font(look, 13.0, true, accent), region.x, region.y, 14.0, region.h, Align::Start);
    let st = font(look, 13.0, false, look.fg);
    let w = measure(cr, text, &st).0.min(region.w - 30.0);
    draw_in_box(cr, text, &st, region.x + 16.0, region.y, region.w - 30.0, region.h, Align::Start);
    w
}

// ── Constellation ─────────────────────────────────────────────────────

/// A tiny pseudo-random number for sparkles from `i` and `seed`.
fn hash(i: u64, seed: u64) -> f64 {
    let mut x = i.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ seed.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^= x >> 31;
    x = x.wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^= x >> 29;
    (x >> 11) as f64 / (1u64 << 53) as f64
}

fn constellation(cr: *mut Cairo, look: &Look, region: Rect, vertical: bool, content: &Content, phase: Phase) {
    let cy = region.y + region.h / 2.0;
    match content {
        Content::Level(_, value) => {
            let n = if vertical { 9 } else { 12 };
            let shown = match phase {
                Phase::In(k) => ease(k),
                Phase::Hold => 1.0,
                Phase::Out(k) => 1.0 - ease(k),
            };
            let lit = (value.clamp(0.0, 1.0) * n as f64).round() as usize;
            let pts: Vec<(f64, f64)> = (0..n)
                .map(|i| {
                    let k = i as f64 / (n - 1) as f64;
                    if vertical {
                        let len = (region.h - 40.0).clamp(40.0, 140.0);
                        let y0 = region.y + (region.h - len - 22.0) / 2.0;
                        (region.x + region.w * (0.3 + 0.4 * k), y0 + len * (1.0 - k))
                    } else {
                        let len = (region.w - 70.0).clamp(80.0, 260.0);
                        let x0 = region.x + (region.w - len - 40.0) / 2.0;
                        (x0 + len * k, region.y + region.h - 8.0 - (region.h - 16.0) * k)
                    }
                })
                .collect();
            let visible = (shown * n as f64).ceil() as usize;
            for i in 1..visible.min(n) {
                unsafe {
                    cairo_move_to(cr, pts[i - 1].0, pts[i - 1].1);
                    cairo_line_to(cr, pts[i].0, pts[i].1);
                    cairo_set_source_rgba(cr, 1.0, 0.85, 0.9, if i < lit { 0.45 } else { 0.12 });
                    cairo_set_line_width(cr, 1.0);
                    cairo_stroke(cr);
                }
            }
            for (i, (x, y)) in pts.iter().enumerate().take(visible) {
                let on = i < lit;
                bar_looks::star(cr, *x, *y, if on { 1.8 } else { 1.0 }, if on { 1.0 } else { 0.35 }, if on && i + 1 == lit { 7.0 } else { 0.0 });
            }
            let pct = (value.clamp(0.0, 1.0) * 100.0).round() as i32;
            let last = pts[n - 1];
            let text = font(look, 12.0, true, with_alpha(look.fg, shown));
            if vertical {
                draw_in_box(cr, &pct.to_string(), &text, region.x, pts[0].1 + 6.0, region.w, 18.0, Align::Center);
            } else {
                draw_in_box(cr, &pct.to_string(), &text, last.0 + 10.0, region.y, 40.0, region.h, Align::Start);
            }
        }
        Content::Message { summary, body } => {
            let text = message_text(summary, body);
            let st = font(look, 13.0, false, look.fg);
            let tw = measure(cr, &text, &st).0.min(region.w - 24.0);
            let (tx, tr) = (region.x + (region.w - tw) / 2.0, region.x + (region.w + tw) / 2.0);
            match phase {
                Phase::In(k) => {
                    // A shooting star crosses and the words appear behind it.
                    let head = region.x + (region.w) * ease(k);
                    unsafe { cairo_save(cr) };
                    clip(cr, Rect { w: (head - region.x).max(0.0), ..region });
                    draw_in_box(cr, &text, &st, tx, region.y, tw + 2.0, region.h, Align::Start);
                    unsafe { cairo_restore(cr) };
                    for i in 0..18 {
                        let x = head - hash(i, 1) * 90.0;
                        let y = cy + (hash(i, 2) - 0.5) * region.h * 0.6;
                        bar_looks::star(cr, x, y, 0.6, 0.3 + 0.6 * hash(i, 3), 0.0);
                    }
                    unsafe {
                        cairo_move_to(cr, head - 160.0, cy + 6.0);
                        cairo_line_to(cr, head, cy - 1.0);
                        let p = cairo_pattern_create_linear(head - 160.0, 0.0, head, 0.0);
                        cairo_pattern_add_color_stop_rgba(p, 0.0, 1.0, 1.0, 1.0, 0.0);
                        cairo_pattern_add_color_stop_rgba(p, 1.0, 1.0, 1.0, 1.0, 0.8);
                        cairo_set_source(cr, p);
                        cairo_set_line_width(cr, 1.4);
                        cairo_stroke(cr);
                        cairo_pattern_destroy(p);
                    }
                    bar_looks::star(cr, head, cy - 1.0, 2.0, 1.0, 12.0);
                }
                Phase::Hold => {
                    draw_in_box(cr, &text, &st, tx, region.y, tw + 2.0, region.h, Align::Start);
                }
                Phase::Out(k) => {
                    // The words drift apart into stardust.
                    let e = ease(k);
                    draw_in_box(cr, &text, &font(look, 13.0, false, with_alpha(look.fg, 1.0 - e)), tx, region.y - 3.0 * e, tw + 2.0, region.h, Align::Start);
                    let n = (tw / 3.0) as u64;
                    for i in 0..n {
                        let x = tx + hash(i, 4) * (tr - tx) + (hash(i, 5) - 0.5) * 20.0 * e;
                        let y = cy + (hash(i, 6) - 0.5) * 12.0 - 10.0 * e * hash(i, 7);
                        bar_looks::star(cr, x, y, 0.6, (1.0 - e) * (0.4 + 0.6 * hash(i, 8)), 0.0);
                    }
                }
            }
        }
        Content::Marker => {
            let a = match phase {
                Phase::In(k) => k,
                Phase::Hold => 1.0,
                Phase::Out(k) => 1.0 - k,
            };
            let twinkle = 0.75 + 0.25 * (crate::desktop::widgets::LocalTime::now().millis as f64 / 1000.0 * 2.0 * PI).sin();
            bar_looks::star(cr, region.x + region.w / 2.0, cy, 2.4, a, 14.0 * twinkle);
            crate::ui::keep_animating();
        }
    }
    if phase != Phase::Hold {
        crate::ui::keep_animating();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ui() -> Style {
        let cfg = prism_common::Config::default();
        Style::new(&cfg, &prism_common::Theme::default())
    }

    fn msg(s: &str) -> Content {
        Content::Message { summary: s.into(), body: String::new() }
    }

    #[test]
    fn three_waiting_messages_become_one() {
        let ui = ui();
        let mut e = Events::default();
        e.message(msg("a"), &ui);
        for s in ["b", "c", "d"] {
            e.message(msg(s), &ui);
        }
        assert_eq!(e.queue.len(), 1);
        assert_eq!(e.queue[0], msg("3 new notifications"));
        assert!(matches!(e.now(Kind::Prism, &ui), Some((Content::Message { .. }, Phase::In(_), _))));
    }

    #[test]
    fn a_level_updates_in_place_and_puts_a_message_back() {
        let ui = ui();
        let mut e = Events::default();
        e.message(msg("hello"), &ui);
        e.level(Level::Volume, 0.4, &ui);
        e.level(Level::Volume, 0.6, &ui);
        assert_eq!(e.queue.len(), 1);
        let (c, _, _) = e.now(Kind::Prism, &ui).unwrap();
        assert_eq!(c, Content::Level(Level::Volume, 0.6));
    }
}
