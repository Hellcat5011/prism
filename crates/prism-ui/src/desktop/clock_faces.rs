// ─────────────────────────────────────────────────────────────────────────
// desktop/clock_faces.rs — the digital clock widget's other faces
// (`style`): Stacked (hour over an outlined minute, the day written
// up the side in a gradient), Tiles (two-tone 2×2 digits cut apart where they overlap) and Outline (thin outlined
// digits, dot colon). Each face has its own fixed fonts: the widget's font
// option is for the Classic face only.
// ─────────────────────────────────────────────────────────────────────────

use std::f64::consts::PI;
use std::sync::atomic::{AtomicBool, Ordering};

use prism_common::config::WidgetPosition;

use super::text::{draw_in_box, draw_ink, fit_px, ink_extents, ink_path, Align, TextStyle};
use super::widgets::{hsla, rgb_to_hsl, LocalTime, Look, Rgba};
use crate::cairo_backend::*;

/// Heavy digits (Stacked).
const HEAVY: &str = "Inter Display, Inter, Sans Black";
/// Rounded heavy digits (Tiles; deploy/fonts, the installer offers it).
const TILES: &str = "Baloo 2, Inter Display, Inter, Sans ExtraBold";
/// Light digits for outlining (Outline).
const LIGHT: &str = "Inter Display, Inter, Sans Medium";
/// The handwritten day (deploy/fonts; the installer offers it).
const SCRIPT: &str = "Water Brush, Fast Hand, Sans";

/// The face to draw for `style`.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Face {
    Classic,
    Stacked,
    Tiles,
    Outline,
}

impl Face {
    pub const ALL: [Face; 4] = [Face::Classic, Face::Stacked, Face::Tiles, Face::Outline];

    pub fn from_style(s: &str) -> Face {
        match s {
            "stacked" => Face::Stacked,
            "tiles" => Face::Tiles,
            "outline" => Face::Outline,
            _ => Face::Classic,
        }
    }

    pub fn style(self) -> &'static str {
        match self {
            Face::Classic => "",
            Face::Stacked => "stacked",
            Face::Tiles => "tiles",
            Face::Outline => "outline",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Face::Classic => "Classic",
            Face::Stacked => "Stacked",
            Face::Tiles => "Tiles",
            Face::Outline => "Outline",
        }
    }

    /// Whether the face shows the date (and so the "Hide date" option applies).
    pub fn has_date(self) -> bool {
        self != Face::Tiles
    }

    /// Whether the widget's font option applies (the other faces pick their own fonts).
    pub fn custom_font(self) -> bool {
        self == Face::Classic
    }
}

static H24: AtomicBool = AtomicBool::new(true);

/// 24-hour digits on the faces, following the bar's clock format (12-hour when it uses %I or %l).
pub fn set_clock_format(fmt: &str) {
    H24.store(!(fmt.contains("%I") || fmt.contains("%l") || fmt.contains("%r")), Ordering::Relaxed);
}

/// The hour as two digits, 24- or 12-hour.
fn hour_digits(now: &LocalTime) -> String {
    let h = if H24.load(Ordering::Relaxed) {
        now.hour
    } else if now.hour.is_multiple_of(12) {
        12
    } else {
        now.hour % 12
    };
    format!("{h:02}")
}

fn with_alpha(c: Rgba, a: f64) -> Rgba {
    (c.0, c.1, c.2, c.3 * a)
}

/// Content box of the faces: the widget less a margin that scales with it.
fn content(w: f64, h: f64) -> (f64, f64, f64, f64) {
    let m = (w.min(h) * 0.08).clamp(8.0, 22.0).round();
    (m, m, (w - 2.0 * m).max(1.0), (h - 2.0 * m).max(1.0))
}

// ── Stacked ───────────────────────────────────────────────────────────────

/// A face's font; tests may try another through `env`.
fn font(env: &str, default: &str) -> String {
    #[cfg(test)]
    if let Ok(f) = std::env::var(env) {
        return f;
    }
    let _ = env;
    default.to_string()
}

/// The day's gradient: from the theme's primary hue to a neighbour a little further round the
/// wheel, fully saturated; light on dark themes, deep on light ones.
fn day_stops(look: &Look) -> [Rgba; 2] {
    let (h, _, _) = rgb_to_hsl(look.primary.0, look.primary.1, look.primary.2);
    let (_, _, fg_l) = rgb_to_hsl(look.fg.0, look.fg.1, look.fg.2);
    let (l0, l1) = if fg_l > 0.5 { (0.68, 0.62) } else { (0.42, 0.5) };
    [hsla(h, 0.95, l0), hsla((h + 0.13).rem_euclid(1.0), 0.95, l1)]
}

pub fn draw_stacked(cr: *mut Cairo, w: f64, h: f64, p: &WidgetPosition, look: &Look, now: &LocalTime) {
    let (fx, fy, fw, fh) = content(w, h);
    let hour = hour_digits(now);
    let minute = format!("{:02}", now.minute);
    let heavy = font("PRISM_CLOCK_HEAVY", HEAVY);
    let script = font("PRISM_CLOCK_TAG", SCRIPT);

    // Measured at a 100 px reference and scaled together at the end. The day is written up the
    // side, as tall as the two lines of digits, its first strokes leaking onto them.
    let probe = TextStyle { family: &heavy, px: 100.0, bold: false, color: look.fg };
    let (_, _, hw, hh) = ink_extents(cr, &hour, &probe);
    let (_, _, mw, mh) = ink_extents(cr, &minute, &probe);
    let line_gap = 0.08 * hh;
    let tall = hh + line_gap + mh;
    let digits_w = hw.max(mw);

    let day = now.format("%A");
    let day_probe = TextStyle { family: &script, px: 100.0, bold: false, color: look.primary };
    let (_, _, dlen, dthick) = ink_extents(cr, &day, &day_probe);
    let day_px = 100.0 * tall / dlen.max(1.0);
    let day_t = dthick * tall / dlen.max(1.0);
    let leak = day_t * 0.2;
    let total_w = if p.hide_date { digits_w } else { digits_w - leak + day_t };

    let s = (fw / total_w.max(1.0)).min(fh / tall.max(1.0));
    let st = TextStyle { px: (100.0 * s).floor().max(8.0), ..probe };
    let (_, _, hw, hh) = ink_extents(cr, &hour, &st);
    let (_, _, mw, mh) = ink_extents(cr, &minute, &st);
    let line_gap = line_gap * s;
    let tall = hh + line_gap + mh;
    let x = fx + (fw - total_w * s) / 2.0;
    let top = fy + (fh - tall) / 2.0;
    let digits_w = hw.max(mw);
    draw_ink(cr, &hour, &st, x + (digits_w - hw) / 2.0, top, None);
    let lw = (st.px * 0.022).max(1.2);
    draw_ink(cr, &minute, &TextStyle { color: look.primary, ..st }, x + (digits_w - mw) / 2.0 + lw / 2.0, top + hh + line_gap, Some(lw));
    if p.hide_date {
        return;
    }

    let day_st = TextStyle { px: day_px * s, ..day_probe };
    let (_, _, dlen, _) = ink_extents(cr, &day, &day_st);
    let along = (tall - dlen) / 2.0;
    // A stroke of the same paint fattens the brush.
    let pen = (day_st.px * 0.07).max(1.5);
    let shadow = (day_st.px * 0.07).max(1.5);
    unsafe {
        cairo_save(cr);
        // A quarter turn: x runs up from the bottom, y to the right.
        cairo_translate(cr, x + digits_w - leak * s, top + tall);
        cairo_rotate(cr, -PI / 2.0);
        cairo_set_line_join(cr, 1);
        cairo_set_line_cap(cr, 1);
        // A heavy offset shadow (down and right on screen) lifts it off the digits it crosses.
        let bg = with_alpha(look.background, 0.9);
        ink_path(cr, &day, &day_st, along - shadow, shadow);
        cairo_set_source_rgba(cr, bg.0, bg.1, bg.2, bg.3);
        cairo_set_line_width(cr, pen);
        cairo_fill_preserve(cr);
        cairo_stroke(cr);
        // The day in a gradient along its length.
        let grad = cairo_pattern_create_linear(along, 0.0, along + dlen, 0.0);
        for (k, c) in day_stops(look).iter().enumerate() {
            cairo_pattern_add_color_stop_rgba(grad, k as f64, c.0, c.1, c.2, 1.0);
        }
        ink_path(cr, &day, &day_st, along, 0.0);
        cairo_set_source(cr, grad);
        cairo_fill_preserve(cr);
        cairo_stroke(cr);
        cairo_pattern_destroy(grad);
        cairo_restore(cr);
    }
}

// ── Tiles ─────────────────────────────────────────────────────────────────

pub fn draw_tiles(cr: *mut Cairo, w: f64, h: f64, _p: &WidgetPosition, look: &Look, now: &LocalTime) {
    let (fx, fy, fw, fh) = content(w, h);
    let digits: Vec<char> = format!("{}{:02}", hour_digits(now), now.minute).chars().collect();
    let family = font("PRISM_CLOCK_TILES", TILES);
    // Every digit is measured against the widest one so the block keeps its shape all day.
    let probe = TextStyle { family: &family, px: 100.0, bold: false, color: look.fg };
    let (_, _, _, ih) = ink_extents(cr, "0", &probe);
    let iw = ('0'..='9').map(|c| ink_extents(cr, &c.to_string(), &probe).2).fold(0.0, f64::max);
    // Set too tight on purpose: the right digit lies over the left, the bottom row over the top.
    let (row_gap, col_gap) = (-0.06 * ih, -0.1 * iw);
    let (bw, bh) = (2.0 * iw + col_gap, 2.0 * ih + row_gap);
    let scale = (fw / bw).min(fh / bh);
    let st = TextStyle { px: (100.0 * scale).floor().max(8.0), ..probe };
    let (cw, ch) = (iw * scale, ih * scale);
    let (cg, rg) = (col_gap * scale, row_gap * scale);
    let ox = fx + (fw - (2.0 * cw + cg)) / 2.0;
    let oy = fy + (fh - (2.0 * ch + rg)) / 2.0;
    let tones = [look.fg, look.primary];
    // Each digit cuts a thin gap around itself into the ones below it, so overlaps read as
    // separate pieces. Drawn in a group so the cut never reaches the widget's background.
    let gap = (ch * 0.03).max(1.5);
    unsafe {
        cairo_push_group(cr);
        cairo_set_line_join(cr, 1);
    }
    for (k, d) in digits.iter().enumerate() {
        let (row, col) = (k / 2, k % 2);
        let text = d.to_string();
        let (_, _, dw, dh) = ink_extents(cr, &text, &st);
        // Left digits lean right, right digits lean left, so they meet in the middle.
        let x = ox + col as f64 * (cw + cg) + if col == 0 { cw - dw } else { 0.0 };
        let y = oy + row as f64 * (ch + rg) + (ch - dh);
        let c = tones[(row + col) % 2];
        ink_path(cr, &text, &st, x, y);
        unsafe {
            cairo_set_operator(cr, CAIRO_OPERATOR_CLEAR);
            cairo_set_line_width(cr, gap * 2.0);
            cairo_stroke_preserve(cr);
            cairo_set_operator(cr, 2); // OVER
            cairo_set_source_rgba(cr, c.0, c.1, c.2, c.3);
            cairo_fill(cr);
        }
    }
    unsafe {
        cairo_pop_group_to_source(cr);
        cairo_paint(cr);
    }
}

// ── Outline ───────────────────────────────────────────────────────────────

pub fn draw_outline(cr: *mut Cairo, w: f64, h: f64, p: &WidgetPosition, look: &Look, now: &LocalTime) {
    let (fx, fy, fw, fh) = content(w, h);
    let hour = hour_digits(now);
    let minute = format!("{:02}", now.minute);
    let date_h = if p.hide_date { 0.0 } else { (fh * 0.16).clamp(12.0, 34.0) };
    let time_h = (fh - date_h * 1.3).max(1.0);

    let probe = TextStyle { family: LIGHT, px: 100.0, bold: false, color: look.fg };
    let (_, _, hw, hh) = ink_extents(cr, &hour, &probe);
    let (_, _, mw, mh) = ink_extents(cr, &minute, &probe);
    let ih = hh.max(mh);
    let dot = ih * 0.2;
    let gap = ih * 0.12;
    let total_w = hw + mw + dot + 2.0 * gap;
    let scale = (fw / total_w).min(time_h / ih);
    let st = TextStyle { px: (100.0 * scale).floor().max(8.0), ..probe };
    let (_, _, hw, hh) = ink_extents(cr, &hour, &st);
    let (_, _, mw, mh) = ink_extents(cr, &minute, &st);
    let (ih, dot, gap) = (hh.max(mh), dot * scale, gap * scale);
    let total_w = hw + mw + dot + 2.0 * gap;
    let x = fx + (fw - total_w) / 2.0;
    let top = fy + (time_h - ih) / 2.0;
    let lw = (st.px * 0.013).max(1.2);
    let stroke = TextStyle { color: with_alpha(look.fg, 0.85), ..st };
    draw_ink(cr, &hour, &stroke, x, top + ih - hh, Some(lw));
    draw_ink(cr, &minute, &stroke, x + hw + 2.0 * gap + dot, top + ih - mh, Some(lw));
    let dc = with_alpha(look.fg, 0.6);
    let cx = x + hw + gap + dot / 2.0;
    unsafe {
        cairo_set_source_rgba(cr, dc.0, dc.1, dc.2, dc.3);
        for at in [0.3, 0.76] {
            cairo_new_path(cr);
            cairo_arc(cr, cx, top + ih * at, dot / 2.0, 0.0, PI * 2.0);
            cairo_fill(cr);
        }
    }

    if !p.hide_date {
        let date = now.format("%A  %-d %B").to_uppercase();
        let st = TextStyle { family: LIGHT, px: date_h * 0.7, bold: false, color: with_alpha(look.fg, 0.75) };
        let px = fit_px(cr, &date, &st, total_w, date_h, 7.0);
        draw_in_box(cr, &date, &TextStyle { px, ..st }, x, fy + fh - date_h, total_w, date_h, Align::Center);
    }
}

#[cfg(test)]
mod depth {
    use super::*;
    use crate::desktop::widgets::draw_clock;

    /// The depth effect cuts the scenery's mask out of a widget after it is drawn (DEST_OUT over
    /// the whole buffer). Every face must leave cairo as it found it (no open group, clip or
    /// operator), so the cut removes all of its pixels under the mask and none elsewhere.
    #[test]
    fn faces_take_the_depth_cut() {
        let theme = prism_common::Theme::default();
        let cfg = prism_common::Config::default();
        let look = Look::new(&crate::ui::Style::new(&cfg, &theme), &theme);
        let (w, h) = (360, 260);
        for face in Face::ALL {
            for hide_date in [false, true] {
                let mut p = cfg.desktop_layout.clock.clone();
                p.style = face.style().into();
                p.hide_date = hide_date;
                p.transparent_bg = true;
                let mut now = LocalTime::now();
                now.hour = 16;
                now.minute = 56;
                unsafe {
                    let surf = cairo_image_surface_create(0, w, h);
                    let cr = cairo_create(surf);
                    draw_clock(cr, w as f64, h as f64, &p, &look, &now);
                    // The scenery: opaque over the left half.
                    let mask = cairo_image_surface_create(0, w, h);
                    let mc = cairo_create(mask);
                    cairo_set_source_rgba(mc, 0.0, 0.0, 0.0, 1.0);
                    cairo_rectangle(mc, 0.0, 0.0, w as f64 / 2.0, h as f64);
                    cairo_fill(mc);
                    cairo_destroy(mc);
                    cairo_save(cr);
                    cairo_set_operator(cr, CAIRO_OPERATOR_DEST_OUT);
                    cairo_set_source_surface(cr, mask, 0.0, 0.0);
                    cairo_paint(cr);
                    cairo_restore(cr);
                    cairo_surface_flush(surf);
                    let data = cairo_image_surface_get_data(surf);
                    let stride = cairo_image_surface_get_stride(surf) as usize;
                    let alpha = |x: usize, y: usize| *data.add(y * stride + x * 4 + 3);
                    let (mut left, mut right) = (0, 0);
                    for y in 0..h as usize {
                        for x in 0..w as usize {
                            if alpha(x, y) > 0 {
                                if x < w as usize / 2 {
                                    left += 1;
                                } else {
                                    right += 1;
                                }
                            }
                        }
                    }
                    cairo_destroy(cr);
                    cairo_surface_destroy(mask);
                    cairo_surface_destroy(surf);
                    assert_eq!(left, 0, "{face:?} (hide_date {hide_date}) kept pixels under the mask");
                    assert!(right > 0, "{face:?} (hide_date {hide_date}) drew nothing");
                }
            }
        }
    }
}

#[cfg(test)]
mod render {
    use super::*;
    use crate::desktop::widgets::draw_clock;

    /// `PRISM_CLOCK_RENDER_DIR=<dir> cargo test --release -p prism-ui clock_faces_png -- --ignored`
    #[test]
    #[ignore]
    fn clock_faces_png() {
        let dir = std::env::var("PRISM_CLOCK_RENDER_DIR").unwrap_or_else(|_| "/tmp".into());
        let cfg = prism_common::Config::load();
        let theme = prism_common::Theme::load();
        let style = crate::ui::Style::new(&cfg, &theme);
        let look = Look::new(&style, &theme);
        set_clock_format(&cfg.bar.clock_format);
        let faces = [
            ("", 360, 180, false),
            ("stacked", 360, 260, false),
            ("stacked", 240, 260, true),
            ("tiles", 220, 260, false),
            ("outline", 420, 180, false),
            ("outline", 420, 140, true),
        ];
        for (face, w, h, hide) in faces {
            let mut p = cfg.desktop_layout.clock.clone();
            p.style = face.into();
            p.hide_date = hide;
            p.transparent_bg = false;
            let mut now = LocalTime::now();
            let hm = std::env::var("PRISM_CLOCK_TIME").unwrap_or_else(|_| "1710".into());
            now.hour = hm[..2].parse().unwrap_or(17);
            now.minute = hm[2..].parse().unwrap_or(10);
            unsafe {
                let surf = cairo_image_surface_create(0, w, h);
                let cr = cairo_create(surf);
                draw_clock(cr, w as f64, h as f64, &p, &look, &now);
                let name = format!("{dir}/clock-{}{}.png", if face.is_empty() { "classic" } else { face }, if hide { "-nodate" } else { "" });
                let path = std::ffi::CString::new(name).unwrap();
                cairo_surface_write_to_png(surf, path.as_ptr());
                cairo_destroy(cr);
                cairo_surface_destroy(surf);
            }
        }
    }
}
