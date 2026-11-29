// ─────────────────────────────────────────────────────────────────────────
// desktop/weather_looks.rs — the Weather widget's other styles
//
// Forecast: now and the next days in columns, each with a bar showing its
// low-to-high span within the week's range. Sentence: the weather as a
// line of text with the numbers picked out. Scene: an illustrated sky
// behind the temperature.
//
// The Scene is built to cost next to nothing: the sky (gradient, sun or
// moon placed by sunrise and sunset, stars) is drawn once into a cached
// surface and only redrawn when the weather, the size or the sun's place
// changes. A frame paints that cache and then the few things that move
// (clouds, rain, snow, twinkling), whose positions are pure functions of
// the clock, so there is no state to step. The desktop asks for frames
// about 12 times a second only while something moves, never while windows
// cover the desktop, in game mode or with animations off (`looks_tick`).
// ─────────────────────────────────────────────────────────────────────────

use std::cell::RefCell;
use std::f64::consts::{PI, TAU};

use prism_common::config::WidgetPosition;

use super::layout::Rect;
use super::text::{draw_in_box, escape, fit_px, wrapped_markup, Align, TextStyle};
use super::widgets::{draw_background, Hit, Hits, LocalTime, Look, Rgba};
use crate::cairo_backend::*;
use crate::weather::{describe, glyph_path, Glyph, Weather};

type Data = (Option<Weather>, Option<String>);

fn alpha(c: Rgba, a: f64) -> Rgba {
    (c.0, c.1, c.2, a)
}

fn set_rgba(cr: *mut Cairo, c: Rgba) {
    unsafe { cairo_set_source_rgba(cr, c.0, c.1, c.2, c.3) }
}

fn wall_secs() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

/// A repeatable pseudo-random number in 0..1 for (`i`, `salt`).
fn hash(i: usize, salt: usize) -> f64 {
    let mut x = (i as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ (salt as u64).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^= x >> 31;
    x = x.wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^= x >> 29;
    (x % 10_000) as f64 / 10_000.0
}

/// Loading or failed: the message, and a click fetches again. None when there is weather.
fn waiting(cr: *mut Cairo, w: f64, h: f64, family: &str, look: &Look, data: &Data) -> Option<Hits> {
    if data.0.is_some() {
        return None;
    }
    let msg = data.1.clone().unwrap_or_else(|| "Loading weather\u{2026}".into());
    draw_in_box(cr, &msg, &TextStyle { family, px: 13.0, bold: true, color: alpha(look.fg, 0.65) }, 16.0, 0.0, w - 32.0, h, Align::Center);
    Some(vec![(Hit::WeatherRefresh, Rect { x: 0.0, y: 0.0, w, h })])
}

fn deg(t: f64) -> String {
    format!("{t:.0}\u{b0}")
}

// ── Forecast strip ────────────────────────────────────────────────────────

pub fn draw_forecast(cr: *mut Cairo, w: f64, h: f64, p: &WidgetPosition, look: &Look, data: &Data) -> Hits {
    const PAD: f64 = 14.0;
    draw_background(cr, w, h, look, p.transparent_bg);
    let family = look.family_for(&p.font_family);
    if let Some(hits) = waiting(cr, w, h, &family, look, data) {
        return hits;
    }
    let wx = data.0.as_ref().expect("checked by waiting");
    // Columns: today, then as many days as fit at 54 px or more.
    let fit = (((w - 2.0 * PAD) / 54.0).floor() as usize).max(1);
    let n = (1 + wx.days.len()).min(fit);
    let cw = (w - 2.0 * PAD) / n as f64;
    let cols: Vec<(String, u32, bool, f64, f64)> = std::iter::once(("Now".to_string(), wx.code, wx.is_day, wx.today_max, wx.today_min))
        .chain(wx.days.iter().map(|d| (d.name.clone(), d.code, true, d.max, d.min)))
        .take(n)
        .collect();
    let lo = cols.iter().map(|c| c.4).fold(f64::INFINITY, f64::min);
    let hi = cols.iter().map(|c| c.3).fold(f64::NEG_INFINITY, f64::max);
    let span = (hi - lo).max(1.0);
    let muted = alpha(look.fg, 0.6);
    let name_h = 18.0;
    let glyph = (cw * 0.42).clamp(16.0, 28.0);
    let temp_h = 18.0;
    let top = PAD;
    let bar_top = top + name_h + 8.0 + glyph + 8.0 + temp_h + 4.0;
    let bar_bottom = h - PAD - temp_h - 4.0;
    let bar_h = (bar_bottom - bar_top).max(0.0);
    for (k, (name, code, day, max, min)) in cols.iter().enumerate() {
        let x = PAD + k as f64 * cw;
        let now = k == 0;
        if now {
            fill_rounded_rect(cr, x + 2.0, top - 6.0, cw - 4.0, h - 2.0 * PAD + 12.0, 12.0, alpha(look.primary, 0.14));
        }
        draw_in_box(cr, name, &TextStyle { family: &family, px: 12.0, bold: true, color: if now { look.fg } else { muted } }, x, top, cw, name_h, Align::Center);
        let (_, g) = describe(*code);
        crate::svg::draw_path(cr, glyph_path(g, *day), x + (cw - glyph) / 2.0, top + name_h + 8.0, glyph, look.fg, Some(1.8));
        let ty = top + name_h + 8.0 + glyph + 8.0;
        let label = if now { deg(wx.temp) } else { deg(*max) };
        draw_in_box(cr, &label, &TextStyle { family: &family, px: 14.0, bold: true, color: look.fg }, x, ty, cw, temp_h, Align::Center);
        if bar_h >= 16.0 {
            // The day's span within the week's range, top = warmest.
            let bx = x + cw / 2.0 - 3.0;
            fill_rounded_rect(cr, bx, bar_top, 6.0, bar_h, 3.0, alpha(look.fg, 0.1));
            let y_of = |t: f64| bar_top + bar_h * (1.0 - (t - lo) / span);
            let (y0, y1) = (y_of(*max), y_of(*min));
            fill_rounded_rect(cr, bx, y0, 6.0, (y1 - y0).max(6.0), 3.0, if now { look.primary } else { alpha(look.primary, 0.7) });
            if now {
                // Where the temperature is now.
                fill_circle(cr, bx + 3.0, y_of(wx.temp.clamp(*min, *max)), 4.5, look.fg);
            }
        }
        let low = deg(*min);
        draw_in_box(cr, &low, &TextStyle { family: &family, px: 11.5, bold: false, color: muted }, x, h - PAD - temp_h, cw, temp_h, Align::Center);
    }
    vec![(Hit::WeatherRefresh, Rect { x: 0.0, y: 0.0, w, h })]
}

// ── Sentence ──────────────────────────────────────────────────────────────

/// The condition as the end of "It's 14° and …".
fn phrase(code: u32, day: bool) -> &'static str {
    match (code, day) {
        (0 | 1, true) => "clear",
        (0 | 1, false) => "a clear night",
        (2, _) => "partly cloudy",
        (3, _) => "overcast",
        (45 | 48, _) => "foggy",
        (51..=57, _) => "drizzling",
        (61..=67 | 80..=82, _) => "raining",
        (71..=77 | 85 | 86, _) => "snowing",
        (95..=99, _) => "stormy",
        _ => "cloudy",
    }
}

fn hex(c: Rgba) -> String {
    format!("#{:02x}{:02x}{:02x}", (c.0 * 255.0) as u8, (c.1 * 255.0) as u8, (c.2 * 255.0) as u8)
}

pub fn draw_sentence(cr: *mut Cairo, w: f64, h: f64, p: &WidgetPosition, look: &Look, data: &Data) -> Hits {
    const PAD: f64 = 20.0;
    draw_background(cr, w, h, look, p.transparent_bg);
    let family = look.family_for(&p.font_family);
    if let Some(hits) = waiting(cr, w, h, &family, look, data) {
        return hits;
    }
    let wx = data.0.as_ref().expect("checked by waiting");
    let accent = hex(look.primary);
    let pick = |s: &str| format!("<span foreground=\"{accent}\" weight=\"bold\">{}</span>", escape(s));
    let place = if wx.place.is_empty() { String::new() } else { format!(" in {}", escape(&wx.place)) };
    let main = format!("It\u{2019}s {} and {}{place}.", pick(&deg(wx.temp)), pick(phrase(wx.code, wx.is_day)));
    let mut more = format!("Feels like {}. Today {} to {}.", deg(wx.feels), deg(wx.today_min), deg(wx.today_max));
    if let Some(d) = wx.days.first() {
        more.push_str(&format!(" Tomorrow {} and {}.", deg(d.max), phrase(d.code, true)));
    }
    let tw = w - 2.0 * PAD;
    let sub = TextStyle { family: &family, px: (h * 0.075).clamp(11.0, 15.0), bold: false, color: alpha(look.fg, 0.65) };
    let sub_h = wrapped_markup(cr, &escape(&more), &sub, tw, None);
    // The largest size at which the main line fits above the small print.
    let room = h - 2.0 * PAD - sub_h - 10.0;
    let mut px = (h * 0.24).clamp(16.0, 56.0);
    let st = |px: f64| TextStyle { family: &family, px, bold: false, color: look.fg };
    while px > 14.0 && wrapped_markup(cr, &main, &st(px), tw, None) > room {
        px -= 1.0;
    }
    let main_h = wrapped_markup(cr, &main, &st(px), tw, None);
    let y = (h - main_h - 10.0 - sub_h) / 2.0;
    wrapped_markup(cr, &main, &st(px), tw, Some((PAD, y)));
    if room > 0.0 {
        wrapped_markup(cr, &escape(&more), &sub, tw, Some((PAD, y + main_h + 10.0)));
    }
    vec![(Hit::WeatherRefresh, Rect { x: 0.0, y: 0.0, w, h })]
}

// ── Scene ─────────────────────────────────────────────────────────────────

/// What moves in the sky for a weather code.
#[derive(Clone, Copy, PartialEq)]
enum Sky {
    Clear,
    Clouds(u8),
    Fog,
    Rain(bool),
    Snow,
}

fn sky_of(code: u32) -> Sky {
    match describe(code).1 {
        Glyph::Clear => Sky::Clear,
        Glyph::PartCloud => Sky::Clouds(2),
        Glyph::Cloud => Sky::Clouds(4),
        Glyph::Fog => Sky::Fog,
        Glyph::Rain => Sky::Rain(false),
        Glyph::Storm => Sky::Rain(true),
        Glyph::Snow => Sky::Snow,
    }
}

/// Whether the Scene has anything moving: a clear day is still.
pub fn scene_animates(data: &Data) -> bool {
    data.0.as_ref().is_some_and(|wx| !(sky_of(wx.code) == Sky::Clear && wx.is_day))
}

/// Where the sun (by day) or moon (by night) is on its arc: 0 rising, 1 setting.
fn arc_progress(wx: &Weather) -> f64 {
    let now = LocalTime::now();
    let m = (now.hour * 60 + now.minute) as f64;
    let (rise, set) = (wx.sunrise as f64, wx.sunset as f64);
    if wx.is_day {
        ((m - rise) / (set - rise).max(1.0)).clamp(0.0, 1.0)
    } else {
        let night = 1440.0 - (set - rise);
        let since = if m >= set { m - set } else { m + 1440.0 - set };
        (since / night.max(1.0)).clamp(0.0, 1.0)
    }
}

fn mix(a: Rgba, b: Rgba, t: f64) -> Rgba {
    (a.0 + (b.0 - a.0) * t, a.1 + (b.1 - a.1) * t, a.2 + (b.2 - a.2) * t, a.3 + (b.3 - a.3) * t)
}

/// Sky colours (top, bottom), nudged towards the theme so the scene sits with the rest.
fn sky_colours(sky: Sky, day: bool, progress: f64, look: &Look) -> (Rgba, Rgba) {
    let (top, bottom) = match (sky, day) {
        (Sky::Clear, true) | (Sky::Clouds(2), true) => ((0.22, 0.50, 0.86, 1.0), (0.62, 0.80, 0.96, 1.0)),
        (Sky::Clouds(_), true) | (Sky::Fog, true) => ((0.45, 0.52, 0.60, 1.0), (0.72, 0.76, 0.80, 1.0)),
        (Sky::Rain(_), true) => ((0.28, 0.33, 0.40, 1.0), (0.50, 0.55, 0.60, 1.0)),
        (Sky::Snow, true) => ((0.62, 0.68, 0.76, 1.0), (0.86, 0.89, 0.93, 1.0)),
        (Sky::Clear, false) | (Sky::Clouds(2), false) => ((0.03, 0.05, 0.14, 1.0), (0.10, 0.14, 0.30, 1.0)),
        (_, false) => ((0.06, 0.07, 0.11, 1.0), (0.16, 0.18, 0.24, 1.0)),
    };
    // Dawn and dusk warm the horizon by day.
    let edge = if day { (1.0 - (progress * 2.0 - 1.0).abs() * 1.0).min(1.0) } else { 1.0 };
    let warm = if day { ((0.25 - edge.min(0.25)) / 0.25).clamp(0.0, 1.0) * 0.55 } else { 0.0 };
    let bottom = mix(bottom, (0.98, 0.62, 0.42, 1.0), warm);
    let tint = alpha(look.primary, 1.0);
    (mix(top, tint, 0.12), mix(bottom, tint, 0.08))
}

/// The cached still part of the sky: key and surface.
struct Still {
    key: String,
    surf: *mut CairoSurface,
}

thread_local! {
    /// A few sizes at once: the desktop's widget and Settings' preview.
    static STILLS: RefCell<Vec<Still>> = const { RefCell::new(Vec::new()) };
}

fn still_sky(w: f64, h: f64, wx: &Weather, look: &Look) -> *mut CairoSurface {
    let sky = sky_of(wx.code);
    let progress = arc_progress(wx);
    let (top, bottom) = sky_colours(sky, wx.is_day, progress, look);
    // The sun moves about a pixel every few minutes: redraw at 1/200 steps of its arc.
    let key = format!("{w:.0}x{h:.0} {} {} {:.0} {top:?}{bottom:?}", wx.code, wx.is_day, progress * 200.0);
    if let Some(s) = STILLS.with(|c| c.borrow().iter().find(|s| s.key == key).map(|s| s.surf)) {
        return s;
    }
    let surf = unsafe { cairo_image_surface_create(0, w.ceil() as i32, h.ceil() as i32) };
    let cr = unsafe { cairo_create(surf) };
    unsafe {
        let pat = cairo_pattern_create_linear(0.0, 0.0, 0.0, h);
        cairo_pattern_add_color_stop_rgba(pat, 0.0, top.0, top.1, top.2, 1.0);
        cairo_pattern_add_color_stop_rgba(pat, 1.0, bottom.0, bottom.1, bottom.2, 1.0);
        cairo_set_source(cr, pat);
        cairo_paint(cr);
        cairo_pattern_destroy(pat);
    }
    // Stars on clear or broken nights.
    if !wx.is_day && matches!(sky, Sky::Clear | Sky::Clouds(2)) {
        for i in 0..60 {
            let (x, y) = (hash(i, 1) * w, hash(i, 2) * h * 0.75);
            fill_circle(cr, x, y, 0.4 + hash(i, 3) * 0.9, (1.0, 1.0, 1.0, 0.25 + 0.5 * hash(i, 4)));
        }
    }
    // Sun or moon on an arc from the lower left to the lower right, behind any cover.
    let veiled = matches!(sky, Sky::Clouds(4) | Sky::Fog | Sky::Rain(_) | Sky::Snow);
    let a = PI * (1.0 - progress);
    let (cx, cy) = (w * 0.5 + w * 0.42 * a.cos(), h * 0.92 - h * 0.72 * a.sin());
    let r = (h * 0.13).clamp(8.0, 26.0);
    unsafe {
        let glow = if wx.is_day { (1.0, 0.86, 0.55) } else { (0.85, 0.88, 1.0) };
        let pat = cairo_pattern_create_radial(cx, cy, r * 0.5, cx, cy, r * 3.5);
        cairo_pattern_add_color_stop_rgba(pat, 0.0, glow.0, glow.1, glow.2, if veiled { 0.18 } else { 0.45 });
        cairo_pattern_add_color_stop_rgba(pat, 1.0, glow.0, glow.1, glow.2, 0.0);
        cairo_set_source(cr, pat);
        cairo_paint(cr);
        cairo_pattern_destroy(pat);
    }
    if !veiled {
        if wx.is_day {
            fill_circle(cr, cx, cy, r, (1.0, 0.93, 0.72, 1.0));
        } else {
            // A crescent: the disc less a shifted disc.
            unsafe {
                cairo_push_group(cr);
                fill_circle(cr, cx, cy, r * 0.8, (0.95, 0.95, 1.0, 1.0));
                cairo_set_operator(cr, CAIRO_OPERATOR_DEST_OUT);
                fill_circle(cr, cx + r * 0.38, cy - r * 0.18, r * 0.72, (0.0, 0.0, 0.0, 1.0));
                cairo_set_operator(cr, 2);
                cairo_pop_group_to_source(cr);
                cairo_paint(cr);
            }
        }
    }
    // Low hills along the bottom, darker than the sky, for a sense of ground.
    unsafe {
        let ground = mix(bottom, (0.0, 0.0, 0.0, 1.0), if wx.is_day { 0.45 } else { 0.55 });
        cairo_new_path(cr);
        cairo_move_to(cr, 0.0, h);
        let steps = 24;
        for i in 0..=steps {
            let x = w * i as f64 / steps as f64;
            let y = h * 0.86 - h * 0.05 * (x / w * TAU * 1.3 + 0.8).sin() - h * 0.025 * (x / w * TAU * 3.1).sin();
            cairo_line_to(cr, x, y);
        }
        cairo_line_to(cr, w, h);
        cairo_close_path(cr);
        set_rgba(cr, ground);
        cairo_fill(cr);
        cairo_destroy(cr);
    }
    STILLS.with(|c| {
        let mut c = c.borrow_mut();
        if c.len() >= 3 {
            let old = c.remove(0);
            unsafe { cairo_surface_destroy(old.surf) };
        }
        c.push(Still { key, surf });
    });
    surf
}

/// A cloud: overlapping discs filled as one shape, so it is evenly translucent.
fn cloud(cr: *mut Cairo, x: f64, y: f64, s: f64, c: Rgba) {
    unsafe {
        cairo_new_path(cr);
        for (dx, dy, r) in [(0.0, 0.1, 0.42), (0.45, -0.2, 0.55), (1.0, 0.0, 0.45), (0.5, 0.18, 0.45), (1.35, 0.15, 0.32)] {
            cairo_new_sub_path(cr);
            cairo_arc(cr, x + dx * s, y + dy * s, r * s, 0.0, TAU);
        }
        set_rgba(cr, c);
        cairo_fill(cr);
    }
}

pub fn draw_scene(cr: *mut Cairo, w: f64, h: f64, p: &WidgetPosition, look: &Look, data: &Data) -> Hits {
    let family = look.family_for(&p.font_family);
    let Some(wx) = &data.0 else {
        draw_background(cr, w, h, look, p.transparent_bg);
        return waiting(cr, w, h, &family, look, data).unwrap_or_default();
    };
    let t = wall_secs();
    unsafe {
        cairo_save(cr);
        rounded_rect_path(cr, 0.0, 0.0, w, h, 10.0);
        cairo_clip(cr);
    }
    if !p.transparent_bg {
        let still = still_sky(w, h, wx, look);
        unsafe {
            cairo_set_source_surface(cr, still, 0.0, 0.0);
            cairo_paint(cr);
        }
    }
    let sky = sky_of(wx.code);
    let cloud_c = if wx.is_day { (1.0, 1.0, 1.0, 0.6) } else { (0.75, 0.78, 0.86, 0.3) };
    let dark_cloud = if wx.is_day { (0.55, 0.59, 0.66, 0.7) } else { (0.30, 0.32, 0.38, 0.55) };
    match sky {
        Sky::Clear => {
            if !wx.is_day {
                // A few stars twinkle.
                for i in 0..8 {
                    let (x, y) = (hash(i, 11) * w, hash(i, 12) * h * 0.6);
                    let a = 0.5 + 0.5 * (t * (0.8 + hash(i, 13)) + hash(i, 14) * TAU).sin();
                    fill_circle(cr, x, y, 1.3, (1.0, 1.0, 1.0, 0.25 + 0.6 * a));
                }
            }
        }
        Sky::Clouds(n) => {
            for i in 0..n as usize {
                let s = h * (0.11 + 0.06 * hash(i, 21));
                let speed = 4.0 + 6.0 * hash(i, 22);
                let span = w + 3.0 * s;
                let x = (hash(i, 23) * span + t * speed) % span - 1.5 * s;
                let y = h * (0.12 + 0.3 * hash(i, 24));
                cloud(cr, x, y, s, if n > 2 && i % 2 == 0 { dark_cloud } else { cloud_c });
            }
        }
        Sky::Fog => {
            for i in 0..4 {
                let y = h * (0.35 + 0.15 * i as f64);
                let x = ((t * (6.0 + 3.0 * i as f64)) % (w * 0.6)) - w * 0.3;
                fill_rounded_rect(cr, x, y, w * 1.4, h * 0.08, h * 0.04, (1.0, 1.0, 1.0, if wx.is_day { 0.22 } else { 0.1 }));
            }
        }
        Sky::Rain(storm) => {
            for i in 0..3 {
                let s = h * 0.17;
                let x = (hash(i, 31) * (w + 2.0 * s) + t * 5.0) % (w + 2.0 * s) - s;
                cloud(cr, x, h * (0.08 + 0.1 * hash(i, 32)), s, dark_cloud);
            }
            // Lightning: a brief flash every few seconds in a storm.
            if storm && (t % 7.0) < 0.12 {
                unsafe {
                    cairo_set_source_rgba(cr, 1.0, 1.0, 1.0, 0.35);
                    cairo_paint(cr);
                }
            }
            unsafe {
                cairo_set_line_width(cr, 1.2);
                cairo_set_line_cap(cr, 1);
                cairo_new_path(cr);
                let len = h * 0.07;
                for i in 0..36 {
                    let speed = h * (1.6 + 0.6 * hash(i, 33));
                    let x = hash(i, 34) * (w + 20.0) - 10.0;
                    let y = (hash(i, 35) * (h + len) + t * speed) % (h + len) - len;
                    cairo_move_to(cr, x, y);
                    cairo_line_to(cr, x - len * 0.25, y + len);
                }
                cairo_set_source_rgba(cr, 0.78, 0.86, 1.0, 0.55);
                cairo_stroke(cr);
            }
        }
        Sky::Snow => {
            for i in 0..30 {
                let speed = h * (0.12 + 0.1 * hash(i, 41));
                let y = (hash(i, 42) * (h + 6.0) + t * speed) % (h + 6.0) - 3.0;
                let x = hash(i, 43) * w + 6.0 * (t * 0.8 + hash(i, 44) * TAU).sin();
                fill_circle(cr, x, y, 1.2 + 1.3 * hash(i, 45), (1.0, 1.0, 1.0, 0.85));
            }
        }
    }
    unsafe { cairo_restore(cr) };

    // The temperature and conditions over the sky, with a soft shadow so they read on any sky.
    let pad = (h * 0.1).clamp(10.0, 18.0);
    let (desc, _) = describe(wx.code);
    let temp = format!("{:.0}\u{b0}", wx.temp);
    let text_c = (1.0, 1.0, 1.0, 1.0);
    let shadow = (0.0, 0.0, 0.0, 0.35);
    let big = TextStyle { family: &family, px: h * 0.36, bold: true, color: text_c };
    let px = fit_px(cr, &temp, &big, w * 0.5, h * 0.42, 16.0);
    let line = if wx.place.is_empty() { desc.to_string() } else { format!("{desc} \u{b7} {}", wx.place) };
    let small = (h * 0.09).clamp(11.0, 15.0);
    for (dx, c) in [(1.0, shadow), (0.0, text_c)] {
        draw_in_box(cr, &temp, &TextStyle { px, color: c, ..big }, pad + dx, pad + dx, w * 0.6, h * 0.42, Align::Start);
        let st = TextStyle { family: &family, px: small, bold: true, color: c };
        draw_in_box(cr, &line, &st, pad + dx, pad + h * 0.42 + dx, w - 2.0 * pad, small * 1.5, Align::Start);
        let hl = format!("H {}  L {}", deg(wx.today_max), deg(wx.today_min));
        draw_in_box(cr, &hl, &TextStyle { bold: false, ..st }, pad + dx, pad + h * 0.42 + small * 1.5 + dx, w - 2.0 * pad, small * 1.5, Align::Start);
    }
    vec![(Hit::WeatherRefresh, Rect { x: 0.0, y: 0.0, w, h })]
}
