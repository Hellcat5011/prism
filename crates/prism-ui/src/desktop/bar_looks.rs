// ─────────────────────────────────────────────────────────────────────────
// desktop/bar_looks.rs — the bar's styles other than Classic
//
// Prism (glass, a beam of light marks the active workspace and splits into
// a spectrum while it glides), Halftone (comic strip: ink outlines, dot
// shading, workspaces as panels), Terminal (a tmux status line) and
// Constellation (night sky, workspaces as linked stars). bar.rs lays the
// modules out and calls these for what each style draws differently.
// Stills (Halftone's dots, Constellation's sky) are drawn once per size
// into a cached surface.
// ─────────────────────────────────────────────────────────────────────────

use std::f64::consts::PI;
use std::time::{Duration, Instant};

use prism_common::config::BarConfig;

use crate::cairo_backend::*;
use crate::ui::mix;

use super::layout::Rect;
use super::widgets::{LocalTime, Look, Rgba};

const OPERATOR_ADD: i32 = 12;
const LINE_CAP_ROUND: i32 = 1;

pub const INK: Rgba = (0.08, 0.06, 0.07, 1.0);
const CREAM: Rgba = (0.98, 0.94, 0.84, 1.0);
const STARLIGHT: Rgba = (1.0, 0.93, 0.95, 1.0);
const NIGHT_EDGE: Rgba = (0.04, 0.03, 0.12, 1.0);
const NIGHT_MID: Rgba = (0.09, 0.04, 0.14, 1.0);
const TERM_BG: Rgba = (0.05, 0.05, 0.06, 1.0);
/// Prism's spectrum, red to violet.
pub const SPECTRUM: [Rgba; 6] = [
    (1.0, 0.25, 0.3, 1.0),
    (1.0, 0.6, 0.15, 1.0),
    (1.0, 0.93, 0.3, 1.0),
    (0.3, 1.0, 0.5, 1.0),
    (0.25, 0.7, 1.0, 1.0),
    (0.6, 0.35, 1.0, 1.0),
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Classic,
    Prism,
    Halftone,
    Terminal,
    Constellation,
}

impl Kind {
    pub fn of(cfg: &BarConfig) -> Kind {
        match cfg.style_id() {
            "prism" => Kind::Prism,
            "halftone" => Kind::Halftone,
            "terminal" => Kind::Terminal,
            "constellation" => Kind::Constellation,
            _ => Kind::Classic,
        }
    }
}

/// A cached still: what it was drawn for and the surface.
struct Still {
    key: (Kind, i32, i32, u64),
    surface: *mut CairoSurface,
}

impl Drop for Still {
    fn drop(&mut self) {
        unsafe { cairo_surface_destroy(self.surface) };
    }
}

#[derive(Default)]
pub struct LooksState {
    still: Option<Still>,
    /// Where the active workspace's marker was drawn, for Prism's edge light.
    pub marker: Option<Rect>,
    /// The next shooting star (Constellation), and when the current one started.
    shooting_next: Option<Instant>,
    shooting_since: Option<(Instant, u64)>,
}

// ── Colours and fonts of each style ───────────────────────────────────

fn halftone_paper(cfg: &BarConfig, base: &Look) -> Rgba {
    if cfg.halftone_paper == "palette" { mix(base.primary, (1.0, 1.0, 1.0, 1.0), 0.72) } else { CREAM }
}

/// Halftone's strong colour: the palette's primary hue as a deep, saturated ink that stands
/// out on paper (whatever the palette's lightness).
pub fn halftone_strong(base: &Look) -> Rgba {
    let (r, g, b) = (base.primary.0, base.primary.1, base.primary.2);
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let d = max - min;
    let hue = if d < 1e-6 {
        0.0
    } else if max == r {
        ((g - b) / d).rem_euclid(6.0)
    } else if max == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    } * 60.0;
    hsl(hue, if d < 1e-6 { 0.0 } else { 0.75 }, 0.42)
}

fn hsl(h: f64, s: f64, l: f64) -> Rgba {
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - ((h / 60.0).rem_euclid(2.0) - 1.0).abs());
    let m = l - c / 2.0;
    let (r, g, b) = match (h / 60.0) as i32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    (r + m, g + m, b + m, 1.0)
}

fn terminal_color(cfg: &BarConfig, base: &Look) -> Rgba {
    match cfg.terminal_color.as_str() {
        "amber" => (1.0, 0.72, 0.2, 1.0),
        "palette" => base.primary,
        _ => (0.55, 0.95, 0.55, 1.0),
    }
}

/// The Look a style's modules draw with: its text colour, font and background colour.
pub fn skin(kind: Kind, cfg: &BarConfig, base: &Look) -> Look {
    let mut l = base.clone();
    match kind {
        Kind::Classic | Kind::Prism => {}
        Kind::Halftone => {
            l.fg = INK;
            l.card = halftone_paper(cfg, base);
            l.family = "Baloo 2".into();
        }
        Kind::Terminal => {
            l.fg = terminal_color(cfg, base);
            l.card = TERM_BG;
            l.family = "Monospace".into();
        }
        Kind::Constellation => {
            l.fg = STARLIGHT;
            l.card = NIGHT_MID;
        }
    }
    l
}

// ── Small drawing helpers ─────────────────────────────────────────────

fn rgba(cr: *mut Cairo, c: Rgba, a: f64) {
    unsafe { cairo_set_source_rgba(cr, c.0, c.1, c.2, c.3 * a) };
}

fn linear(x0: f64, y0: f64, x1: f64, y1: f64, stops: &[(f64, Rgba)]) -> *mut std::ffi::c_void {
    unsafe {
        let p = cairo_pattern_create_linear(x0, y0, x1, y1);
        for (o, c) in stops {
            cairo_pattern_add_color_stop_rgba(p, *o, c.0, c.1, c.2, c.3);
        }
        p
    }
}

fn radial(x: f64, y: f64, r: f64, stops: &[(f64, Rgba)]) -> *mut std::ffi::c_void {
    unsafe {
        let p = cairo_pattern_create_radial(x, y, 0.0, x, y, r);
        for (o, c) in stops {
            cairo_pattern_add_color_stop_rgba(p, *o, c.0, c.1, c.2, c.3);
        }
        p
    }
}

fn fill_with(cr: *mut Cairo, pattern: *mut std::ffi::c_void) {
    unsafe {
        cairo_set_source(cr, pattern);
        cairo_fill(cr);
        cairo_pattern_destroy(pattern);
    }
}

fn with_alpha(c: Rgba, a: f64) -> Rgba {
    (c.0, c.1, c.2, c.3 * a)
}

/// A small deterministic random sequence (xorshift), so stills look the same every time.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// A glowing star: core of radius `r`, halo `glow` (0: none) with a faint cross flare.
pub fn star(cr: *mut Cairo, x: f64, y: f64, r: f64, a: f64, glow: f64) {
    unsafe {
        if glow > 0.0 {
            cairo_arc(cr, x, y, glow, 0.0, 2.0 * PI);
            fill_with(cr, radial(x, y, glow, &[(0.0, (1.0, 0.9, 0.95, 0.45 * a)), (1.0, (1.0, 0.9, 0.95, 0.0))]));
            cairo_move_to(cr, x - glow * 0.7, y);
            cairo_line_to(cr, x + glow * 0.7, y);
            cairo_move_to(cr, x, y - glow * 0.55);
            cairo_line_to(cr, x, y + glow * 0.55);
            rgba(cr, (1.0, 0.95, 1.0, 1.0), 0.5 * a);
            cairo_set_line_width(cr, 0.8);
            cairo_stroke(cr);
        }
    }
    fill_circle(cr, x, y, r, (1.0, 0.97, 0.98, a));
}

// ── Backgrounds ───────────────────────────────────────────────────────

/// The style's background over the whole surface (Classic draws its own in bar.rs).
pub fn background(cr: *mut Cairo, kind: Kind, cfg: &BarConfig, look: &Look, w: f64, h: f64, st: &mut LooksState) {
    let vertical = matches!(cfg.position.as_str(), "left" | "right");
    let radius = bar_radius(cfg, w, h);
    let opacity = cfg.opacity as f64;
    match kind {
        Kind::Classic => {}
        Kind::Prism => {
            fill_rounded_rect(cr, 0.0, 0.0, w, h, radius, with_alpha(look.card, opacity * 0.75));
            // Sheen on the outer half, hairline all round.
            rounded_rect_path(cr, 0.0, 0.0, w, h, radius);
            let sheen = if vertical { linear(0.0, 0.0, w, 0.0, &[(0.0, (1.0, 1.0, 1.0, 0.0)), (0.5, (1.0, 1.0, 1.0, 0.0)), (1.0, (1.0, 1.0, 1.0, 0.10))]) } else { linear(0.0, 0.0, 0.0, h, &[(0.0, (1.0, 1.0, 1.0, 0.10)), (0.5, (1.0, 1.0, 1.0, 0.0))]) };
            fill_with(cr, sheen);
            stroke_rounded_rect(cr, 0.5, 0.5, w - 1.0, h - 1.0, radius, (1.0, 1.0, 1.0, 0.16), 1.0);
        }
        Kind::Terminal => fill_rounded_rect(cr, 0.0, 0.0, w, h, radius, with_alpha(TERM_BG, opacity.max(0.6))),
        Kind::Halftone | Kind::Constellation => {
            let key = (kind, w as i32, h as i32, still_key(cfg, look));
            if st.still.as_ref().map(|s| s.key) != Some(key) {
                st.still = None;
                let surface = unsafe { cairo_image_surface_create(CAIRO_FORMAT_ARGB32, w as i32, h as i32) };
                let c = unsafe { cairo_create(surface) };
                if kind == Kind::Halftone {
                    halftone_still(c, cfg, look, w, h, radius);
                } else {
                    sky_still(c, cfg, w, h, radius, vertical);
                }
                unsafe { cairo_destroy(c) };
                st.still = Some(Still { key, surface });
            }
            if let Some(s) = &st.still {
                unsafe {
                    cairo_set_source_surface(cr, s.surface, 0.0, 0.0);
                    cairo_paint(cr);
                }
            }
        }
    }
}

/// The corner radius the bar is drawn with: none when it is fixed edge to edge.
pub fn bar_radius(cfg: &BarConfig, w: f64, h: f64) -> f64 {
    if cfg.edge_to_edge() { 0.0 } else { (cfg.radius as f64).min(w.min(h) / 2.0) }
}

/// What a cached still depends on besides its size.
fn still_key(cfg: &BarConfig, look: &Look) -> u64 {
    let c = look.card;
    let q = |v: f64| (v * 255.0) as u64;
    q(c.0) | q(c.1) << 8 | q(c.2) << 16 | (cfg.radius as u64) << 24 | ((cfg.opacity * 100.0) as u64) << 32 | (cfg.position.len() as u64) << 40 | (cfg.position.as_bytes()[0] as u64) << 48 | (cfg.edge_to_edge() as u64) << 56
}

/// Dots of `color` on a grid of `step`, sized by `density(x, y)` (0 to 1).
fn halftone_dots(cr: *mut Cairo, r: Rect, color: Rgba, step: f64, density: impl Fn(f64, f64) -> f64) {
    unsafe {
        cairo_save(cr);
        cairo_rectangle(cr, r.x, r.y, r.w, r.h);
        cairo_clip(cr);
    }
    rgba(cr, color, 1.0);
    let rows = (r.h / step).ceil() as i32 + 1;
    let cols = (r.w / step).ceil() as i32 + 1;
    for j in 0..rows {
        for i in 0..cols {
            let x = r.x + i as f64 * step + if j % 2 == 1 { step / 2.0 } else { 0.0 };
            let y = r.y + j as f64 * step;
            let d = density(x, y) * step * 0.55;
            if d > 0.3 {
                unsafe {
                    cairo_new_sub_path(cr);
                    cairo_arc(cr, x, y, d, 0.0, 2.0 * PI);
                }
            }
        }
    }
    unsafe {
        cairo_fill(cr);
        cairo_restore(cr);
    }
}

fn halftone_still(cr: *mut Cairo, cfg: &BarConfig, look: &Look, w: f64, h: f64, radius: f64) {
    fill_rounded_rect(cr, 0.0, 0.0, w, h, radius, look.card);
    unsafe {
        cairo_save(cr);
        rounded_rect_path(cr, 0.0, 0.0, w, h, radius);
        cairo_clip(cr);
    }
    // Dots grow toward the edge that faces the screen.
    let inner_far = |x: f64, y: f64| match cfg.position.as_str() {
        "bottom" => 1.0 - y / h,
        "left" => x / w,
        "right" => 1.0 - x / w,
        _ => y / h,
    };
    let dots = mix(look.card, halftone_strong(look), 0.35);
    halftone_dots(cr, Rect { x: 0.0, y: 0.0, w, h }, dots, 5.0, |x, y| (inner_far(x, y) - 0.35).max(0.0));
    unsafe { cairo_restore(cr) };
    stroke_rounded_rect(cr, 1.5, 1.5, w - 3.0, h - 3.0, (radius - 1.5).max(0.0), INK, 3.0);
}

fn sky_still(cr: *mut Cairo, cfg: &BarConfig, w: f64, h: f64, radius: f64, vertical: bool) {
    let a = (cfg.opacity as f64).max(0.6);
    rounded_rect_path(cr, 0.0, 0.0, w, h, radius);
    let (x1, y1) = if vertical { (0.0, h) } else { (w, 0.0) };
    fill_with(cr, linear(0.0, 0.0, x1, y1, &[(0.0, with_alpha(NIGHT_EDGE, a)), (0.5, with_alpha(NIGHT_MID, a)), (1.0, with_alpha(NIGHT_EDGE, a))]));
    unsafe {
        cairo_save(cr);
        rounded_rect_path(cr, 0.0, 0.0, w, h, radius);
        cairo_clip(cr);
    }
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let n = (w * h / 60.0) as usize;
    for _ in 0..n {
        let (x, y) = (rng.next() * w, rng.next() * h);
        let r = 0.3 + rng.next() * 0.6;
        let alpha = 0.15 + rng.next() * 0.45;
        fill_circle(cr, x, y, r, (1.0, 0.97, 0.98, alpha));
    }
    unsafe { cairo_restore(cr) };
}

// ── Prism ─────────────────────────────────────────────────────────────

/// The beam over workspace place `p`: a white pill with a glow; while it moves (`speed` in
/// places per second) it splits into the spectrum, spread along the bar.
pub fn prism_beam(cr: *mut Cairo, p: Rect, vertical: bool, speed: f64) {
    let inset = 3.0;
    let (x, y, w, h) = (p.x + inset, p.y + inset, p.w - 2.0 * inset, p.h - 2.0 * inset);
    let (cx, cy) = (x + w / 2.0, y + h / 2.0);
    let spread = (speed.abs() * 2.2).min(9.0);
    let core = 1.0 - (spread / 11.0);
    unsafe {
        cairo_arc(cr, cx, cy, w.max(h) * 0.9, 0.0, 2.0 * PI);
        fill_with(cr, radial(cx, cy, w.max(h) * 0.9, &[(0.0, (1.0, 1.0, 1.0, 0.30)), (1.0, (1.0, 1.0, 1.0, 0.0))]));
    }
    if spread > 0.4 {
        unsafe {
            cairo_save(cr);
            cairo_set_operator(cr, OPERATOR_ADD);
        }
        let n = SPECTRUM.len() as f64;
        for (i, c) in SPECTRUM.iter().enumerate() {
            let off = (i as f64 - (n - 1.0) / 2.0) * spread * speed.signum();
            let (bx, by) = if vertical { (x, y + off) } else { (x + off, y) };
            fill_rounded_rect(cr, bx, by, w, h, 8.0f64.min(w.min(h) / 2.0), (c.0, c.1, c.2, 0.55));
        }
        unsafe { cairo_restore(cr) };
    }
    fill_rounded_rect(cr, x, y, w, h, 8.0f64.min(w.min(h) / 2.0), (1.0, 1.0, 1.0, 0.92 * core));
}

/// The spectrum line along the bar's inner edge, brightest under the beam.
pub fn prism_edge(cr: *mut Cairo, cfg: &BarConfig, w: f64, h: f64, marker: Option<Rect>) {
    let vertical = matches!(cfg.position.as_str(), "left" | "right");
    let len = if vertical { h } else { w };
    let at = marker.map_or(len / 2.0, |m| if vertical { m.y + m.h / 2.0 } else { m.x + m.w / 2.0 });
    let reach = 260.0f64.min(len * 0.4);
    let n = SPECTRUM.len() - 1;
    let stops: Vec<(f64, Rgba)> = SPECTRUM.iter().enumerate().map(|(i, c)| (i as f64 / n as f64, (c.0, c.1, c.2, if i == 0 || i == n { 0.0 } else { 0.6 }))).collect();
    let thick = 1.5;
    let (rx, ry, rw, rh) = match cfg.position.as_str() {
        "bottom" => (14.0, 0.0, w - 28.0, thick),
        "left" => (w - thick, 14.0, thick, h - 28.0),
        "right" => (0.0, 14.0, thick, h - 28.0),
        _ => (14.0, h - thick, w - 28.0, thick),
    };
    unsafe { cairo_rectangle(cr, rx, ry, rw, rh) };
    let p = if vertical { linear(0.0, at - reach, 0.0, at + reach, &stops) } else { linear(at - reach, 0.0, at + reach, 0.0, &stops) };
    fill_with(cr, p);
}

// ── Halftone ──────────────────────────────────────────────────────────

/// A comic panel for a workspace: an ink frame, faint when the workspace is empty.
pub fn halftone_panel(cr: *mut Cairo, p: Rect, occupied: bool) {
    let r = Rect { x: p.x + 3.0, y: p.y + 4.0, w: p.w - 6.0, h: p.h - 8.0 };
    unsafe { cairo_rectangle(cr, r.x, r.y, r.w, r.h) };
    rgba(cr, INK, if occupied { 1.0 } else { 0.4 });
    unsafe {
        cairo_set_line_width(cr, 2.0);
        cairo_stroke(cr);
    }
}

/// The marker: a filled, dotted panel at `p` (between places while gliding).
pub fn halftone_marker(cr: *mut Cairo, p: Rect, look: &Look) {
    let r = Rect { x: p.x + 3.0, y: p.y + 4.0, w: p.w - 6.0, h: p.h - 8.0 };
    let strong = halftone_strong(look);
    unsafe { cairo_rectangle(cr, r.x, r.y, r.w, r.h) };
    rgba(cr, strong, 1.0);
    unsafe { cairo_fill(cr) };
    halftone_dots(cr, r, mix(strong, (0.0, 0.0, 0.0, 1.0), 0.45), 4.0, |_, _| 0.55);
    unsafe { cairo_rectangle(cr, r.x, r.y, r.w, r.h) };
    rgba(cr, INK, 1.0);
    unsafe {
        cairo_set_line_width(cr, 2.0);
        cairo_stroke(cr);
    }
}

// ── Terminal ──────────────────────────────────────────────────────────

/// Terminal's label for workspace `pos` (0-based place in the list): its number, a `*` when
/// active, and the name from Settings if there is one.
pub fn terminal_label(cfg: &BarConfig, pos: usize, number: &str, active: bool, vertical: bool) -> String {
    let flag = if active { '*' } else { ' ' };
    let name = cfg.terminal_names.split(',').map(str::trim).nth(pos).filter(|n| !n.is_empty());
    match name {
        Some(n) if !vertical => format!("{number}{flag}:{n}"),
        _ => format!("{number}{flag}"),
    }
}

/// The prompt segment (the launcher's place): the name on the text colour with an arrow.
/// `bar` is the bar's size and corner radius; a segment at the bar's start reaches its end
/// and takes the bar's rounded corners there, as a tmux status line does.
pub fn terminal_prompt(cr: *mut Cairo, r: Rect, look: &Look, name: &str, vertical: bool, bar: (f64, f64, f64)) {
    let (bw, bh, radius) = bar;
    let at_start = if vertical { r.y < 12.0 } else { r.x < 12.0 };
    let seg = match (vertical, at_start) {
        (true, true) => Rect { x: 0.0, y: 0.0, w: bw, h: r.y + r.h },
        (true, false) => Rect { x: r.x + 4.0, y: r.y + 2.0, w: r.w - 8.0, h: r.h - 4.0 },
        (false, true) => Rect { x: 0.0, y: 0.0, w: r.x + r.w, h: bh },
        (false, false) => r,
    };
    unsafe {
        cairo_save(cr);
        rounded_rect_path(cr, 0.0, 0.0, bw, bh, radius);
        cairo_clip(cr);
    }
    if vertical {
        fill_rounded_rect(cr, seg.x, seg.y, seg.w, seg.h, if at_start { 0.0 } else { 4.0 }, look.fg);
        unsafe { cairo_restore(cr) };
        let st = super::text::TextStyle { family: &look.family, px: 13.0, bold: true, color: TERM_BG };
        super::text::draw_in_box(cr, "\u{276f}", &st, r.x, r.y, r.w, r.h, super::text::Align::Center);
        return;
    }
    let arrow = r.h * 0.32;
    unsafe {
        cairo_move_to(cr, seg.x, seg.y);
        cairo_line_to(cr, seg.x + seg.w - arrow, seg.y);
        cairo_line_to(cr, seg.x + seg.w, seg.y + seg.h / 2.0);
        cairo_line_to(cr, seg.x + seg.w - arrow, seg.y + seg.h);
        cairo_line_to(cr, seg.x, seg.y + seg.h);
        cairo_close_path(cr);
    }
    rgba(cr, look.fg, 1.0);
    unsafe {
        cairo_fill(cr);
        cairo_restore(cr);
    }
    let st = super::text::TextStyle { family: &look.family, px: 13.0, bold: true, color: TERM_BG };
    super::text::draw_in_box(cr, name, &st, r.x + 10.0, r.y, r.w - arrow - 12.0, r.h, super::text::Align::Start);
}

/// Width of the prompt segment.
pub fn terminal_prompt_len(cr: *mut Cairo, look: &Look, name: &str, t: f64) -> f64 {
    let st = super::text::TextStyle { family: &look.family, px: 13.0, bold: true, color: look.fg };
    super::text::measure(cr, name, &st).0.ceil() + 22.0 + t * 0.32
}

/// The block cursor; blinks once a second when set to.
pub fn terminal_cursor(cr: *mut Cairo, x: f64, cy: f64, look: &Look, blink: bool) -> Option<Duration> {
    let ms = LocalTime::now().millis;
    let on = !blink || ms < 600;
    if on {
        fill_rounded_rect(cr, x, cy - 8.0, 8.0, 16.0, 1.0, with_alpha(look.fg, 0.9));
    }
    blink.then(|| Duration::from_millis(if on { 600 - ms as u64 } else { 1000 - ms as u64 } + 5))
}

// ── Constellation ─────────────────────────────────────────────────────

/// How far workspace `index`'s star sits from the bar's middle line, as a share of the
/// thickness (the same every time, so the figure keeps its shape).
pub fn star_offset(index: usize) -> f64 {
    let mut rng = Rng(0x2545_F491_4F6C_DD1D ^ (index as u64 + 1).wrapping_mul(0x9E37_79B9));
    rng.next();
    (rng.next() - 0.5) * 0.44
}

/// The star of a workspace place.
pub fn star_point(p: Rect, index: usize, vertical: bool, t: f64) -> (f64, f64) {
    let off = star_offset(index) * t;
    if vertical { (p.x + p.w / 2.0 + off, p.y + p.h / 2.0) } else { (p.x + p.w / 2.0, p.y + p.h / 2.0 + off) }
}

pub fn constellation_line(cr: *mut Cairo, a: (f64, f64), b: (f64, f64)) {
    unsafe {
        cairo_move_to(cr, a.0, a.1);
        cairo_line_to(cr, b.0, b.1);
    }
    rgba(cr, (1.0, 0.85, 0.9, 1.0), 0.35);
    unsafe {
        cairo_set_line_width(cr, 0.8);
        cairo_stroke(cr);
    }
}

/// The light travelling from star `from` to star `to` (`k` 0 to 1 of the way), with its trail.
pub fn constellation_travel(cr: *mut Cairo, from: (f64, f64), to: (f64, f64), k: f64) {
    let (mx, my) = (from.0 + (to.0 - from.0) * k, from.1 + (to.1 - from.1) * k);
    unsafe {
        cairo_move_to(cr, from.0, from.1);
        cairo_line_to(cr, mx, my);
        cairo_set_line_width(cr, 2.0);
        cairo_set_line_cap(cr, LINE_CAP_ROUND);
        let p = linear(from.0, from.1, mx, my, &[(0.0, (1.0, 0.8, 0.85, 0.0)), (1.0, (1.0, 0.8, 0.85, 0.9))]);
        cairo_set_source(cr, p);
        cairo_stroke(cr);
        cairo_pattern_destroy(p);
    }
    star(cr, mx, my, 1.5, 1.0, 7.0);
}

/// Moon phase now: 0 new, 0.5 full.
pub fn moon_phase() -> f64 {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
    // A new moon: 2000-01-06 18:14 UTC.
    let days = (secs - 947_182_440.0) / 86_400.0;
    (days / 29.530_588_853).rem_euclid(1.0)
}

/// The moon at its phase, radius `r`.
pub fn moon(cr: *mut Cairo, cx: f64, cy: f64, r: f64, phase: f64) {
    fill_circle(cr, cx, cy, r, (1.0, 0.93, 0.85, 0.12));
    let k = (2.0 * PI * phase).cos();
    let waxing = phase < 0.5;
    let side = if waxing { 1.0 } else { -1.0 };
    let steps = 24;
    unsafe {
        // The limb, top to bottom on the lit side, then the terminator back up.
        for s in 0..=steps {
            let y = -r + 2.0 * r * s as f64 / steps as f64;
            let x = side * (r * r - y * y).max(0.0).sqrt();
            if s == 0 { cairo_move_to(cr, cx + x, cy + y) } else { cairo_line_to(cr, cx + x, cy + y) }
        }
        for s in (0..=steps).rev() {
            let y = -r + 2.0 * r * s as f64 / steps as f64;
            let x = side * k * (r * r - y * y).max(0.0).sqrt();
            cairo_line_to(cr, cx + x, cy + y);
        }
        cairo_close_path(cr);
    }
    rgba(cr, (1.0, 0.93, 0.85, 1.0), 0.92);
    unsafe { cairo_fill(cr) };
}

/// Seconds between shooting stars for the setting; None: off.
fn shooting_period(cfg: &BarConfig) -> Option<f64> {
    match cfg.constellation_shooting_stars.as_str() {
        "often" => Some(25.0),
        "rare" => Some(120.0),
        _ => None,
    }
}

const SHOOTING_SECS: f64 = 0.9;

/// A shooting star now and then. Returns how long until the bar must be drawn again for it.
pub fn shooting_star(cr: *mut Cairo, cfg: &BarConfig, w: f64, h: f64, st: &mut LooksState, animate: bool) -> Option<Duration> {
    let period = shooting_period(cfg).filter(|_| animate)?;
    let now = Instant::now();
    let next = *st.shooting_next.get_or_insert_with(|| now + Duration::from_secs_f64(period * 0.5));
    if st.shooting_since.is_none() && now >= next {
        let seed = now.elapsed().as_nanos() as u64 ^ next.elapsed().as_nanos() as u64 ^ 0xA5A5;
        st.shooting_since = Some((now, seed));
        let mut rng = Rng(seed | 1);
        st.shooting_next = Some(now + Duration::from_secs_f64(period * (0.6 + 0.8 * rng.next())));
    }
    if let Some((since, seed)) = st.shooting_since {
        let k = since.elapsed().as_secs_f64() / SHOOTING_SECS;
        if k >= 1.0 {
            st.shooting_since = None;
        } else {
            let vertical = matches!(cfg.position.as_str(), "left" | "right");
            let mut rng = Rng(seed | 1);
            let e = 1.0 - (1.0 - k).powi(2);
            let fade = if k > 0.7 { (1.0 - k) / 0.3 } else { 1.0 };
            let (sx, sy, dx, dy) = if vertical {
                let x0 = w * (0.2 + 0.6 * rng.next());
                let y0 = h * (0.15 + 0.5 * rng.next());
                (x0, y0, w * 0.3, 160.0)
            } else {
                let x0 = w * (0.15 + 0.6 * rng.next());
                (x0, h * 0.15, 170.0, h * 0.6)
            };
            let (hx, hy) = (sx + dx * e, sy + dy * e);
            let (tx, ty) = (sx + dx * (e - 0.45).max(0.0), sy + dy * (e - 0.45).max(0.0));
            unsafe {
                cairo_move_to(cr, tx, ty);
                cairo_line_to(cr, hx, hy);
                cairo_set_line_width(cr, 1.4);
                let p = linear(tx, ty, hx, hy, &[(0.0, (1.0, 1.0, 1.0, 0.0)), (1.0, (1.0, 1.0, 1.0, 0.9 * fade))]);
                cairo_set_source(cr, p);
                cairo_stroke(cr);
                cairo_pattern_destroy(p);
            }
            star(cr, hx, hy, 1.5, fade, 8.0);
            crate::ui::keep_animating();
        }
    }
    let wait = st.shooting_next.map(|n| n.saturating_duration_since(now)).unwrap_or(Duration::from_secs(60));
    Some(wait + Duration::from_millis(5))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn star_offsets_stay_inside_the_bar_and_repeat() {
        for i in 0..20 {
            let o = star_offset(i);
            assert!(o.abs() <= 0.22, "{o}");
            assert_eq!(o, star_offset(i));
        }
        assert_ne!(star_offset(0), star_offset(1));
    }

    #[test]
    fn terminal_labels_keep_their_width() {
        let cfg = BarConfig { terminal_names: "web, code".into(), ..BarConfig::default() };
        assert_eq!(terminal_label(&cfg, 0, "1", false, false), "1 :web");
        assert_eq!(terminal_label(&cfg, 1, "2", true, false), "2*:code");
        assert_eq!(terminal_label(&cfg, 2, "3", false, false), "3 ");
        assert_eq!(terminal_label(&cfg, 1, "2", true, true), "2*");
    }

    #[test]
    fn the_moon_phase_is_a_fraction() {
        let p = moon_phase();
        assert!((0.0..1.0).contains(&p));
    }
}
