//! Live previews in Settings: the palette and a card, the wallpaper, the lock screen and the
//! greeter (drawn by prism-lock itself), the dock, the launcher and the monitors.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{Receiver, Sender};
use std::time::{Duration, Instant};

use prism_common::apps::DesktopApp;
use prism_common::{Config, Theme};

use crate::cairo_backend::*;
use crate::desktop::dock::{self, DockItem, DockState};
use crate::desktop::layout::Rect;
use crate::desktop::text::{draw_in_box, measure, Align, TextStyle};
use crate::desktop::widgets::Look;
use crate::ui::Style;
use crate::uikit::{self, Palette};
use crate::view::CardView;
use crate::waker::Waker;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Palette,
    Wallpaper,
    Lock,
    Greeter,
    Dock,
    Launcher,
    Displays,
}

/// Pictures are at most this wide; they sit in the middle of a wider row.
const MAX_W: f64 = 640.0;
const ROUND: f64 = 12.0;
const SHOT: (i32, i32) = (1280, 720);
/// Rendered lock screens kept on disk.
const SHOTS_KEPT: usize = 24;
/// A launcher still loading its icons is drawn again for at most this long.
const LAUNCHER_SETTLE: Duration = Duration::from_secs(3);

/// Costly first drawings wait until a tab has entered.
pub const ENTER_TIME: Duration = Duration::from_millis(350);

/// Height of a preview in a row `w` wide.
pub fn height(kind: Kind, w: f64) -> f64 {
    let pw = w.min(MAX_W);
    match kind {
        Kind::Palette => 178.0,
        Kind::Dock | Kind::Displays => (pw * 0.42).round(),
        Kind::Wallpaper | Kind::Lock | Kind::Greeter | Kind::Launcher => (pw * 9.0 / 16.0).round(),
    }
}

enum Loaded {
    Apps(Vec<DesktopApp>, Vec<DockItem>),
    /// prism-lock was asked for this picture; whether it made it.
    Shot(String, bool),
}

/// The launcher drawn once, kept until something it shows changes.
struct Drawn {
    key: String,
    surface: *mut CairoSurface,
    since: Instant,
    settled: bool,
}

impl Drop for Drawn {
    fn drop(&mut self) {
        unsafe { cairo_surface_destroy(self.surface) };
    }
}

pub struct Previews {
    waker: Waker,
    tx: Sender<Loaded>,
    rx: Receiver<Loaded>,
    asked_apps: bool,
    apps: Option<Vec<DesktopApp>>,
    dock: DockState,
    launcher: Option<(String, Box<dyn CardView>)>,
    /// When a launcher preview was first asked for.
    launcher_since: Option<Instant>,
    drawn: Option<Drawn>,
    /// Lock screen pictures by file: asked for, and whether they are there.
    asked: HashSet<String>,
    shots: HashMap<String, bool>,
    /// The last picture shown for each mode, while a new one is being made.
    last_shot: HashMap<&'static str, String>,
}

impl Previews {
    pub fn new(waker: Waker) -> Previews {
        let (tx, rx) = std::sync::mpsc::channel();
        Previews {
            waker,
            tx,
            rx,
            asked_apps: false,
            apps: None,
            dock: DockState::default(),
            launcher: None,
            launcher_since: None,
            drawn: None,
            asked: HashSet::new(),
            shots: HashMap::new(),
            last_shot: HashMap::new(),
        }
    }

    /// Results of the worker threads; true if a redraw is needed.
    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        for m in self.rx.try_iter() {
            match m {
                Loaded::Apps(apps, items) => {
                    self.apps = Some(apps);
                    self.dock.items = items;
                }
                Loaded::Shot(file, ok) => {
                    self.shots.insert(file, ok);
                }
            }
            changed = true;
        }
        changed
    }

    /// `id`: the lock screen design to show (`Kind::Lock`, `Kind::Greeter`).
    #[allow(clippy::too_many_arguments)]
    pub fn draw(&mut self, cr: *mut Cairo, kind: Kind, r: Rect, c: &Config, id: &str, style: &Style, theme: &Theme, p: &Palette) {
        let pw = r.w.min(MAX_W);
        let pic = Rect { x: r.x + (r.w - pw) / 2.0, w: pw, ..r };
        match kind {
            Kind::Palette => palette(cr, r, c, style, theme, p),
            Kind::Wallpaper => {
                clipped(cr, pic, || backdrop(cr, pic, theme));
                let name = if c.wallpaper_daemon == "prism-video" { std::path::Path::new(&c.wallpaper_video).file_name().map(|n| n.to_string_lossy().into_owned()) } else { None };
                if let Some(n) = name {
                    tag(cr, pic, &format!("Video: {n}"), p);
                }
                edge(cr, pic, p);
            }
            Kind::Lock => self.lock(cr, pic, "lock", c, id, style, theme, p),
            Kind::Greeter => self.lock(cr, pic, "greeter", c, id, style, theme, p),
            Kind::Dock => self.draw_dock(cr, pic, c, style, theme, p),
            Kind::Launcher => self.draw_launcher(cr, pic, c, style, theme, p),
            Kind::Displays => displays(cr, r, c, theme, p),
        }
    }

    fn need_apps(&mut self) {
        if std::mem::replace(&mut self.asked_apps, true) {
            return;
        }
        let (tx, waker) = (self.tx.clone(), self.waker.clone());
        std::thread::spawn(move || {
            let apps = prism_common::apps::load_all_desktop_apps();
            for (_, id) in crate::launcher_themes::THEMES {
                crate::launcher_themes::prepare(id, &apps);
            }
            let items = dock::preview_items(&apps);
            let _ = tx.send(Loaded::Apps(apps, items));
            waker.wake();
        });
    }

    // ── Lock screen and greeter ──

    #[allow(clippy::too_many_arguments)]
    fn lock(&mut self, cr: *mut Cairo, pic: Rect, mode: &'static str, c: &Config, id: &str, style: &Style, theme: &Theme, p: &Palette) {
        let file = shot_file(mode, c, id, theme);
        if self.asked.insert(file.clone()) {
            let (tx, waker, id, file) = (self.tx.clone(), self.waker.clone(), id.to_string(), file.clone());
            std::thread::spawn(move || {
                let ok = std::path::Path::new(&file).exists() || take_shot(mode, &id, &file);
                let _ = tx.send(Loaded::Shot(file, ok));
                waker.wake();
            });
        }
        let ready = self.shots.get(&file).copied();
        if ready == Some(true) {
            self.last_shot.insert(mode, file);
        }
        // The design before, until the new one is drawn.
        let show = if ready == Some(false) { None } else { self.last_shot.get(mode) };
        let image = show.and_then(|f| cached_icon(f, (pic.w * style.scale).ceil() as i32, (pic.h * style.scale).ceil() as i32, true));
        clipped(cr, pic, || match image {
            Some(img) => cover(cr, img, pic),
            None => backdrop(cr, pic, theme),
        });
        if ready == Some(false) {
            tag(cr, pic, "No preview: prism-lock is missing or older", p);
        }
        edge(cr, pic, p);
    }

    // ── Dock ──

    fn draw_dock(&mut self, cr: *mut Cairo, pic: Rect, c: &Config, style: &Style, theme: &Theme, p: &Palette) {
        self.need_apps();
        let look = Look::new(style, theme);
        let cfg = &c.dock;
        // Part of a 1440p screen, around the edge the dock is on.
        let k = 0.62;
        let (sw, sh) = (pic.w / k, pic.h / k);
        let vertical = dock::is_vertical(cfg);
        let n = self.dock.items.len();
        let th = dock::thickness(cfg);
        let len = dock::length(cfg, n.max(1), if vertical { sh - 24.0 } else { sw - 24.0 });
        let gap = (cfg.gap as f64).min(40.0);
        let (x, y, w, h) = match cfg.position.as_str() {
            "left" => (gap, (sh - len) / 2.0, th, len),
            "right" => (sw - th - gap, (sh - len) / 2.0, th, len),
            _ => ((sw - len) / 2.0, sh - th - gap, len, th),
        };
        let state = &mut self.dock;
        clipped(cr, pic, || {
            backdrop(cr, pic, theme);
            unsafe {
                cairo_save(cr);
                cairo_translate(cr, pic.x, pic.y);
                cairo_scale(cr, k, k);
                cairo_translate(cr, x, y);
            }
            if n > 0 {
                dock::draw(cr, w, h, cfg, state, None, style.radius, &look, style);
            }
            unsafe { cairo_restore(cr) };
        });
        if !cfg.enabled {
            tag(cr, pic, "The dock is off", p);
        }
        edge(cr, pic, p);
    }

    // ── Launcher ──

    fn draw_launcher(&mut self, cr: *mut Cairo, pic: Rect, c: &Config, style: &Style, theme: &Theme, p: &Palette) {
        self.need_apps();
        let id = c.launcher_theme.as_str();
        let (cw, ch) = crate::launcher_themes::card_size(id);
        let k = ((pic.w - 48.0) / cw).min((pic.h - 36.0) / ch);
        clipped(cr, pic, || backdrop(cr, pic, theme));
        if self.launcher_since.get_or_insert_with(Instant::now).elapsed() < ENTER_TIME {
            crate::ui::keep_animating();
        } else if let Some(apps) = &self.apps {
            if self.launcher.as_ref().is_none_or(|(i, _)| i != id) {
                self.launcher = Some((id.to_string(), crate::launcher_themes::view(id, apps.clone())));
                self.drawn = None;
            }
            let px = k * style.scale;
            let key = format!("{id} {px:.4} {} {:?} {:?} {:?} {}", style.font_family, style.card_bg, style.accent, style.radius, theme.primary_container);
            if self.drawn.as_ref().is_none_or(|d| d.key != key) {
                let surface = unsafe { cairo_image_surface_create(CAIRO_FORMAT_ARGB32, (cw * px).ceil() as i32, (ch * px).ceil() as i32) };
                self.drawn = Some(Drawn { key, surface, since: Instant::now(), settled: false });
            }
            if let (Some(d), Some((_, view))) = (self.drawn.as_mut(), self.launcher.as_mut()) {
                if !d.settled {
                    view.poll();
                    // What still moves in there (icons being loaded) decides whether to draw it
                    // again; the rest of the card keeps its own.
                    let before = crate::ui::take_anim_pending();
                    unsafe {
                        let c2 = cairo_create(d.surface);
                        cairo_set_operator(c2, CAIRO_OPERATOR_CLEAR);
                        cairo_paint(c2);
                        cairo_set_operator(c2, CAIRO_OPERATOR_OVER);
                        cairo_scale(c2, px, px);
                        view.draw(c2, Rect { x: 0.0, y: 0.0, w: cw, h: ch }, style, theme);
                        cairo_destroy(c2);
                    }
                    let moving = crate::ui::take_anim_pending() || view.animating();
                    d.settled = !moving || d.since.elapsed() > LAUNCHER_SETTLE;
                    if before || !d.settled {
                        crate::ui::keep_animating();
                    }
                }
                let (x, y) = (pic.x + (pic.w - cw * k) / 2.0, pic.y + (pic.h - ch * k) / 2.0);
                unsafe {
                    cairo_save(cr);
                    cairo_translate(cr, x, y);
                    cairo_scale(cr, k / px, k / px);
                    cairo_set_source_surface(cr, d.surface, 0.0, 0.0);
                    cairo_paint(cr);
                    cairo_restore(cr);
                }
            }
        }
        edge(cr, pic, p);
    }
}

/// Where a lock screen picture is kept: everything it shows is in its name.
fn shot_file(mode: &str, c: &Config, id: &str, theme: &Theme) -> String {
    use std::hash::{Hash, Hasher};
    let home = std::env::var("HOME").unwrap_or_default();
    let wall = std::fs::metadata(format!("{home}/.wa.jpg")).and_then(|m| m.modified()).ok();
    let day = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() / 86_400);
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (id, wall, day, &c.lockscreen_alignment, c.show_lockscreen_session_controls, &theme.primary, &theme.background, &theme.primary_container, &theme.on_primary_container).hash(&mut h);
    format!("{home}/.cache/prism/previews/{mode}-{:016x}.png", h.finish())
}

/// Have prism-lock draw a design into `file`. It only draws: `--render` never locks, and an
/// older prism-lock refuses the unknown flag.
fn take_shot(mode: &str, id: &str, file: &str) -> bool {
    let path = std::path::Path::new(file);
    let Some(dir) = path.parent() else { return false };
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    let beside = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join("prism-lock"))).filter(|p| p.exists());
    let tmp = format!("{file}.{}.tmp", std::process::id());
    let ok = std::process::Command::new(beside.unwrap_or_else(|| "prism-lock".into()))
        .args(["--render", mode, &format!("{}x{}", SHOT.0, SHOT.1), &tmp])
        .env("PRISM_LOCK_THEME", id)
        .stdin(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    let ok = ok && std::fs::rename(&tmp, path).is_ok();
    if !ok {
        let _ = std::fs::remove_file(&tmp);
        return false;
    }
    let mut shots: Vec<_> = std::fs::read_dir(dir).into_iter().flatten().flatten().filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path()))).collect();
    shots.sort();
    let extra = shots.len().saturating_sub(SHOTS_KEPT);
    for (_, old) in &shots[..extra] {
        let _ = std::fs::remove_file(old);
    }
    true
}

// ── Drawing ────────────────────────────────────────────────────────────────

fn clipped(cr: *mut Cairo, r: Rect, draw: impl FnOnce()) {
    unsafe {
        cairo_save(cr);
        rounded_rect_path(cr, r.x, r.y, r.w, r.h, ROUND);
        cairo_clip(cr);
    }
    draw();
    unsafe { cairo_restore(cr) };
}

fn edge(cr: *mut Cairo, r: Rect, p: &Palette) {
    stroke_rounded_rect(cr, r.x + 0.5, r.y + 0.5, r.w - 1.0, r.h - 1.0, ROUND - 0.5, (p.fg.0, p.fg.1, p.fg.2, 0.16), 1.0);
}

fn cover(cr: *mut Cairo, img: *mut CairoSurface, r: Rect) {
    let (iw, ih) = image_size(img);
    let k = (r.w / iw.max(1.0)).max(r.h / ih.max(1.0));
    unsafe {
        cairo_save(cr);
        cairo_translate(cr, r.x + (r.w - iw * k) / 2.0, r.y + (r.h - ih * k) / 2.0);
        cairo_scale(cr, k, k);
        cairo_set_source_surface(cr, img, 0.0, 0.0);
        cairo_paint(cr);
        cairo_restore(cr);
    }
}

/// The wallpaper (the background colour until it is loaded).
fn backdrop(cr: *mut Cairo, r: Rect, theme: &Theme) {
    let bg = hex_to_rgba(&theme.background, 1.0);
    fill_rounded_rect(cr, r.x, r.y, r.w, r.h, 0.0, bg);
    if let Some(img) = wallpaper_panel_path().and_then(|f| cached_image_cover_soon(&f, r.w.round() as i32, r.h.round() as i32)) {
        cover(cr, img, r);
    }
}

/// A note in a picture's corner.
fn tag(cr: *mut Cairo, r: Rect, text: &str, p: &Palette) {
    let st = TextStyle { family: &p.family, px: 12.0, bold: true, color: p.fg };
    let w = (measure(cr, text, &st).0 + 26.0).min(r.w - 24.0);
    let (x, y) = (r.x + 12.0, r.y + r.h - 40.0);
    fill_rounded_rect(cr, x, y, w, 28.0, 14.0, (p.card.0, p.card.1, p.card.2, 0.9));
    draw_in_box(cr, text, &st, x + 12.0, y, w - 22.0, 28.0, Align::Center);
}

/// A card over the wallpaper, as cards look now, and the palette.
fn palette(cr: *mut Cairo, r: Rect, c: &Config, style: &Style, theme: &Theme, p: &Palette) {
    let pic = Rect { h: r.h - 46.0, ..r };
    clipped(cr, pic, || {
        backdrop(cr, pic, theme);
        if c.dim_enabled {
            fill_rounded_rect(cr, pic.x, pic.y, pic.w, pic.h, 0.0, (0.0, 0.0, 0.0, c.dim_opacity as f64));
        }
        let w = (pic.w * 0.62).min(340.0);
        let card = Rect { x: pic.x + (pic.w - w) / 2.0, y: pic.y + 18.0, w, h: pic.h - 36.0 };
        if c.shadows_enabled {
            drop_shadow(cr, card.x, card.y, card.w, card.h, style.radius, 16.0, 6.0, 0.5);
        }
        crate::ui::card_surface(cr, card.x, card.y, card.w, card.h, style);
        let (x, w) = (card.x + 18.0, card.w - 36.0);
        draw_in_box(cr, "Prism", &TextStyle { family: &p.family, px: 15.0, bold: true, color: p.fg }, x, card.y + 14.0, w - 60.0, 20.0, Align::Start);
        uikit::switch(cr, Rect { x: x + w - 42.0, y: card.y + 12.0, w: 42.0, h: 24.0 }, 1.0, 0.0, p);
        uikit::slider(cr, Rect { x, y: card.y + 44.0, w: w - 10.0, h: 24.0 }, 0.6, 0.0, 0.0, p);
    });
    edge(cr, pic, p);
    let colours = [&theme.background, &theme.surface_variant, &theme.primary_container, &theme.secondary_container, &theme.primary, &theme.secondary, &theme.outline, &theme.error];
    let gap = 8.0;
    let w = (r.w - gap * (colours.len() - 1) as f64) / colours.len() as f64;
    for (k, hex) in colours.iter().enumerate() {
        let x = r.x + k as f64 * (w + gap);
        fill_rounded_rect(cr, x, r.y + r.h - 34.0, w, 34.0, 10.0, hex_to_rgba(hex, 1.0));
        stroke_rounded_rect(cr, x + 0.5, r.y + r.h - 33.5, w - 1.0, 33.0, 9.5, (p.fg.0, p.fg.1, p.fg.2, 0.14), 1.0);
    }
}

/// The monitors as they are arranged; the one the settings below change is outlined.
fn displays(cr: *mut Cairo, r: Rect, c: &Config, theme: &Theme, p: &Palette) {
    let chosen = crate::displays::selected(c).map(|o| o.name);
    let screens: Vec<(String, String, Rect, bool)> = crate::displays::outputs()
        .iter()
        .filter_map(|o| {
            let m = o.current_mode()?;
            let scale = if o.scale > 0.0 { o.scale } else { 1.0 };
            let (w, h) = (m.width as f64 / scale, m.height as f64 / scale);
            let (w, h) = if o.transform.contains("90") || o.transform.contains("270") { (h, w) } else { (w, h) };
            Some((o.name.clone(), m.label(), Rect { x: o.position.0 as f64, y: o.position.1 as f64, w, h }, o.enabled))
        })
        .collect();
    let on: Vec<&Rect> = screens.iter().filter(|s| s.3).map(|s| &s.2).collect();
    fill_rounded_rect(cr, r.x, r.y, r.w, r.h, ROUND, (0.0, 0.0, 0.0, 0.18));
    let Some(first) = on.first() else {
        draw_in_box(cr, "Reading the monitors\u{2026}", &TextStyle { family: &p.family, px: 13.0, bold: false, color: (p.fg.0, p.fg.1, p.fg.2, 0.6) }, r.x, r.y, r.w, r.h, Align::Center);
        crate::ui::keep_animating();
        return;
    };
    let (mut x0, mut y0, mut x1, mut y1) = (first.x, first.y, first.x + first.w, first.y + first.h);
    for s in &on {
        (x0, y0, x1, y1) = (x0.min(s.x), y0.min(s.y), x1.max(s.x + s.w), y1.max(s.y + s.h));
    }
    let k = ((r.w - 40.0) / (x1 - x0).max(1.0)).min((r.h - 32.0) / (y1 - y0).max(1.0));
    let (ox, oy) = (r.x + (r.w - (x1 - x0) * k) / 2.0, r.y + (r.h - (y1 - y0) * k) / 2.0);
    for (name, mode, s, enabled) in &screens {
        if !enabled {
            continue;
        }
        let d = Rect { x: ox + (s.x - x0) * k + 2.0, y: oy + (s.y - y0) * k + 2.0, w: s.w * k - 4.0, h: s.h * k - 4.0 };
        clipped(cr, d, || {
            backdrop(cr, d, theme);
            fill_rounded_rect(cr, d.x, d.y, d.w, d.h, 0.0, (0.0, 0.0, 0.0, 0.35));
        });
        let white = (1.0, 1.0, 1.0, 1.0);
        draw_in_box(cr, name, &TextStyle { family: &p.family, px: 15.0, bold: true, color: white }, d.x + 8.0, d.y + d.h / 2.0 - 21.0, d.w - 16.0, 22.0, Align::Center);
        draw_in_box(cr, mode, &TextStyle { family: &p.family, px: 11.5, bold: false, color: (1.0, 1.0, 1.0, 0.8) }, d.x + 8.0, d.y + d.h / 2.0 + 2.0, d.w - 16.0, 18.0, Align::Center);
        if chosen.as_deref() == Some(name) {
            stroke_rounded_rect(cr, d.x + 1.0, d.y + 1.0, d.w - 2.0, d.h - 2.0, ROUND - 1.0, p.accent, 2.0);
        } else {
            edge(cr, d, p);
        }
    }
}
