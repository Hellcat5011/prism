// ─────────────────────────────────────────────────────────────────────────
// desktop/media_looks.rs — the Media Player widget's Karaoke and Ambient styles
//
// Karaoke: a small cover, title and controls over the lyrics, the sung
// line large in the middle and the lines around it smaller and fainter;
// on each new line they glide up. Ambient: the cover blurred into a
// backdrop, the current line large over it, title and artist below.
// Without lyrics (none found, still looking, or lyrics off) both show the
// track instead. The desktop redraws them when the next line is due and
// once a second for the progress bar, at full rate only while a line
// glides in (`Desk::draw_media_look`, `looks_tick`).
// ─────────────────────────────────────────────────────────────────────────

use std::cell::RefCell;

use prism_common::config::WidgetPosition;

use super::layout::Rect;
use super::text::{draw_in_box, fit_px, Align, TextStyle};
use super::widgets::{draw_background, Hit, Hits, Look, MediaView, Rgba};
use crate::cairo_backend::*;
use crate::lyrics::Lyrics;

/// The lyrics part of a frame.
pub struct LyricView<'a> {
    pub lyrics: Option<&'a Lyrics>,
    /// Shown instead of lyrics when there are none ("Looking for lyrics…").
    pub note: &'a str,
    /// The current line (None: before the first).
    pub line: Option<usize>,
    /// 0 → 1 as the current line takes its place (eased).
    pub ease: f64,
}

fn alpha(c: Rgba, a: f64) -> Rgba {
    (c.0, c.1, c.2, a)
}

fn lerp(a: f64, b: f64, t: f64) -> f64 {
    a + (b - a) * t
}

/// Previous, play/pause and next, right-aligned in `r`.
fn controls(cr: *mut Cairo, r: Rect, playing: bool, c: Rgba, hits: &mut Hits) {
    use crate::phone::{ICON_NEXT, ICON_PAUSE, ICON_PLAY, ICON_PREV};
    let s = r.h;
    let i = s * 0.5;
    let mut x = r.x + r.w - s;
    for (icon, hit) in [(ICON_NEXT, Hit::MediaNext), (if playing { ICON_PAUSE } else { ICON_PLAY }, Hit::MediaPlayPause), (ICON_PREV, Hit::MediaPrev)] {
        crate::svg::draw_path(cr, icon, x + (s - i) / 2.0, r.y + (s - i) / 2.0, i, c, None);
        hits.push((hit, Rect { x, y: r.y, w: s, h: s }));
        x -= s + 2.0;
    }
}

fn progress_bar(cr: *mut Cairo, x: f64, y: f64, w: f64, v: &MediaView, track: Rgba, fill: Rgba) {
    fill_rounded_rect(cr, x, y, w, 3.0, 1.5, track);
    if let Some(m) = v.media.filter(|m| m.length_s > 0.0) {
        let f = (v.position / m.length_s).clamp(0.0, 1.0);
        if f > 0.0 {
            fill_rounded_rect(cr, x, y, (w * f).max(3.0), 3.0, 1.5, fill);
        }
    }
}

/// The cover in a rounded square, or a note glyph on a tinted square.
fn cover(cr: *mut Cairo, r: Rect, radius: f64, v: &MediaView, look: &Look) {
    match v.art {
        Some(img) => unsafe {
            let (iw, ih) = (cairo_image_surface_get_width(img) as f64, cairo_image_surface_get_height(img) as f64);
            cairo_save(cr);
            rounded_rect_path(cr, r.x, r.y, r.w, r.h, radius);
            cairo_clip(cr);
            let s = (r.w / iw).max(r.h / ih);
            cairo_translate(cr, r.x + (r.w - iw * s) / 2.0, r.y + (r.h - ih * s) / 2.0);
            cairo_scale(cr, s, s);
            cairo_set_source_surface(cr, img, 0.0, 0.0);
            cairo_pattern_set_filter(cairo_get_source(cr), 1);
            cairo_paint(cr);
            cairo_restore(cr);
        },
        None => {
            fill_rounded_rect(cr, r.x, r.y, r.w, r.h, radius, alpha(look.primary, 0.25));
            draw_in_box(cr, "\u{266a}", &TextStyle { family: &look.family, px: r.h * 0.5, bold: true, color: look.fg }, r.x, r.y, r.w, r.h, Align::Center);
        }
    }
}

// ── Karaoke ───────────────────────────────────────────────────────────────

pub fn draw_karaoke(cr: *mut Cairo, w: f64, h: f64, p: &WidgetPosition, look: &Look, v: &MediaView, ly: &LyricView) -> Hits {
    let mut hits = Hits::new();
    draw_background(cr, w, h, look, p.transparent_bg);
    let family = look.family_for(&p.font_family);
    let pad = (h * 0.07).clamp(10.0, 16.0);
    let Some(m) = v.media else {
        draw_in_box(cr, "Nothing playing", &TextStyle { family: &family, px: 14.0, bold: true, color: alpha(look.fg, 0.6) }, 0.0, 0.0, w, h, Align::Center);
        return hits;
    };
    // Header: cover, title and artist, controls.
    let head = (h * 0.24).clamp(34.0, 56.0);
    cover(cr, Rect { x: pad, y: pad, w: head, h: head }, 8.0, v, look);
    let ctl_h = (head * 0.6).min(30.0);
    let ctl_w = 3.0 * ctl_h + 4.0;
    controls(cr, Rect { x: w - pad - ctl_w, y: pad + (head - ctl_h) / 2.0, w: ctl_w, h: ctl_h }, m.playing, look.fg, &mut hits);
    let tx = pad + head + 12.0;
    let tw = (w - tx - ctl_w - pad - 8.0).max(10.0);
    draw_in_box(cr, &m.title, &TextStyle { family: &family, px: (head * 0.3).clamp(12.0, 16.0), bold: true, color: look.fg }, tx, pad + head * 0.08, tw, head * 0.46, Align::Start);
    draw_in_box(cr, &m.artist, &TextStyle { family: &family, px: (head * 0.24).clamp(10.0, 13.0), bold: false, color: alpha(look.fg, 0.65) }, tx, pad + head * 0.52, tw, head * 0.4, Align::Start);

    // Lyrics between the header and the progress bar.
    let area = Rect { x: pad, y: pad + head + 6.0, w: w - 2.0 * pad, h: h - pad - head - 6.0 - pad - 10.0 };
    progress_bar(cr, pad, h - pad - 3.0, w - 2.0 * pad, v, alpha(look.fg, 0.12), look.primary);
    let Some(lyr) = ly.lyrics.filter(|l| !l.lines.is_empty()) else {
        if !ly.note.is_empty() {
            draw_in_box(cr, ly.note, &TextStyle { family: &family, px: 12.5, bold: false, color: alpha(look.fg, 0.5) }, area.x, area.y, area.w, area.h, Align::Center);
        }
        return hits;
    };
    let line_h = (area.h / 4.2).clamp(18.0, 46.0);
    let (small, big) = (line_h * 0.42, line_h * 0.66);
    let cur = ly.line.map_or(-1, |c| c as isize);
    let centre = area.y + area.h / 2.0;
    unsafe {
        cairo_save(cr);
        cairo_rectangle(cr, area.x - 2.0, area.y, area.w + 4.0, area.h);
        cairo_clip(cr);
        // Drawn into a group, then faded out towards the area's top and bottom edges.
        cairo_push_group(cr);
    }
    let reach = (area.h / line_h / 2.0).ceil() as isize + 1;
    for k in (cur - reach).max(0)..=(cur + reach + 1) {
        let Some((_, text)) = lyr.lines.get(k as usize) else { continue };
        let d = (k - cur) as f64 + (1.0 - ly.ease);
        let y = centre + d * line_h - line_h / 2.0;
        // The line coming in grows as the one leaving shrinks.
        let (px, a, bold) = if k == cur {
            (lerp(small, big, ly.ease), lerp(0.45, 1.0, ly.ease), true)
        } else if k == cur - 1 {
            (lerp(big, small, ly.ease), lerp(1.0, 0.45, ly.ease), false)
        } else {
            (small, (0.45 - 0.13 * (d.abs() - 1.0)).clamp(0.08, 0.45), false)
        };
        let text = if text.is_empty() { "\u{266a}" } else { text.as_str() };
        let st = TextStyle { family: &family, px, bold, color: alpha(if k == cur { look.primary } else { look.fg }, a) };
        let px = fit_px(cr, text, &st, area.w, line_h, (px * 0.7).max(10.0));
        draw_in_box(cr, text, &TextStyle { px, ..st }, area.x, y, area.w, line_h, Align::Center);
    }
    unsafe {
        cairo_pop_group_to_source(cr);
        let fade = (line_h * 0.9 / area.h).min(0.45);
        let mask = cairo_pattern_create_linear(0.0, area.y, 0.0, area.y + area.h);
        cairo_pattern_add_color_stop_rgba(mask, 0.0, 0.0, 0.0, 0.0, 0.0);
        cairo_pattern_add_color_stop_rgba(mask, fade, 0.0, 0.0, 0.0, 1.0);
        cairo_pattern_add_color_stop_rgba(mask, 1.0 - fade, 0.0, 0.0, 0.0, 1.0);
        cairo_pattern_add_color_stop_rgba(mask, 1.0, 0.0, 0.0, 0.0, 0.0);
        cairo_mask(cr, mask);
        cairo_pattern_destroy(mask);
        cairo_restore(cr);
    }
    hits
}

// ── Ambient ───────────────────────────────────────────────────────────────

thread_local! {
    /// The cover shrunk to a few pixels (then drawn large and smooth: a blur), by cover.
    static BLURRED: RefCell<Option<(usize, *mut CairoSurface)>> = const { RefCell::new(None) };
}

/// A soft version of the cover: 8 px, then 48 px, both scaled with bilinear filtering.
fn blurred(img: *mut CairoSurface) -> *mut CairoSurface {
    if let Some(s) = BLURRED.with(|b| b.borrow().filter(|(k, _)| *k == img as usize).map(|(_, s)| s)) {
        return s;
    }
    let scaled = |src: *mut CairoSurface, size: i32| unsafe {
        let (sw, sh) = (cairo_image_surface_get_width(src) as f64, cairo_image_surface_get_height(src) as f64);
        let dst = cairo_image_surface_create(CAIRO_FORMAT_ARGB32, size, size);
        let cr = cairo_create(dst);
        cairo_scale(cr, size as f64 / sw, size as f64 / sh);
        cairo_set_source_surface(cr, src, 0.0, 0.0);
        cairo_pattern_set_filter(cairo_get_source(cr), 1);
        cairo_paint(cr);
        cairo_destroy(cr);
        dst
    };
    let tiny = scaled(img, 8);
    let soft = scaled(tiny, 48);
    unsafe { cairo_surface_destroy(tiny) };
    BLURRED.with(|b| {
        if let Some((_, old)) = b.borrow_mut().replace((img as usize, soft)) {
            unsafe { cairo_surface_destroy(old) };
        }
    });
    soft
}

pub fn draw_ambient(cr: *mut Cairo, w: f64, h: f64, p: &WidgetPosition, look: &Look, v: &MediaView, ly: &LyricView) -> Hits {
    let mut hits = Hits::new();
    let family = look.family_for(&p.font_family);
    let Some(m) = v.media else {
        draw_background(cr, w, h, look, p.transparent_bg);
        draw_in_box(cr, "Nothing playing", &TextStyle { family: &family, px: 14.0, bold: true, color: alpha(look.fg, 0.6) }, 0.0, 0.0, w, h, Align::Center);
        return hits;
    };
    unsafe {
        cairo_save(cr);
        rounded_rect_path(cr, 0.0, 0.0, w, h, 10.0);
        cairo_clip(cr);
    }
    // The backdrop: the blurred cover, else the cover's colours, darkened towards the bottom.
    match v.art {
        Some(img) => unsafe {
            let soft = blurred(img);
            let s = w.max(h) / 48.0 * 1.15;
            cairo_save(cr);
            cairo_translate(cr, (w - 48.0 * s) / 2.0, (h - 48.0 * s) / 2.0);
            cairo_scale(cr, s, s);
            cairo_set_source_surface(cr, soft, 0.0, 0.0);
            cairo_pattern_set_filter(cairo_get_source(cr), 4); // BILINEAR
            cairo_paint(cr);
            cairo_restore(cr);
        },
        None => {
            let (a, b) = (v.palette.back, v.palette.mid);
            fill_rounded_rect_gradient(cr, 0.0, 0.0, w, h, 10.0, alpha(a, 1.0), alpha(b, 1.0), 0.0, 1.0);
        }
    }
    unsafe {
        let pat = cairo_pattern_create_linear(0.0, 0.0, 0.0, h);
        cairo_pattern_add_color_stop_rgba(pat, 0.0, 0.0, 0.0, 0.0, 0.15);
        cairo_pattern_add_color_stop_rgba(pat, 1.0, 0.0, 0.0, 0.0, 0.6);
        cairo_set_source(cr, pat);
        cairo_paint(cr);
        cairo_pattern_destroy(pat);
    }
    let white = (1.0, 1.0, 1.0, 1.0);
    let pad = (h * 0.08).clamp(12.0, 20.0);
    // Title and artist at the bottom left, controls at the bottom right.
    let ctl_h = (h * 0.15).clamp(22.0, 32.0);
    let ctl_w = 3.0 * ctl_h + 4.0;
    let base = h - pad - 8.0;
    controls(cr, Rect { x: w - pad - ctl_w, y: base - ctl_h, w: ctl_w, h: ctl_h }, m.playing, white, &mut hits);
    let tw = w - 2.0 * pad - ctl_w - 10.0;
    let artist_px = (h * 0.07).clamp(11.0, 14.0);
    draw_in_box(cr, &m.artist, &TextStyle { family: &family, px: artist_px, bold: false, color: alpha(white, 0.75) }, pad, base - artist_px * 1.5, tw, artist_px * 1.5, Align::Start);
    let title_px = (h * 0.11).clamp(14.0, 24.0);
    let title_y = base - artist_px * 1.5 - title_px * 1.4;
    draw_in_box(cr, &m.title, &TextStyle { family: &family, px: title_px, bold: true, color: white }, pad, title_y, tw, title_px * 1.4, Align::Start);
    progress_bar(cr, pad, h - pad + 2.0, w - 2.0 * pad, v, alpha(white, 0.25), alpha(white, 0.9));

    // The sung line above, the previous one fading up and out.
    let area = Rect { x: pad, y: pad, w: w - 2.0 * pad, h: title_y - pad - 6.0 };
    if area.h > 20.0 {
        match ly.lyrics.filter(|l| !l.lines.is_empty()) {
            Some(lyr) => {
                let px = (area.h * 0.34).clamp(14.0, 34.0);
                let draw_line = |k: usize, a: f64, dy: f64| {
                    let Some((_, text)) = lyr.lines.get(k) else { return };
                    let text = if text.is_empty() { "\u{266a}" } else { text.as_str() };
                    let st = TextStyle { family: &family, px, bold: true, color: alpha(white, a) };
                    let fit = fit_px(cr, text, &st, area.w, area.h, (px * 0.6).max(12.0));
                    super::text::wrapped(cr, text, &TextStyle { px: fit, ..st }, area.w, Some((area.x, area.y + area.h * 0.15 + dy)));
                };
                if let Some(c) = ly.line {
                    if ly.ease < 1.0 && c > 0 {
                        draw_line(c - 1, 1.0 - ly.ease, -12.0 * ly.ease);
                    }
                    draw_line(c, ly.ease, 12.0 * (1.0 - ly.ease));
                } else {
                    // Before the first line: it waits, faint.
                    draw_line(0, 0.35, 0.0);
                }
            }
            None if !ly.note.is_empty() => {
                draw_in_box(cr, ly.note, &TextStyle { family: &family, px: 12.5, bold: false, color: alpha(white, 0.6) }, area.x, area.y, area.w, area.h, Align::Start);
            }
            None => {}
        }
    }
    unsafe { cairo_restore(cr) };
    hits
}
