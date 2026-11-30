// ─────────────────────────────────────────────────────────────────────────
// desktop/styles.rs — the looks each desktop widget can take
//
// `WidgetPosition::style` names one of them ("" is the widget's first,
// original style). Edit mode's popover and Settings > Widgets both list
// them from here, and Settings draws each as a preview with sample data
// through the same drawing functions the desktop uses.
// ─────────────────────────────────────────────────────────────────────────

use prism_common::config::WidgetPosition;
use prism_common::ipc::TimerState;
use prism_common::phone::{PhoneBattery, PhoneDevice, PhoneNetwork, PhoneState};

use super::clock_faces::Face;
use super::layout::WidgetId;
use super::widgets::{draw_analog_clock, draw_batteries, draw_calendar, draw_clock, draw_phone, draw_timer, draw_weather, CalState, CalView, ClockHands, LocalTime, Look};
use crate::cairo_backend::*;

/// A widget's styles as (label, value); empty for a widget with only one look.
pub fn styles(id: WidgetId) -> Vec<(&'static str, &'static str)> {
    match id {
        WidgetId::Clock => Face::ALL.iter().map(|f| (f.label(), f.style())).collect(),
        WidgetId::AnalogClock => vec![("Classic", ""), ("Orbit", "orbit")],
        WidgetId::Batteries => vec![("List", ""), ("Pills", "pills"), ("Rings", "rings")],
        WidgetId::Phone => vec![("Classic", ""), ("Orb", "orb"), ("Ticker", "ticker")],
        WidgetId::Timer => vec![("Classic", ""), ("Ring", "ring"), ("Bar", "bar")],
        WidgetId::Calendar => vec![("Month", ""), ("Agenda", "agenda"), ("Tear-off", "tearoff")],
        WidgetId::Mpris => vec![("Classic", ""), ("Karaoke", "karaoke"), ("Ambient", "ambient")],
        WidgetId::Weather => vec![("Classic", ""), ("Forecast", "forecast"), ("Sentence", "sentence"), ("Scene", "scene")],
        _ => Vec::new(),
    }
}

/// Whether the widget has more than one look to choose from.
pub fn has_styles(id: WidgetId) -> bool {
    styles(id).len() > 1
}

/// The size a style is previewed at (the drawing is then scaled into its tile).
pub fn preview_size(id: WidgetId, style: &str) -> (f64, f64) {
    match (id, style) {
        (WidgetId::Clock, "stacked") => (360.0, 260.0),
        (WidgetId::Clock, "tiles") => (220.0, 260.0),
        (WidgetId::Clock, "outline") => (420.0, 180.0),
        (WidgetId::Clock, _) => (360.0, 180.0),
        (WidgetId::AnalogClock, _) => (200.0, 200.0),
        (WidgetId::Batteries, "rings") => (340.0, 170.0),
        (WidgetId::Batteries, _) => (340.0, 160.0),
        (WidgetId::Phone, "ticker") => (420.0, 56.0),
        (WidgetId::Phone, "orb") => (340.0, 150.0),
        (WidgetId::Phone, _) => (360.0, 140.0),
        (WidgetId::Timer, "ring") => (220.0, 220.0),
        (WidgetId::Timer, "bar") => (380.0, 90.0),
        (WidgetId::Timer, _) => (320.0, 170.0),
        (WidgetId::Calendar, "tearoff") => (200.0, 230.0),
        (WidgetId::Calendar, "agenda") => (300.0, 300.0),
        (WidgetId::Calendar, _) => (320.0, 290.0),
        (WidgetId::Mpris, "karaoke") => (360.0, 260.0),
        (WidgetId::Mpris, "ambient") => (380.0, 220.0),
        (WidgetId::Mpris, _) => (400.0, 170.0),
        (WidgetId::Weather, "forecast") => (420.0, 200.0),
        (WidgetId::Weather, "sentence") => (360.0, 190.0),
        (WidgetId::Weather, "scene") => (340.0, 190.0),
        (WidgetId::Weather, _) => (340.0, 190.0),
        _ => (320.0, 200.0),
    }
}

fn sample_phone() -> PhoneState {
    let device = PhoneDevice {
        name: "Pixel".into(),
        device_type: "phone".into(),
        paired: true,
        reachable: true,
        battery: Some(PhoneBattery { percent: 72, charging: false }),
        network: Some(PhoneNetwork { kind: "5G".into(), strength: 3 }),
        ..Default::default()
    };
    PhoneState { devices: vec![device], ..Default::default() }
}

fn sample_weather() -> crate::weather::Weather {
    let day = |name: &str, code, max, min| crate::weather::Day { name: name.into(), code, max, min };
    crate::weather::Weather {
        place: "Lisbon".into(),
        temp: 19.0,
        feels: 18.0,
        code: 2,
        is_day: true,
        unit: "\u{b0}C".into(),
        days: vec![day("Mon", 1, 21.0, 14.0), day("Tue", 3, 18.0, 13.0), day("Wed", 61, 16.0, 12.0), day("Thu", 2, 19.0, 12.0), day("Fri", 0, 22.0, 14.0), day("Sat", 0, 23.0, 15.0)],
        today_max: 20.0,
        today_min: 13.0,
        sunrise: 7 * 60 + 20,
        sunset: 17 * 60 + 30,
    }
}

fn sample_timer() -> TimerState {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0);
    // Counts down from 10:00 over and over, so the preview moves.
    let total = 10 * 60_000;
    TimerState { end_ms: Some(now - now % total + total), total_ms: total, ..Default::default() }
}

/// Draw `style` of widget `id` at `preview_size`, in local coordinates, with `base` (the user's
/// widget settings) for everything but the style.
pub fn draw_preview(cr: *mut Cairo, id: WidgetId, style: &str, base: &WidgetPosition, look: &Look) {
    let (w, h) = preview_size(id, style);
    let mut p = base.clone();
    p.style = style.to_string();
    // A preview always shows the widget's card, so a transparent one still reads as a widget.
    p.transparent_bg = false;
    p.hide_date = false;
    let now = LocalTime::now();
    match id {
        WidgetId::Clock => draw_clock(cr, w, h, &p, look, &now),
        WidgetId::AnalogClock => {
            let hands = ClockHands {
                hour: ((now.hour % 12) as f64 + now.minute as f64 / 60.0) * 30.0,
                minute: (now.minute as f64 + now.second as f64 / 60.0) * 6.0,
                second: now.second as f64 * 6.0,
            };
            draw_analog_clock(cr, w, h, &p, look, &hands);
        }
        WidgetId::Batteries => {
            draw_batteries(cr, w, h, &p, look, Some(&crate::device_battery::samples()));
        }
        WidgetId::Phone => {
            draw_phone(cr, w, h, &p, look, Some(&sample_phone()), None);
        }
        WidgetId::Timer => {
            draw_timer(cr, w, h, &p, look, &sample_timer(), None);
        }
        WidgetId::Mpris => draw_media_sample(cr, w, h, &p, look),
        WidgetId::Weather => {
            // The real weather once it is known, else a made-up day.
            let real = crate::weather::snapshot();
            let data = if real.0.is_some() { real } else { (Some(sample_weather()), None) };
            draw_weather(cr, w, h, &p, look, &data);
        }
        WidgetId::Calendar => {
            let cal = CalState { year: now.year, month: now.month0, view: CalView::Days };
            draw_calendar(cr, w, h, &p, look, &cal, &now);
        }
        _ => {}
    }
}

/// The Media Player in its style (`p.style`) with a made-up track and lyrics: the Settings
/// preview and edit mode, so a style looks like itself while it is placed and sized.
pub fn draw_media_sample(cr: *mut Cairo, w: f64, h: f64, p: &WidgetPosition, look: &Look) {
    let media = super::dbus::MediaState {
        bus_name: String::new(),
        title: "Neon Rivers".into(),
        artist: "The Glass Hours".into(),
        album: String::new(),
        url: String::new(),
        art_path: None,
        playing: true,
        position_s: 62.0,
        length_s: 214.0,
        sampled_at: std::time::Instant::now(),
    };
    let view = super::widgets::MediaView { media: Some(&media), art: None, palette: super::widgets::MediaPalette::fallback(look), wave_time: 1.0, wave_height: 1.0, position: 62.0 };
    let lyrics = crate::lyrics::sample();
    let ly = super::media_looks::LyricView { lyrics: Some(&lyrics), note: "", line: Some(1), ease: 1.0 };
    match p.style.as_str() {
        "karaoke" => {
            let (_, c) = super::media_looks::draw_karaoke(cr, w, h, p, look, &view, &ly);
            super::media_looks::draw_progress(cr, &p.style, c, look, &view);
        }
        "ambient" => {
            let (_, c) = super::media_looks::draw_ambient(cr, w, h, p, look, &view, &ly);
            super::media_looks::draw_progress(cr, &p.style, c, look, &view);
        }
        _ => {
            super::widgets::draw_mpris(cr, w, h, p, look, &view);
        }
    }
}

#[cfg(test)]
mod render {
    use super::*;

    /// Every style of every widget as PNG, for looking at them side by side:
    /// `PRISM_STYLES_DIR=<dir> cargo test --release -p prism-ui widget_styles_png -- --ignored`
    #[test]
    #[ignore]
    fn widget_styles_png() {
        let dir = std::env::var("PRISM_STYLES_DIR").unwrap_or_else(|_| "/tmp".into());
        let cfg = prism_common::Config::load();
        let theme = prism_common::Theme::load();
        let look = Look::new(&crate::ui::Style::new(&cfg, &theme), &theme);
        for id in WidgetId::ALL {
            for (_, style) in styles(id) {
                let (w, h) = preview_size(id, style);
                unsafe {
                    let surf = cairo_image_surface_create(0, w as i32 + 40, h as i32 + 40);
                    let cr = cairo_create(surf);
                    // A dark backdrop standing in for the wallpaper.
                    let bg = hex_to_rgba(&theme.background, 1.0);
                    cairo_set_source_rgba(cr, bg.0, bg.1, bg.2, 1.0);
                    cairo_paint(cr);
                    cairo_translate(cr, 20.0, 20.0);
                    draw_preview(cr, id, style, id.cfg(&cfg.desktop_layout), &look);
                    let name = format!("{dir}/{}-{}.png", id.label().to_lowercase().replace(' ', "-"), if style.is_empty() { "default" } else { style });
                    let path = std::ffi::CString::new(name).unwrap();
                    cairo_surface_write_to_png(surf, path.as_ptr());
                    cairo_destroy(cr);
                    cairo_surface_destroy(surf);
                }
            }
        }
        // The Shortcuts widget with every built-in button, game mode on.
        {
            let mut p = cfg.desktop_layout.shortcuts.clone();
            p.shortcuts.items = Some(crate::desktop::shortcuts::BUILTINS.iter().map(|b| b.id.to_string()).collect());
            p.transparent_bg = false;
            crate::desktop::widgets::PHONE_SYNC.store(true, std::sync::atomic::Ordering::Relaxed);
            crate::desktop::shortcuts::set_game_mode(true);
            let (w, h) = (16.0 * 52.0, 56.0);
            unsafe {
                let surf = cairo_image_surface_create(0, w as i32, h as i32);
                let cr = cairo_create(surf);
                crate::desktop::widgets::draw_shortcuts(cr, w, h, &p, &look, false, Some(3), false, false);
                let path = std::ffi::CString::new(format!("{dir}/shortcuts.png")).unwrap();
                cairo_surface_write_to_png(surf, path.as_ptr());
                cairo_destroy(cr);
                cairo_surface_destroy(surf);
            }
        }
        // The weather Scene in other weathers and at night.
        for (code, day) in [(0, false), (3, true), (61, true), (95, false), (71, true), (45, true)] {
            let mut wx = sample_weather();
            wx.code = code;
            wx.is_day = day;
            let mut p = cfg.desktop_layout.weather.clone();
            p.style = "scene".into();
            p.transparent_bg = false;
            let (w, h) = preview_size(WidgetId::Weather, "scene");
            unsafe {
                let surf = cairo_image_surface_create(0, w as i32, h as i32);
                let cr = cairo_create(surf);
                crate::desktop::weather_looks::draw_scene(cr, w, h, &p, &look, &(Some(wx.clone()), None));
                // Cost of one animation frame once the still sky is cached.
                let start = std::time::Instant::now();
                for _ in 0..100 {
                    crate::desktop::weather_looks::draw_scene(cr, w, h, &p, &look, &(Some(wx.clone()), None));
                }
                println!("scene {code} {}: {:.2} ms a frame", if day { "day" } else { "night" }, start.elapsed().as_secs_f64() * 10.0);
                let name = format!("{dir}/weather-scene-{code}-{}.png", if day { "day" } else { "night" });
                let path = std::ffi::CString::new(name).unwrap();
                cairo_surface_write_to_png(surf, path.as_ptr());
                cairo_destroy(cr);
                cairo_surface_destroy(surf);
            }
        }
    }
}

