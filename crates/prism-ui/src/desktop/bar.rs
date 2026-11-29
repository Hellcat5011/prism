// ─────────────────────────────────────────────────────────────────────────
// desktop/bar.rs — the bar's layout and modules
//
// Three sections (left, center, right) of modules along a screen edge. On a
// left or right edge the same modules stack vertically. Draws in surface
// coordinates and returns hit regions; panel.rs owns the surface and input.
// ─────────────────────────────────────────────────────────────────────────

use prism_common::config::BarConfig;

use std::time::{Duration, Instant};

use crate::cairo_backend::*;
use crate::ui::{Fades, SpringValue, Style};

use super::bar_events::{self, Mask};
use super::bar_looks::{self, Kind};

use super::dbus::{MediaState, TrayItem};
use super::layout::Rect;
use super::panel::PanelHit;
use super::sysmon::Stats;
use super::text::{draw_in_box, measure, Align, TextStyle};
use super::widgets::{LocalTime, Look, Rgba, TrayIcon};
use super::windows::WorkspaceView;

const ICON_BELL: &str = "M6 8a6 6 0 0 1 12 0c0 7 3 9 3 9H3s3-2 3-9 M10.3 21a1.94 1.94 0 0 0 3.4 0";
const ICON_POWER: &str = "M12 2v10 M18.4 6.6a9 9 0 1 1-12.77.04";
const ICON_CPU: &str = "M6 6h12v12H6Z M9 9h6v6H9Z M9 2v2 M15 2v2 M9 20v2 M15 20v2 M2 9h2 M2 15h2 M20 9h2 M20 15h2";
const ICON_MEMORY: &str = "M3 7h18v9H3Z M7 11v2 M12 11v2 M17 11v2 M6 16v3 M18 16v3";
const ICON_PACKAGE: &str = "M16.5 9.4 7.55 4.24M21 16V8a2 2 0 0 0-1-1.73l-7-4a2 2 0 0 0-2 0l-7 4A2 2 0 0 0 3 8v8a2 2 0 0 0 1 1.73l7 4a2 2 0 0 0 2 0l7-4A2 2 0 0 0 21 16zM3.27 6.96 12 12.01l8.73-5.05M12 22.08V12";
const ICON_TEMPERATURE: &str = "M14 14.76V5a2 2 0 0 0-4 0v9.76a4 4 0 1 0 4 0Z";
// Filled.
const ICON_PREVIOUS: &str = "M19 5v14L8 12Z M5 5h2v14H5Z";
const ICON_NEXT: &str = "M5 5v14l11-7Z M17 5h2v14h-2Z";
const ICON_PLAY: &str = "M7 4v16l13-8Z";
const ICON_PAUSE: &str = "M7 4h4v16H7Z M13 4h4v16h-4Z";

/// Space between modules, and from the bar's ends to the first and last module.
const MODULE_GAP: f64 = 6.0;
const END_PAD: f64 = 8.0;
/// Longest media title on a horizontal bar.
const TITLE_MAX: f64 = 220.0;
/// The active workspace's marker gliding between workspaces.
const SPRING_GLIDE: (f64, f64) = (0.32, 0.82);

/// The bar's styles as (label, value), in Settings' order.
pub const STYLES: [(&str, &str); 5] = [("Classic", "classic"), ("Prism", "prism"), ("Halftone", "halftone"), ("Terminal", "terminal"), ("Constellation", "constellation")];

#[derive(Default)]
pub struct BarState {
    pub fades: Fades<PanelHit>,
    glide: Option<SpringValue>,
    /// Accumulated wheel movement over the workspaces.
    pub wheel: f64,
    /// The clock text last drawn, to redraw when it changes.
    pub clock: String,
    pub looks: bar_looks::LooksState,
    /// Volume, brightness and notifications shown on the bar.
    pub events: bar_events::Events,
    pub hide: Hide,
    /// The bar's size and corner radius as last drawn.
    shape: (f64, f64, f64),
    /// When the bar must be drawn again for something timed (a blinking cursor, a shooting
    /// star), set by each draw.
    pub wake: Option<Instant>,
}

/// Auto-hide: where the bar is on its slide and why.
pub struct Hide {
    /// 0 on screen, 1 hidden.
    pub offset: SpringValue,
    /// The pointer is on the bar or on the strip along its screen edge.
    pub hovered: bool,
    hide_at: Option<Instant>,
}

impl Default for Hide {
    fn default() -> Self {
        Hide { offset: SpringValue::new(0.0), hovered: false, hide_at: None }
    }
}

impl Hide {
    /// Head for shown or hidden; returns how long until the next decision is due.
    pub fn update(&mut self, autohide: bool, menu_open: bool, style: &Style) -> Option<Duration> {
        if !autohide || self.hovered || menu_open {
            self.hide_at = None;
            if self.offset.target() != 0.0 {
                self.offset.set(0.0, super::dock::SPRING_SLIDE, style);
            }
            return None;
        }
        if self.offset.target() == 1.0 {
            return None;
        }
        let now = Instant::now();
        let at = *self.hide_at.get_or_insert(now + super::dock::HIDE_DELAY);
        if now >= at {
            self.hide_at = None;
            self.offset.set(1.0, super::dock::SPRING_SLIDE, style);
            return None;
        }
        Some(at - now)
    }

    /// Off screen, or on its way there.
    pub fn hidden(&self) -> bool {
        self.offset.target() == 1.0 || self.offset.value() > 0.5
    }
}

impl BarState {
    pub fn wake_in(&mut self, d: Duration) {
        let at = Instant::now() + d;
        self.wake = Some(self.wake.map_or(at, |w| w.min(at)));
    }
}

/// What the modules show.
pub struct BarView<'a> {
    pub cfg: &'a BarConfig,
    pub look: &'a Look,
    pub style: &'a Style,
    pub workspaces: &'a [WorkspaceView],
    pub tray: &'a [TrayItem],
    pub tray_icons: &'a [TrayIcon],
    pub media: Option<&'a MediaState>,
    pub stats: Stats,
    pub updates: Option<super::updates::Updates>,
    pub now: &'a LocalTime,
    pub hover: Option<PanelHit>,
}

pub fn is_vertical(cfg: &BarConfig) -> bool {
    matches!(cfg.position.as_str(), "left" | "right")
}

/// The text of the clock module on a horizontal bar.
pub fn clock_text(cfg: &BarConfig, now: &LocalTime) -> String {
    let time = now.format(&cfg.clock_format);
    if cfg.clock_date {
        format!("{}  {}", now.format("%a %d %b"), time)
    } else {
        time
    }
}

/// Whether the clock shows seconds and so changes every second.
pub fn clock_ticks(cfg: &BarConfig) -> bool {
    ["%S", "%s", "%T", "%r", "%X", "%c"].iter().any(|f| cfg.clock_format.contains(f))
}

fn shown_workspaces<'a>(view: &BarView<'a>) -> Vec<&'a WorkspaceView> {
    view.workspaces.iter().filter(|w| !view.cfg.workspace_hide_empty || w.occupied || w.active).collect()
}

fn stat_count(cfg: &BarConfig) -> usize {
    [cfg.sysmon_cpu, cfg.sysmon_memory, cfg.sysmon_temperature].iter().filter(|on| **on).count()
}

/// Size of one clickable place in the bar.
fn cell(t: f64) -> f64 {
    (t * 0.76).round()
}

fn workspace_cell(cfg: &BarConfig, kind: Kind, t: f64) -> f64 {
    match kind {
        Kind::Classic if cfg.workspace_style != "numbers" => (t * 0.52).round(),
        Kind::Constellation => (t * 0.9).round(),
        _ => cell(t),
    }
}

/// Length of each shown workspace's place along the bar.
fn workspace_sizes(cr: *mut Cairo, v: &BarView, list: &[&WorkspaceView], vertical: bool, t: f64) -> Vec<f64> {
    let kind = Kind::of(v.cfg);
    match kind {
        Kind::Terminal if !vertical => list
            .iter()
            .enumerate()
            .map(|(i, w)| measure(cr, &bar_looks::terminal_label(v.cfg, i, &w.name, true, false), &font(v.look, 13.0, true, v.look.fg)).0.ceil() + 14.0)
            .collect(),
        _ => vec![workspace_cell(v.cfg, kind, t); list.len()],
    }
}

/// The clock's text on a horizontal bar, as the style writes it.
fn clock_label(v: &BarView) -> String {
    let text = clock_text(v.cfg, v.now);
    if Kind::of(v.cfg) == Kind::Halftone { text.to_uppercase() } else { text }
}

fn clock_px(kind: Kind) -> f64 {
    match kind {
        Kind::Halftone => 15.0,
        Kind::Terminal => 13.0,
        _ => 14.0,
    }
}

/// Constellation's moon beside the clock.
fn shows_moon(v: &BarView, vertical: bool) -> bool {
    Kind::of(v.cfg) == Kind::Constellation && v.cfg.constellation_moon && !vertical
}

/// Terminal's system monitor as one line of text.
fn terminal_sysmon(v: &BarView) -> String {
    let mut parts = Vec::new();
    if v.cfg.sysmon_cpu {
        parts.push(format!("cpu {}%", v.stats.cpu));
    }
    if v.cfg.sysmon_memory {
        parts.push(format!("mem {}%", v.stats.memory));
    }
    if v.cfg.sysmon_temperature {
        parts.push(v.stats.temperature.map_or_else(|| "tmp \u{2014}".to_string(), |t| format!("tmp {t}\u{b0}")));
    }
    parts.join("  ")
}

fn font<'a>(look: &'a Look, px: f64, bold: bool, color: Rgba) -> TextStyle<'a> {
    TextStyle { family: &look.family, px, bold, color }
}

/// Length of a module along the bar; 0 when it has nothing to show.
fn module_len(cr: *mut Cairo, id: &str, v: &BarView, vertical: bool, t: f64) -> f64 {
    let kind = Kind::of(v.cfg);
    match id {
        "workspaces" => workspace_sizes(cr, v, &shown_workspaces(v), vertical, t).iter().sum(),
        "clock" if vertical => 44.0,
        "clock" => {
            let moon = if shows_moon(v, vertical) { 24.0 } else { 0.0 };
            measure(cr, &clock_label(v), &font(v.look, clock_px(kind), true, v.look.fg)).0.ceil() + 16.0 + moon
        }
        "launcher" if kind == Kind::Terminal && !vertical => bar_looks::terminal_prompt_len(cr, v.look, &v.cfg.terminal_prompt, t),
        "sysmon" if stat_count(v.cfg) == 0 => 0.0,
        "sysmon" if kind == Kind::Terminal && !vertical => measure(cr, &terminal_sysmon(v), &font(v.look, 13.0, false, v.look.fg)).0.ceil() + 12.0,
        "sysmon" if vertical => stat_count(v.cfg) as f64 * 38.0,
        "sysmon" => stat_count(v.cfg) as f64 * 62.0,
        "tray" => v.tray.len() as f64 * cell(t),
        "mpris" => match v.media {
            None => 0.0,
            Some(_) if vertical => cell(t),
            Some(m) => {
                let title = if v.cfg.media_title { measure(cr, &media_text(m), &font(v.look, 13.0, false, v.look.fg)).0.ceil().min(TITLE_MAX) + 10.0 } else { 0.0 };
                title + 3.0 * cell(t)
            }
        },
        "updates" => match v.updates.map(|u| u.total()) {
            None | Some(0) => 0.0,
            Some(_) if vertical => cell(t),
            Some(n) => cell(t) + measure(cr, &n.to_string(), &font(v.look, 13.0, true, v.look.fg)).0.ceil() + 8.0,
        },
        "launcher" | "notifications" | "power" => cell(t),
        _ => 0.0,
    }
}

fn media_text(m: &MediaState) -> String {
    if m.artist.is_empty() { m.title.clone() } else { format!("{} \u{2014} {}", m.title, m.artist) }
}

/// Where each section starts along a bar of length `total`. The center section stays in the
/// middle unless a side section needs its place.
fn arrange(left: f64, center: f64, right: f64, total: f64) -> (f64, f64, f64) {
    let start = END_PAD;
    let end = total - END_PAD - right;
    let low = start + left + if left > 0.0 { MODULE_GAP } else { 0.0 };
    let high = end - center - if right > 0.0 { MODULE_GAP } else { 0.0 };
    let middle = (total - center) / 2.0;
    let mid = if high >= low { middle.clamp(low, high) } else { low };
    (start, mid, end)
}

/// Rectangle `len` long at `pos` along the bar, across its whole thickness.
fn along(vertical: bool, pos: f64, len: f64, t: f64) -> Rect {
    if vertical {
        Rect { x: 0.0, y: pos, w: t, h: len }
    } else {
        Rect { x: pos, y: 0.0, w: len, h: t }
    }
}

/// A square of side `size` centered in `r`.
fn centered(r: Rect, size: f64) -> Rect {
    Rect { x: r.x + (r.w - size) / 2.0, y: r.y + (r.h - size) / 2.0, w: size, h: size }
}

fn draw_hover(cr: *mut Cairo, r: Rect, level: f64, look: &Look) {
    if level > 0.0 {
        let radius = r.w.min(r.h) / 2.0;
        fill_rounded_rect(cr, r.x, r.y, r.w, r.h, radius.min(10.0), (look.fg.0, look.fg.1, look.fg.2, 0.14 * level));
    }
}

/// A round button with an icon.
fn icon_button(cr: *mut Cairo, r: Rect, hit: PanelHit, icon: &str, filled: bool, v: &BarView, st: &mut BarState, hits: &mut Vec<(PanelHit, Rect)>) {
    let b = centered(r, r.w.min(r.h));
    let level = st.fades.level(hit, v.hover == Some(hit), v.style);
    draw_hover(cr, b, level, v.look);
    let i = (b.w * 0.56).round();
    crate::svg::draw_path(cr, icon, b.x + (b.w - i) / 2.0, b.y + (b.h - i) / 2.0, i, v.look.fg, if filled { None } else { Some(2.0) });
    hits.push((hit, b));
}

/// The launcher button shows the Prism logo mark instead of a monochrome glyph.
fn logo_button(cr: *mut Cairo, r: Rect, v: &BarView, st: &mut BarState, hits: &mut Vec<(PanelHit, Rect)>) {
    let hit = PanelHit::Launcher;
    let b = centered(r, r.w.min(r.h));
    let level = st.fades.level(hit, v.hover == Some(hit), v.style);
    draw_hover(cr, b, level, v.look);
    let i = (b.w * 0.6).round();
    crate::svg::draw_logo(cr, b.x + (b.w - i) / 2.0, b.y + (b.h - i) / 2.0, i);
    hits.push((hit, b));
}

/// Place `len` long at `pos` along the bar, `cross` wide across it, centred.
fn place_rect(vertical: bool, pos: f64, len: f64, cross: f64, t: f64) -> Rect {
    if vertical {
        Rect { x: (t - cross) / 2.0, y: pos, w: cross, h: len }
    } else {
        Rect { x: pos, y: (t - cross) / 2.0, w: len, h: cross }
    }
}

fn lerp_rect(a: Rect, b: Rect, k: f64) -> Rect {
    Rect { x: a.x + (b.x - a.x) * k, y: a.y + (b.y - a.y) * k, w: a.w + (b.w - a.w) * k, h: a.h + (b.h - a.h) * k }
}

fn draw_workspaces(cr: *mut Cairo, r: Rect, vertical: bool, t: f64, v: &BarView, st: &mut BarState, hits: &mut Vec<(PanelHit, Rect)>) {
    let kind = Kind::of(v.cfg);
    let list = shown_workspaces(v);
    if list.is_empty() {
        return;
    }
    let sizes = workspace_sizes(cr, v, &list, vertical, t);
    let mut pos = if vertical { r.y } else { r.x };
    let places: Vec<Rect> = sizes
        .iter()
        .map(|len| {
            let cross = if kind == Kind::Classic { *len } else { cell(t) };
            let p = place_rect(vertical, pos, *len, cross, t);
            pos += len;
            p
        })
        .collect();
    let active = list.iter().position(|w| w.active);
    // The marker glides to the active workspace; `speed` in places per second.
    let (marker, speed) = match active {
        Some(a) => {
            let target = a as f64;
            let glide = st.glide.get_or_insert_with(|| SpringValue::new(target));
            if glide.target() != target {
                glide.set(target, SPRING_GLIDE, v.style);
            }
            (Some(glide.animated(0.002).clamp(0.0, (places.len() - 1) as f64)), glide.state().1)
        }
        None => (None, 0.0),
    };
    let marker_rect = marker.map(|m| {
        let (i, k) = (m.floor() as usize, m.fract());
        lerp_rect(places[i], places[(i + 1).min(places.len() - 1)], k)
    });
    st.looks.marker = marker_rect;
    let opaque_card = (v.look.card.0, v.look.card.1, v.look.card.2, 1.0);
    // Under the labels: each style's marker.
    match kind {
        Kind::Classic => {
            if let Some(p) = marker_rect {
                match v.cfg.workspace_style.as_str() {
                    "numbers" => fill_rounded_rect(cr, p.x + 3.0, p.y + 3.0, p.w - 6.0, p.h - 6.0, 8.0, v.look.fg),
                    _ => {
                        let (w, h) = if v.cfg.workspace_style == "pills" { if vertical { (8.0, p.h - 4.0) } else { (p.w - 4.0, 8.0) } } else { (10.0, 10.0) };
                        fill_rounded_rect(cr, p.x + (p.w - w) / 2.0, p.y + (p.h - h) / 2.0, w, h, w.min(h) / 2.0, v.look.fg);
                    }
                }
            }
        }
        Kind::Prism => {
            if let Some(p) = marker_rect {
                bar_looks::prism_beam(cr, p, vertical, speed);
            }
        }
        Kind::Halftone => {
            for (i, w) in list.iter().enumerate() {
                bar_looks::halftone_panel(cr, places[i], w.occupied || w.active);
            }
            if let Some(p) = marker_rect {
                bar_looks::halftone_marker(cr, p, v.look);
            }
        }
        Kind::Terminal => {
            if let Some(p) = marker_rect {
                fill_rounded_rect(cr, p.x + 1.0, p.y + 2.0, p.w - 2.0, p.h - 4.0, 2.0, (v.look.fg.0, v.look.fg.1, v.look.fg.2, 0.16));
            }
        }
        Kind::Constellation => {
            let stars: Vec<(f64, f64)> = places.iter().enumerate().map(|(i, p)| bar_looks::star_point(*p, list[i].index, vertical, t)).collect();
            let lit: Vec<usize> = (0..list.len()).filter(|i| list[*i].occupied || list[*i].active).collect();
            for pair in lit.windows(2) {
                bar_looks::constellation_line(cr, stars[pair[0]], stars[pair[1]]);
            }
            if let Some(m) = marker {
                if active.is_some_and(|a| (m - a as f64).abs() > 0.02) {
                    let at = |x: f64| {
                        let x = x.clamp(0.0, (stars.len() - 1) as f64);
                        let (i, k) = (x.floor() as usize, x.fract());
                        let (a, b) = (stars[i], stars[(i + 1).min(stars.len() - 1)]);
                        (a.0 + (b.0 - a.0) * k, a.1 + (b.1 - a.1) * k)
                    };
                    let back = if speed >= 0.0 { -0.8 } else { 0.8 };
                    bar_looks::constellation_travel(cr, at(m + back), at(m), 1.0);
                }
            }
        }
    }
    for (i, w) in list.iter().enumerate() {
        let p = places[i];
        let hit = PanelHit::Workspace(w.index);
        let level = st.fades.level(hit, v.hover == Some(hit), v.style);
        // How much of this place the gliding marker covers.
        let over = marker.map_or(0.0, |m| 1.0 - (m - i as f64).abs().min(1.0));
        let dim = if w.occupied || w.active { 1.0 } else { 0.5 };
        let base = if w.urgent { v.look.error } else { (v.look.fg.0, v.look.fg.1, v.look.fg.2, dim) };
        match kind {
            Kind::Classic => {
                if !w.active {
                    draw_hover(cr, Rect { x: p.x + 3.0, y: p.y + 3.0, w: p.w - 6.0, h: p.h - 6.0 }, level, v.look);
                }
                match v.cfg.workspace_style.as_str() {
                    "numbers" => {
                        let color = crate::ui::mix(base, opaque_card, over);
                        draw_in_box(cr, &w.name, &font(v.look, 13.0, w.active, color), p.x, p.y, p.w, p.h, Align::Center);
                    }
                    "pills" => {
                        let (bw, bh) = if vertical { (4.0, p.h - 8.0) } else { (p.w - 8.0, 4.0) };
                        fill_rounded_rect(cr, p.x + (p.w - bw) / 2.0, p.y + (p.h - bh) / 2.0, bw, bh, 2.0, base);
                    }
                    _ => fill_circle(cr, p.x + p.w / 2.0, p.y + p.h / 2.0, if w.occupied { 3.5 } else { 2.5 }, base),
                }
            }
            Kind::Prism | Kind::Halftone => {
                if !w.active {
                    draw_hover(cr, Rect { x: p.x + 3.0, y: p.y + 3.0, w: p.w - 6.0, h: p.h - 6.0 }, level, v.look);
                }
                let on_marker = if kind == Kind::Prism { (0.12, 0.05, 0.08, 1.0) } else { opaque_card };
                let color = crate::ui::mix(base, on_marker, over);
                let px = if kind == Kind::Halftone { 14.0 } else { 13.0 };
                draw_in_box(cr, &w.name, &font(v.look, px, w.active || kind == Kind::Halftone, color), p.x, p.y, p.w, p.h, Align::Center);
            }
            Kind::Terminal => {
                draw_hover(cr, Rect { x: p.x + 1.0, y: p.y + 2.0, w: p.w - 2.0, h: p.h - 4.0 }, level * 0.6, v.look);
                let label = bar_looks::terminal_label(v.cfg, i, &w.name, w.active, vertical);
                let alpha = if w.active { 1.0 } else if w.occupied { 0.75 } else { 0.4 };
                let color = if w.urgent { v.look.error } else { (v.look.fg.0, v.look.fg.1, v.look.fg.2, alpha) };
                draw_in_box(cr, &label, &font(v.look, 13.0, w.active, color), p.x, p.y, p.w, p.h, Align::Center);
            }
            Kind::Constellation => {
                let (sx, sy) = bar_looks::star_point(p, w.index, vertical, t);
                let lit = w.occupied || w.active;
                let core = if lit { 1.6 } else { 1.0 } + over;
                let glow = (if lit { 6.0 } else { 0.0 } + 10.0 * over + 4.0 * level).max(if level > 0.0 { 5.0 } else { 0.0 });
                bar_looks::star(cr, sx, sy, core, if lit { 1.0 } else { 0.5 }, glow);
                // The number beside its star, on the roomier side.
                let above = if vertical { sx > t / 2.0 } else { sy > t / 2.0 };
                let label = &font(v.look, 8.0, w.active, (v.look.fg.0, v.look.fg.1, v.look.fg.2, if lit { 0.7 } else { 0.4 }));
                let (lx, ly) = if vertical { (if above { sx - 16.0 } else { sx + 4.0 }, sy + 2.0) } else { (sx + 4.0, if above { sy - 13.0 } else { sy + 2.0 }) };
                draw_in_box(cr, &w.name, label, lx, ly, 12.0, 11.0, Align::Start);
            }
        }
        hits.push((hit, p));
    }
}

fn draw_clock(cr: *mut Cairo, r: Rect, vertical: bool, v: &BarView) {
    if vertical {
        let (h, m) = (v.now.format("%H"), v.now.format("%M"));
        draw_in_box(cr, &h, &font(v.look, 15.0, true, v.look.fg), r.x, r.y + 2.0, r.w, 20.0, Align::Center);
        draw_in_box(cr, &m, &font(v.look, 15.0, false, v.look.fg), r.x, r.y + 22.0, r.w, 20.0, Align::Center);
        return;
    }
    let kind = Kind::of(v.cfg);
    let moon = if shows_moon(v, vertical) { 24.0 } else { 0.0 };
    draw_in_box(cr, &clock_label(v), &font(v.look, clock_px(kind), true, v.look.fg), r.x, r.y, r.w - moon, r.h, Align::Center);
    if moon > 0.0 {
        bar_looks::moon(cr, r.x + r.w - 14.0, r.y + r.h / 2.0, 6.0, bar_looks::moon_phase());
    }
}

fn draw_sysmon(cr: *mut Cairo, r: Rect, vertical: bool, v: &BarView) {
    if Kind::of(v.cfg) == Kind::Terminal && !vertical {
        draw_in_box(cr, &terminal_sysmon(v), &font(v.look, 13.0, false, v.look.fg), r.x + 6.0, r.y, r.w - 6.0, r.h, Align::Start);
        return;
    }
    let mut entries: Vec<(&str, String)> = Vec::new();
    if v.cfg.sysmon_cpu {
        entries.push((ICON_CPU, format!("{}%", v.stats.cpu)));
    }
    if v.cfg.sysmon_memory {
        entries.push((ICON_MEMORY, format!("{}%", v.stats.memory)));
    }
    if v.cfg.sysmon_temperature {
        entries.push((ICON_TEMPERATURE, v.stats.temperature.map_or_else(|| "\u{2014}".to_string(), |t| format!("{t}\u{b0}"))));
    }
    for (i, (icon, text)) in entries.iter().enumerate() {
        if vertical {
            let y = r.y + i as f64 * 38.0;
            crate::svg::draw_path(cr, icon, r.x + (r.w - 15.0) / 2.0, y + 3.0, 15.0, v.look.fg, Some(2.0));
            draw_in_box(cr, text, &font(v.look, 11.0, true, v.look.fg), r.x, y + 19.0, r.w, 16.0, Align::Center);
        } else {
            let x = r.x + i as f64 * 62.0;
            crate::svg::draw_path(cr, icon, x + 4.0, r.y + (r.h - 16.0) / 2.0, 16.0, v.look.fg, Some(2.0));
            draw_in_box(cr, text, &font(v.look, 13.0, true, v.look.fg), x + 24.0, r.y, 36.0, r.h, Align::Start);
        }
    }
}

fn draw_tray(cr: *mut Cairo, r: Rect, vertical: bool, t: f64, v: &BarView, st: &mut BarState, hits: &mut Vec<(PanelHit, Rect)>) {
    let size = cell(t);
    let icon = (t * 0.46).round();
    let start = if vertical { r.y } else { r.x };
    for (i, item) in v.tray.iter().enumerate() {
        let b = centered(along(vertical, start + i as f64 * size, size, t), size);
        let hit = PanelHit::Tray(i);
        let level = st.fades.level(hit, v.hover == Some(hit), v.style);
        draw_hover(cr, b, level, v.look);
        let image = v.tray_icons.get(i).and_then(|c| c.surface).or_else(|| item.icon_path.as_ref().and_then(|p| cached_image(&p.to_string_lossy(), icon as i32, icon as i32, true)));
        match image {
            Some(img) => unsafe {
                let (iw, ih) = image_size(img);
                let k = (icon / iw).min(icon / ih);
                cairo_save(cr);
                cairo_translate(cr, b.x + (b.w - iw * k) / 2.0, b.y + (b.h - ih * k) / 2.0);
                cairo_scale(cr, k, k);
                cairo_set_source_surface(cr, img, 0.0, 0.0);
                cairo_pattern_set_filter(cairo_get_source(cr), CAIRO_FILTER_BILINEAR);
                cairo_paint(cr);
                cairo_restore(cr);
            },
            None => {
                let letter: String = item.title.chars().next().unwrap_or('?').to_uppercase().collect();
                draw_in_box(cr, &letter, &font(v.look, 13.0, true, v.look.fg), b.x, b.y, b.w, b.h, Align::Center);
            }
        }
        hits.push((hit, b));
    }
}

fn draw_media(cr: *mut Cairo, r: Rect, vertical: bool, t: f64, v: &BarView, st: &mut BarState, hits: &mut Vec<(PanelHit, Rect)>) {
    let Some(m) = v.media else { return };
    let play = if m.playing { ICON_PAUSE } else { ICON_PLAY };
    if vertical {
        icon_button(cr, r, PanelHit::MediaPlay, play, true, v, st, hits);
        return;
    }
    let size = cell(t);
    let title_w = r.w - 3.0 * size;
    if title_w > 0.0 {
        draw_in_box(cr, &media_text(m), &font(v.look, 13.0, false, v.look.fg), r.x + 4.0, r.y, title_w - 6.0, r.h, Align::Start);
    }
    let x = r.x + title_w;
    icon_button(cr, along(false, x, size, t), PanelHit::MediaPrev, ICON_PREVIOUS, true, v, st, hits);
    icon_button(cr, along(false, x + size, size, t), PanelHit::MediaPlay, play, true, v, st, hits);
    icon_button(cr, along(false, x + 2.0 * size, size, t), PanelHit::MediaNext, ICON_NEXT, true, v, st, hits);
}

/// Package icon with the number of updates (vertical: a dot instead of the number).
fn draw_updates(cr: *mut Cairo, r: Rect, vertical: bool, t: f64, v: &BarView, st: &mut BarState, hits: &mut Vec<(PanelHit, Rect)>) {
    let Some(n) = v.updates.map(|u| u.total()).filter(|n| *n > 0) else { return };
    let level = st.fades.level(PanelHit::Updates, v.hover == Some(PanelHit::Updates), v.style);
    let pad = centered(r, r.w.min(r.h));
    let b = if vertical { pad } else { Rect { x: r.x, y: pad.y, w: r.w, h: pad.h } };
    draw_hover(cr, b, level, v.look);
    let size = cell(t);
    let i = (size * 0.56).round();
    let ix = if vertical { b.x + (b.w - i) / 2.0 } else { r.x + (size - i) / 2.0 };
    crate::svg::draw_path(cr, ICON_PACKAGE, ix, b.y + (b.h - i) / 2.0, i, v.look.fg, Some(2.0));
    if vertical {
        fill_rounded_rect(cr, b.x + b.w - 9.0, b.y + 3.0, 6.0, 6.0, 3.0, v.look.fg);
    } else {
        draw_in_box(cr, &n.to_string(), &font(v.look, 13.0, true, v.look.fg), r.x + size - 2.0, r.y, r.w - size, r.h, Align::Start);
    }
    hits.push((PanelHit::Updates, b));
}

fn draw_module(cr: *mut Cairo, id: &str, r: Rect, vertical: bool, t: f64, v: &BarView, st: &mut BarState, hits: &mut Vec<(PanelHit, Rect)>) {
    match id {
        "workspaces" => draw_workspaces(cr, r, vertical, t, v, st, hits),
        "clock" => {
            draw_clock(cr, r, vertical, v);
            hits.push((PanelHit::Clock, r));
        }
        "sysmon" => draw_sysmon(cr, r, vertical, v),
        "tray" => draw_tray(cr, r, vertical, t, v, st, hits),
        "mpris" => draw_media(cr, r, vertical, t, v, st, hits),
        "launcher" if Kind::of(v.cfg) == Kind::Terminal => {
            bar_looks::terminal_prompt(cr, r, v.look, &v.cfg.terminal_prompt, vertical, st.shape);
            hits.push((PanelHit::Launcher, r));
        }
        "launcher" => logo_button(cr, r, v, st, hits),
        "notifications" => icon_button(cr, r, PanelHit::Notifications, ICON_BELL, false, v, st, hits),
        "power" => icon_button(cr, r, PanelHit::Power, ICON_POWER, false, v, st, hits),
        "updates" => draw_updates(cr, r, vertical, t, v, st, hits),
        _ => {}
    }
}

/// The modules of a section that have something to show, with their lengths.
fn section_modules(cr: *mut Cairo, section: usize, v: &BarView, vertical: bool, t: f64) -> Vec<(String, f64)> {
    v.cfg.section(section).iter().map(|id| (id.clone(), module_len(cr, id, v, vertical, t))).filter(|(_, len)| *len > 0.0).collect()
}

fn section_len(modules: &[(String, f64)]) -> f64 {
    modules.iter().map(|(_, len)| *len).sum::<f64>() + modules.len().saturating_sub(1) as f64 * MODULE_GAP
}

/// Where an event shows along the bar, and whether it covers the center modules: around
/// the center section, wider than it if there is room; Terminal types after its workspaces
/// when there is room there.
fn event_region(kind: Kind, vertical: bool, t: f64, total: f64, lens: [f64; 3], starts: (f64, f64, f64), workspaces_end: Option<f64>) -> (Rect, bool) {
    let (a, b, c) = starts;
    if kind == Kind::Terminal && !vertical {
        if let Some(end) = workspaces_end {
            let (from, to) = (end + 22.0, if lens[1] > 0.0 { b - 16.0 } else { c - 16.0 });
            if to - from >= 240.0 {
                return (along(false, from, (to - from).min(560.0), t), false);
            }
        }
    }
    let want = lens[1].max(if vertical { 170.0f64.min(total * 0.4) } else { 560.0f64.min(total * 0.45) });
    let mid = if lens[1] > 0.0 { b + lens[1] / 2.0 } else { total / 2.0 };
    let lo = if lens[0] > 0.0 { a + lens[0] + MODULE_GAP } else { END_PAD };
    let hi = if lens[2] > 0.0 { c - MODULE_GAP } else { total - END_PAD };
    let (start, len) = if hi - lo <= want { (lo, (hi - lo).max(0.0)) } else { ((mid - want / 2.0).clamp(lo, hi - want), want) };
    (along(vertical, start, len, t), true)
}

/// Draw the bar on a surface of `w` by `h`.
pub fn draw(cr: *mut Cairo, w: f64, h: f64, v: &BarView, st: &mut BarState) -> Vec<(PanelHit, Rect)> {
    let kind = Kind::of(v.cfg);
    let look = bar_looks::skin(kind, v.cfg, v.look);
    let v = &BarView { look: &look, ..*v };
    st.wake = None;
    let vertical = is_vertical(v.cfg);
    let (t, total) = if vertical { (w, h) } else { (h, w) };
    let card = (v.look.card.0, v.look.card.1, v.look.card.2, v.cfg.opacity as f64);
    let edge = (v.look.fg.0, v.look.fg.1, v.look.fg.2, 0.12);
    let radius = if kind == Kind::Classic { (v.cfg.radius as f64).min(t / 2.0) } else { bar_looks::bar_radius(v.cfg, w, h) };
    st.shape = (w, h, radius);
    let islands = kind == Kind::Classic && v.cfg.layout_id() == "islands";
    match kind {
        Kind::Classic => match v.cfg.layout_id() {
            "full" => fill_rounded_rect(cr, 0.0, 0.0, w, h, 0.0, card),
            "islands" => {}
            _ => {
                fill_rounded_rect(cr, 0.0, 0.0, w, h, radius, card);
                stroke_rounded_rect(cr, 0.5, 0.5, w - 1.0, h - 1.0, radius, edge, 1.0);
            }
        },
        _ => bar_looks::background(cr, kind, v.cfg, v.look, w, h, &mut st.looks),
    }
    if kind == Kind::Constellation {
        if let Some(d) = bar_looks::shooting_star(cr, v.cfg, w, h, &mut st.looks, v.style.time_scale().is_some()) {
            st.wake_in(d);
        }
    }
    let sections = [section_modules(cr, 0, v, vertical, t), section_modules(cr, 1, v, vertical, t), section_modules(cr, 2, v, vertical, t)];
    let lens = [section_len(&sections[0]), section_len(&sections[1]), section_len(&sections[2])];
    let (a, b, c) = arrange(lens[0], lens[1], lens[2], total);
    let mut hits = Vec::new();
    st.looks.marker = None;
    let workspaces_end = [a, b, c].into_iter().enumerate().find_map(|(k, start)| {
        let mut pos = start;
        sections[k].iter().find_map(|(id, len)| {
            pos += len + MODULE_GAP;
            (id == "workspaces").then_some(pos - MODULE_GAP)
        })
    });
    // An event on the bar, and where: what it covers draws as the style lets it through.
    let event = if kind == Kind::Classic { None } else { st.events.now(kind, v.style) };
    let place = event.as_ref().map(|_| event_region(kind, vertical, t, total, lens, (a, b, c), workspaces_end));
    let mask = match (&event, place) {
        (Some((_, phase, _)), Some((region, covers))) => bar_events::mask(kind, *phase, region, vertical, covers),
        _ => Mask::Full,
    };
    for (k, start) in [a, b, c].into_iter().enumerate() {
        if sections[k].is_empty() {
            continue;
        }
        if islands {
            let pill = along(vertical, start - END_PAD / 2.0, lens[k] + END_PAD, t);
            fill_rounded_rect(cr, pill.x, pill.y, pill.w, pill.h, radius, card);
            stroke_rounded_rect(cr, pill.x + 0.5, pill.y + 0.5, pill.w - 1.0, pill.h - 1.0, radius, edge, 1.0);
        }
        let section_mask = if k == 1 { mask } else { Mask::Full };
        if matches!(section_mask, Mask::Hidden) {
            continue;
        }
        unsafe {
            match section_mask {
                Mask::Clip(r) => {
                    cairo_save(cr);
                    cairo_rectangle(cr, r.x, r.y, r.w, r.h);
                    cairo_clip(cr);
                }
                Mask::Alpha(_) => cairo_push_group(cr),
                _ => {}
            }
        }
        let mut pos = start;
        for (id, len) in &sections[k] {
            draw_module(cr, id, along(vertical, pos, *len, t), vertical, t, v, st, &mut hits);
            pos += len + MODULE_GAP;
        }
        unsafe {
            match section_mask {
                Mask::Clip(_) => cairo_restore(cr),
                Mask::Alpha(alpha) => {
                    cairo_pop_group_to_source(cr);
                    cairo_paint_with_alpha(cr, alpha);
                }
                _ => {}
            }
        }
    }
    if let (Some((content, phase, wait)), Some((region, _))) = (&event, place) {
        bar_events::draw(cr, kind, v.cfg, v.look, region, vertical, content, *phase);
        if let Some(d) = wait {
            st.wake_in(*d);
        }
        if matches!(content, bar_events::Content::Message { .. }) {
            hits.insert(0, (PanelHit::Notifications, region));
        }
    }
    match kind {
        Kind::Prism if v.cfg.prism_rainbow_edge => bar_looks::prism_edge(cr, v.cfg, w, h, st.looks.marker),
        Kind::Terminal if !vertical && event.is_none() => {
            if let Some(end) = workspaces_end {
                if let Some(d) = bar_looks::terminal_cursor(cr, end + 10.0, t / 2.0, v.look, v.cfg.terminal_cursor_blink && v.style.time_scale().is_some()) {
                    st.wake_in(d);
                }
            }
        }
        _ => {}
    }
    hits
}

/// Sample workspaces for previews: five, the second active, the first, second and fourth with
/// windows.
fn sample_workspaces() -> Vec<WorkspaceView> {
    (0..5).map(|i| WorkspaceView { index: i, name: (i + 1).to_string(), active: i == 1, urgent: false, occupied: matches!(i, 0 | 1 | 3) }).collect()
}

fn sample_media() -> MediaState {
    MediaState {
        bus_name: String::new(),
        title: "Neon Rivers".into(),
        artist: "The Glass Hours".into(),
        album: String::new(),
        url: String::new(),
        art_path: None,
        playing: true,
        position_s: 5.0,
        length_s: 214.0,
        sampled_at: Instant::now(),
    }
}

/// Settings' preview of `style`: a horizontal bar of `w` by `h` with the user's modules and
/// sample workspaces, media and stats.
pub fn draw_preview(cr: *mut Cairo, w: f64, h: f64, base: &BarConfig, style: &str, look: &Look, ui: &Style, st: &mut BarState) {
    let mut cfg = base.clone();
    cfg.set_style(style);
    cfg.position = "top".into();
    cfg.workspace_hide_empty = false;
    let workspaces = sample_workspaces();
    let media = sample_media();
    let now = LocalTime::now();
    let view = BarView {
        cfg: &cfg,
        look,
        style: ui,
        workspaces: &workspaces,
        tray: &[],
        tray_icons: &[],
        media: Some(&media),
        stats: Stats { cpu: 12, memory: 41, temperature: Some(48) },
        updates: None,
        now: &now,
        hover: None,
    };
    draw(cr, w, h, &view, st);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Time to draw the bar once at 2560 by 40, per style, at rest, gliding and during an event:
    /// `cargo test --release -p prism-ui bar_draw_time -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn bar_draw_time() {
        let cfg = prism_common::Config::load();
        let theme = prism_common::Theme::load();
        let ui = Style::new(&cfg, &theme);
        let look = Look::new(&ui, &theme);
        let workspaces = sample_workspaces();
        let media = sample_media();
        let now = LocalTime::now();
        for (_, style) in STYLES {
            let mut c = cfg.bar.clone();
            c.set_style(style);
            c.position = "top".into();
            let view = BarView { cfg: &c, look: &look, style: &ui, workspaces: &workspaces, tray: &[], tray_icons: &[], media: Some(&media), stats: Stats { cpu: 12, memory: 41, temperature: Some(48) }, updates: None, now: &now, hover: None };
            let mut line = format!("{style:>14}:");
            for case in ["rest", "glide", "event"] {
                let mut st = BarState::default();
                if case == "event" && style != "classic" {
                    st.events.fixed = Some((bar_events::Content::Message { summary: "Sam".into(), body: "dinner at 8?".into() }, bar_events::Phase::In(0.5)));
                }
                unsafe {
                    let surf = cairo_image_surface_create(0, 2560, 40);
                    let cr = cairo_create(surf);
                    draw(cr, 2560.0, 40.0, &view, &mut st);
                    let n = 200;
                    let t0 = Instant::now();
                    for _ in 0..n {
                        if case == "glide" {
                            let mut g = SpringValue::new(1.4);
                            g.launch(1.0, 7.0, SPRING_GLIDE, Some(1.0));
                            st.glide = Some(g);
                        }
                        cairo_set_operator(cr, CAIRO_OPERATOR_CLEAR);
                        cairo_paint(cr);
                        cairo_set_operator(cr, 2);
                        draw(cr, 2560.0, 40.0, &view, &mut st);
                    }
                    let ms = t0.elapsed().as_secs_f64() * 1000.0 / n as f64;
                    line += &format!("  {case} {ms:.2} ms");
                    cairo_destroy(cr);
                    cairo_surface_destroy(surf);
                }
            }
            println!("{line}");
        }
    }

    /// Every style as PNG, horizontal and vertical, at rest and with the marker gliding:
    /// `PRISM_BAR_DIR=<dir> cargo test --release -p prism-ui bar_styles_png -- --ignored`.
    #[test]
    #[ignore]
    fn bar_styles_png() {
        let dir = std::env::var("PRISM_BAR_DIR").unwrap_or_else(|_| "/tmp".into());
        let cfg = prism_common::Config::load();
        let theme = prism_common::Theme::load();
        let ui = Style::new(&cfg, &theme);
        let look = Look::new(&ui, &theme);
        let workspaces = sample_workspaces();
        let media = sample_media();
        let now = LocalTime::now();
        for (_, style) in STYLES {
            for (position, w, h) in [("top", 1400.0, 40.0), ("left", 40.0, 720.0)] {
                let events: [(&str, Option<(bar_events::Content, bar_events::Phase)>); 7] = {
                    use bar_events::{Content, Level, Phase};
                    let m = Content::Message { summary: "Sam".into(), body: "dinner at 8? I booked the place".into() };
                    [
                        ("", None),
                        ("-glide", None),
                        ("-msg-in", Some((if position == "left" { Content::Marker } else { m.clone() }, Phase::In(0.45)))),
                        ("-msg", Some((if position == "left" { Content::Marker } else { m.clone() }, Phase::Hold))),
                        ("-msg-out", Some((if position == "left" { Content::Marker } else { m }, Phase::Out(0.5)))),
                        ("-vol", Some((Content::Level(Level::Volume, 0.7), Phase::Hold))),
                        ("-bri-in", Some((Content::Level(Level::Brightness, 0.45), Phase::In(0.5)))),
                    ]
                };
                for (suffix, event) in events {
                    if event.is_some() && style == "classic" {
                        continue;
                    }
                    let gliding = suffix == "-glide";
                    let mut c = cfg.bar.clone();
                    c.set_style(style);
                    c.position = position.into();
                    c.workspace_hide_empty = false;
                    let view = BarView { cfg: &c, look: &look, style: &ui, workspaces: &workspaces, tray: &[], tray_icons: &[], media: Some(&media), stats: Stats { cpu: 12, memory: 41, temperature: Some(48) }, updates: None, now: &now, hover: None };
                    let mut st = BarState::default();
                    st.events.fixed = event;
                    if gliding {
                        let mut g = SpringValue::new(1.4);
                        g.launch(1.0, 7.0, SPRING_GLIDE, Some(1.0));
                        st.glide = Some(g);
                    }
                    unsafe {
                        let surf = cairo_image_surface_create(0, w as i32 + 40, h as i32 + 40);
                        let cr = cairo_create(surf);
                        let bg = hex_to_rgba(&theme.background, 1.0);
                        cairo_set_source_rgba(cr, bg.0 + 0.25, bg.1 + 0.1, bg.2 + 0.18, 1.0);
                        cairo_paint(cr);
                        cairo_translate(cr, 20.0, 20.0);
                        draw(cr, w, h, &view, &mut st);
                        let name = format!("{dir}/bar-{style}-{position}{suffix}.png");
                        let path = std::ffi::CString::new(name).unwrap();
                        cairo_surface_write_to_png(surf, path.as_ptr());
                        cairo_destroy(cr);
                        cairo_surface_destroy(surf);
                    }
                }
            }
        }
    }

    #[test]
    fn the_center_section_stays_in_the_middle_when_there_is_room() {
        let (left, mid, right) = arrange(100.0, 200.0, 100.0, 1000.0);
        assert_eq!(left, END_PAD);
        assert_eq!(mid, 400.0);
        assert_eq!(right, 1000.0 - END_PAD - 100.0);
    }

    #[test]
    fn a_long_side_section_pushes_the_center_aside() {
        let (_, mid, _) = arrange(600.0, 200.0, 50.0, 1000.0);
        assert_eq!(mid, END_PAD + 600.0 + MODULE_GAP);
        let (_, mid, right) = arrange(50.0, 200.0, 600.0, 1000.0);
        assert_eq!(mid, right - MODULE_GAP - 200.0);
    }

    #[test]
    fn sections_keep_clear_of_each_other_on_a_short_bar() {
        let (_, mid, _) = arrange(300.0, 300.0, 300.0, 500.0);
        assert_eq!(mid, END_PAD + 300.0 + MODULE_GAP);
    }

    #[test]
    fn only_clock_formats_with_seconds_tick() {
        let cfg = |f: &str| BarConfig { clock_format: f.into(), ..BarConfig::default() };
        assert!(!clock_ticks(&cfg("%H:%M")));
        assert!(clock_ticks(&cfg("%H:%M:%S")));
        assert!(clock_ticks(&cfg("%T")));
    }
}
