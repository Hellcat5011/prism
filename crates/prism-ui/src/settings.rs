// ─────────────────────────────────────────────────────────────────────────
// settings.rs — the Settings window (port of modules/SettingsWindow.qml)
//
// Built from a table of rows, each bound to a Config field through a getter
// and setter, so every visible control actually reads and writes the config.
// Changes apply at once: each one is written to ~/.config/prism/config.json
// (prismd and the desktop reload it via inotify, cards read it on open) and
// can be undone. Only the fields a change touched are merged into the file,
// so values changed elsewhere meanwhile (edit mode, prism-ctl) are kept.
// Slider drags and text edits count as one change each, when they finish.
//
// Look follows the QML window: sidebar with search and tabs (selected tab
// filled with onPrimaryContainer @0.85), a darker content pane (black @0.25,
// outlineVariant @0.45 border), header with close button, scrolling rows
// (title 15 px medium, subtitle 12 px @0.6), and a persistent footer.
// ─────────────────────────────────────────────────────────────────────────

use std::collections::HashMap;
use std::sync::mpsc::{Receiver, Sender};

use prism_common::{Config, Theme};

use crate::cairo_backend::*;
use crate::desktop::layout::Rect;
use crate::desktop::text::{draw_in_box, measure, wrapped, Align, TextStyle};
use crate::ui::{SpringValue, Style};
use crate::uikit::{self, ButtonKind, Dropdown, Palette};
use crate::desktop::clock_faces::Face;
use crate::desktop::layout::WidgetId;
use crate::desktop::bar;
use crate::desktop::styles;
use crate::settings_layers::{self as layers, Layer};
use crate::settings_look as sl;
use crate::settings_previews::{self as previews, Kind};
use crate::waker::Waker;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicBool, AtomicUsize};

/// Room for a slider's value ("100 MB/s", "No limit") before its track.
const SLIDER_LABEL_W: f64 = 64.0;
pub const TABS: [&str; 19] = prism_common::ipc::SETTINGS_TABS;
/// Undo steps kept per Settings session.
const UNDO_LIMIT: usize = 100;

const MARGIN: f64 = 12.0;
const SIDEBAR_W: f64 = 240.0;
const PANE_PAD: f64 = 24.0;
/// Height of a tab in the sidebar: all of them fit the card.
const TAB_H: f64 = 39.0;
/// The header's icon tile.
const HEAD_H: f64 = 52.0;
/// Seconds between two sections' entrances, and how many come in turn (the rest with the last).
const SECTION_STEP: f64 = 0.045;
const SECTION_STEPS: usize = 8;
/// Rows opening and closing, and search results finding their places.
const ROW_SPRING: (f64, f64) = (0.34, 0.92);
const SEARCH_SPRING: (f64, f64) = (0.32, 0.88);

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Action {
    KeyringAccess,
    EditMode,
    ResetLayout,
    RebuildIndex,
    DepthGenerate,
    DepthClear,
    DepthInstallCpu,
    DepthInstallGpu,
    OpenPhone,
    ExportConfig,
    ImportConfig,
    EditShortcuts,
    EditRules,
    RunGuide,
    PlayNotificationSound,
    ChooseVideoWallpaper,
    CalendarAccounts,
    CalendarList,
    FirefoxExtension,
}

/// The Prism Downloads extension on addons.mozilla.org.
const FIREFOX_EXTENSION_URL: &str = "https://addons.mozilla.org/en-US/firefox/addon/prism-downloads/";

/// Title of the row whose subtitle is the live depth-runtime status.
const DEPTH_STATUS_ROW: &str = "Status & Device";

/// Last `wallpaper-depth.py status`, shown as that row's subtitle (QML DepthService).
static DEPTH_STATUS: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());
/// Set when DEPTH_STATUS or INDEX_LAST changed and the view has not redrawn since.
static DEPTH_STATUS_NEW: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

const WALLPAPER_DAEMON_ROW: &str = "Wallpaper Daemon";
const VIDEO_WALLPAPER_ROW: &str = "Video";
/// File name of the video wallpaper, for its row's subtitle (kept in step by `draw`).
static VIDEO_NAME: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

/// Title of the row that picks a sound file instead of a folder.
const NOTIFICATION_SOUND_ROW: &str = "Sound";
/// The last entry of the sound list: not a sound, it asks for a file to add.
const ADD_SOUND: &str = "\u{1}add-sound";
/// The user's sounds in the list, kept in step with the config by `draw`.
static ADDED_SOUNDS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// The user's sounds: the files they added, and the selected sound if it is not among them (one
/// chosen before it had to be added).
fn added_sounds(c: &Config) -> Vec<String> {
    let mut list = c.notification_sounds.clone();
    let current = &c.notification_sound_file;
    if !current.is_empty() && !list.contains(current) {
        list.push(current.clone());
    }
    list
}

/// Prism's chime, the user's sounds, and the way to add another.
fn sound_options() -> Vec<(String, String)> {
    let added = ADDED_SOUNDS.lock().map(|a| a.clone()).unwrap_or_default();
    let sounds = added.iter().map(|p| (prism_common::sound::label(p), p.clone()));
    std::iter::once(("Prism Chime".to_string(), String::new()))
        .chain(sounds)
        .chain(std::iter::once(("Add New Sound\u{2026}".to_string(), ADD_SOUND.to_string())))
        .collect()
}

/// Title of the file-index row; its subtitle ends with the last index time (QML IndexService).
const INDEX_ROW: &str = "Rebuild File Index";
static INDEX_LAST: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

/// Read the plocate database time in the background (no I/O on the render path).
fn refresh_index_time(waker: Waker) {
    std::thread::spawn(move || {
        *INDEX_LAST.lock().unwrap() = prism_common::files::last_indexed();
        DEPTH_STATUS_NEW.store(true, std::sync::atomic::Ordering::SeqCst);
        waker.wake();
    });
}

/// Query the depth runtime in the background; `waker` redraws when it is known.
fn refresh_depth_status(waker: Waker) {
    std::thread::spawn(move || {
        let text = match prism_common::depth::script()
            .and_then(|s| std::process::Command::new("python3").arg(s).arg("status").output().ok())
            .and_then(|o| serde_json::from_slice::<serde_json::Value>(&o.stdout).ok())
        {
            Some(v) => {
                let installed = v["installed"].as_bool().unwrap_or(false);
                let device = if v["gpuInstalled"].as_bool().unwrap_or(false) { "GPU (CUDA)" } else { "CPU" };
                let cache = v["cacheSizeFormatted"].as_str().unwrap_or("0 B");
                if installed {
                    format!("Status: Ready \u{2022} Device: {device} \u{2022} Cache: {cache}")
                } else {
                    format!("Status: Not installed \u{2022} Cache: {cache}")
                }
            }
            None => "Status: wallpaper-depth.py unavailable".into(),
        };
        *DEPTH_STATUS.lock().unwrap() = text;
        DEPTH_STATUS_NEW.store(true, std::sync::atomic::Ordering::SeqCst);
        waker.wake();
    });
}

enum Control {
    Switch(fn(&Config) -> bool, fn(&mut Config, bool)),
    Slider { min: f64, max: f64, step: f64, get: fn(&Config) -> f64, set: fn(&mut Config, f64), fmt: fn(f64) -> String },
    /// Text input; `set` returns false when the value is invalid (it is then not applied).
    /// `browse` adds a button that picks a folder with the system file dialog.
    Text { get: fn(&Config) -> String, set: fn(&mut Config, &str) -> bool, placeholder: &'static str, browse: bool },
    /// (label, value) options; `fonts` renders each option in its own font.
    Combo { options: fn(&Config) -> Vec<(String, String)>, get: fn(&Config) -> String, set: fn(&mut Config, &str), fonts: bool },
    Buttons(&'static [(&'static str, Action, ButtonKind)]),
    /// Toggle pills: (label, value) options, any number on.
    Pills { options: fn(&Config) -> Vec<(String, String)>, get: fn(&Config) -> Vec<String>, set: fn(&mut Config, Vec<String>) },
    /// The bar's modules: drag them between left, center, right and off.
    BarModules,
    /// Calendar feeds in the keyring (`settings_calendars.rs`): hidden until unlocked.
    Calendars,
    /// Settings > Widgets: a preview of each style of the chosen widget; a click picks it.
    WidgetStyles,
    /// Settings > Bar: a preview strip of each bar style; a click picks it.
    BarStyles,
    /// A live preview of what the tab's settings make; not focusable, hidden in search results.
    Preview(Kind),
    /// Small print at the end of a tab (the row subtitle); not focusable, hidden in search results.
    Note,
    /// Section heading (the row title) grouping the rows after it; not focusable, hidden
    /// in search results and when its section has no visible rows.
    Heading,
}

/// Lock screen designs that rework the wallpaper picture (Bounce: its dark veil would hide a
/// video); a video wallpaper does not allow them, so they are left out of the lists while one is
/// set (prism-lock would show Classic instead).
const PICTURE_THEMES: &[&str] = &["tide", "ink", "halftone", "rings", "slits", "bounce"];

fn video_wallpaper(c: &Config) -> bool {
    c.wallpaper_daemon == "prism-video"
}

/// The lock screen designs that work with the current wallpaper.
fn lock_theme_options(c: &Config) -> Vec<(String, String)> {
    let shown: Vec<(&str, &str)> = LOCK_THEMES.iter().copied().filter(|(_, id)| !video_wallpaper(c) || !PICTURE_THEMES.contains(id)).collect();
    opts(&shown)
}

/// A design as it will be shown: one the wallpaper does not allow reads as Classic.
fn shown_theme(c: &Config, id: &str) -> String {
    if video_wallpaper(c) && PICTURE_THEMES.contains(&id) { "classic".into() } else { id.to_string() }
}

/// The lock screen shows Classic (picked, or what the wallpaper allows).
fn lock_is_classic(c: &Config) -> bool {
    shown_theme(c, &c.lockscreen_theme) == "classic"
}

/// Settings > Lock Screen > Alignment: Classic has no centred layout.
fn lock_alignment_options(c: &Config) -> Vec<(String, String)> {
    if lock_is_classic(c) {
        opts(&[("Left", "left"), ("Right", "right")])
    } else {
        opts(&[("Left", "left"), ("Center", "center"), ("Right", "right")])
    }
}

const LOCK_THEMES: &[(&str, &str)] = &[("Classic", "classic"), ("Stencil", "stencil"), ("Sentence", "sentence"), ("Aperture", "aperture"), ("Tide", "tide"), ("Ink", "ink"), ("Fireflies", "fireflies"), ("Halftone", "halftone"), ("Rings", "rings"), ("Slits", "slits"), ("Bounce", "bounce")];
const THEME_FILTER_NOTE: &str = "Every theme shows your current wallpaper, including any wallpaper filter applied to it.";
/// Settings > Widgets.
const WIDGETS_TAB: usize = 3;

/// The widgets in Settings > Widgets' list, in the order shown.
const WIDGET_ORDER: [WidgetId; 12] = [
    WidgetId::Clock,
    WidgetId::AnalogClock,
    WidgetId::Calendar,
    WidgetId::Weather,
    WidgetId::Mpris,
    WidgetId::Timer,
    WidgetId::Batteries,
    WidgetId::Phone,
    WidgetId::Shortcuts,
    WidgetId::Notes,
    WidgetId::Tray,
    WidgetId::Cat,
];
/// The widget chosen in Settings > Widgets (index into WIDGET_ORDER). It is not a setting, so it
/// lives here and the rows' fn pointers read it.
static WIDGET_SEL: AtomicUsize = AtomicUsize::new(0);
/// Settings is searching: every widget's rows are matched, not only the chosen widget's.
static WIDGET_SEARCH: AtomicBool = AtomicBool::new(false);

fn selected_widget() -> WidgetId {
    WIDGET_ORDER[WIDGET_SEL.load(Relaxed).min(WIDGET_ORDER.len() - 1)]
}

fn widget_searching() -> bool {
    WIDGET_SEARCH.load(Relaxed)
}

/// A row about bar style `id`: shown while it is the bar's style, and in search results.
fn bar_style_shown(c: &Config, id: &str) -> bool {
    widget_searching() || c.bar.style_id() == id
}

/// A row about widget `id`: shown while it is the chosen widget, and in search results.
fn widget_shown(id: WidgetId) -> bool {
    widget_searching() || selected_widget() == id
}

/// Widgets whose text can take their own font (as in edit mode, less the ones without text).
fn widget_has_font(id: WidgetId, c: &Config) -> bool {
    match id {
        WidgetId::AnalogClock | WidgetId::Shortcuts | WidgetId::Cat | WidgetId::Tray => false,
        WidgetId::Clock => Face::from_style(&c.desktop_layout.clock.style).custom_font(),
        _ => true,
    }
}

/// The Shortcuts widget's buttons as pills: every built-in one, then the user's own.
fn shortcut_pills(c: &Config) -> Vec<(String, String)> {
    let sc = &c.desktop_layout.shortcuts.shortcuts;
    crate::desktop::shortcuts::BUILTINS
        .iter()
        .map(|b| (b.label.to_string(), b.id.to_string()))
        .chain(sc.custom.iter().map(|c| (c.name.clone(), format!("custom:{}", c.id))))
        .collect()
}

fn shortcut_pills_get(c: &Config) -> Vec<String> {
    c.desktop_layout.shortcuts.shortcuts.order()
}

/// The buttons shown, in order; a custom button turned off is deleted.
fn shortcut_pills_set(c: &mut Config, on: Vec<String>) {
    let sc = &mut c.desktop_layout.shortcuts.shortcuts;
    sc.custom.retain(|cu| on.iter().any(|v| *v == format!("custom:{}", cu.id)));
    sc.items = Some(on);
}

/// Installed applications (name, desktop id) for "Add Application", read once off the UI
/// thread; empty until then.
static APPS: std::sync::Mutex<Option<Vec<(String, String, String)>>> = std::sync::Mutex::new(None);

fn app_choices() -> Vec<(String, String)> {
    let mut apps = APPS.lock().unwrap();
    let Some(list) = apps.as_ref() else {
        *apps = Some(Vec::new());
        std::thread::spawn(|| {
            let mut v: Vec<(String, String, String)> = prism_common::apps::load_all_desktop_apps()
                .into_iter()
                .filter(|a| !a.no_display)
                .map(|a| (a.name, a.id, a.icon.unwrap_or_default()))
                .collect();
            v.sort_by_key(|a| a.0.to_lowercase());
            v.dedup_by(|a, b| a.1 == b.1);
            *APPS.lock().unwrap() = Some(v);
        });
        return vec![("Loading\u{2026}".into(), String::new())];
    };
    std::iter::once(("Choose\u{2026}".to_string(), String::new())).chain(list.iter().map(|(n, id, _)| (n.clone(), id.clone()))).collect()
}

/// "Add Application": a new button for the app with this desktop id.
fn add_app_shortcut(c: &mut Config, id: &str) {
    let found = APPS.lock().unwrap().as_ref().and_then(|l| l.iter().find(|a| a.1 == id).cloned());
    if let Some((name, id, icon)) = found {
        let cu = prism_common::config::CustomShortcut { name, app: id, icon, ..Default::default() };
        c.desktop_layout.shortcuts.shortcuts.add_custom(cu);
    }
}

struct Row {
    tab: usize,
    title: &'static str,
    subtitle: &'static str,
    control: Control,
    visible: fn(&Config) -> bool,
}

/// A Settings option the setup guide shows (switches, choices and folders).
pub(crate) enum GuideControl {
    Switch(fn(&Config) -> bool, fn(&mut Config, bool)),
    Choice(fn(&Config) -> Vec<(String, String)>, fn(&Config) -> String, fn(&mut Config, &str)),
    /// A path chosen with the system folder dialog.
    Folder(fn(&Config) -> String, fn(&mut Config, &str) -> bool),
}

pub(crate) struct GuideRow {
    pub title: &'static str,
    pub control: GuideControl,
    pub visible: fn(&Config) -> bool,
}

/// The Settings rows (tab, title) as guide rows, in the order asked; rows that are not a switch,
/// a choice or a folder to browse for are left out.
pub(crate) fn guide_rows(want: &[(usize, &str)]) -> Vec<GuideRow> {
    let all = rows();
    want.iter()
        .filter_map(|(tab, title)| {
            // A section heading may share the title: take the row with a switch or a choice.
            all.iter().filter(|r| r.tab == *tab && r.title == *title).find_map(|r| {
                let control = match &r.control {
                    Control::Switch(g, s) => GuideControl::Switch(*g, *s),
                    Control::Combo { options, get, set, .. } => GuideControl::Choice(*options, *get, *set),
                    Control::Text { get, set, browse: true, .. } => GuideControl::Folder(*get, *set),
                    // The bar's style previews become a plain choice of their names.
                    Control::BarStyles => GuideControl::Choice(|_| opts(&bar::STYLES), |c| c.bar.style_id().to_string(), |c, v| c.bar.set_style(v)),
                    _ => return None,
                };
                // Widgets rows follow the widget chosen on that tab; the guide shows them all.
                let visible = if r.tab == WIDGETS_TAB { always } else { r.visible };
                Some(GuideRow { title: guide_title(*tab, r.title), control, visible })
            })
        })
        .collect()
}

/// A row's name in the guide, where it stands without its Settings tab around it.
fn guide_title(tab: usize, title: &'static str) -> &'static str {
    match (tab, title) {
        (5, "Style") => "Bar Style",
        (5, "Auto-Hide") => "Hide the Bar",
        (5, "Notifications") => "Notifications on the Bar",
        _ => title,
    }
}

const CAL_LINE_H: f64 = 44.0;
const CAL_GAP: f64 = 6.0;

/// Height of the Calendars row's list and button.
fn calendars_height(c: &crate::settings_calendars::Calendars) -> f64 {
    let lines = if c.shown { c.list.len() as f64 * (CAL_LINE_H + CAL_GAP) } else { 0.0 };
    lines + 34.0
}

const STYLE_COLS: usize = 3;
const STYLE_TILE_H: f64 = 240.0;
const STYLE_GAP: f64 = 12.0;
/// Height of a style tile's name under its preview.
const STYLE_LABEL_H: f64 = 30.0;

/// The time a widget's previews show, at the step they change: seconds for the analog clock
/// and the timer, minutes for the digital clock; None for previews that do not move.
fn preview_clock(id: WidgetId) -> Option<u64> {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
    match id {
        WidgetId::AnalogClock | WidgetId::Timer => Some(secs),
        WidgetId::Clock => Some(secs / 60),
        _ => None,
    }
}

/// The bar previews: drawn this long, then scaled to the row's width.
const BAR_PREVIEW_W: f64 = 1100.0;
const BAR_PREVIEW_T: f64 = 40.0;

/// Height of one bar style's tile in a row `w` wide.
fn bar_tile_h(w: f64) -> f64 {
    let scale = (w - 36.0) / BAR_PREVIEW_W;
    BAR_PREVIEW_T * scale + 28.0 + STYLE_LABEL_H
}

/// Height of the bar style previews.
fn bar_styles_height(w: f64) -> f64 {
    let n = bar::STYLES.len() as f64;
    n * bar_tile_h(w) + (n - 1.0) * STYLE_GAP
}

/// Height of the chosen widget's style previews.
fn widget_styles_height(_w: f64) -> f64 {
    let n = styles::styles(selected_widget()).len();
    let rows = n.div_ceil(STYLE_COLS) as f64;
    rows * STYLE_TILE_H + (rows - 1.0).max(0.0) * STYLE_GAP
}

/// Labels and minimum widths of a Buttons / Pills row.
fn button_labels(r: &Row, c: &Config) -> Vec<(String, f64)> {
    match &r.control {
        Control::Buttons(btns) => btns.iter().map(|(l, _, _)| (l.to_string(), 120.0)).collect(),
        Control::Pills { options, get, .. } => {
            let options = options(c);
            pill_order(&options, &get(c)).into_iter().map(|b| (options[b].0.clone(), 100.0)).collect()
        }
        _ => Vec::new(),
    }
}

/// Pills as shown: the ones that are on in their configured order, then the others as listed.
fn pill_order<S: AsRef<str>>(options: &[(S, S)], on: &[String]) -> Vec<usize> {
    let mut order: Vec<usize> = Vec::new();
    for b in on.iter().filter_map(|v| options.iter().position(|(_, o)| o.as_ref() == v)) {
        if !order.contains(&b) {
            order.push(b);
        }
    }
    let off: Vec<usize> = (0..options.len()).filter(|b| !order.contains(b)).collect();
    order.extend(off);
    order
}

/// Where a pill dropped at `pos` goes: its index among the other pills (reading order).
fn pill_slot(others: &[Rect], pos: (f64, f64)) -> usize {
    others.iter().filter(|r| r.y + r.h < pos.1 || (pos.1 >= r.y && r.x + r.w / 2.0 < pos.0)).count()
}

/// The on list after moving pill `b` to `slot` among the others: dropping an off pill before
/// the last pill that is on turns it on.
fn pills_after_move<S: AsRef<str>>(options: &[(S, S)], on: &[String], b: usize, slot: usize) -> Vec<String> {
    let order = pill_order(options, on);
    let is_on = |k: usize| on.iter().any(|v| v == options[k].1.as_ref());
    let mut rest: Vec<usize> = order.into_iter().filter(|&k| k != b).collect();
    let on_count = rest.iter().filter(|&&k| is_on(k)).count();
    let slot = slot.min(rest.len());
    let turn_on = is_on(b) || slot < on_count;
    rest.insert(slot, b);
    rest.into_iter().filter(|&k| is_on(k) || (k == b && turn_on)).map(|k| options[k].1.as_ref().to_string()).collect()
}

/// Text style of the sidebar search field.
fn search_style(p: &Palette, color: (f64, f64, f64, f64)) -> TextStyle<'_> {
    TextStyle { family: &p.family, px: 14.0, bold: false, color }
}

/// A pill being dragged to a new place.
struct PillDrag {
    row: usize,
    b: usize,
    start: (f64, f64),
    pos: (f64, f64),
    offset: (f64, f64),
    size: (f64, f64),
    moved: bool,
}

/// Where a button goes in a wrapped row (offsets from the row's top left).
#[derive(Clone, Copy)]
struct Place {
    x: f64,
    y: f64,
    w: f64,
}

/// Lay buttons out left to right, starting a new line when the next one would pass `max_w`.
fn flow(cr: *mut Cairo, labels: &[(String, f64)], family: &str, max_w: f64) -> Vec<Place> {
    const GAP: f64 = 10.0;
    let (mut x, mut y) = (0.0, 0.0);
    labels
        .iter()
        .map(|(label, min_w)| {
            let w = (crate::desktop::text::measure(cr, label, &TextStyle { family, px: 13.0, bold: true, color: (0.0, 0.0, 0.0, 1.0) }).0 + 40.0).max(*min_w).min(max_w);
            if x > 0.0 && x + w > max_w {
                x = 0.0;
                y += 34.0 + GAP;
            }
            let p = Place { x, y, w };
            x += w + GAP;
            p
        })
        .collect()
}

fn flow_height(places: &[Place]) -> f64 {
    places.iter().map(|p| p.y + 34.0).fold(34.0, f64::max)
}

/// The window switcher row's compositor advice (filled when the switcher is turned on).
const SWITCHER_ROW: &str = "Compositor Setup";
/// A battery here can stop charging early (the Charge Limit row is shown).
static CHARGE_LIMIT: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| !prism_common::hardware::charge_limit_files().is_empty());
static SWITCHER_STATUS: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

/// Turning the switcher on: look for Alt+Tab in the compositor's config and say what to change
/// (here and in a notification); turning it off clears the advice.
fn switcher_check(on: bool) {
    let advice = if on { prism_common::alt_tab::advice() } else { None };
    *SWITCHER_STATUS.lock().unwrap() = advice.clone().unwrap_or_default();
    if let Some(text) = advice {
        std::thread::spawn(move || {
            if let Ok(c) = zbus::blocking::Connection::session() {
                const D: &str = "org.freedesktop.Notifications";
                let hints: std::collections::HashMap<&str, zbus::zvariant::Value> = std::collections::HashMap::new();
                let _ = c.call_method(Some(D), "/org/freedesktop/Notifications", Some(D), "Notify", &("Prism", 0u32, "preferences-desktop-keyboard", "Set up Alt+Tab", text.as_str(), Vec::<&str>::new(), hints, 0i32));
            }
        });
    }
}

/// "HH:MM" in 24-hour time.
fn valid_hhmm(v: &str) -> bool {
    v.trim().split_once(':').is_some_and(|(h, m)| h.trim().parse::<u32>().is_ok_and(|h| h < 24) && m.trim().len() == 2 && m.trim().parse::<u32>().is_ok_and(|m| m < 60))
}

/// A note's text (the window switcher's note is live).
fn row_subtitle(r: &Row) -> std::borrow::Cow<'static, str> {
    if r.title == SWITCHER_ROW {
        let s = SWITCHER_STATUS.lock().unwrap();
        if !s.is_empty() {
            return s.clone().into();
        }
    }
    r.subtitle.into()
}

/// A row's live status, shown under its title (the description itself is behind the (i)).
fn row_status(r: &Row) -> Option<String> {
    if r.title == DEPTH_STATUS_ROW {
        let s = DEPTH_STATUS.lock().unwrap();
        return Some(if s.is_empty() { r.subtitle.to_string() } else { s.clone() });
    }
    if r.title == VIDEO_WALLPAPER_ROW {
        let name = VIDEO_NAME.lock().unwrap();
        return (!name.is_empty()).then(|| name.clone());
    }
    if r.title == INDEX_ROW {
        return INDEX_LAST.lock().unwrap().as_ref().map(|t| format!("Last indexed: {t}"));
    }
    None
}

/// The text behind a row's (i) button ("" for none).
fn row_info(r: &Row) -> &'static str {
    if r.title == DEPTH_STATUS_ROW {
        return "";
    }
    r.subtitle
}

impl Control {
    /// The control's value as a comparable string; None for buttons.
    fn value(&self, c: &Config) -> Option<String> {
        match self {
            Control::Switch(get, _) => Some(get(c).to_string()),
            Control::Slider { get, .. } => Some(get(c).to_string()),
            Control::Text { get, .. } | Control::Combo { get, .. } => Some(get(c)),
            Control::Pills { get, .. } => Some(get(c).join(",")),
            Control::BarModules => Some(format!("{:?}", (&c.bar.left, &c.bar.center, &c.bar.right))),
            Control::WidgetStyles => Some(selected_widget().cfg(&c.desktop_layout).style.clone()),
            Control::BarStyles => Some(c.bar.style_id().to_string()),
            Control::Buttons(_) | Control::Heading | Control::Note | Control::Preview(_) | Control::Calendars => None,
        }
    }

    /// Copy this control's value from `from` into `to`.
    fn copy_value(&self, from: &Config, to: &mut Config) {
        match self {
            Control::Switch(get, set) => set(to, get(from)),
            Control::Slider { get, set, .. } => set(to, get(from)),
            Control::Text { get, set, .. } => {
                set(to, &get(from));
            }
            Control::Combo { get, set, .. } => set(to, &get(from)),
            Control::Pills { get, set, .. } => set(to, get(from)),
            Control::BarModules => {
                to.bar.left = from.bar.left.clone();
                to.bar.center = from.bar.center.clone();
                to.bar.right = from.bar.right.clone();
            }
            Control::BarStyles => to.bar.set_style(from.bar.style_id()),
            Control::WidgetStyles => {
                let id = selected_widget();
                id.cfg_mut(&mut to.desktop_layout).style = id.cfg(&from.desktop_layout).style.clone();
            }
            Control::Buttons(_) | Control::Heading | Control::Note | Control::Preview(_) | Control::Calendars => {}
        }
    }
}

fn always(_: &Config) -> bool {
    true
}

fn note(tab: usize, subtitle: &'static str) -> Row {
    Row { tab, title: "", subtitle, control: Control::Note, visible: always }
}

fn heading(tab: usize, title: &'static str) -> Row {
    Row { tab, title, subtitle: "", control: Control::Heading, visible: always }
}

fn preview(tab: usize, kind: Kind, visible: fn(&Config) -> bool) -> Row {
    Row { tab, title: "", subtitle: "", control: Control::Preview(kind), visible }
}

fn opts(list: &[(&str, &str)]) -> Vec<(String, String)> {
    list.iter().map(|(l, v)| (l.to_string(), v.to_string())).collect()
}

fn expand_home(p: &str) -> std::path::PathBuf {
    match p.strip_prefix("~/") {
        Some(rest) => std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(rest),
        None => std::path::PathBuf::from(p),
    }
}

fn valid_time(s: &str) -> bool {
    let mut it = s.split(':');
    match (it.next().and_then(|h| h.parse::<u32>().ok()), it.next().and_then(|m| m.parse::<u32>().ok()), it.next()) {
        (Some(h), Some(m), None) => h < 24 && m < 60 && s.len() == 5,
        _ => false,
    }
}

/// Saved settings to go back to, newest first ("" = keep the present ones).
fn history_options() -> Vec<(String, String)> {
    let mut out = vec![("Choose\u{2026}".to_string(), String::new())];
    for (ts, path) in prism_common::config_history::list() {
        out.push((local_time_label(ts), path.to_string_lossy().to_string()));
    }
    out
}

/// "21 Nov, 14:05" in local time.
fn local_time_label(ts: u64) -> String {
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let t = ts as libc::time_t;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&t, &mut tm) }.is_null() {
        return ts.to_string();
    }
    format!("{} {}, {:02}:{:02}", tm.tm_mday, MONTHS[tm.tm_mon.clamp(0, 11) as usize], tm.tm_hour, tm.tm_min)
}

/// An import replaced config.json: Settings reloads it.
/// Tab from `prism-ctl settings tab`, shown by the next `poll` (usize::MAX: none).
static PENDING_TAB: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(usize::MAX);

pub fn open_on_tab(tab: usize) {
    PENDING_TAB.store(tab, std::sync::atomic::Ordering::SeqCst);
}

static RELOAD_CONFIG: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// What a hot corner can do (`desktop/corners.rs`).
fn corner_actions() -> Vec<(String, String)> {
    opts(&[
        ("Nothing", "none"),
        ("Launcher", "launcher"),
        ("Search", "search"),
        ("Notification Centre", "notifications"),
        ("Window Overview", "overview"),
        ("Clipboard", "clipboard"),
        ("Calendar", "calendar"),
        ("Screenshot", "screenshot"),
        ("Power Menu", "power"),
        ("Lock Screen", "lock"),
        ("Settings", "settings"),
    ])
}

fn rows() -> Vec<Row> {
    use Control::*;
    let pct = |v: f64| format!("{:.0}%", v * 100.0);
    let _ = pct;
    vec![
        // ── Appearance ──
        heading(0, "Colours"),
        preview(0, Kind::Palette, always),
        Row { tab: 0, title: "Matugen Colour Mode", subtitle: "Light or dark palette generated from the wallpaper. Auto is light by day and dark at night, on the Night Light schedule (its times, or sunset and sunrise), even while Night Light itself is off.", visible: always,
            control: Combo { options: |_| opts(&[("Dark", "dark"), ("Light", "light"), ("Smart", "smart"), ("Auto (day and night)", "auto")]), get: |c| c.matugen_mode.clone(), set: |c, v| c.matugen_mode = v.to_string(), fonts: false } },
        Row { tab: 0, title: "Palette Scheme", subtitle: "Material You scheme used by matugen.", visible: always,
            control: Combo {
                options: |_| opts(&[("Smart", "scheme-smart"), ("Tonal Spot", "scheme-tonal-spot"), ("Expressive", "scheme-expressive"),
                    ("Fruit Salad", "scheme-fruit-salad"), ("Vibrant", "scheme-vibrant"), ("Rainbow", "scheme-rainbow"),
                    ("Neutral", "scheme-neutral"), ("Fidelity", "scheme-fidelity"), ("Content", "scheme-content"), ("Monochrome", "scheme-monochrome")]),
                get: |c| c.matugen_scheme.clone(), set: |c, v| c.matugen_scheme = v.to_string(), fonts: false } },
        heading(0, "Font & Size"),
        Row { tab: 0, title: "Font", subtitle: "Font for the shell and desktop widgets.", visible: always,
            control: Combo {
                options: |_| {
                    let mut v = vec![("System Default".to_string(), String::new())];
                    v.extend(uikit::font_families().into_iter().map(|f| (f.clone(), f)));
                    v
                },
                get: |c| if c.global_font == "System Default" { String::new() } else { c.global_font.clone() },
                set: |c, v| c.global_font = v.to_string(),
                fonts: true,
            } },
        Row { tab: 0, title: "Interface Scale", subtitle: "Size of cards and popups. Auto follows the screen resolution (100% at 1440p).", visible: always,
            control: Combo {
                options: |_| opts(&[("Auto", "0"), ("75%", "0.75"), ("90%", "0.9"), ("100%", "1"), ("110%", "1.1"), ("125%", "1.25"), ("150%", "1.5"), ("175%", "1.75"), ("200%", "2")]),
                get: |c| if c.ui_scale > 0.0 { format!("{}", c.ui_scale) } else { "0".into() },
                set: |c, v| c.ui_scale = v.parse().unwrap_or(0.0),
                fonts: false,
            } },
        heading(0, "Windows"),
        Row { tab: 0, title: "Window Background Blur", subtitle: "Compositor blur behind Prism cards.", visible: always,
            control: Switch(|c| c.blur_enabled, |c, v| c.blur_enabled = v) },
        Row { tab: 0, title: "Blur Strength", subtitle: "Blur passes and offset used by the compositor (level 1 to 5).",
            visible: |c| c.blur_enabled && prism_common::blur::compositor().is_some(),
            control: Slider { min: 1.0, max: 5.0, step: 1.0, get: |c| prism_common::blur::level(c.blur_strength) as f64, set: |c, v| c.blur_strength = v.round() as f32, fmt: |v| format!("Level {:.0}", v) } },
        Row { tab: 0, title: "Blur Widgets", subtitle: "Compositor blur behind the desktop widgets' cards. Each widget has its own switch under Widgets.", visible: |c| c.blur_enabled,
            control: Switch(|c| c.widget_blur, |c, v| c.widget_blur = v) },
        Row { tab: 0, title: "Window Shadows", subtitle: "Soft drop shadow under cards.", visible: always,
            control: Switch(|c| c.shadows_enabled, |c, v| c.shadows_enabled = v) },
        Row { tab: 0, title: "Window Background Opacity", subtitle: "Opacity of every card's background.", visible: always,
            control: Slider { min: 0.2, max: 1.0, step: 0.01, get: |c| c.background_opacity as f64, set: |c, v| c.background_opacity = v as f32, fmt: |v| format!("{:.0}%", v * 100.0) } },
        Row { tab: 0, title: "Window Corner Radius", subtitle: "Corner rounding of every card.", visible: always,
            control: Slider { min: 0.0, max: 36.0, step: 1.0, get: |c| c.window_radius as f64, set: |c, v| c.window_radius = v as u32, fmt: |v| format!("{:.0} px", v) } },
        heading(0, "Motion"),
        Row { tab: 0, title: "Animations", subtitle: "Card open/close and in-card motion, synced to the display refresh.", visible: always,
            control: Switch(|c| c.animations_enabled, |c, v| c.animations_enabled = v) },
        Row { tab: 0, title: "Animation Speed", subtitle: "Multiplier for every animation (1.0 = original timings).", visible: |c| c.animations_enabled,
            control: Slider { min: 0.5, max: 2.0, step: 0.05, get: |c| c.animation_speed as f64, set: |c, v| c.animation_speed = v as f32, fmt: |v| format!("{:.2}x", v) } },
        heading(0, "Background Dim"),
        Row { tab: 0, title: "Dim Background", subtitle: "Darken the screen behind open cards.", visible: always,
            control: Switch(|c| c.dim_enabled, |c, v| c.dim_enabled = v) },
        Row { tab: 0, title: "Dim Strength", subtitle: "", visible: |c| c.dim_enabled,
            control: Slider { min: 0.0, max: 0.8, step: 0.01, get: |c| c.dim_opacity as f64, set: |c, v| c.dim_opacity = v as f32, fmt: |v| format!("{:.0}%", v * 100.0) } },
        // ── Wallpaper ──
        heading(1, "General"),
        preview(1, Kind::Wallpaper, always),
        Row { tab: 1, title: "Wallpaper Directory", subtitle: "The directory containing your wallpaper images (~ is expanded).", visible: always,
            control: Text { get: |c| c.wallpaper_dir.clone(), set: |c, v| { let v = v.trim(); if v.is_empty() { return false; } c.wallpaper_dir = v.to_string(); true }, placeholder: "~/Pictures/Wallpapers", browse: true } },
        Row { tab: 1, title: WALLPAPER_DAEMON_ROW, subtitle: "The backend used to set and render your desktop wallpapers.", visible: always,
            control: Combo { options: |_| opts(&[("Built-in", "prism"), ("Built-in Video", "prism-video"), ("awww", "awww"), ("swww", "swww")]), get: |c| c.wallpaper_daemon.clone(), set: |c, v| c.wallpaper_daemon = v.to_string(), fonts: false } },
        Row { tab: 1, title: VIDEO_WALLPAPER_ROW, subtitle: "The video playing as your wallpaper. Wallpaper filters do not apply to it.", visible: |c| c.wallpaper_daemon == "prism-video",
            control: Buttons(&[("Choose Video\u{2026}", Action::ChooseVideoWallpaper, ButtonKind::Primary)]) },
        Row { tab: 1, title: "Smooth Video", subtitle: "Plays the video at up to 60 frames a second with sharper (lanczos) scaling.", visible: |c| c.wallpaper_daemon == "prism-video",
            control: Switch(|c| c.wallpaper_video_smooth, |c, v| c.wallpaper_video_smooth = v) },
        Row { tab: 1, title: "", subtitle: "Smooth video takes noticeably more CPU, often about twice as much.", control: Control::Note, visible: |c| c.wallpaper_daemon == "prism-video" },
        Row { tab: 1, title: "Pause Video", subtitle: "Hold the video on its current frame while windows cover the desktop.", visible: |c| c.wallpaper_daemon == "prism-video",
            control: Combo { options: |_| opts(&[("Never", "never"), ("When Windows Are Open", "windows"), ("When Windows Cover the Desktop", "covered"), ("When a Fullscreen App Has Focus", "fullscreen")]), get: |c| c.wallpaper_video_pause.clone(), set: |c, v| c.wallpaper_video_pause = v.to_string(), fonts: false } },
        Row { tab: 1, title: "Transition", subtitle: "How a new wallpaper replaces the old one.", visible: |c| c.wallpaper_daemon == "prism",
            control: Combo { options: |_| opts(&[("Random", "random"), ("Fade", "fade"), ("Wipe", "wipe"), ("Grow", "grow"), ("None", "none")]), get: |c| c.wallpaper_transition.clone(), set: |c, v| c.wallpaper_transition = v.to_string(), fonts: false } },
        Row { tab: 1, title: "Use Wallpaper Filters", subtitle: "Choose a colour filter when applying a wallpaper.", visible: |c| c.wallpaper_daemon != "prism-video",
            control: Switch(|c| c.wallpaper_filters_enabled, |c, v| c.wallpaper_filters_enabled = v) },
        heading(1, "Depth Effect"),
        Row { tab: 1, title: "Wallpaper Depth", subtitle: "Makes desktop widgets pass behind wallpaper foregrounds.", visible: always,
            control: Switch(|c| c.depth_enabled, |c, v| c.depth_enabled = v) },
        Row { tab: 1, title: DEPTH_STATUS_ROW, subtitle: "Status: checking\u{2026}", visible: |c| c.depth_enabled,
            control: Buttons(&[("Install CPU (~120 MB)", Action::DepthInstallCpu, ButtonKind::Primary), ("Install GPU support (~1.5 GB)", Action::DepthInstallGpu, ButtonKind::Primary)]) },
        Row { tab: 1, title: "Compute Device", subtitle: "Execution provider for neural depth estimation.", visible: |c| c.depth_enabled,
            control: Combo { options: |_| opts(&[("CPU", "cpu"), ("GPU (CUDA)", "cuda")]), get: |c| c.depth_device.clone(), set: |c, v| c.depth_device = v.to_string(), fonts: false } },
        Row { tab: 1, title: "Generate Automatically", subtitle: "Generate the mask when the wallpaper or parameters change.", visible: |c| c.depth_enabled,
            control: Switch(|c| c.depth_auto_generate, |c, v| c.depth_auto_generate = v) },
        Row { tab: 1, title: "Pre-Generate Masks", subtitle: "Generate masks for every wallpaper in the background.", visible: |c| c.depth_enabled,
            control: Switch(|c| c.depth_pregenerate, |c, v| c.depth_pregenerate = v) },
        heading(1, "Depth Mask"),
        Row { tab: 1, title: "Foreground Threshold", subtitle: "Lower threshold = more of the scene in front of widgets.", visible: |c| c.depth_enabled,
            control: Slider { min: 0.0, max: 100.0, step: 1.0, get: |c| c.depth_threshold as f64, set: |c, v| c.depth_threshold = v as u32, fmt: |v| format!("{:.0}%", v) } },
        Row { tab: 1, title: "Edge Feather", subtitle: "Smoothness between foreground and background (0-50).", visible: |c| c.depth_enabled,
            control: Slider { min: 0.0, max: 50.0, step: 1.0, get: |c| c.depth_feather as f64, set: |c, v| c.depth_feather = v as u32, fmt: |v| format!("{:.0}", v) } },
        Row { tab: 1, title: "Depth Actions", subtitle: "Generate the mask for the current wallpaper or clear cached files.", visible: |c| c.depth_enabled,
            control: Buttons(&[("Generate now", Action::DepthGenerate, ButtonKind::Primary), ("Clear cache", Action::DepthClear, ButtonKind::Danger)]) },
        // ── Desktop ──
        heading(2, "Layout"),
        Row { tab: 2, title: "Desktop Edit Mode", subtitle: "Reposition, resize, remove and re-add desktop widgets.", visible: always,
            control: Buttons(&[("Enter desktop edit mode", Action::EditMode, ButtonKind::Primary), ("Reset layout", Action::ResetLayout, ButtonKind::Danger)]) },
        // ── Widgets: the widget chosen at the top, its looks, and its options ──
        Row { tab: WIDGETS_TAB, title: "Widget", subtitle: "Choose a widget to see its styles and options.", visible: |_| !widget_searching(),
            control: Combo { options: |_| WIDGET_ORDER.iter().enumerate().map(|(k, id)| (id.label().to_string(), k.to_string())).collect(), get: |_| WIDGET_SEL.load(Relaxed).to_string(), set: |_, v| WIDGET_SEL.store(v.parse().unwrap_or(0), Relaxed), fonts: false } },
        Row { tab: WIDGETS_TAB, title: "Style", subtitle: "", visible: |_| !widget_searching() && styles::has_styles(selected_widget()),
            control: WidgetStyles },
        Row { tab: WIDGETS_TAB, title: "Media Player", subtitle: "Album art, track info and controls.", visible: |_| widget_shown(WidgetId::Mpris),
            control: Switch(|c| c.desktop_layout.mpris.visible, |c, v| c.desktop_layout.mpris.visible = v) },
        Row { tab: WIDGETS_TAB, title: "System Tray", subtitle: "Status icons of running applications.", visible: |_| widget_shown(WidgetId::Tray),
            control: Switch(|c| c.desktop_layout.tray.visible, |c, v| c.desktop_layout.tray.visible = v) },
        Row { tab: WIDGETS_TAB, title: "Digital Clock", subtitle: "Time and date.", visible: |_| widget_shown(WidgetId::Clock),
            control: Switch(|c| c.desktop_layout.clock.visible, |c, v| c.desktop_layout.clock.visible = v) },
        Row { tab: WIDGETS_TAB, title: "Calendar", subtitle: "Month view with today highlighted.", visible: |_| widget_shown(WidgetId::Calendar),
            control: Switch(|c| c.desktop_layout.calendar.visible, |c, v| c.desktop_layout.calendar.visible = v) },
        Row { tab: WIDGETS_TAB, title: "Analog Clock", subtitle: "Scalloped clock face with a ticking second dot.", visible: |_| widget_shown(WidgetId::AnalogClock),
            control: Switch(|c| c.desktop_layout.analogclock.visible, |c, v| c.desktop_layout.analogclock.visible = v) },
        Row { tab: WIDGETS_TAB, title: "Shortcuts", subtitle: "Buttons that open Prism's cards.", visible: |_| widget_shown(WidgetId::Shortcuts),
            control: Switch(|c| c.desktop_layout.shortcuts.visible, |c, v| c.desktop_layout.shortcuts.visible = v) },
        Row { tab: WIDGETS_TAB, title: "Phone", subtitle: "Battery, status and media of the paired phone, with find my phone.", visible: |_| widget_shown(WidgetId::Phone),
            control: Switch(|c| c.desktop_layout.phone.visible, |c, v| c.desktop_layout.phone.visible = v) },
        Row { tab: WIDGETS_TAB, title: "Batteries", subtitle: "Battery levels of connected headphones, speakers, controllers and other devices.", visible: |_| widget_shown(WidgetId::Batteries),
            control: Switch(|c| c.desktop_layout.batteries.visible, |c, v| c.desktop_layout.batteries.visible = v) },
        Row { tab: WIDGETS_TAB, title: "Weather", subtitle: "Current weather and three days ahead (Open-Meteo, no account needed). Click it to refresh.", visible: |_| widget_shown(WidgetId::Weather),
            control: Switch(|c| c.desktop_layout.weather.visible, |c, v| c.desktop_layout.weather.visible = v) },
        Row { tab: WIDGETS_TAB, title: "Timer", subtitle: "The Control Centre's timer and stopwatch on the desktop, with their buttons.", visible: |_| widget_shown(WidgetId::Timer),
            control: Switch(|c| c.desktop_layout.timer.visible, |c, v| c.desktop_layout.timer.visible = v) },
        Row { tab: WIDGETS_TAB, title: "Notes", subtitle: "Your pinned and latest notes on the desktop; click one to open it.", visible: |_| widget_shown(WidgetId::Notes),
            control: Switch(|c| c.desktop_layout.notes.visible, |c, v| c.desktop_layout.notes.visible = v) },
        Row { tab: WIDGETS_TAB, title: "Cat", subtitle: "A black cat that sleeps on your desktop. Hover over it to wake it up and watch it play.", visible: |_| widget_shown(WidgetId::Cat),
            control: Switch(|c| c.desktop_layout.cat.visible, |c, v| c.desktop_layout.set_cat_visible(v)) },
        Row { tab: WIDGETS_TAB, title: "Weather Place", subtitle: "A town or city. Empty: the blue light filter's location if set, else found from your IP address.", visible: |_| widget_shown(WidgetId::Weather),
            control: Text { get: |c| c.weather_location.clone(), set: |c, v| { c.weather_location = v.trim().to_string(); true }, placeholder: "e.g. Berlin", browse: false } },
        Row { tab: WIDGETS_TAB, title: "Lyrics", subtitle: "Karaoke and Ambient show the song's words in time with it, from a .lrc file beside the track or lyrics stored in the file.", visible: |c| widget_shown(WidgetId::Mpris) && matches!(c.desktop_layout.mpris.style.as_str(), "karaoke" | "ambient"),
            control: Switch(|c| c.lyrics_enabled, |c, v| c.lyrics_enabled = v) },
        Row { tab: WIDGETS_TAB, title: "Look Up Lyrics Online", subtitle: "Ask lrclib.net for lyrics the files do not have. This sends the title, artist, album and length of each song played; what it finds is kept in ~/.cache/prism/lyrics.", visible: |c| widget_shown(WidgetId::Mpris) && c.lyrics_enabled && matches!(c.desktop_layout.mpris.style.as_str(), "karaoke" | "ambient"),
            control: Switch(|c| c.lyrics_online, |c, v| c.lyrics_online = v) },
        Row { tab: WIDGETS_TAB, title: "Animated Scene", subtitle: "Clouds drift, rain and snow fall and stars twinkle, about 12 times a second and only while the desktop is uncovered. Off: a still picture.", visible: |c| widget_shown(WidgetId::Weather) && c.desktop_layout.weather.style == "scene",
            control: Switch(|c| c.weather_scene_animated, |c, v| c.weather_scene_animated = v) },
        Row { tab: WIDGETS_TAB, title: "Fahrenheit", subtitle: "Show temperatures in \u{b0}F.", visible: |_| widget_shown(WidgetId::Weather),
            control: Switch(|c| c.weather_fahrenheit, |c, v| c.weather_fahrenheit = v) },
        Row { tab: WIDGETS_TAB, title: "Shortcut Buttons", subtitle: "Lit buttons are on the widget, in this order: click to add or remove one, drag to reorder. Removing one of your own deletes it. Phone shows only while phone sync is on.", visible: |_| !widget_searching() && selected_widget() == WidgetId::Shortcuts,
            control: Pills { options: shortcut_pills, get: shortcut_pills_get, set: shortcut_pills_set } },
        Row { tab: WIDGETS_TAB, title: "Add Application", subtitle: "A button that starts an installed application.", visible: |_| !widget_searching() && selected_widget() == WidgetId::Shortcuts,
            control: Combo { options: |_| app_choices(), get: |_| String::new(), set: add_app_shortcut, fonts: false } },
        Row { tab: WIDGETS_TAB, title: "Add Command", subtitle: "A button that runs a command: type a name, a colon and the command, then press Enter.", visible: |_| !widget_searching() && selected_widget() == WidgetId::Shortcuts,
            control: Text { get: |_| String::new(), set: |c, v| match crate::desktop::shortcuts::parse_command(v) {
                Some(cu) => { c.desktop_layout.shortcuts.shortcuts.add_custom(cu); true }
                None => v.trim().is_empty(),
            }, placeholder: "Files: nautilus", browse: false } },
        Row { tab: WIDGETS_TAB, title: "Hide Date", subtitle: "Show only the time.", visible: |c| !widget_searching() && selected_widget() == WidgetId::Clock && Face::from_style(&c.desktop_layout.clock.style).has_date(),
            control: Switch(|c| c.desktop_layout.clock.hide_date, |c, v| c.desktop_layout.clock.hide_date = v) },
        Row { tab: WIDGETS_TAB, title: "Widget Font", subtitle: "Default: the font chosen under Appearance.", visible: |c| !widget_searching() && widget_has_font(selected_widget(), c),
            control: Combo {
                options: |_| {
                    let mut v = vec![("Default".to_string(), String::new())];
                    v.extend(uikit::font_families().into_iter().map(|f| (f.clone(), f)));
                    v
                },
                get: |c| selected_widget().cfg(&c.desktop_layout).font_family.clone(),
                set: |c, v| selected_widget().cfg_mut(&mut c.desktop_layout).font_family = v.to_string(),
                fonts: true,
            } },
        Row { tab: WIDGETS_TAB, title: "Transparent Background", subtitle: "No card behind the widget.", visible: |_| !widget_searching(),
            control: Switch(|c| selected_widget().cfg(&c.desktop_layout).transparent_bg, |c, v| selected_widget().cfg_mut(&mut c.desktop_layout).transparent_bg = v) },
        Row { tab: WIDGETS_TAB, title: "Blur", subtitle: "Compositor blur behind the widget's card (Appearance > Blur Widgets turns it off for all).", visible: |c| !widget_searching() && c.blur_enabled && c.widget_blur && !selected_widget().cfg(&c.desktop_layout).transparent_bg,
            control: Switch(|c| selected_widget().cfg(&c.desktop_layout).blur, |c, v| selected_widget().cfg_mut(&mut c.desktop_layout).blur = v) },
        Row { tab: WIDGETS_TAB, title: "Behind Wallpaper Scenery", subtitle: "With Wallpaper Depth on, the wallpaper's foreground covers the widget.", visible: |c| !widget_searching() && c.depth_enabled,
            control: Switch(|c| selected_widget().cfg(&c.desktop_layout).send_to_background, |c, v| selected_widget().cfg_mut(&mut c.desktop_layout).send_to_background = v) },
        // ── Bar ──
        heading(4, "Accounts and Feeds"),
        Row { tab: 4, title: "Calendars", subtitle: "iCalendar (.ics) links: Google Calendar's secret address in iCal format, a Nextcloud or iCloud share link, Outlook's ICS link, or a .ics file. Their addresses are kept in your keyring, not in Prism's settings; your password shows the list. Events show on the Calendar widget and in the notification centre.", visible: always,
            control: Calendars },
        Row { tab: 4, title: "Calendar Accounts", subtitle: "Google, Microsoft and CalDAV accounts (iCloud, Fastmail, Nextcloud) whose calendars sync both ways: add, change and delete events from the Calendar widget's day page. Kept by GNOME Online Accounts and evolution-data-server; there is also a local calendar on this computer.", visible: always,
            control: Buttons(&[("Accounts\u{2026}", Action::CalendarAccounts, ButtonKind::Primary), ("Calendars\u{2026}", Action::CalendarList, ButtonKind::Outline)]) },
        Row { tab: 4, title: "Event Reminders", subtitle: "A notification before each event with a start time.", visible: always,
            control: Combo { options: |_| opts(&[("Off", "0"), ("5 minutes before", "5"), ("10 minutes before", "10"), ("15 minutes before", "15"), ("30 minutes before", "30"), ("1 hour before", "60")]), get: |c| c.calendar_reminder_minutes.to_string(), set: |c, v| c.calendar_reminder_minutes = v.parse().unwrap_or(10), fonts: false } },
        heading(2, "Hot Corners"),
        Row { tab: 2, title: "Top Left Corner", subtitle: "Push the pointer into this corner of the screen to run an action. Fullscreen windows cover the corners.", visible: always,
            control: Combo { options: |_| corner_actions(), get: |c| c.hot_corners.top_left.clone(), set: |c, v| c.hot_corners.top_left = v.to_string(), fonts: false } },
        Row { tab: 2, title: "Top Right Corner", subtitle: "", visible: always,
            control: Combo { options: |_| corner_actions(), get: |c| c.hot_corners.top_right.clone(), set: |c, v| c.hot_corners.top_right = v.to_string(), fonts: false } },
        Row { tab: 2, title: "Bottom Left Corner", subtitle: "", visible: always,
            control: Combo { options: |_| corner_actions(), get: |c| c.hot_corners.bottom_left.clone(), set: |c, v| c.hot_corners.bottom_left = v.to_string(), fonts: false } },
        Row { tab: 2, title: "Bottom Right Corner", subtitle: "", visible: always,
            control: Combo { options: |_| corner_actions(), get: |c| c.hot_corners.bottom_right.clone(), set: |c, v| c.hot_corners.bottom_right = v.to_string(), fonts: false } },
        Row { tab: 2, title: "Corner Delay", subtitle: "How long the pointer rests in a corner before its action runs.", visible: |c| c.hot_corners.actions().iter().any(|a| *a != "none"),
            control: Combo { options: |_| opts(&[("Instant", "0"), ("Short", "150"), ("Medium", "300"), ("Long", "600")]), get: |c| c.hot_corners.delay_ms.to_string(), set: |c, v| c.hot_corners.delay_ms = v.parse().unwrap_or(150), fonts: false } },
        heading(5, "Bar"),
        Row { tab: 5, title: "Show Bar", subtitle: "A panel along one edge of the screen.", visible: always,
            control: Switch(|c| c.bar.enabled, |c, v| c.bar.enabled = v) },
        Row { tab: 5, title: "Style", subtitle: "", visible: |_| !widget_searching(), control: BarStyles },
        // ── The chosen style's own options ──
        Row { tab: 5, title: "Layout", subtitle: "Edge to edge, one floating panel, or a separate island for each section.", visible: |c| bar_style_shown(c, "classic"),
            control: Combo { options: |_| opts(&[("Full Width", "full"), ("Floating", "floating"), ("Islands", "islands")]), get: |c| c.bar.layout_id().to_string(), set: |c, v| c.bar.set_layout(v), fonts: false } },
        Row { tab: 5, title: "Layout", subtitle: "A floating panel with rounded corners, or fixed edge to edge.", visible: |c| widget_searching() || c.bar.style_id() != "classic",
            control: Combo { options: |_| opts(&[("Floating", "floating"), ("Fixed", "full")]), get: |c| if c.bar.edge_to_edge() { "full".into() } else { "floating".into() }, set: |c, v| c.bar.set_layout(v), fonts: false } },
        Row { tab: 5, title: "Workspace Style", subtitle: "How workspaces are drawn.", visible: |c| bar_style_shown(c, "classic"),
            control: Combo { options: |_| opts(&[("Numbers", "numbers"), ("Dots", "dots"), ("Pills", "pills")]), get: |c| c.bar.workspace_style.clone(), set: |c, v| c.bar.workspace_style = v.to_string(), fonts: false } },
        Row { tab: 5, title: "Rainbow Edge", subtitle: "A spectrum line along the bar's inner edge, brightest under the active workspace.", visible: |c| bar_style_shown(c, "prism"),
            control: Switch(|c| c.bar.prism_rainbow_edge, |c, v| c.bar.prism_rainbow_edge = v) },
        Row { tab: 5, title: "Paper", subtitle: "Cream paper, or paper tinted with your colour scheme.", visible: |c| bar_style_shown(c, "halftone"),
            control: Combo { options: |_| opts(&[("Cream", "cream"), ("Palette Colour", "palette")]), get: |c| c.bar.halftone_paper.clone(), set: |c, v| c.bar.halftone_paper = v.to_string(), fonts: false } },
        Row { tab: 5, title: "Sound Effects", subtitle: "Comic words such as POW! and WHOOSH when something happens on the bar.", visible: |c| bar_style_shown(c, "halftone"),
            control: Switch(|c| c.bar.halftone_effects, |c, v| c.bar.halftone_effects = v) },
        Row { tab: 5, title: "Prompt Name", subtitle: "The name in the prompt at the start of the bar.", visible: |c| bar_style_shown(c, "terminal"),
            control: Text { get: |c| c.bar.terminal_prompt.clone(), set: |c, v| { c.bar.terminal_prompt = v.trim().to_string(); true }, placeholder: "prism", browse: false } },
        Row { tab: 5, title: "Workspace Names", subtitle: "Names for the workspaces in order, separated by commas, such as web, code, chat. Empty: their numbers only. A side bar shows the numbers.", visible: |c| bar_style_shown(c, "terminal"),
            control: Text { get: |c| c.bar.terminal_names.clone(), set: |c, v| { c.bar.terminal_names = v.trim().to_string(); true }, placeholder: "web, code, chat", browse: false } },
        Row { tab: 5, title: "Text Colour", subtitle: "", visible: |c| bar_style_shown(c, "terminal"),
            control: Combo { options: |_| opts(&[("Green", "green"), ("Amber", "amber"), ("Palette Colour", "palette")]), get: |c| c.bar.terminal_color.clone(), set: |c, v| c.bar.terminal_color = v.to_string(), fonts: false } },
        Row { tab: 5, title: "Blinking Cursor", subtitle: "", visible: |c| bar_style_shown(c, "terminal"),
            control: Switch(|c| c.bar.terminal_cursor_blink, |c, v| c.bar.terminal_cursor_blink = v) },
        Row { tab: 5, title: "Shooting Stars", subtitle: "Now and then a shooting star crosses the bar.", visible: |c| bar_style_shown(c, "constellation"),
            control: Combo { options: |_| opts(&[("Off", "off"), ("Rare", "rare"), ("Often", "often")]), get: |c| c.bar.constellation_shooting_stars.clone(), set: |c, v| c.bar.constellation_shooting_stars = v.to_string(), fonts: false } },
        Row { tab: 5, title: "Moon Phase", subtitle: "Tonight's moon beside the clock.", visible: |c| bar_style_shown(c, "constellation"),
            control: Switch(|c| c.bar.constellation_moon, |c, v| c.bar.constellation_moon = v) },
        // ── Every style ──
        Row { tab: 5, title: "Position", subtitle: "The screen edge the bar sits on.", visible: always,
            control: Combo { options: |_| opts(&[("Top", "top"), ("Bottom", "bottom"), ("Left", "left"), ("Right", "right")]), get: |c| c.bar.position.clone(), set: |c, v| c.bar.position = v.to_string(), fonts: false } },
        Row { tab: 5, title: "Thickness", subtitle: "How tall the bar is, or how wide on a side edge.", visible: always,
            control: Slider { min: 28.0, max: 64.0, step: 1.0, get: |c| c.bar.thickness as f64, set: |c, v| c.bar.thickness = v.round() as u32, fmt: |v| format!("{v:.0} px") } },
        Row { tab: 5, title: "Screen Gap", subtitle: "Space between the bar and the screen edges.", visible: |c| !c.bar.edge_to_edge(),
            control: Slider { min: 0.0, max: 32.0, step: 1.0, get: |c| c.bar.gap as f64, set: |c, v| c.bar.gap = v.round() as u32, fmt: |v| format!("{v:.0} px") } },
        Row { tab: 5, title: "Corner Radius", subtitle: "Roundness of the bar's corners.", visible: |c| !c.bar.edge_to_edge(),
            control: Slider { min: 0.0, max: 32.0, step: 1.0, get: |c| c.bar.radius as f64, set: |c, v| c.bar.radius = v.round() as u32, fmt: |v| format!("{v:.0} px") } },
        Row { tab: 5, title: "Opacity", subtitle: "How solid the bar's background is.", visible: |c| c.bar.style_id() != "halftone",
            control: Slider { min: 0.0, max: 1.0, step: 0.05, get: |c| c.bar.opacity as f64, set: |c, v| c.bar.opacity = v as f32, fmt: |v| format!("{:.0}%", v * 100.0) } },
        Row { tab: 5, title: "Auto-Hide", subtitle: "The bar slides away and comes back when the pointer reaches its screen edge. Windows use the whole screen.", visible: always,
            control: Switch(|c| c.bar.autohide, |c, v| c.bar.autohide = v) },
        Row { tab: 5, title: "Reserve Space", subtitle: "Windows stay clear of the bar instead of going under it.", visible: |c| !c.bar.autohide,
            control: Switch(|c| c.bar.reserve_space, |c, v| c.bar.reserve_space = v) },
        Row { tab: 5, title: "Hide Empty Workspaces", subtitle: "Only show workspaces with windows, and the active one.", visible: always,
            control: Switch(|c| c.bar.workspace_hide_empty, |c, v| c.bar.workspace_hide_empty = v) },
        heading(5, "On the Bar"),
        Row { tab: 5, title: "Volume and Brightness", subtitle: "Changes show on the bar in its style instead of the on-screen display, while the bar is on that screen.", visible: |c| c.bar.style_id() != "classic",
            control: Switch(|c| c.bar.show_osd, |c, v| c.bar.show_osd = v) },
        Row { tab: 5, title: "Notifications", subtitle: "Simple: notifications without buttons show on the bar; critical ones, ones with buttons or a picture preview (screenshots), and everything while a fullscreen window may cover the bar stay popups. All: popups only for critical ones and ones with buttons. A side bar shows a marker and the popup.", visible: |c| c.bar.style_id() != "classic",
            control: Combo { options: |_| opts(&[("Off", "off"), ("Simple Ones", "simple"), ("All", "all")]), get: |c| c.bar.notifications.clone(), set: |c, v| c.bar.notifications = v.to_string(), fonts: false } },
        heading(5, "Modules"),
        Row { tab: 5, title: "Arrangement", subtitle: "Drag modules between sections to arrange them. Click one to turn it on or off.", visible: always, control: BarModules },
        heading(5, "Clock"),
        Row { tab: 5, title: "Time Format", subtitle: "strftime format, such as %H:%M or %I:%M %p.", visible: always,
            control: Text { get: |c| c.bar.clock_format.clone(), set: |c, v| { let v = v.trim(); if v.is_empty() { return false; } c.bar.clock_format = v.to_string(); true }, placeholder: "%H:%M", browse: false } },
        Row { tab: 5, title: "Show Date", subtitle: "The date next to the time on a horizontal bar.", visible: always,
            control: Switch(|c| c.bar.clock_date, |c, v| c.bar.clock_date = v) },
        heading(5, "System Monitor"),
        Row { tab: 5, title: "CPU Usage", subtitle: "", visible: always, control: Switch(|c| c.bar.sysmon_cpu, |c, v| c.bar.sysmon_cpu = v) },
        Row { tab: 5, title: "Memory Usage", subtitle: "", visible: always, control: Switch(|c| c.bar.sysmon_memory, |c, v| c.bar.sysmon_memory = v) },
        Row { tab: 5, title: "CPU Temperature", subtitle: "", visible: always, control: Switch(|c| c.bar.sysmon_temperature, |c, v| c.bar.sysmon_temperature = v) },
        heading(5, "Media Player"),
        Row { tab: 5, title: "Show Title", subtitle: "The playing track next to the controls.", visible: always,
            control: Switch(|c| c.bar.media_title, |c, v| c.bar.media_title = v) },
        // ── Dock ──
        heading(6, "Dock"),
        preview(6, Kind::Dock, always),
        Row { tab: 6, title: "Show Dock", subtitle: "Starts with your terminal, files and browser pinned. Right-click an app to pin or remove it.", visible: always,
            control: Switch(|c| c.dock.enabled, |c, v| c.dock.enabled = v) },
        Row { tab: 6, title: "Position", subtitle: "The screen edge the dock sits on.", visible: always,
            control: Combo { options: |_| opts(&[("Bottom", "bottom"), ("Left", "left"), ("Right", "right")]), get: |c| c.dock.position.clone(), set: |c, v| c.dock.position = v.to_string(), fonts: false } },
        Row { tab: 6, title: "Icon Size", subtitle: "", visible: always,
            control: Slider { min: 32.0, max: 72.0, step: 2.0, get: |c| c.dock.icon_size as f64, set: |c, v| c.dock.icon_size = v.round() as u32, fmt: |v| format!("{v:.0} px") } },
        Row { tab: 6, title: "Screen Gap", subtitle: "Space between the dock and the screen edge.", visible: always,
            control: Slider { min: 0.0, max: 32.0, step: 1.0, get: |c| c.dock.gap as f64, set: |c, v| c.dock.gap = v.round() as u32, fmt: |v| format!("{v:.0} px") } },
        Row { tab: 6, title: "Opacity", subtitle: "How solid the dock's background is.", visible: always,
            control: Slider { min: 0.0, max: 1.0, step: 0.05, get: |c| c.dock.opacity as f64, set: |c, v| c.dock.opacity = v as f32, fmt: |v| format!("{:.0}%", v * 100.0) } },
        heading(6, "Behaviour"),
        Row { tab: 6, title: "Auto-Hide", subtitle: "Smart keeps the dock up until windows are on screen. A hidden dock returns when you hover the screen edge.", visible: always,
            control: Combo { options: |_| opts(&[("Never", "off"), ("Always", "always"), ("Smart", "smart")]), get: |c| c.dock.autohide.clone(), set: |c, v| c.dock.autohide = v.to_string(), fonts: false } },
        Row { tab: 6, title: "Windows Behind Dock", subtitle: "Windows use the full screen and pass behind the dock.", visible: |c| c.dock.autohide == "off",
            control: Switch(|c| c.dock.windows_behind, |c, v| c.dock.windows_behind = v) },
        // ── Launcher ──
        preview(7, Kind::Launcher, always),
        Row { tab: 7, title: "Launcher Theme", subtitle: "The design of the app launcher.", visible: always,
            control: Combo { options: |_| opts(crate::launcher_themes::THEMES), get: |c| c.launcher_theme.clone(), set: |c, v| c.launcher_theme = v.to_string(), fonts: false } },
        // ── Search ──
        heading(8, "Sources"),
        Row { tab: 8, title: "Search Section Order", subtitle: "Order of the result sections in Spotlight.", visible: always,
            control: Combo {
                options: |_| {
                    let perms = ["apps,folders,files", "apps,files,folders", "folders,apps,files", "folders,files,apps", "files,apps,folders", "files,folders,apps"];
                    perms.iter().map(|p| (p.split(',').map(|s| { let mut c = s.chars(); c.next().map(|f| f.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default() }).collect::<Vec<_>>().join(", "), p.to_string())).collect()
                },
                get: |c| c.search_section_order.clone(), set: |c, v| c.search_section_order = v.to_string(), fonts: false } },
        Row { tab: 8, title: "Quick Answers", subtitle: "Calculator (2*(3+4), 20% of 340), unit conversion (5 km in mi, 70 f to c) and \u{201c}> command\u{201d} in the launcher and search. Enter copies the result.", visible: always,
            control: Switch(|c| c.quick_answers, |c, v| c.quick_answers = v) },
        Row { tab: 8, title: "Web Search", subtitle: "Offered for anything typed in search (in the launcher only when no app matches); {} is the query. Empty turns it off.", visible: |c| c.quick_answers,
            control: Text { get: |c| c.web_search_url.clone(), set: |c, v| { c.web_search_url = v.trim().to_string(); true }, placeholder: "https://duckduckgo.com/?q={}", browse: false } },
        Row { tab: 8, title: "Search Applications", subtitle: "Include installed applications.", visible: always,
            control: Switch(|c| c.search_enable_apps, |c, v| c.search_enable_apps = v) },
        Row { tab: 8, title: "Search Folders", subtitle: "Include folders from the file index.", visible: always,
            control: Switch(|c| c.search_enable_folders, |c, v| c.search_enable_folders = v) },
        Row { tab: 8, title: "Search Files", subtitle: "Include files from the file index.", visible: always,
            control: Switch(|c| c.search_enable_files, |c, v| c.search_enable_files = v) },
        heading(8, "Results"),
        Row { tab: 8, title: "Max Folder Results", subtitle: "", visible: |c| c.search_enable_folders,
            control: Combo { options: |_| ["5", "10", "15", "20", "30"].iter().map(|s| (s.to_string(), s.to_string())).collect(),
                get: |c| c.search_max_folder_results.to_string(), set: |c, v| c.search_max_folder_results = v.parse().unwrap_or(10), fonts: false } },
        Row { tab: 8, title: "Max File Results", subtitle: "", visible: |c| c.search_enable_files,
            control: Combo { options: |_| ["10", "15", "20", "30", "50"].iter().map(|s| (s.to_string(), s.to_string())).collect(),
                get: |c| c.search_max_file_results.to_string(), set: |c, v| c.search_max_file_results = v.parse().unwrap_or(20), fonts: false } },
        Row { tab: 8, title: "Include Hidden Files & Folders", subtitle: "Show dot-files and dot-folders in results.", visible: always,
            control: Switch(|c| c.search_include_hidden, |c, v| c.search_include_hidden = v) },
        heading(8, "File Index"),
        Row { tab: 8, title: "Rebuild File Index", subtitle: "Indexes files system-wide for search (pkexec updatedb). Can take a few minutes.", visible: always,
            control: Buttons(&[("Rebuild index", Action::RebuildIndex, ButtonKind::Primary)]) },
        // ── Notifications ──
        heading(9, "Popups"),
        Row { tab: 9, title: "Popup Position", subtitle: "Where notification popups appear on screen.", visible: always,
            control: Combo {
                options: |_| opts(&[("Top Left", "top-left"), ("Top Center", "top-center"), ("Top Right", "top-right"),
                    ("Bottom Left", "bottom-left"), ("Bottom Center", "bottom-center"), ("Bottom Right", "bottom-right")]),
                get: |c| c.notification_popup_position.clone(),
                set: |c, v| c.notification_popup_position = v.to_string(),
                fonts: false,
            } },
        heading(9, "Sound"),
        Row { tab: 9, title: "Notification Sound", subtitle: "Play a sound when a notification arrives. Silent mode keeps it quiet, except for critical notifications.", visible: always,
            control: Switch(|c| c.notification_sound, |c, v| c.notification_sound = v) },
        Row { tab: 9, title: NOTIFICATION_SOUND_ROW, subtitle: "The sound notifications play. Choose Add New Sound to put your own in the list.", visible: |c| c.notification_sound,
            control: Combo { options: |_| sound_options(), get: |c| c.notification_sound_file.clone(), set: |c, v| c.notification_sound_file = v.to_string(), fonts: false } },
        Row { tab: 9, title: "Preview", subtitle: "Hear the sound that is selected.", visible: |c| c.notification_sound,
            control: Buttons(&[("Play Sound", Action::PlayNotificationSound, ButtonKind::Outline)]) },
        heading(9, "Notification Centre"),
        Row { tab: 9, title: "Notification Centre Position", subtitle: "Which side of the screen the notification center opens on.", visible: always,
            control: Combo {
                options: |_| opts(&[("Left", "left"), ("Center", "center"), ("Right", "right")]),
                get: |c| c.notification_center_position.clone(),
                set: |c, v| c.notification_center_position = v.to_string(),
                fonts: false,
            } },
        Row { tab: 9, title: "Control Centre Tiles", subtitle: "Tiles shown in the Control Centre; the others close up the gap. Drag a tile to change the order.", visible: always,
            control: Pills { options: |_| opts(&[("Network", "network"), ("Bluetooth", "bluetooth"), ("VPN", "vpn"), ("Notifications", "notifications"), ("Caffeine", "caffeine"), ("Game Mode", "game"), ("Timer", "timer"), ("Sound", "audio")]), get: |c| c.nc_tiles.clone(), set: |c, v| c.nc_tiles = v } },
        Row { tab: 9, title: "Silent on a Schedule", subtitle: "Turn silent mode on and off at set times every day (critical notifications still pop up). Switching it by hand in between sticks until the next change.", visible: always,
            control: Switch(|c| c.silent_schedule_enabled, |c, v| c.silent_schedule_enabled = v) },
        Row { tab: 9, title: "Silent From", subtitle: "24-hour time, HH:MM.", visible: |c| c.silent_schedule_enabled,
            control: Text { get: |c| c.silent_schedule_start.clone(), set: |c, v| { if !valid_hhmm(v) { return false; } c.silent_schedule_start = v.trim().to_string(); true }, placeholder: "23:00", browse: false } },
        Row { tab: 9, title: "Silent Until", subtitle: "24-hour time, HH:MM; may be the next morning.", visible: |c| c.silent_schedule_enabled,
            control: Text { get: |c| c.silent_schedule_end.clone(), set: |c, v| { if !valid_hhmm(v) { return false; } c.silent_schedule_end = v.trim().to_string(); true }, placeholder: "07:00", browse: false } },
        heading(9, "Pomodoro"),
        Row { tab: 9, title: "Focus Session", subtitle: "Length of a focus session. Start a Pomodoro on the Control Centre's Timer page or with prism-ctl pomodoro.", visible: always,
            control: Slider { min: 5.0, max: 90.0, step: 5.0, get: |c| c.pomodoro_focus_minutes as f64, set: |c, v| c.pomodoro_focus_minutes = v.round() as u32, fmt: |v| format!("{v:.0} min") } },
        Row { tab: 9, title: "Short Break", subtitle: "The break after each focus session.", visible: always,
            control: Slider { min: 1.0, max: 30.0, step: 1.0, get: |c| c.pomodoro_short_break_minutes as f64, set: |c, v| c.pomodoro_short_break_minutes = v.round() as u32, fmt: |v| format!("{v:.0} min") } },
        Row { tab: 9, title: "Long Break", subtitle: "The longer break that ends a cycle.", visible: always,
            control: Slider { min: 5.0, max: 60.0, step: 5.0, get: |c| c.pomodoro_long_break_minutes as f64, set: |c, v| c.pomodoro_long_break_minutes = v.round() as u32, fmt: |v| format!("{v:.0} min") } },
        Row { tab: 9, title: "Sessions Before a Long Break", subtitle: "Focus sessions in a cycle.", visible: always,
            control: Slider { min: 2.0, max: 8.0, step: 1.0, get: |c| c.pomodoro_long_break_every as f64, set: |c, v| c.pomodoro_long_break_every = v.round() as u32, fmt: |v| format!("{v:.0}") } },
        Row { tab: 9, title: "Silent While Focusing", subtitle: "Turn silent mode on for focus sessions and back to how it was for breaks and when the Pomodoro ends. Apps allowed through Focus in the Control Centre still pop up.", visible: always,
            control: Switch(|c| c.pomodoro_silent, |c, v| c.pomodoro_silent = v) },
        Row { tab: 9, title: "Start Next Phase Automatically", subtitle: "Go straight from focus to break and back. Off: each phase waits, paused, until you press Resume.", visible: always,
            control: Switch(|c| c.pomodoro_auto_continue, |c, v| c.pomodoro_auto_continue = v) },
        // ── Lock Screen ──
        heading(10, "Design"),
        preview(10, Kind::Lock, always),
        Row { tab: 10, title: "Lock Screen Theme", subtitle: "The design of the lock screen.", visible: always,
            control: Combo { options: lock_theme_options, get: |c| shown_theme(c, &c.lockscreen_theme), set: |c, v| c.lockscreen_theme = v.to_string(), fonts: false } },
        Row { tab: 10, title: "Alignment", subtitle: "Where the clock, date and password field sit, in every theme. Center is offered for every theme except Classic, which then stays on the left. The greeter uses the same alignment.", visible: always,
            control: Combo { options: lock_alignment_options, get: |c| if lock_is_classic(c) && c.lockscreen_alignment == "center" { "left".into() } else { c.lockscreen_alignment.clone() }, set: |c, v| c.lockscreen_alignment = v.to_string(), fonts: false } },
        Row { tab: 10, title: "Power Menu", subtitle: "Allow Suspend, Reboot and Shutdown directly from the lock screen.", visible: always,
            control: Switch(|c| c.show_lockscreen_session_controls, |c, v| c.show_lockscreen_session_controls = v) },
        note(10, THEME_FILTER_NOTE),
        heading(10, "Idle & Lock"),
        Row { tab: 10, title: "Unlock Keyring Too", subtitle: "When the lock screen accepts your password, it also unlocks your keyring with it, so calendars and apps that keep passwords there need no second password. Works when the keyring's password is your login password. With Prism's keyring (Settings > System), the keyring is also locked while the screen is locked.", visible: always,
            control: Switch(|c| c.keyring_unlock_with_lock, |c, v| c.keyring_unlock_with_lock = v) },
        Row { tab: 10, title: "Lock When Idle", subtitle: "Lock the screen automatically when the system is idle.", visible: always,
            control: Switch(|c| c.manage_idle, |c, v| c.manage_idle = v) },
        Row { tab: 10, title: "Lock After (Minutes)", subtitle: "Minutes of inactivity before the screen locks.", visible: |c| c.manage_idle,
            control: Text { get: |c| c.idle_timeout.to_string(), set: |c, v| match v.trim().parse::<u32>() { Ok(n) if n >= 1 => { c.idle_timeout = n; true } _ => false }, placeholder: "5", browse: false } },
        // ── Greeter ──
        preview(11, Kind::Greeter, always),
        Row { tab: 11, title: "Unlock Keyring at Login", subtitle: "Logging in through the greeter also unlocks your keyring, so calendars and apps that keep passwords there need no second password. With Prism's keyring (Settings > System) Prism adds pam_prism_keyring to /etc/pam.d/greetd. With gnome-keyring your keyring must be the \u{201c}login\u{201d} keyring with your login password: Prism renames your default keyring to it (after a backup in ~/.local/share) and adds pam_gnome_keyring to /etc/pam.d/greetd. Both ask for your password.", visible: always,
            control: Switch(|c| c.keyring_unlock_at_login, |c, v| c.keyring_unlock_at_login = v) },
        Row { tab: 11, title: "Greeter Theme", subtitle: "The design of the login screen.", visible: always,
            control: Combo { options: |c| { let mut o = opts(&[("Mirror the Lock Screen", "mirror")]); o.extend(lock_theme_options(c)); o }, get: |c| shown_theme(c, &c.greeter_theme), set: |c, v| c.greeter_theme = v.to_string(), fonts: false } },
        Row { tab: 11, title: "Remember Last User", subtitle: "Pre-select the last user and session on the next boot (applies after logout).", visible: always,
            control: Switch(|c| c.remember_last_user, |c, v| c.remember_last_user = v) },
        note(11, THEME_FILTER_NOTE),
        // ── Power ──
        heading(12, "Design"),
        Row { tab: 12, title: "Power Menu Theme", subtitle: "The design of the power menu.", visible: always,
            control: Combo { options: |_| opts(crate::power::THEMES), get: |c| crate::power::theme_id(&c.power_theme), set: |c, v| c.power_theme = v.to_string(), fonts: false } },
        Row { tab: 12, title: "Hold to Confirm", subtitle: "Logout, Reboot and Shutdown run only after being held for a second.", visible: always,
            control: Switch(|c| c.power_hold_to_confirm, |c, v| c.power_hold_to_confirm = v) },
        heading(12, "Actions"),
        Row { tab: 12, title: "Lock", subtitle: "Keep everything open behind the lock screen.", visible: always,
            control: Switch(|c| c.power_lock, |c, v| c.power_lock = v) },
        Row { tab: 12, title: "Logout", subtitle: "Close your apps and end this session.", visible: always,
            control: Switch(|c| c.power_logout, |c, v| c.power_logout = v) },
        Row { tab: 12, title: "Suspend", subtitle: "Pause in memory and wake up quickly.", visible: |_| prism_common::power::support().suspend,
            control: Switch(|c| c.power_suspend, |c, v| c.power_suspend = v) },
        Row { tab: 12, title: "Sleep", subtitle: "Pause in memory with a safe copy on disk (hybrid sleep).", visible: |_| prism_common::power::support().sleep,
            control: Switch(|c| c.power_sleep, |c, v| c.power_sleep = v) },
        Row { tab: 12, title: "Hibernate", subtitle: "Save everything to disk and power off.", visible: |_| prism_common::power::support().hibernate,
            control: Switch(|c| c.power_hibernate, |c, v| c.power_hibernate = v) },
        Row { tab: 12, title: "Reboot", subtitle: "Close your apps and restart the computer.", visible: always,
            control: Switch(|c| c.power_reboot, |c, v| c.power_reboot = v) },
        Row { tab: 12, title: "Shutdown", subtitle: "Close your apps and power off.", visible: always,
            control: Switch(|c| c.power_shutdown, |c, v| c.power_shutdown = v) },
        Row { tab: 12, title: "", subtitle: "Sleep and Hibernate appear here when this computer supports them. Both need swap space on disk that is at least as large as your memory.", control: Control::Note,
            visible: |_| { let s = prism_common::power::support(); !s.sleep || !s.hibernate } },
        // ── Display ──
        heading(13, "Monitor"),
        preview(13, Kind::Displays, |_| crate::displays::count() > 0),
        Row { tab: 13, title: "Monitor", subtitle: "Which monitor the settings below change.", visible: |_| crate::displays::count() > 1,
            control: Combo { options: |_| crate::displays::monitor_options(), get: |c| crate::displays::selected(c).map(|o| o.name).unwrap_or_default(), set: |c, v| c.display_output = v.to_string(), fonts: false } },
        Row { tab: 13, title: "Enabled", subtitle: "Turn this monitor off or on.", visible: |_| crate::displays::count() > 1,
            control: Switch(|c| crate::displays::entry(c).map(|e| e.enabled).unwrap_or(true), |c, v| crate::displays::update(c, |e| e.enabled = v)) },
        Row { tab: 13, title: "Resolution", subtitle: "Size and refresh rate. A change is undone after 15 seconds unless you keep it.", visible: |_| crate::displays::count() > 0,
            control: Combo { options: |_| crate::displays::mode_options(), get: |c| crate::displays::entry(c).map(|e| e.mode).unwrap_or_default(), set: |c, v| crate::displays::update(c, |e| e.mode = v.to_string()), fonts: false } },
        Row { tab: 13, title: "Display Scale", subtitle: "How large everything is drawn on this monitor (compositor scale).", visible: |_| crate::displays::count() > 0,
            control: Combo { options: |_| crate::displays::scale_options(), get: |c| crate::displays::entry(c).map(|e| format!("{:.2}", e.scale)).unwrap_or_default(), set: |c, v| { if let Ok(s) = v.parse::<f64>() { crate::displays::update(c, |e| e.scale = s) } }, fonts: false } },
        Row { tab: 13, title: "Rotation", subtitle: "", visible: |_| crate::displays::count() > 0,
            control: Combo { options: |_| opts(&[("Normal", "normal"), ("90\u{00B0}", "90"), ("180\u{00B0}", "180"), ("270\u{00B0}", "270"), ("Flipped", "flipped")]), get: |c| crate::displays::entry(c).map(|e| e.transform).unwrap_or_default(), set: |c, v| crate::displays::update(c, |e| e.transform = v.to_string()), fonts: false } },
        Row { tab: 13, title: "Adaptive Sync", subtitle: "Variable refresh rate (FreeSync / G-Sync Compatible).", visible: |c| crate::displays::selected(c).is_some_and(|o| o.adaptive_sync.is_some()),
            control: Switch(|c| crate::displays::entry(c).and_then(|e| e.adaptive_sync).unwrap_or(false), |c, v| crate::displays::update(c, |e| e.adaptive_sync = Some(v))) },
        Row { tab: 13, title: "Position", subtitle: "Top-left corner in the layout, as X,Y in logical pixels.", visible: |_| crate::displays::count() > 1,
            control: Text { get: |c| crate::displays::entry(c).and_then(|e| e.position).map(|(x, y)| format!("{x},{y}")).unwrap_or_default(), set: |c, v| match v.split_once(',').and_then(|(x, y)| Some((x.trim().parse::<i32>().ok()?, y.trim().parse::<i32>().ok()?))) { Some(p) => { crate::displays::update(c, |e| e.position = Some(p)); true } None => false }, placeholder: "0,0", browse: false } },
        heading(13, "Blue Light Filter"),
        Row { tab: 13, title: "Blue Light Filter", subtitle: "Adjust display colour temperature based on time or location.", visible: always,
            control: Switch(|c| c.blue_light_enabled, |c, v| c.blue_light_enabled = v) },
        Row { tab: 13, title: "Turn On Now", subtitle: "Force the blue light filter on.", visible: |c| c.blue_light_enabled,
            control: Switch(|c| c.blue_light_manual_on, |c, v| c.blue_light_manual_on = v) },
        Row { tab: 13, title: "Mode", subtitle: "How day and night are determined.", visible: |c| c.blue_light_enabled,
            control: Combo { options: |_| opts(&[("Fixed Time", "fixed_time"), ("Sunset/Sunrise", "sunset_sunrise")]),
                get: |c| if c.blue_light_mode == "time" { "fixed_time".into() } else { c.blue_light_mode.clone() }, set: |c, v| c.blue_light_mode = v.to_string(), fonts: false } },
        heading(13, "Schedule"),
        Row { tab: 13, title: "Night Starts (HH:MM)", subtitle: "Overnight windows like 22:00 to 06:00 are supported.", visible: |c| c.blue_light_enabled && c.blue_light_mode != "sunset_sunrise",
            control: Text { get: |c| c.blue_light_night_start.clone(), set: |c, v| { let v = v.trim(); if !valid_time(v) { return false; } c.blue_light_night_start = v.to_string(); true }, placeholder: "22:00", browse: false } },
        Row { tab: 13, title: "Night Ends (HH:MM)", subtitle: "", visible: |c| c.blue_light_enabled && c.blue_light_mode != "sunset_sunrise",
            control: Text { get: |c| c.blue_light_night_end.clone(), set: |c, v| { let v = v.trim(); if !valid_time(v) { return false; } c.blue_light_night_end = v.to_string(); true }, placeholder: "06:00", browse: false } },
        Row { tab: 13, title: "Use Location From IP", subtitle: "Look up coordinates automatically instead of entering them.", visible: |c| c.blue_light_enabled && c.blue_light_mode == "sunset_sunrise",
            control: Switch(|c| c.blue_light_use_ip_location, |c, v| c.blue_light_use_ip_location = v) },
        Row { tab: 13, title: "Latitude", subtitle: "Used to calculate sunrise and sunset.", visible: |c| c.blue_light_enabled && c.blue_light_mode == "sunset_sunrise" && !c.blue_light_use_ip_location,
            control: Text { get: |c| c.blue_light_latitude.clone(), set: |c, v| match v.trim().parse::<f64>() { Ok(x) if (-90.0..=90.0).contains(&x) => { c.blue_light_latitude = v.trim().to_string(); true } _ => v.trim().is_empty() && { c.blue_light_latitude.clear(); true } }, placeholder: "e.g. 12.97", browse: false } },
        Row { tab: 13, title: "Longitude", subtitle: "", visible: |c| c.blue_light_enabled && c.blue_light_mode == "sunset_sunrise" && !c.blue_light_use_ip_location,
            control: Text { get: |c| c.blue_light_longitude.clone(), set: |c, v| match v.trim().parse::<f64>() { Ok(x) if (-180.0..=180.0).contains(&x) => { c.blue_light_longitude = v.trim().to_string(); true } _ => v.trim().is_empty() && { c.blue_light_longitude.clear(); true } }, placeholder: "e.g. 77.59", browse: false } },
        heading(13, "Colour Temperature"),
        Row { tab: 13, title: "Transition Duration (Minutes)", subtitle: "The transition completes by the scheduled time.", visible: |c| c.blue_light_enabled,
            control: Text { get: |c| c.blue_light_transition_minutes.to_string(), set: |c, v| match v.trim().parse::<u32>() { Ok(n) if n <= 240 => { c.blue_light_transition_minutes = n; true } _ => false }, placeholder: "30", browse: false } },
        Row { tab: 13, title: "Day Temperature", subtitle: "Colour temperature during the day.", visible: |c| c.blue_light_enabled,
            control: Slider { min: 4500.0, max: 6500.0, step: 100.0, get: |c| c.blue_light_day_temp as f64, set: |c, v| c.blue_light_day_temp = v as u32, fmt: |v| format!("{:.0} K", v) } },
        Row { tab: 13, title: "Night Temperature", subtitle: "Colour temperature at night.", visible: |c| c.blue_light_enabled,
            control: Slider { min: 1500.0, max: 6500.0, step: 100.0, get: |c| c.blue_light_night_temp as f64, set: |c, v| c.blue_light_night_temp = v as u32, fmt: |v| format!("{:.0} K", v) } },
        // ── Connections ──
        heading(14, "Network"),
        Row { tab: 14, title: "Network Tray Icon", subtitle: "Network status in the tray; its menu connects VPNs. Replaces nm-applet's icon.", visible: always,
            control: Switch(|c| c.network_tray, |c, v| c.network_tray = v) },
        Row { tab: 14, title: "Network Passwords", subtitle: "Ask for Wi-Fi, VPN and 802.1X secrets when NetworkManager needs them. Replaces nm-applet.", visible: always,
            control: Switch(|c| c.network_agent_enabled, |c, v| c.network_agent_enabled = v) },
        Row { tab: 14, title: "Save VPN User Names", subtitle: "Store the user name typed in the VPN prompt in the connection.", visible: |c| c.network_agent_enabled,
            control: Switch(|c| c.vpn_save_username, |c, v| c.vpn_save_username = v) },
        Row { tab: 14, title: "Save VPN Passwords", subtitle: "Store VPN passwords with NetworkManager (system-owned secrets, like nm-applet's \u{201C}store for all users\u{201D}).", visible: |c| c.network_agent_enabled,
            control: Switch(|c| c.vpn_save_password, |c, v| c.vpn_save_password = v) },
        heading(14, "Bluetooth"),
        Row { tab: 14, title: "Bluetooth Tray Icon", subtitle: "Bluetooth status in the tray; its menu connects devices and sends files. Replaces blueman's icon.", visible: always,
            control: Switch(|c| c.bluetooth_tray, |c, v| c.bluetooth_tray = v) },
        Row { tab: 14, title: "Receive Files", subtitle: "Accept files sent from phones and computers over Bluetooth (asks each time; needs bluez-obex). Replaces blueman's file receiving.", visible: always,
            control: Switch(|c| c.bluetooth_receive_files, |c, v| c.bluetooth_receive_files = v) },
        Row { tab: 14, title: "Bluetooth Download Folder", subtitle: "Where received files are saved (~ is expanded).", visible: |c| c.bluetooth_receive_files,
            control: Text { get: |c| c.bluetooth_download_dir.clone(), set: |c, v| { let v = v.trim(); if v.is_empty() { return false; } c.bluetooth_download_dir = v.to_string(); true }, placeholder: "~/Downloads", browse: true } },
        // ── Phone ──
        heading(15, "Connection"),
        Row { tab: 15, title: "Phone Sync", subtitle: "Connect an Android phone running KDE Connect (same Wi-Fi). Needs the ports open: sudo ufw allow KDEConnect.", visible: always,
            control: Switch(|c| c.phone_enabled, |c, v| c.phone_enabled = v) },
        Row { tab: 15, title: "Device Name", subtitle: "How this computer appears on the phone. Empty = the host name.", visible: |c| c.phone_enabled,
            control: Text { get: |c| c.phone_device_name.clone(), set: |c, v| { c.phone_device_name = v.trim().chars().take(32).collect(); true }, placeholder: "host name", browse: false } },
        Row { tab: 15, title: "Pairing & Status", subtitle: "Pair a phone, see battery, media, notifications and transfers.", visible: |c| c.phone_enabled,
            control: Buttons(&[("Open the Phone card", Action::OpenPhone, ButtonKind::Primary)]) },
        heading(15, "Phone Card Access"),
        Row { tab: 15, title: "Shortcuts Button", subtitle: "A phone button in the desktop Shortcuts widget (when that widget is shown).", visible: |c| c.phone_enabled,
            control: Switch(|c| c.desktop_layout.shortcuts.shortcuts.phone, |c, v| c.desktop_layout.shortcuts.shortcuts.phone = v) },
        Row { tab: 15, title: "Tray Icon", subtitle: "A phone icon in the system tray (Prism's tray widget or any other tray).", visible: |c| c.phone_enabled,
            control: Switch(|c| c.phone_tray, |c, v| c.phone_tray = v) },
        heading(15, "Remote Input"),
        Row { tab: 15, title: "Allow Remote Input", subtitle: "The phone can move the pointer and type (KDE Connect \u{201c}Remote input\u{201d} and presenter).", visible: |c| c.phone_enabled,
            control: Switch(|c| c.phone_allow_input, |c, v| c.phone_allow_input = v) },
        Row { tab: 15, title: "Also While Locked", subtitle: "Accept remote input while the screen is locked.", visible: |c| c.phone_enabled && c.phone_allow_input,
            control: Switch(|c| c.phone_input_when_locked, |c, v| c.phone_input_when_locked = v) },
        heading(15, "Sync"),
        Row { tab: 15, title: "Clipboard", subtitle: "Copies go to the phone. From the phone, use Send clipboard in KDE Connect (Android blocks automatic reading).", visible: |c| c.phone_enabled,
            control: Switch(|c| c.phone_clipboard_sync, |c, v| c.phone_clipboard_sync = v) },
        Row { tab: 15, title: "Media Control", subtitle: "The phone shows what plays here and controls it (KDE Connect \u{201c}Multimedia control\u{201d}).", visible: |c| c.phone_enabled,
            control: Switch(|c| c.phone_media_control, |c, v| c.phone_media_control = v) },
        Row { tab: 15, title: "Phone Notifications", subtitle: "Show the phone's notifications here, with reply and actions. Allow notification access for KDE Connect on the phone.", visible: |c| c.phone_enabled,
            control: Switch(|c| c.phone_notifications, |c, v| c.phone_notifications = v) },
        Row { tab: 15, title: "Notification Popups", subtitle: "Pop up phone notifications (they are always listed in the Phone card).", visible: |c| c.phone_enabled && c.phone_notifications,
            control: Switch(|c| c.phone_notification_popups, |c, v| c.phone_notification_popups = v) },
        heading(15, "Calls"),
        Row { tab: 15, title: "Call Notifications", subtitle: "Tell when the phone rings (with Mute for the ringer) and when a call was missed. Allow the Phone, Call log and Contacts permissions for KDE Connect on the phone.", visible: |c| c.phone_enabled,
            control: Switch(|c| c.phone_call_notifications, |c, v| c.phone_call_notifications = v) },
        Row { tab: 15, title: "Pause Media", subtitle: "Pause what plays here during a call and resume it when the call ends.", visible: |c| c.phone_enabled,
            control: Combo { options: |_| opts(&[("When it rings", "ringing"), ("Once answered", "talking"), ("Never", "off")]), get: |c| c.phone_call_pause.clone(), set: |c, v| c.phone_call_pause = v.to_string(), fonts: false } },
        Row { tab: 15, title: "Mute Sound", subtitle: "Also mute the sound during a call (unmuted after, unless it was muted before).", visible: |c| c.phone_enabled && c.phone_call_pause != "off",
            control: Switch(|c| c.phone_call_mute, |c, v| c.phone_call_mute = v) },
        heading(15, "Phone Mirroring"),
        Row { tab: 15, title: "Phone Mirroring", subtitle: "Show the phone's screen in a window and control it with the mouse and keyboard (Mirror in the Phone card). Needs Developer options on the phone: Wireless debugging for mirroring over Wi-Fi (pair once in the Phone card), or USB debugging with a cable. Some phones turn Wireless debugging off when they lock.", visible: |c| c.phone_enabled,
            control: Switch(|c| c.phone_mirror_enabled, |c, v| c.phone_mirror_enabled = v) },
        Row { tab: 15, title: "Phone Sound", subtitle: "Play the phone's sound here while mirroring (Android 11 and newer; some apps do not allow it).", visible: |c| c.phone_enabled && c.phone_mirror_enabled,
            control: Switch(|c| c.phone_mirror_audio, |c, v| c.phone_mirror_audio = v) },
        Row { tab: 15, title: "Picture Size", subtitle: "Longest side of the mirrored picture. Smaller is smoother over a slow Wi-Fi.", visible: |c| c.phone_enabled && c.phone_mirror_enabled,
            control: Combo { options: |_| opts(&[("Phone's own", "0"), ("1920", "1920"), ("1600", "1600"), ("1280", "1280"), ("1024", "1024")]), get: |c| c.phone_mirror_max_size.to_string(), set: |c, v| c.phone_mirror_max_size = v.parse().unwrap_or(1920), fonts: false } },
        Row { tab: 15, title: "Phone Screen Off", subtitle: "Turn the phone's own screen off while mirroring (it keeps working and comes back on when the mirror closes).", visible: |c| c.phone_enabled && c.phone_mirror_enabled,
            control: Switch(|c| c.phone_mirror_screen_off, |c, v| c.phone_mirror_screen_off = v) },
        heading(15, "Files"),
        Row { tab: 15, title: "Download Folder", subtitle: "Where files from the phone are saved (~ is expanded).", visible: |c| c.phone_enabled,
            control: Text { get: |c| c.phone_download_dir.clone(), set: |c, v| { let v = v.trim(); if v.is_empty() { return false; } c.phone_download_dir = v.to_string(); true }, placeholder: "~/Downloads", browse: true } },
        Row { tab: 15, title: "Open Received Files", subtitle: "Open each file with its default app when it arrives.", visible: |c| c.phone_enabled,
            control: Switch(|c| c.phone_open_received, |c, v| c.phone_open_received = v) },
        // ── Capture ──
        heading(16, "Screenshots"),
        Row { tab: 16, title: "Screenshot Folder", subtitle: "Where screenshots are saved (~ is expanded).", visible: always,
            control: Text { get: |c| c.capture_screenshot_dir.clone(), set: |c, v| { let v = v.trim(); if v.is_empty() { return false; } c.capture_screenshot_dir = v.to_string(); true }, placeholder: "~/Pictures/Screenshots", browse: true } },
        Row { tab: 16, title: "Copy to Clipboard", subtitle: "Put every screenshot on the clipboard as an image.", visible: always,
            control: Switch(|c| c.capture_copy_to_clipboard, |c, v| c.capture_copy_to_clipboard = v) },
        Row { tab: 16, title: "Show the Pointer", subtitle: "Include the mouse pointer in screenshots and recordings.", visible: always,
            control: Switch(|c| c.capture_cursor, |c, v| c.capture_cursor = v) },
        heading(16, "Recording"),
        Row { tab: 16, title: "Recording Folder", subtitle: "Where recordings are saved (~ is expanded).", visible: always,
            control: Text { get: |c| c.capture_recording_dir.clone(), set: |c, v| { let v = v.trim(); if v.is_empty() { return false; } c.capture_recording_dir = v.to_string(); true }, placeholder: "~/Videos/Recordings", browse: true } },
        Row { tab: 16, title: "File Format", subtitle: "MKV and MP4 are both written as they record, so a crash still leaves a playable file.", visible: always,
            control: Combo { options: |_| opts(&[("MKV", "mkv"), ("MP4", "mp4")]), get: |c| c.capture_container.clone(), set: |c, v| c.capture_container = v.to_string(), fonts: false } },
        Row { tab: 16, title: "Video Codec", subtitle: "Auto uses H.264 on the GPU (NVENC) when available, else x264.", visible: always,
            control: Combo { options: |_| opts(&[("Auto (H.264)", "auto"), ("HEVC", "hevc"), ("AV1", "av1")]), get: |c| c.capture_codec.clone(), set: |c, v| c.capture_codec = v.to_string(), fonts: false } },
        Row { tab: 16, title: "Quality", subtitle: "Higher quality means larger files.", visible: always,
            control: Combo { options: |_| opts(&[("Low", "low"), ("Medium", "medium"), ("High", "high"), ("Near lossless", "lossless")]), get: |c| c.capture_quality.clone(), set: |c, v| c.capture_quality = v.to_string(), fonts: false } },
        Row { tab: 16, title: "Copy Text Language", subtitle: "Languages for Copy text in the screenshot overlay (tesseract codes, e.g. eng or eng+deu; each needs its tesseract-data package).", visible: always,
            control: Text { get: |c| c.ocr_language.clone(), set: |c, v| { let v = v.trim(); if v.is_empty() { return false; } c.ocr_language = v.to_string(); true }, placeholder: "eng", browse: false } },
        Row { tab: 16, title: "Frame Rate", subtitle: "Most frames per second; still screens use none.", visible: always,
            control: Combo { options: |_| opts(&[("30 fps", "30"), ("60 fps", "60")]), get: |c| c.capture_fps.to_string(), set: |c, v| c.capture_fps = v.parse().unwrap_or(60), fonts: false } },
        Row { tab: 16, title: "Desktop Audio", subtitle: "Record what the speakers play. Also switchable in the capture overlay.", visible: always,
            control: Switch(|c| c.capture_audio_desktop, |c, v| c.capture_audio_desktop = v) },
        Row { tab: 16, title: "Microphone", subtitle: "Record the default microphone. Also switchable in the capture overlay.", visible: always,
            control: Switch(|c| c.capture_audio_mic, |c, v| c.capture_audio_mic = v) },
        // ── System ──
        heading(16, "Replay Buffer"),
        Row { tab: 16, title: "Replay Buffer", subtitle: "Keeps the last seconds of the screen in memory (encoded on the GPU when it can) so you can save something that just happened: bind prism-ctl screenshot replay to a key. Uses the recording folder, format, codec and quality above; desktop audio when that is on.", visible: always,
            control: Switch(|c| c.replay_enabled, |c, v| c.replay_enabled = v) },
        Row { tab: 16, title: "Replay Length", subtitle: "How much a saved replay holds.", visible: |c| c.replay_enabled,
            control: Combo { options: |_| opts(&[("15 seconds", "15"), ("30 seconds", "30"), ("1 minute", "60"), ("2 minutes", "120"), ("5 minutes", "300")]), get: |c| c.replay_seconds.to_string(), set: |c, v| c.replay_seconds = v.parse().unwrap_or(30), fonts: false } },
        heading(17, "Prism Downloads"),
        Row { tab: 17, title: "Firefox Extension", subtitle: "Prism Downloads hands Firefox's downloads to Prism, adds Download with Prism to the link menu and finds videos on pages. Free on addons.mozilla.org.", visible: always,
            control: Buttons(&[("Get Prism Downloads", Action::FirefoxExtension, ButtonKind::Primary)]) },
        Row { tab: 17, title: "Download Folder", subtitle: "Where Prism's own downloads go (prism-ctl download and the Prism Downloads Firefox extension). Empty: your Downloads folder.", visible: always,
            control: Text { get: |c| c.download_dir.clone(), set: |c, v| { c.download_dir = v.trim().to_string(); true }, placeholder: "~/Downloads", browse: true } },
        Row { tab: 17, title: "Confirm Browser Downloads", subtitle: "A download Firefox hands to Prism opens a card first: change its name or folder, then Download (or Cancel).", visible: always,
            control: Switch(|c| c.download_confirm, |c, v| c.download_confirm = v) },
        Row { tab: 17, title: "Connections per Download", subtitle: "A download starts on one connection and adds more while they help, up to this many. Servers that allow fewer get fewer.", visible: always,
            control: Slider { min: 1.0, max: 16.0, step: 1.0, get: |c| c.download_connections as f64, set: |c, v| c.download_connections = v.round() as u32, fmt: |v| format!("{v:.0}") } },
        Row { tab: 17, title: "Downloads at Once", subtitle: "More wait in the queue and start as others finish.", visible: always,
            control: Slider { min: 1.0, max: 8.0, step: 1.0, get: |c| c.download_max_active as f64, set: |c, v| c.download_max_active = v.round() as u32, fmt: |v| format!("{v:.0}") } },
        Row { tab: 17, title: "Speed Limit", subtitle: "Shared by all running downloads.", visible: always,
            control: Slider { min: 0.0, max: 100.0, step: 1.0, get: |c| (c.download_speed_limit_kb / 1024) as f64, set: |c, v| c.download_speed_limit_kb = v.round() as u32 * 1024, fmt: |v| if v < 0.5 { "No limit".into() } else { format!("{v:.0} MB/s") } } },
        heading(17, "Browser Downloads"),
        Row { tab: 17, title: "Download Progress", subtitle: "A pill at the top of the screen while browsers or brisk download into your Downloads folder, and a notification with Open and Show in Folder when a download finishes.", visible: always,
            control: Switch(|c| c.downloads_watch, |c, v| c.downloads_watch = v) },
        Row { tab: 17, title: "More Download Folders", subtitle: "Prism follows your Downloads folder and the folders Firefox, Chromium-based browsers and brisk save to. Add other folders here, separated by spaces.", visible: |c| c.downloads_watch,
            control: Text { get: |c| c.downloads_extra_dirs.join(" "), set: |c, v| { c.downloads_extra_dirs = v.split_whitespace().map(str::to_string).collect(); true }, placeholder: "~/Videos/Incoming", browse: false } },
        heading(18, "Authentication"),
        Row { tab: 18, title: "Polkit Agent", subtitle: "Ask for your password when an app needs administrator rights. Replaces polkit-gnome (stop it first: only one agent per session).", visible: always,
            control: Switch(|c| c.polkit_agent_enabled, |c, v| c.polkit_agent_enabled = v) },
        Row { tab: 18, title: "Use Prism's Keyring", subtitle: "Prism keeps your saved passwords (browsers, email, online accounts, Wi-Fi apps) in its own keyring instead of gnome-keyring: Argon2id and authenticated encryption, secrets locked in memory. Turning it on copies your passwords over and turns gnome-keyring off; with pam_prism_keyring installed it also lets the greeter unlock it at login and keeps it on your login password when you change that (/etc/pam.d/greetd and passwd, one admin prompt). Turning it off brings gnome-keyring back and can copy them back. Never used while another keyring (KeePassXC, KWallet) provides the service.", visible: always,
            control: Switch(|c| c.prism_keyring, |c, v| c.prism_keyring = v) },
        Row { tab: 18, title: "Apps With Keyring Access", subtitle: "An app reads the passwords it saved itself; for any other it asks you first, once, and keeps your answer. See the answers and forget one.", visible: |c| c.prism_keyring,
            control: Buttons(&[("Apps\u{2026}", Action::KeyringAccess, ButtonKind::Primary)]) },
        Row { tab: 18, title: "Keyring Prompts", subtitle: "Ask for the keyring password (gnome-keyring) in a Prism card. Replaces gcr-prompter; restart Prism after turning it off.", visible: always,
            control: Switch(|c| c.keyring_prompter_enabled, |c, v| c.keyring_prompter_enabled = v) },
        heading(18, "Updates"),
        Row { tab: 18, title: "New Prism Releases", subtitle: "Asks GitHub every 6 hours for Prism's latest release and notifies you once about each newer one. Clicking the notification opens the release page; updating is up to you.", visible: always,
            control: Switch(|c| c.release_notifications, |c, v| c.release_notifications = v) },
        Row { tab: 18, title: "Update Notifications", subtitle: "Checks for package updates when Prism starts (checkupdates, and yay or paru for the AUR). Without updates it keeps checking now and then; once it has told you, it waits until the updates are installed or Prism restarts. The bar's Updates module shows the count.", visible: always,
            control: Switch(|c| c.update_notifications, |c, v| c.update_notifications = v) },
        Row { tab: 18, title: "Updates Tray Icon", subtitle: "A tray icon while updates are available: Update Now and Check Again.", visible: always,
            control: Switch(|c| c.updates_tray, |c, v| c.updates_tray = v) },
        Row { tab: 18, title: "Check Every", subtitle: "Hours between checks while no updates are waiting.", visible: always,
            control: Combo { options: |_| opts(&[("Hour", "1"), ("3 hours", "3"), ("6 hours", "6"), ("12 hours", "12"), ("Day", "24")]), get: |c| c.bar.updates_interval_hours.to_string(), set: |c, v| c.bar.updates_interval_hours = v.parse().unwrap_or(3), fonts: false } },
        Row { tab: 18, title: "Update Command", subtitle: "Run in a terminal by Update (empty: yay, paru or sudo pacman -Syu).", visible: always,
            control: Text { get: |c| c.bar.updates_command.clone(), set: |c, v| { c.bar.updates_command = v.trim().to_string(); true }, placeholder: "yay", browse: false } },
        heading(18, "Window Switcher"),
        Row { tab: 18, title: "Window Switcher", subtitle: "Alt+Tab shows your windows with previews, most recent first; let go of Alt to switch. Turning it on checks whether your compositor already uses Alt+Tab.", visible: always,
            control: Switch(|c| c.window_switcher, |c, v| { c.window_switcher = v; switcher_check(v); }) },
        Row { tab: 18, title: SWITCHER_ROW, subtitle: "", visible: |c| c.window_switcher && !SWITCHER_STATUS.lock().unwrap().is_empty(),
            control: Note },
        heading(18, "Battery"),
        Row { tab: 18, title: "Low Battery Warnings", subtitle: "On a laptop: a notification at 20 %, 10 % and 5 % while running on battery.", visible: always,
            control: Switch(|c| c.battery_warnings, |c, v| c.battery_warnings = v) },
        Row { tab: 18, title: "Power Saver When Low", subtitle: "Switch to the power-saver profile at the first warning; the previous profile comes back when you plug in.", visible: |c| c.battery_warnings,
            control: Switch(|c| c.battery_auto_saver, |c, v| c.battery_auto_saver = v) },
        Row { tab: 18, title: "Charge Limit", subtitle: "Stop charging before the battery is full, so it wears out more slowly when the laptop stays plugged in. Changing it may ask for your password.", visible: |_| *CHARGE_LIMIT,
            control: Combo { options: |_| opts(&[("Off", "0"), ("60 %", "60"), ("70 %", "70"), ("80 %", "80"), ("90 %", "90")]), get: |c| c.battery_charge_limit.to_string(), set: |c, v| c.battery_charge_limit = v.parse().unwrap_or(0), fonts: false } },
        heading(18, "Setup Guide"),
        Row { tab: 18, title: "Setup Guide", subtitle: "The tour shown after installing: the main features with an option to turn each on.", visible: always,
            control: Buttons(&[("Open Setup Guide", Action::RunGuide, ButtonKind::Outline)]) },
        heading(18, "Compositor"),
        Row { tab: 18, title: "Shortcuts and Window Rules", subtitle: "Change your compositor's key bindings and window rules (MangoWM, niri or Hyprland). Prism edits the config files in place and keeps a .prism-bak copy of each.", visible: always,
            control: Buttons(&[("Shortcuts\u{2026}", Action::EditShortcuts, ButtonKind::Outline), ("Window Rules\u{2026}", Action::EditRules, ButtonKind::Outline)]) },
        heading(18, "Backup"),
        Row { tab: 18, title: "Earlier Settings", subtitle: "Before the first change each time Settings is used, Prism keeps a copy of your settings (the last 20). Pick one to go back to it; Undo brings the present ones back.", visible: always,
            control: Combo { options: |_| history_options(), get: |_| String::new(), set: |c, v| {
                if let Some(old) = (!v.is_empty()).then(|| prism_common::config_history::load(std::path::Path::new(v))).flatten() {
                    *c = old;
                }
            }, fonts: false } },
        Row { tab: 18, title: "Backup File", subtitle: "Export saves all of ~/.config/prism (settings, dock, notes, colours) as one file; Import puts such a file back.", visible: always,
            control: Buttons(&[("Export\u{2026}", Action::ExportConfig, ButtonKind::Outline), ("Import\u{2026}", Action::ImportConfig, ButtonKind::Outline)]) },
        heading(18, "Removable Drives"),
        Row { tab: 18, title: "Drive Notifications", subtitle: "Announce USB drives and SD cards as they are plugged in, with Open and Eject. Replaces udiskie.", visible: always,
            control: Switch(|c| c.drives_enabled, |c, v| c.drives_enabled = v) },
        Row { tab: 18, title: "Drives Tray Icon", subtitle: "A tray icon while a removable drive is plugged in: open or eject each one.", visible: always,
            control: Switch(|c| c.drives_tray, |c, v| c.drives_tray = v) },
        Row { tab: 18, title: "Mount Automatically", subtitle: "Mount a plugged-in drive right away (under /run/media).", visible: |c| c.drives_enabled,
            control: Switch(|c| c.drives_automount, |c, v| c.drives_automount = v) },
        heading(18, "Privacy"),
        Row { tab: 18, title: "Privacy Indicator", subtitle: "A pill in the top-right corner while an app uses the microphone or camera, or your screen is shared. Hover to see which apps; Stop ends screen sharing.", visible: always,
            control: Switch(|c| c.privacy_indicator, |c, v| c.privacy_indicator = v) },
        heading(18, "Desktop Portal"),
        Row { tab: 18, title: "Screenshots and Screen Sharing", subtitle: "Apps take screenshots, pick colours and share your screen through Prism (xdg-desktop-portal). Replaces xdg-desktop-portal-wlr; restart Prism after turning it off.", visible: always,
            control: Switch(|c| c.portal_enabled, |c, v| c.portal_enabled = v) },
        heading(18, "mpv"),
        Row { tab: 18, title: "mpv Media Controls", subtitle: "Show every mpv as a media player (MPRIS) for media keys, the media widget and the phone, through a small script Prism puts in mpv's scripts folder (~/.config/mpv/scripts/prism-mpris.lua). Replaces mpv-mpris; when mpv-mpris is installed, Prism leaves mpv to it. Restart mpv after turning it on.", visible: always,
            control: Switch(|c| c.mpv_mpris_enabled, |c, v| c.mpv_mpris_enabled = v) },
        heading(18, "Music Player Daemon"),
        Row { tab: 18, title: "MPD Media Controls", subtitle: "Show MPD as a media player (MPRIS) for media keys, the media widget and the phone. Replaces mpd-mpris.", visible: always,
            control: Switch(|c| c.mpd_mpris_enabled, |c, v| c.mpd_mpris_enabled = v) },
        Row { tab: 18, title: "MPD Host", subtitle: "Host name, or the path of MPD's socket.", visible: |c| c.mpd_mpris_enabled,
            control: Text { get: |c| c.mpd_host.clone(), set: |c, v| { let v = v.trim(); if v.is_empty() { return false; } c.mpd_host = v.to_string(); true }, placeholder: "127.0.0.1", browse: false } },
        Row { tab: 18, title: "MPD Port", subtitle: "TCP port (not used with a socket path).", visible: |c| c.mpd_mpris_enabled && !c.mpd_host.starts_with('/'),
            control: Text { get: |c| c.mpd_port.to_string(), set: |c, v| match v.trim().parse::<u16>() { Ok(n) if n > 0 => { c.mpd_port = n; true } _ => false }, placeholder: "6600", browse: false } },
    ]
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Hit {
    Search,
    Tab(usize),
    Close,
    Undo,
    Redo,
    Control(usize),
    Button(usize, usize),
    Reset(usize),
    Browse(usize),
    /// The (i) after a row's title: its description in a popover.
    Info(usize),
    /// An option of a short list, shown as a segmented control.
    Segment(usize, usize),
}

pub enum Effect {
    None,
    Redraw,
    Close,
}

// ── Bar module board ──────────────────────────────────────────────────────

const BOARD_CHIP_H: f64 = 32.0;
const BOARD_CHIP_GAP: f64 = 6.0;
const BOARD_HEADER_H: f64 = 28.0;
const BOARD_GAP: f64 = 10.0;
/// Chips per line in the tray of modules that are off.
const BOARD_OFF_COLUMNS: usize = 3;
const BOARD_SECTIONS: [&str; 3] = ["Left", "Center", "Right"];

fn module_name(id: &str) -> &str {
    prism_common::config::BAR_MODULES.iter().find(|(m, _)| *m == id).map_or(id, |(_, name)| name)
}

fn modules_off(bar: &prism_common::config::BarConfig) -> Vec<&'static str> {
    prism_common::config::BAR_MODULES.iter().map(|(id, _)| *id).filter(|id| bar.section_of(id).is_none()).collect()
}

fn stack_height(chips: usize) -> f64 {
    chips as f64 * (BOARD_CHIP_H + BOARD_CHIP_GAP)
}

/// Height of the section columns: room for the fullest one, and a little to drop into.
fn board_columns_height(bar: &prism_common::config::BarConfig) -> f64 {
    let most = (0..3).map(|s| bar.section(s).len()).max().unwrap_or(0).max(2) + 1;
    BOARD_HEADER_H + stack_height(most) + BOARD_GAP
}

fn board_off_height(bar: &prism_common::config::BarConfig) -> f64 {
    BOARD_HEADER_H + stack_height(modules_off(bar).len().div_ceil(BOARD_OFF_COLUMNS).max(1)) + BOARD_GAP
}

fn board_height(bar: &prism_common::config::BarConfig) -> f64 {
    board_columns_height(bar) + BOARD_GAP + board_off_height(bar)
}

#[derive(Clone)]
struct Chip {
    id: String,
    section: Option<usize>,
    rect: Rect,
}

struct ChipDrag {
    id: String,
    start: (f64, f64),
    pos: (f64, f64),
    /// Where the chip was grabbed, and its size.
    offset: (f64, f64),
    size: (f64, f64),
    moved: bool,
}

#[derive(Default)]
struct Board {
    chips: Vec<Chip>,
    /// Drop areas: a section, or None for the tray of modules that are off.
    zones: Vec<(Option<usize>, Rect)>,
    drag: Option<ChipDrag>,
}

impl Board {
    /// Where dropping `id` at `pos` puts it: a section and place, or None for off. The outer
    /// None means the pointer is not over the board.
    fn target(&self, pos: (f64, f64), id: &str) -> Option<Option<(usize, usize)>> {
        let (zone, _) = self.zones.iter().find(|(_, r)| r.contains(pos.0, pos.1))?;
        Some(zone.map(|section| {
            let above = self.chips.iter().filter(|c| c.section == Some(section) && c.id != id && c.rect.y + c.rect.h / 2.0 < pos.1).count();
            (section, above)
        }))
    }
}

fn draw_chip(cr: *mut Cairo, r: Rect, id: &str, alpha: f64, p: &Palette) {
    fill_rounded_rect(cr, r.x, r.y, r.w, r.h, 8.0, (p.fg.0, p.fg.1, p.fg.2, 0.12 * alpha));
    stroke_rounded_rect(cr, r.x + 0.5, r.y + 0.5, r.w - 1.0, r.h - 1.0, 8.0, (p.fg.0, p.fg.1, p.fg.2, 0.2 * alpha), 1.0);
    let st = TextStyle { family: &p.family, px: 13.0, bold: false, color: (p.fg.0, p.fg.1, p.fg.2, alpha) };
    draw_in_box(cr, module_name(id), &st, r.x + 12.0, r.y, r.w - 20.0, r.h, Align::Start);
}

fn draw_zone(cr: *mut Cairo, r: Rect, title: &str, over: bool, p: &Palette) {
    let tint = if over { 0.14 } else { 0.05 };
    let accent = if over { p.accent } else { p.fg };
    fill_rounded_rect(cr, r.x, r.y, r.w, r.h, 10.0, (accent.0, accent.1, accent.2, tint));
    let st = TextStyle { family: &p.family, px: 11.0, bold: true, color: (p.fg.0, p.fg.1, p.fg.2, 0.6) };
    draw_in_box(cr, title, &st, r.x + 10.0, r.y + 4.0, r.w - 20.0, BOARD_HEADER_H - 6.0, Align::Start);
}

fn draw_board(cr: *mut Cairo, area: Rect, bar: &prism_common::config::BarConfig, board: &mut Board, p: &Palette) {
    let dragged = board.drag.as_ref().filter(|d| d.moved).map(|d| (d.id.clone(), d.pos));
    let over = |r: &Rect| dragged.as_ref().is_some_and(|(_, pos)| r.contains(pos.0, pos.1));
    let alpha = |id: &str| if dragged.as_ref().is_some_and(|(d, _)| d == id) { 0.3 } else { 1.0 };
    let col_h = board_columns_height(bar);
    let col_w = (area.w - 2.0 * BOARD_GAP) / 3.0;
    for (s, title) in BOARD_SECTIONS.iter().enumerate() {
        let zone = Rect { x: area.x + s as f64 * (col_w + BOARD_GAP), y: area.y, w: col_w, h: col_h };
        draw_zone(cr, zone, title, over(&zone), p);
        board.zones.push((Some(s), zone));
        for (k, id) in bar.section(s).iter().enumerate() {
            let rect = Rect { x: zone.x + 8.0, y: zone.y + BOARD_HEADER_H + k as f64 * (BOARD_CHIP_H + BOARD_CHIP_GAP), w: zone.w - 16.0, h: BOARD_CHIP_H };
            draw_chip(cr, rect, id, alpha(id), p);
            board.chips.push(Chip { id: id.clone(), section: Some(s), rect });
        }
    }
    let tray = Rect { x: area.x, y: area.y + col_h + BOARD_GAP, w: area.w, h: board_off_height(bar) };
    draw_zone(cr, tray, "Off", over(&tray), p);
    board.zones.push((None, tray));
    let chip_w = (tray.w - 16.0 - (BOARD_OFF_COLUMNS - 1) as f64 * BOARD_CHIP_GAP) / BOARD_OFF_COLUMNS as f64;
    for (k, id) in modules_off(bar).into_iter().enumerate() {
        let (col, line) = (k % BOARD_OFF_COLUMNS, k / BOARD_OFF_COLUMNS);
        let rect = Rect { x: tray.x + 8.0 + col as f64 * (chip_w + BOARD_CHIP_GAP), y: tray.y + BOARD_HEADER_H + line as f64 * (BOARD_CHIP_H + BOARD_CHIP_GAP), w: chip_w, h: BOARD_CHIP_H };
        draw_chip(cr, rect, id, alpha(id), p);
        board.chips.push(Chip { id: id.to_string(), section: None, rect });
    }
    // Where the dragged module would land.
    if let Some((id, pos)) = &dragged {
        if let Some(Some((section, place))) = board.target(*pos, id) {
            let others: Vec<&Chip> = board.chips.iter().filter(|c| c.section == Some(section) && c.id != *id).collect();
            let zone = board.zones[section].1;
            let y = match others.get(place) {
                Some(c) => c.rect.y - BOARD_CHIP_GAP / 2.0,
                None => others.last().map_or(zone.y + BOARD_HEADER_H, |c| c.rect.y + c.rect.h + BOARD_CHIP_GAP / 2.0),
            };
            fill_rounded_rect(cr, zone.x + 8.0, y - 1.0, zone.w - 16.0, 2.0, 1.0, p.accent);
        }
    }
}

/// The module being dragged, above everything in the list.
fn draw_dragged_chip(cr: *mut Cairo, board: &Board, p: &Palette) {
    let Some(d) = board.drag.as_ref().filter(|d| d.moved) else { return };
    let r = Rect { x: d.pos.0 - d.offset.0, y: d.pos.1 - d.offset.1, w: d.size.0, h: d.size.1 };
    fill_rounded_rect(cr, r.x, r.y, r.w, r.h, 8.0, (p.accent.0, p.accent.1, p.accent.2, 0.9));
    let st = TextStyle { family: &p.family, px: 13.0, bold: true, color: (0.0, 0.0, 0.0, 0.85) };
    draw_in_box(cr, module_name(&d.id), &st, r.x + 12.0, r.y, r.w - 20.0, r.h, Align::Start);
}

/// Paint a row's picture: `shown` of its height, moved by `dy`, faded to `alpha`.
fn paint_row(cr: *mut Cairo, layer: &Layer, r: Rect, dy: f64, shown: f64, alpha: f64) {
    if shown >= r.h - 0.01 {
        layer.paint(cr, r.x, r.y + dy, alpha);
        return;
    }
    unsafe {
        cairo_save(cr);
        cairo_rectangle(cr, r.x, r.y, r.w, shown.max(0.0));
        cairo_clip(cr);
    }
    layer.paint(cr, r.x, r.y + dy, alpha);
    unsafe { cairo_restore(cr) };
}

/// A button held down shrinks a little.
fn squash(r: Rect, held: f64) -> Rect {
    let (dx, dy) = ((r.w * 0.03).min(4.0) * held, 1.5 * held);
    Rect { x: r.x + dx, y: r.y + dy, w: r.w - 2.0 * dx, h: r.h - 2.0 * dy }
}

/// A section's panel: a faint tint, lit from above.
fn draw_panel(cr: *mut Cairo, r: Rect, style: &Style, p: &Palette) {
    let rad = (style.radius * 0.8).clamp(8.0, 20.0);
    fill_rounded_rect(cr, r.x, r.y, r.w, r.h, rad, (p.fg.0, p.fg.1, p.fg.2, 0.045));
    fill_rounded_rect_gradient(cr, r.x, r.y, r.w, r.h, rad, (1.0, 1.0, 1.0, 0.04), (1.0, 1.0, 1.0, 0.0), 0.0, (120.0 / r.h.max(1.0)).min(0.6));
    stroke_rounded_rect_gradient(cr, r.x + 0.5, r.y + 0.5, r.w - 1.0, r.h - 1.0, rad, (1.0, 1.0, 1.0, 0.13), (1.0, 1.0, 1.0, 0.03), 1.0);
}

/// A section's title: a short accent bar and its name.
fn section_title(cr: *mut Cairo, title: &str, x: f64, y: f64, w: f64, p: &Palette) {
    fill_rounded_rect(cr, x, y + 13.0, 4.0, 16.0, 2.0, p.accent);
    draw_in_box(cr, title, &TextStyle { family: &format!("{} Semi-Bold", p.family), px: 14.0, bold: false, color: p.accent }, x + 14.0, y + 10.0, w - 14.0, 22.0, Align::Start);
}

/// Load the fonts Settings draws with, so that opening it does not wait for them: the weights
/// it uses, the symbols that come from other fonts and the list of fonts. Runs once, when the
/// daemon has started.
pub fn warm_fonts(family: &str) {
    uikit::font_families();
    const TEXT: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZ abcdefghijklmnopqrstuvwxyz 0123456789 &'(),-.:;% \u{2315}\u{2715}\u{25BE}\u{2026}\u{201C}\u{201D}\u{00B7}";
    unsafe {
        let surf = cairo_image_surface_create(CAIRO_FORMAT_ARGB32, 1600, 40);
        let cr = cairo_create(surf);
        let semi = format!("{family} Semi-Bold");
        let medium = format!("{family} Medium");
        let text = |family: &str, px: f64, bold: bool| {
            draw_in_box(cr, TEXT, &TextStyle { family, px, bold, color: (1.0, 1.0, 1.0, 1.0) }, 0.0, 0.0, 1600.0, 40.0, Align::Start);
        };
        for px in [11.0, 12.0, 13.0, 14.0, 15.0] {
            text(family, px, false);
            text(family, px, true);
            text(&semi, px, false);
            text(&medium, px, false);
        }
        text(&semi, 24.0, false);
        for tab in 0..TABS.len() {
            sl::icon(cr, tab, 0.0, 0.0, 18.0, (1.0, 1.0, 1.0, 1.0));
        }
        cairo_destroy(cr);
        cairo_surface_destroy(surf);
    }
}

/// A row's picture and the targets in it, where they were when it was drawn at `y`.
struct RowLayer {
    layer: Layer,
    y: f64,
    hits: Vec<(Hit, Rect)>,
    control_rects: Vec<(usize, Rect)>,
    pills: Vec<(usize, usize, Rect)>,
    chips: Vec<Chip>,
    zones: Vec<(Option<usize>, Rect)>,
    segments: Option<usize>,
    preview_drawn: Option<u64>,
}

/// A row's picture is drawn again after this long, for what changes without telling.
const ROW_LAYER_AGE: f64 = 3.0;
/// Pictures of rows kept in all (other tabs').
const ROW_LAYERS: usize = 120;

pub struct SettingsView {
    rows: Vec<Row>,
    /// The time the style previews were drawn for (see `preview_clock`); None when no preview
    /// that shows the time is on screen.
    preview_drawn: Option<u64>,
    /// Settings > Bar's previews, one per style (their caches and markers).
    bar_previews: Vec<bar::BarState>,
    /// The bar's module arrangement, as last drawn.
    board: Board,
    /// Pills as drawn (row, option, rect) and the one being dragged.
    pills: Vec<(usize, usize, Rect)>,
    pill_drag: Option<PillDrag>,
    /// The config as it was when the window opened: rows that differ from it are marked
    /// as changed and can be reverted to it.
    baseline: Config,
    /// The live config, as last written (or being dragged/edited).
    pub config: Config,
    undo: Vec<Config>,
    redo: Vec<Config>,
    /// Config before the slider drag in progress.
    drag_start: Option<Config>,
    tab: usize,
    scroll: crate::ui::Scroller,
    /// Hover fades of every hit target, switch knob positions (per row), the gliding tab pill,
    /// and the gliding keyboard focus ring (x/w and content y/h).
    hover_fade: crate::ui::Fades<Hit>,
    knobs: crate::ui::Fades<usize>,
    tab_y: Option<crate::ui::SpringValue>,
    /// The tab list scrolls when the tabs do not fit; the area it has, and the tab it last
    /// scrolled into view.
    tab_scroll: crate::ui::Scroller,
    tab_area: Rect,
    tab_shown: usize,
    focus_glide: (crate::ui::Glide, crate::ui::Glide),
    /// The header's and each section's entrance after a tab change: when it began, the
    /// direction it comes from (1: below) and one spring per section, started in turn.
    head_in: crate::ui::SpringValue,
    entered: std::time::Instant,
    enter_from: f64,
    section_in: Vec<crate::ui::SpringValue>,
    /// Pointer position, the row under it, and the highlight gliding there (x, content y, w, h).
    pointer: (f64, f64),
    row_hover: Option<usize>,
    row_area: Rect,
    row_rects: Vec<(usize, Rect)>,
    row_glow: Option<[crate::ui::SpringValue; 4]>,
    row_fade: crate::ui::Fades<usize>,
    glow_fade: crate::ui::Fades<()>,
    time_scale: Option<f64>,
    /// Rows opening and closing as other settings show and hide them (1: open), and the tab
    /// they belong to (None while searching).
    row_open: HashMap<usize, SpringValue>,
    row_open_tab: Option<usize>,
    /// Search results on their way to their place (content y) and fading in, and the panels
    /// (y, h) of the tabs they are from.
    found: HashMap<usize, (SpringValue, SpringValue)>,
    found_panels: HashMap<usize, [SpringValue; 2]>,
    /// Rows changed just now light up (fading to 0).
    pulses: HashMap<usize, SpringValue>,
    /// What slider rows show (they ease to a new value) and dropdown labels rolling over
    /// (the label before, the label now, progress).
    slid: HashMap<usize, SpringValue>,
    rolls: HashMap<usize, (String, String, SpringValue)>,
    /// Rows drawn as segments, their number of options, and the pill (x from the left, width).
    segments: HashMap<usize, usize>,
    segment_pills: HashMap<usize, [SpringValue; 2]>,
    /// The control held down, and how far each is pressed in.
    pressed: Option<Hit>,
    press_fade: crate::ui::Fades<Hit>,
    /// The open dropdown's entrance and its row.
    combo_in: SpringValue,
    combo_drawn: Option<usize>,
    previews: previews::Previews,
    /// Pictures of the card's background, the sidebar, the section panels (by size) and the
    /// rows, each with the targets drawn in it.
    base_layer: Option<Layer>,
    sidebar_layer: Option<(Layer, Vec<(Hit, Rect)>)>,
    panel_layers: HashMap<(u64, u64), Layer>,
    row_layers: HashMap<usize, RowLayer>,
    /// Counts what can change any row (clicks, keys, results of workers), and slider drags,
    /// which change the previews.
    epoch: u64,
    drag_epoch: u64,
    /// Style tiles drawn so far, by the widget or bar they are of: one more each frame, as
    /// their first drawing loads fonts.
    tiles_shown: HashMap<String, usize>,
    /// When the shown tab was first drawn.
    tab_since: std::time::Instant,
    tab_seen: usize,
    content_h: f64,
    search: crate::launcher::Query,
    search_focus: bool,
    /// Where the search field was drawn (clicks place its caret).
    search_rect: Rect,
    /// Palette of the last draw (text measuring for clicks in fields).
    last_palette: Option<Palette>,
    editing: Option<(usize, crate::launcher::Query)>,
    invalid: Option<usize>,
    combo: Option<(usize, Dropdown)>,
    /// The row whose description popover is open, and where the popover was drawn.
    info: Option<usize>,
    info_rect: Option<Rect>,
    drag: Option<usize>,
    hover: Option<Hit>,
    /// Keyboard focus: a Control or Button hit. Drawn only after keyboard navigation.
    focus: Option<Hit>,
    focus_visible: bool,
    /// Scroll the focused row into view on the next draw.
    scroll_to_focus: bool,
    /// Focusable controls in visual order, from the last draw.
    focus_order: Vec<Hit>,
    hits: Vec<(Hit, Rect)>,
    control_rects: Vec<(usize, Rect)>,
    pane: Rect,
    card: Rect,
    message: Option<(String, bool)>,
    bg_tx: Sender<(String, bool)>,
    bg_rx: Receiver<(String, bool)>,
    waker: Waker,
    /// `wallpaper-depth.py status` asked this time (it starts Python and nvidia-smi: only
    /// when the row can be seen).
    depth_asked: bool,
    /// The Calendars row's state.
    cals: crate::settings_calendars::Calendars,
    pending_edit_mode: bool,
    /// Row whose folder picker is open, and where its answer arrives.
    picking: Option<usize>,
    pick_tx: Sender<Result<Option<std::path::PathBuf>, String>>,
    pick_rx: Receiver<Result<Option<std::path::PathBuf>, String>>,
    /// Pending request to lower (true) or restore (false) the window around the dialog.
    layer_request: Option<bool>,
    /// True while a polkit dialog is up: the window is lowered and drawn empty so the dialog
    /// is reachable (it comes back when the dialog closes).
    hidden: bool,
    hide_rx: Receiver<bool>,
    hide_tx: std::sync::mpsc::Sender<bool>,
    /// The settings as they were before this session's first change are in the history.
    snapshotted: bool,
}

impl SettingsView {
    pub fn new(config: &Config, waker: Waker) -> Self {
        // Unlock Keyring at Login shows what greetd's PAM service does (changed outside Prism too).
        let mut synced = config.clone();
        let pam = prism_common::keyring::greeter_unlocks();
        let own = prism_secret::setup::is_on();
        if synced.keyring_unlock_at_login != pam || synced.prism_keyring != own {
            synced.keyring_unlock_at_login = pam;
            synced.prism_keyring = own;
            // Tests build views from made-up settings: never write those over the user's.
            if !cfg!(test) {
                let _ = synced.save();
            }
        }
        let config = &synced;
        let (bg_tx, bg_rx) = std::sync::mpsc::channel();
        let (pick_tx, pick_rx) = std::sync::mpsc::channel();
        let (hide_tx, hide_rx) = std::sync::mpsc::channel();
        refresh_index_time(waker.clone());
        SettingsView {
            rows: rows(),
            baseline: config.clone(),
            config: config.clone(),
            undo: Vec::new(),
            redo: Vec::new(),
            drag_start: None,
            tab: 0,
            preview_drawn: None,
            bar_previews: Vec::new(),
            scroll: crate::ui::Scroller::default(),
            hover_fade: crate::ui::Fades::default(),
            knobs: crate::ui::Fades::default(),
            tab_y: None,
            tab_scroll: crate::ui::Scroller::default(),
            tab_area: Rect::default(),
            tab_shown: usize::MAX,
            focus_glide: Default::default(),
            head_in: crate::ui::SpringValue::new(1.0),
            entered: std::time::Instant::now(),
            enter_from: 1.0,
            section_in: Vec::new(),
            pointer: (-1.0, -1.0),
            row_hover: None,
            row_area: Rect::default(),
            row_rects: Vec::new(),
            row_glow: None,
            row_fade: Default::default(),
            glow_fade: Default::default(),
            time_scale: Some(1.0),
            row_open: HashMap::new(),
            row_open_tab: None,
            found: HashMap::new(),
            found_panels: HashMap::new(),
            pulses: HashMap::new(),
            slid: HashMap::new(),
            rolls: HashMap::new(),
            segments: HashMap::new(),
            segment_pills: HashMap::new(),
            pressed: None,
            press_fade: Default::default(),
            combo_in: SpringValue::new(1.0),
            combo_drawn: None,
            previews: previews::Previews::new(waker.clone()),
            base_layer: None,
            sidebar_layer: None,
            panel_layers: HashMap::new(),
            row_layers: HashMap::new(),
            epoch: 0,
            drag_epoch: 0,
            tiles_shown: HashMap::new(),
            tab_since: std::time::Instant::now(),
            tab_seen: usize::MAX,
            board: Board::default(),
            pills: Vec::new(),
            pill_drag: None,
            content_h: 0.0,
            search: Default::default(),
            depth_asked: false,
            search_focus: false,
            search_rect: Rect::default(),
            last_palette: None,
            editing: None,
            invalid: None,
            combo: None,
            info: None,
            info_rect: None,
            drag: None,
            hover: None,
            focus: None,
            focus_visible: false,
            scroll_to_focus: false,
            focus_order: Vec::new(),
            hits: Vec::new(),
            control_rects: Vec::new(),
            pane: Rect::default(),
            card: Rect::default(),
            message: None,
            bg_tx,
            bg_rx,
            cals: crate::settings_calendars::Calendars::new(waker.clone()),
            waker,
            pending_edit_mode: false,
            picking: None,
            pick_tx,
            pick_rx,
            layer_request: None,
            hidden: false,
            hide_rx,
            hide_tx,
            snapshotted: false,
        }
    }

    /// Results of background jobs; true if a redraw is needed.
    /// When the shown style previews need redrawing because time moved on.
    pub fn wake_in(&self) -> Option<std::time::Duration> {
        self.preview_drawn?;
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?;
        let period = if selected_widget() == WidgetId::Clock { 60_000 } else { 1_000 };
        let ms = period - (now.as_millis() as u64 % period) + 5;
        Some(std::time::Duration::from_millis(ms))
    }

    pub fn poll(&mut self) -> bool {
        let changed = self.poll_workers();
        if changed {
            self.epoch += 1;
        }
        changed || self.preview_drawn.is_some_and(|t| Some(t) != preview_clock(selected_widget()))
    }

    fn poll_workers(&mut self) -> bool {
        // The depth status row lives on the Wallpaper tab (and shows in searches).
        if !self.depth_asked && self.config.depth_enabled && (self.tab == 1 || !self.search.text.is_empty()) {
            self.depth_asked = true;
            refresh_depth_status(self.waker.clone());
        }
        let mut changed = DEPTH_STATUS_NEW.swap(false, std::sync::atomic::Ordering::SeqCst);
        let tab = PENDING_TAB.swap(usize::MAX, std::sync::atomic::Ordering::SeqCst);
        if tab < TABS.len() {
            self.commit_edit();
            self.combo = None;
            self.search.clear();
            self.tab = tab;
            self.scroll.reset(0.0);
            self.focus = None;
            changed = true;
        }
        for hide in self.hide_rx.try_iter() {
            if hide != self.hidden {
                self.hidden = hide;
                self.layer_request = Some(hide);
                changed = true;
            }
        }
        changed |= self.previews.poll();
        let (cal_redraw, cal_message) = self.cals.poll();
        if cal_redraw {
            changed = true;
        }
        if let Some(m) = cal_message {
            self.message = Some(m);
        }
        for m in self.bg_rx.try_iter() {
            self.message = Some(m);
            changed = true;
        }
        if RELOAD_CONFIG.swap(false, std::sync::atomic::Ordering::SeqCst) {
            self.config = Config::load();
            self.undo.clear();
            self.redo.clear();
            changed = true;
        }
        if let Ok(result) = self.pick_rx.try_recv() {
            let row = self.picking.take();
            self.layer_request = Some(false);
            changed = true;
            match (result, row) {
                (Ok(Some(path)), Some(i)) => {
                    let home = std::env::var("HOME").unwrap_or_default();
                    let text = path.to_string_lossy().to_string();
                    // Keep paths under $HOME portable, as "~/…".
                    let text = match text.strip_prefix(&format!("{home}/")) {
                        Some(rest) if !home.is_empty() => format!("~/{rest}"),
                        _ => text,
                    };
                    if matches!(self.rows[i].title, WALLPAPER_DAEMON_ROW | VIDEO_WALLPAPER_ROW) {
                        let before = self.config.clone();
                        let mut after = before.clone();
                        if before.wallpaper_daemon != "prism-video" {
                            after.wallpaper_still_daemon = before.wallpaper_daemon.clone();
                        }
                        after.wallpaper_daemon = "prism-video".to_string();
                        after.wallpaper_video = text;
                        self.change(before, after);
                    } else if self.rows[i].title == NOTIFICATION_SOUND_ROW {
                        let before = self.config.clone();
                        let mut after = before.clone();
                        if !after.notification_sounds.contains(&text) {
                            after.notification_sounds.push(text.clone());
                        }
                        after.notification_sound_file = text;
                        self.change(before, after);
                    } else if let Control::Text { set, .. } = &self.rows[i].control {
                        let mut after = self.config.clone();
                        if set(&mut after, &text) {
                            self.editing = None;
                            self.invalid = None;
                            let before = self.config.clone();
                            self.change(before, after);
                        }
                    }
                }
                (Ok(_), _) => {}
                (Err(e), _) => {
                    eprintln!("[prism-ui/settings] file dialog failed: {e}");
                    self.message = Some((format!("File dialog unavailable: {e}"), false));
                }
            }
        }
        changed
    }

    fn palette(style: &Style, theme: &Theme) -> Palette {
        Palette {
            fg: style.fg,
            accent: style.accent,
            card: style.card_bg,
            on_accent: hex_to_rgba(&theme.on_primary, 1.0),
            outline: hex_to_rgba(&theme.outline_variant, 1.0),
            error: hex_to_rgba(&theme.error, 1.0),
            family: style.font_family.clone(),
        }
    }

    fn query(&self) -> String {
        self.search.text.trim().to_lowercase()
    }

    fn row_matches(&self, i: usize, q: &str) -> bool {
        let r = &self.rows[i];
        r.title.to_lowercase().contains(q) || r.subtitle.to_lowercase().contains(q) || TABS[r.tab].to_lowercase().contains(q)
    }

    /// Rows shown in the pane: the current tab, or every match across tabs while searching.
    fn shown_rows(&self) -> Vec<usize> {
        let q = self.query();
        WIDGET_SEARCH.store(!q.is_empty(), Relaxed);
        let mut v: Vec<usize> = (0..self.rows.len())
            .filter(|&i| (self.rows[i].visible)(&self.config))
            .filter(|&i| if q.is_empty() { self.rows[i].tab == self.tab } else { self.row_matches(i, &q) })
            .collect();
        v.sort_by_key(|&i| (self.rows[i].tab, i));
        // Headings: not in search results, and only with at least one row of their section.
        let heading = |i: usize| matches!(self.rows[i].control, Control::Heading);
        let small_print = |i: usize| matches!(self.rows[i].control, Control::Note | Control::Preview(_));
        let v: Vec<usize> = v.into_iter().filter(|&i| q.is_empty() || !(heading(i) || small_print(i))).collect();
        (0..v.len()).filter(|&k| !heading(v[k]) || v.get(k + 1).is_some_and(|&n| !heading(n))).map(|k| v[k]).collect()
    }

    fn tab_matches(&self, tab: usize) -> bool {
        let q = self.search.text.trim().to_lowercase();
        q.is_empty()
            || TABS[tab].to_lowercase().contains(&q)
            || self.rows.iter().any(|r| r.tab == tab && (r.title.to_lowercase().contains(&q) || r.subtitle.to_lowercase().contains(&q)))
    }

    // ── Drawing ───────────────────────────────────────────────────────

    pub fn draw(&mut self, cr: *mut Cairo, card: Rect, style: &Style, theme: &Theme) {
        self.preview_drawn = None;
        if let Ok(mut name) = VIDEO_NAME.lock() {
            let now = std::path::Path::new(&self.config.wallpaper_video).file_name().map_or_else(String::new, |n| format!("{}.", n.to_string_lossy()));
            if *name != now {
                *name = now;
            }
        }
        if let Ok(mut added) = ADDED_SOUNDS.lock() {
            let now = added_sounds(&self.config);
            if *added != now {
                *added = now;
            }
        }
        let p = Self::palette(style, theme);
        self.last_palette = Some(p.clone());
        self.card = card;
        self.hits.clear();
        self.control_rects.clear();
        self.time_scale = style.time_scale();

        if std::mem::replace(&mut self.tab_seen, self.tab) != self.tab {
            self.tab_since = std::time::Instant::now();
        }
        let look = layers::style_key(style, theme);
        // The card, and the content pane's background.
        let pane = Rect { x: card.x + 2.0 * MARGIN + SIDEBAR_W, y: card.y + MARGIN, w: card.w - 3.0 * MARGIN - SIDEBAR_W, h: card.h - 2.0 * MARGIN };
        self.pane = pane;
        let base_key = layers::key((look, [card.w, card.h, style.card_bg.0, style.card_bg.1, style.card_bg.2, style.card_bg.3, style.card_border.0, style.card_border.1, style.card_border.2].map(f64::to_bits)));
        if !self.base_layer.as_ref().is_some_and(|l| l.fresh(base_key)) {
            let ov = hex_to_rgba(&theme.outline_variant, 0.45);
            self.base_layer = Some(Layer::render(self.base_layer.take(), cr, card, style.scale, base_key, |cr| {
                crate::ui::card_surface(cr, card.x, card.y, card.w, card.h, style);
                fill_rounded_rect(cr, pane.x, pane.y, pane.w, pane.h, style.radius, (0.0, 0.0, 0.0, 0.25));
                stroke_rounded_rect(cr, pane.x + 0.5, pane.y + 0.5, pane.w - 1.0, pane.h - 1.0, style.radius, ov, 1.0);
            }));
        }
        if let Some(l) = &self.base_layer {
            l.paint(cr, card.x, card.y, 1.0);
        }

        // The sidebar.
        let side = Rect { x: card.x, y: card.y, w: SIDEBAR_W + MARGIN + 8.0, h: card.h };
        let side_hover = self.hover.filter(|h| matches!(h, Hit::Search | Hit::Tab(_)));
        let side_key = layers::key((look, card.h.to_bits(), self.epoch, self.drag_epoch, side_hover, self.tab, &self.search.text, self.search_focus, self.tab_scroll.target().to_bits()));
        let reuse = !self.search_focus && self.sidebar_layer.as_ref().is_some_and(|(l, _)| l.fresh(side_key));
        if !reuse {
            let old = self.sidebar_layer.take().map(|(l, _)| l);
            let layer = Layer::render(old, cr, side, style.scale, side_key, |cr| self.draw_sidebar(cr, card, style, theme, &p));
            self.sidebar_layer = Some((layer, self.hits.clone()));
        }
        if let Some((l, hits)) = &self.sidebar_layer {
            l.paint(cr, side.x, side.y, 1.0);
            if reuse {
                self.hits.extend(hits.iter().copied());
            }
        }
        let searching = !self.query().is_empty();
        // ── Content pane ──
        let ix = pane.x + PANE_PAD;
        let iw = pane.w - 2.0 * PANE_PAD;
        let hy = pane.y + PANE_PAD;
        let head = self.head_in.animated(0.002);
        let title = if searching { format!("Results for \u{201C}{}\u{201D}", self.search.text.trim()) } else { TABS[self.tab].to_string() };
        let summary = if searching { "From every tab".to_string() } else { sl::summary(self.tab, &self.config) };
        let tile = Rect { x: ix, y: hy, w: HEAD_H, h: HEAD_H };
        fill_rounded_rect_gradient(cr, tile.x, tile.y, tile.w, tile.h, 16.0, (p.accent.0, p.accent.1, p.accent.2, 0.30), (p.accent.0, p.accent.1, p.accent.2, 0.12), 0.0, 1.0);
        stroke_rounded_rect(cr, tile.x + 0.5, tile.y + 0.5, tile.w - 1.0, tile.h - 1.0, 15.5, (p.accent.0, p.accent.1, p.accent.2, 0.35), 1.0);
        let isz = 28.0 * (0.55 + 0.45 * if searching { 1.0 } else { head });
        let shade = if searching { 1.0 } else { head.clamp(0.0, 1.0) };
        sl::icon(cr, if searching { 8 } else { self.tab }, tile.x + (tile.w - isz) / 2.0, tile.y + (tile.h - isz) / 2.0, isz, (p.accent.0, p.accent.1, p.accent.2, shade));
        let tx = ix + HEAD_H + 16.0 + if searching { 0.0 } else { 14.0 * (1.0 - head) };
        draw_in_box(cr, &title, &TextStyle { family: &format!("{} Semi-Bold", p.family), px: 24.0, bold: false, color: (p.fg.0, p.fg.1, p.fg.2, p.fg.3 * shade) }, tx, hy + 1.0, iw - HEAD_H - 70.0, 30.0, Align::Start);
        draw_in_box(cr, &summary, &TextStyle { family: &p.family, px: 13.0, bold: false, color: (p.fg.0, p.fg.1, p.fg.2, 0.6 * shade) }, tx, hy + 31.0, iw - HEAD_H - 70.0, 20.0, Align::Start);
        let close = Rect { x: ix + iw - 32.0, y: hy, w: 32.0, h: 32.0 };
        let ch = self.hover_fade.level(Hit::Close, self.hover == Some(Hit::Close), style);
        fill_rounded_rect(cr, close.x, close.y, 32.0, 32.0, 16.0, (p.error.0, p.error.1, p.error.2, 0.8 * ch));
        if ch < 1.0 {
            stroke_rounded_rect(cr, close.x + 0.5, close.y + 0.5, 31.0, 31.0, 16.0, (p.outline.0, p.outline.1, p.outline.2, p.outline.3 * (1.0 - ch)), 1.0);
        }
        draw_in_box(cr, "\u{2715}", &TextStyle { family: &p.family, px: 14.0, bold: false, color: crate::ui::mix(p.fg, (1.0, 1.0, 1.0, 1.0), ch) }, close.x, close.y, 32.0, 32.0, Align::Center);
        self.hits.push((Hit::Close, close));
        let sep_y = hy + HEAD_H + 14.0;
        fill_rounded_rect(cr, ix, sep_y, iw, 1.0, 0.0, hex_to_rgba(&theme.outline_variant, 0.3));

        // Footer
        let footer_y = pane.y + pane.h - PANE_PAD - 36.0;
        fill_rounded_rect(cr, ix, footer_y - 17.0, iw, 1.0, 0.0, hex_to_rgba(&theme.outline_variant, 0.3));
        let redo = Rect { x: ix + iw - 110.0, y: footer_y, w: 110.0, h: 36.0 };
        let undo = Rect { x: redo.x - 120.0, y: footer_y, w: 110.0, h: 36.0 };
        let (hu, hr) = (self.hover_fade.level(Hit::Undo, self.hover == Some(Hit::Undo), style), self.hover_fade.level(Hit::Redo, self.hover == Some(Hit::Redo), style));
        uikit::button(cr, undo, "Undo", ButtonKind::Outline, hu, !self.undo.is_empty(), &p);
        uikit::button(cr, redo, "Redo", ButtonKind::Outline, hr, !self.redo.is_empty(), &p);
        self.hits.push((Hit::Undo, undo));
        self.hits.push((Hit::Redo, redo));
        let msg = match &self.message {
            Some((m, ok)) => Some((m.clone(), *ok)),
            None => Some(("Changes apply instantly".to_string(), true)),
        };
        if let Some((m, ok)) = msg {
            let c = if ok { (p.fg.0, p.fg.1, p.fg.2, 0.6) } else { p.error };
            draw_in_box(cr, &m, &TextStyle { family: &p.family, px: 13.0, bold: false, color: c }, ix, footer_y, undo.x - ix - 12.0, 36.0, Align::Start);
        }

        // ── Rows (scrolling) ──
        let list = Rect { x: ix, y: sep_y + 17.0, w: iw, h: footer_y - 17.0 - 16.0 - (sep_y + 17.0) };
        let title_fam = format!("{} Medium", p.family);
        let draft = self.config.clone();
        let shown = self.shown_rows();
        let query = self.query();
        // Rows that another setting shows or hides open and close; a tab change or a search
        // replaces them at once.
        let place = (!searching).then_some(self.tab);
        if place.is_none() || place != self.row_open_tab || style.time_scale().is_none() {
            self.row_open.clear();
            self.row_open.extend(shown.iter().map(|&i| (i, SpringValue::new(1.0))));
            self.row_open_tab = place;
        }
        for &i in &shown {
            let v = self.row_open.entry(i).or_insert_with(|| SpringValue::new(0.0));
            if v.target() < 1.0 {
                v.set(1.0, ROW_SPRING, style);
            }
        }
        for (i, v) in self.row_open.iter_mut() {
            if v.target() > 0.0 && shown.binary_search_by_key(&(self.rows[*i].tab, *i), |&n| (self.rows[n].tab, n)).is_err() {
                v.set(0.0, ROW_SPRING, style);
            }
        }
        self.row_open.retain(|_, v| v.target() > 0.0 || !v.settled(0.004));
        let mut visible: Vec<usize> = self.row_open.keys().copied().collect();
        visible.sort_by_key(|&i| (self.rows[i].tab, i));
        let open: Vec<f64> = visible.iter().map(|i| self.row_open[i].animated(0.004).max(0.0)).collect();
        if !searching {
            self.found.clear();
            self.found_panels.clear();
        }
        self.segments.clear();
        let heading = |i: usize| matches!(self.rows[i].control, Control::Heading);
        let wide = |r: &Row| matches!(r.control, Control::Buttons(_) | Control::Pills { .. } | Control::BarModules | Control::Calendars | Control::WidgetStyles | Control::BarStyles);
        // Sections: from each heading on; while searching, each tab's results.
        let mut sections: Vec<sl::Section> = Vec::new();
        for (k, &i) in visible.iter().enumerate() {
            let starts = k == 0 || if searching { self.rows[visible[k - 1]].tab != self.rows[i].tab } else { heading(i) };
            if starts {
                let tab = self.rows[i].tab;
                let weight = self.rows[i + 1..].iter().filter(|r| r.tab == tab).take_while(|r| !matches!(r.control, Control::Heading)).map(|r| if matches!(r.control, Control::Preview(_)) { 5 } else { 1 }).sum();
                sections.push(sl::Section { start: k, end: k, wide: false, weight, title: searching.then(|| TABS[tab]), panel: Rect::default() });
            }
            if let Some(s) = sections.last_mut() {
                s.end = k + 1;
                s.wide |= wide(&self.rows[i]) && !matches!(self.rows[i].control, Control::Buttons(_));
            }
        }
        sl::columns(&mut sections, list, searching);
        // Each row's cell: inside its section's panel.
        let cells: Vec<Rect> = sections.iter().flat_map(|s| (s.start..s.end).map(|_| Rect { x: s.panel.x + sl::PAD, w: s.panel.w - 2.0 * sl::PAD, ..list })).collect();
        // Measure
        let mut heights = Vec::with_capacity(visible.len());
        for (k, &i) in visible.iter().enumerate() {
            let r = &self.rows[i];
            let list = cells[k];
            // Room between text and control for the reset button.
            let text_w = list.w - sl::control_w(list.w) - 44.0;
            if matches!(r.control, Control::Heading) {
                heights.push(sl::TITLE_H);
                continue;
            }
            if let Control::Preview(kind) = r.control {
                heights.push(previews::height(kind, list.w) + 28.0);
                continue;
            }
            if matches!(r.control, Control::Note) {
                heights.push(wrapped(cr, &row_subtitle(r), &TextStyle { family: &p.family, px: 11.5, bold: false, color: p.fg }, list.w, None) + 28.0);
                continue;
            }
            let status = row_status(r);
            let th = 20.0 + match &status {
                Some(sub) => 4.0 + wrapped(cr, sub, &TextStyle { family: &p.family, px: 12.0, bold: false, color: p.fg }, if wide(r) { list.w } else { text_w }, None),
                None => 0.0,
            };
            let ctl_h = match r.control {
                Control::Buttons(_) | Control::Pills { .. } => th + 12.0 + flow_height(&flow(cr, &button_labels(r, &draft), &p.family, list.w)),
                Control::BarModules => th + 12.0 + board_height(&self.config.bar),
                Control::Calendars => th + 12.0 + calendars_height(&self.cals),
                Control::WidgetStyles => th + 12.0 + widget_styles_height(list.w),
                Control::BarStyles => th + 12.0 + bar_styles_height(list.w),
                _ => th.max(36.0),
            };
            heights.push(ctl_h + 28.0);
        }
        let full = heights;
        let heights: Vec<f64> = full.iter().zip(&open).map(|(h, o)| h * o).collect();
        let (mut tops, content_h) = sl::stack(&mut sections, &heights, &open);
        self.content_h = content_h;
        if std::mem::take(&mut self.scroll_to_focus) {
            let focused_row = match self.focus {
                Some(Hit::Control(i)) | Some(Hit::Button(i, _)) | Some(Hit::Browse(i)) => Some(i),
                _ => None,
            };
            if let Some(k) = focused_row.and_then(|f| visible.iter().position(|&i| i == f)) {
                let top = tops[k];
                self.scroll.set_max(self.content_h - list.h, style);
                self.scroll.ensure_visible(top, heights[k], list.h);
            }
        }
        self.scroll.set_max(self.content_h - list.h, style);
        // On whole pixels: every row's picture is then at the same place within a pixel.
        let scroll = (self.scroll.pos() * style.scale).round() / style.scale;
        // Search results move to their new places, and new ones fade in.
        let mut fade = vec![1.0; visible.len()];
        if searching && style.time_scale().is_some() {
            for (k, &i) in visible.iter().enumerate() {
                let (y, a) = self.found.entry(i).or_insert_with(|| (SpringValue::new(tops[k] + 18.0), SpringValue::new(0.0)));
                for (v, to) in [(&mut *y, tops[k]), (&mut *a, 1.0)] {
                    if (v.target() - to).abs() > 1e-6 {
                        v.set(to, SEARCH_SPRING, style);
                    }
                }
                tops[k] = y.animated(0.2);
                fade[k] = a.animated(0.004).clamp(0.0, 1.0);
            }
            for s in sections.iter_mut() {
                let g = self.found_panels.entry(self.rows[visible[s.start]].tab).or_insert_with(|| [s.panel.y + 18.0, s.panel.h].map(SpringValue::new));
                for (v, to) in g.iter_mut().zip([s.panel.y, s.panel.h]) {
                    if (v.target() - to).abs() > 1e-6 {
                        v.set(to, SEARCH_SPRING, style);
                    }
                }
                (s.panel.y, s.panel.h) = (g[0].animated(0.2), g[1].animated(0.2).max(0.0));
            }
            self.found.retain(|i, _| visible.contains(i));
            self.found_panels.retain(|t, _| visible.iter().any(|&i| self.rows[i].tab == *t));
        }
        // A row on its way out takes no input.
        let leaving: Vec<bool> = visible.iter().map(|i| self.row_open[i].target() < 1.0).collect();
        unsafe {
            cairo_save(cr);
            cairo_rectangle(cr, list.x - 4.0, list.y, list.w + 8.0, list.h);
            cairo_clip(cr);
        }
        // The row under the pointer (the dropdown's own row while one is open).
        self.row_rects = (0..visible.len()).filter(|&k| !leaving[k] && !matches!(self.rows[visible[k]].control, Control::Heading | Control::Note | Control::Preview(_))).map(|k| (visible[k], Rect { x: cells[k].x - 10.0, y: list.y - scroll + tops[k], w: cells[k].w + 20.0, h: heights[k] })).collect();
        self.row_area = list;
        self.row_hover = self.row_at(self.pointer.0, self.pointer.1, list);
        let glow_at = self.row_hover.and_then(|i| self.row_rects.iter().find(|(k, _)| *k == i)).map(|(_, r)| *r);
        let glow_a = self.glow_fade.level((), glow_at.is_some(), style);
        if let Some(r) = glow_at {
            let to = [r.x, r.y + scroll + 2.0, r.w, r.h - 4.0];
            let g = self.row_glow.get_or_insert_with(|| to.map(crate::ui::SpringValue::new));
            for (v, t) in g.iter_mut().zip(to) {
                if (v.target() - t).abs() > 1e-6 {
                    v.set(t, (0.26, 0.82), style);
                }
            }
        } else if glow_a <= 0.0 {
            self.row_glow = None;
        }
        let glow = self.row_glow.as_ref().map(|g| Rect { x: g[0].animated(0.2), y: g[1].animated(0.2) - scroll, w: g[2].animated(0.2), h: g[3].animated(0.2) });
        // Tab change: the sections come in one after another, from the side the tab lies on.
        let section_in: Vec<f64> = match style.time_scale() {
            None => vec![1.0; sections.len()],
            Some(k) => {
                let due = (self.entered.elapsed().as_secs_f64() * k / SECTION_STEP) as usize + 1;
                // While searching, sections come and go with the letters typed: no entrance.
                let wanted = if searching { 0 } else { sections.len().min(SECTION_STEPS) };
                while self.section_in.len() < due.min(wanted) {
                    let mut v = crate::ui::SpringValue::new(0.0);
                    v.set(1.0, (0.40, 0.80), style);
                    self.section_in.push(v);
                }
                if self.section_in.len() < wanted {
                    crate::ui::keep_animating();
                }
                (0..sections.len())
                    .map(|n| if searching { 1.0 } else { self.section_in.get(n.min(SECTION_STEPS - 1)).map_or(0.0, |v| v.animated(0.002)) })
                    .collect()
            }
        };
        let mut open_section: Option<usize> = None;
        let mut open_combo_anchor = None;
        let mut bubble: Option<(f64, f64, String, f64)> = None;
        let mut info_anchor: Option<(usize, Rect)> = None;
        self.focus_order.clear();
        self.board.chips.clear();
        self.board.zones.clear();
        self.pills.clear();
        if visible.is_empty() {
            let msg = if searching { format!("No settings match \u{201C}{}\u{201D}", self.search.text.trim()) } else { "Nothing to configure here".into() };
            draw_in_box(cr, &msg, &TextStyle { family: &p.family, px: 14.0, bold: false, color: (p.fg.0, p.fg.1, p.fg.2, 0.6) }, list.x, list.y + 20.0, list.w, 24.0, Align::Center);
        }
        for (k, &i) in visible.iter().enumerate() {
            match self.rows[i].control {
                _ if leaving[k] => {}
                Control::Buttons(btns) => self.focus_order.extend((0..btns.len()).map(|b| Hit::Button(i, b))),
                Control::Pills { options, .. } => self.focus_order.extend((0..options(&self.config).len()).map(|b| Hit::Button(i, b))),
                Control::Text { browse: true, .. } => self.focus_order.extend([Hit::Control(i), Hit::Browse(i)]),
                Control::Calendars => self.focus_order.extend((0..self.cals.labels().len()).map(|b| Hit::Button(i, b))),
                Control::WidgetStyles => self.focus_order.extend((0..styles::styles(selected_widget()).len()).map(|b| Hit::Button(i, b))),
                Control::BarStyles => self.focus_order.extend((0..bar::STYLES.len()).map(|b| Hit::Button(i, b))),
                Control::Heading | Control::Note | Control::Preview(_) | Control::BarModules => {}
                _ => self.focus_order.push(Hit::Control(i)),
            }
            let h = full[k];
            let y = list.y - scroll + tops[k];
            let here = sections.iter().position(|s| s.end > k);
            if here != open_section {
                open_section = here;
                if let Some(n) = here {
                    let s = &sections[n];
                    let panel = Rect { y: list.y - scroll + s.panel.y, ..s.panel };
                    let moving = searching || (s.start..s.end).any(|k| open[k] < 0.999);
                    let dy = 34.0 * self.enter_from * (1.0 - section_in[n]);
                    if panel.y + dy < list.y + list.h && panel.y + panel.h + dy > list.y {
                        let size = (panel.w.to_bits(), panel.h.to_bits());
                        let panel_key = layers::key((look, size));
                        if moving {
                            draw_panel(cr, panel, style, &p);
                        } else {
                            // Panels of one size may sit at different fractions of a pixel.
                            if !self.panel_layers.get(&size).is_some_and(|l| l.fresh(panel_key)) {
                                if self.panel_layers.len() > 40 {
                                    self.panel_layers.clear();
                                }
                                let l = Layer::render(None, cr, panel, style.scale, panel_key, |cr| draw_panel(cr, panel, style, &p));
                                self.panel_layers.insert(size, l);
                            }
                            if let Some(l) = self.panel_layers.get(&size) {
                                l.paint(cr, panel.x, panel.y + dy, section_in[n].clamp(0.0, 1.0));
                            }
                        }
                        if let (Some(g), true) = (glow, glow_a > 0.0) {
                            unsafe {
                                cairo_save(cr);
                                cairo_rectangle(cr, panel.x, panel.y, panel.w, panel.h);
                                cairo_clip(cr);
                            }
                            fill_rounded_rect(cr, g.x, g.y, g.w, g.h, 12.0, (p.fg.0, p.fg.1, p.fg.2, 0.065 * glow_a));
                            unsafe { cairo_restore(cr) };
                        }
                        if let Some(t) = s.title {
                            section_title(cr, t, panel.x + sl::PAD, panel.y + 6.0, panel.w - 2.0 * sl::PAD, &p);
                        }
                    }
                }
            }
            if y + heights[k] < list.y || y > list.y + list.h {
                continue;
            }
            // Its place while its section is still entering (its targets are where it ends up).
            let enter = here.map_or(1.0, |n| section_in[n]);
            let (enter_dy, enter_a) = (34.0 * self.enter_from * (1.0 - enter), enter.clamp(0.0, 1.0));
            let alpha = open[k].min(1.0) * fade[k] * enter_a;
            let row_rect = Rect { x: cells[k].x - 12.0, y, w: cells[k].w + 24.0, h };
            let key = self.row_key(i, look, row_rect, style);
            if let (Some(l), Some(key)) = (self.row_layers.get(&i), key) {
                if l.layer.fresh(key) && l.layer.drawn.elapsed().as_secs_f64() < ROW_LAYER_AGE + (i % 8) as f64 * 0.1 {
                    paint_row(cr, &l.layer, row_rect, enter_dy, heights[k], alpha);
                    if !leaving[k] {
                        let d = y - l.y;
                        let at = |r: &Rect| Rect { y: r.y + d, ..*r };
                        self.hits.extend(l.hits.iter().map(|(h, r)| (*h, at(r))));
                        self.control_rects.extend(l.control_rects.iter().map(|(n, r)| (*n, at(r))));
                        self.pills.extend(l.pills.iter().map(|(a, b, r)| (*a, *b, at(r))));
                        self.board.chips.extend(l.chips.iter().map(|c| Chip { rect: at(&c.rect), ..c.clone() }));
                        self.board.zones.extend(l.zones.iter().map(|(z, r)| (*z, at(r))));
                        if let Some(n) = l.segments {
                            self.segments.insert(i, n);
                        }
                    }
                    self.preview_drawn = self.preview_drawn.or(l.preview_drawn);
                    continue;
                }
            }
            let before = (self.hits.len(), self.control_rects.len(), self.pills.len(), self.board.chips.len(), self.board.zones.len());
            let clock_before = self.preview_drawn.take();
            let old = self.row_layers.remove(&i).map(|l| l.layer);
            let layer = Layer::render(old, cr, row_rect, style.scale, key.unwrap_or(0), |cr| 'row: {
            let pane_list = list;
            let list = Rect { y: pane_list.y, h: pane_list.h, ..cells[k] };
            let control_w = sl::control_w(list.w);
            let text_w = list.w - control_w - 44.0;
            if matches!(self.rows[i].control, Control::Heading) {
                section_title(cr, self.rows[i].title, list.x, y + 4.0, list.w, &p);
                break 'row;
            }
            if let Control::Preview(kind) = self.rows[i].control {
                // The greeter's "mirror" is the lock screen's design.
                let id = match kind {
                    Kind::Greeter if draft.greeter_theme != "mirror" => &draft.greeter_theme,
                    _ => &draft.lockscreen_theme,
                };
                self.previews.draw(cr, kind, Rect { x: list.x, y: y + 14.0, w: list.w, h: h - 28.0 }, &draft, &shown_theme(&draft, id), style, theme, &p);
                break 'row;
            }
            if matches!(self.rows[i].control, Control::Note) {
                wrapped(cr, &row_subtitle(&self.rows[i]), &TextStyle { family: &p.family, px: 11.5, bold: false, color: (p.fg.0, p.fg.1, p.fg.2, 0.55) }, list.w, Some((list.x, y + 14.0)));
                break 'row;
            }
            let r = &self.rows[i];
            let focused = self.focus_visible && matches!(self.focus, Some(Hit::Control(f) | Hit::Button(f, _) | Hit::Browse(f)) if f == i);
            let lit = self.row_fade.level(i, self.row_hover == Some(i) || focused, style);
            if let Some(v) = self.pulses.get(&i).map(|v| v.animated(0.004)).filter(|v| *v > 0.0) {
                fill_rounded_rect(cr, row_rect.x + 2.0, y + 2.0, row_rect.w - 4.0, h - 4.0, 12.0, (p.accent.0, p.accent.1, p.accent.2, 0.20 * v));
            }
            // A lone title sits level with its control.
            let ry = y + 14.0 + if wide(r) || row_status(r).is_some() { 0.0 } else { 8.0 };
            let title_st = TextStyle { family: &title_fam, px: 15.0, bold: false, color: p.fg };
            // Short lists are segments when they fit beside the title, its (i) and the reset button.
            let segments = match &r.control {
                Control::Combo { options, get, fonts: false, .. } => {
                    let opts = options(&draft);
                    let cur = get(&draft);
                    let room = list.w - measure(cr, r.title, &title_st).0 - 86.0;
                    let labels: Vec<String> = opts.iter().map(|(l, _)| l.clone()).collect();
                    let sel = opts.iter().position(|(_, v)| *v == cur);
                    let plain = opts.iter().all(|(_, v)| v != ADD_SOUND);
                    sel.filter(|_| plain).and_then(|sel| sl::segment_widths(cr, &labels, &p.family, room).map(|w| (labels, w, sel)))
                }
                _ => None,
            };
            let control_w = segments.as_ref().map_or(control_w, |(_, w, _)| w.iter().sum());
            let text_w = if segments.is_some() { list.w - control_w - 44.0 } else { text_w };
            if let Some(m) = sl::match_range(r.title, &query) {
                let x0 = list.x + measure(cr, &r.title[..m.start], &title_st).0;
                let x1 = list.x + measure(cr, &r.title[..m.end], &title_st).0;
                let right = (x1 + 2.0).min(list.x + text_w);
                if right > x0 {
                    fill_rounded_rect(cr, x0 - 2.0, ry - 1.0, right - x0 + 2.0, 22.0, 5.0, (p.accent.0, p.accent.1, p.accent.2, 0.32));
                }
            }
            let (_, _, tw, _) = draw_in_box(cr, r.title, &title_st, list.x, ry, text_w, 20.0, Align::Start);
            let mut after_title = list.x + tw.min(text_w - 6.0) + 8.0;
            if !row_info(r).is_empty() {
                // (i): the row's description, in a popover.
                let ir = Rect { x: after_title, y: ry + 1.0, w: 18.0, h: 18.0 };
                let open = self.info == Some(i);
                let ih = self.hover_fade.level(Hit::Info(i), self.hover == Some(Hit::Info(i)) || open, style);
                if ih > 0.0 {
                    fill_rounded_rect(cr, ir.x, ir.y, ir.w, ir.h, 9.0, (p.fg.0, p.fg.1, p.fg.2, 0.14 * ih));
                }
                let seen = if open { 1.0 } else { lit };
                stroke_rounded_rect(cr, ir.x + 0.5, ir.y + 0.5, ir.w - 1.0, ir.h - 1.0, 8.5, (p.fg.0, p.fg.1, p.fg.2, (0.35 + 0.35 * ih) * seen), 1.2);
                draw_in_box(cr, "i", &TextStyle { family: &format!("{} Semi-Bold", p.family), px: 11.5, bold: false, color: (p.fg.0, p.fg.1, p.fg.2, (0.6 + 0.4 * ih) * seen) }, ir.x, ir.y, ir.w, ir.h, Align::Center);
                self.hits.push((Hit::Info(i), Rect { x: ir.x - 5.0, y: ir.y - 5.0, w: ir.w + 10.0, h: ir.h + 10.0 }));
                if open {
                    info_anchor = Some((i, ir));
                }
                after_title = ir.x + ir.w + 8.0;
            }
            let modified = r.control.value(&draft) != r.control.value(&self.baseline);
            if modified {
                // Changed-this-session marker after the title, and a revert button.
                fill_rounded_rect(cr, after_title, ry + 7.0, 6.0, 6.0, 3.0, p.accent);
                let rr = Rect { x: list.x + list.w - control_w - 36.0, y: y + h / 2.0 - 14.0, w: 28.0, h: 28.0 };
                let rh = self.hover_fade.level(Hit::Reset(i), self.hover == Some(Hit::Reset(i)), style);
                if rh > 0.0 {
                    fill_rounded_rect(cr, rr.x, rr.y, rr.w, rr.h, 14.0, (p.fg.0, p.fg.1, p.fg.2, 0.15 * rh));
                }
                let a = (0.55 + 0.45 * rh) * lit;
                draw_in_box(cr, "\u{21BA}", &TextStyle { family: &p.family, px: 16.0, bold: false, color: (p.fg.0, p.fg.1, p.fg.2, a) }, rr.x, rr.y, rr.w, rr.h, Align::Center);
                self.hits.push((Hit::Reset(i), rr));
            }
            if let Some(sub) = row_status(r) {
                let sw = if wide(r) { list.w } else { text_w };
                wrapped(cr, &sub, &TextStyle { family: &p.family, px: 12.0, bold: false, color: (p.fg.0, p.fg.1, p.fg.2, 0.6) }, sw, Some((list.x, ry + 24.0)));
            }
            let cx = list.x + list.w - control_w;
            let mid = y + h / 2.0;
            let hov = self.hover_fade.level(Hit::Control(i), self.hover == Some(Hit::Control(i)) || self.drag == Some(i), style).max(0.35 * lit);
            match &r.control {
                Control::Switch(get, _) => {
                    let sr = Rect { x: list.x + list.w - 50.0, y: mid - 14.0, w: 50.0, h: 28.0 };
                    let knob = self.knobs.settled_level(i, get(&draft), crate::ui::SPRING_KNOB, style);
                    let held = self.press_fade.level(Hit::Control(i), self.pressed == Some(Hit::Control(i)), style);
                    uikit::switch_pressed(cr, sr, knob, hov, held, &p);
                    self.control_rects.push((i, sr));
                }
                Control::Slider { min, max, step, get, fmt, .. } => {
                    // The knob and the number ease to a value set elsewhere (undo, reset, keys);
                    // a drag is followed exactly.
                    let to = get(&draft);
                    let sv = self.slid.entry(i).or_insert_with(|| SpringValue::new(to));
                    if self.drag == Some(i) {
                        sv.snap(to);
                    } else if (sv.target() - to).abs() > 1e-9 {
                        sv.set(to, (0.34, 1.0), style);
                    }
                    let shown = sv.animated((max - min).abs() * 0.001);
                    let v = if shown == to { to } else { (shown / step).round() * step };
                    let label = fmt(v);
                    draw_in_box(cr, &label, &TextStyle { family: &p.family, px: 12.0, bold: true, color: p.fg }, cx, mid - 9.0, SLIDER_LABEL_W, 18.0, Align::Start);
                    // The knob is centred on the track's ends: keep it clear of the label.
                    let tx = cx + SLIDER_LABEL_W + uikit::SLIDER_KNOB + 4.0;
                    let sr = Rect { x: tx, y: mid - 12.0, w: cx + control_w - uikit::SLIDER_KNOB - tx, h: 24.0 };
                    let held = self.press_fade.level(Hit::Control(i), self.drag == Some(i), style);
                    uikit::slider(cr, sr, (shown - min) / (max - min), hov, held, &p);
                    if held > 0.0 {
                        bubble = Some((sr.x + sr.w * ((shown - min) / (max - min)).clamp(0.0, 1.0), sr.y, label, held));
                    }
                    self.control_rects.push((i, sr));
                }
                Control::Text { get, placeholder, browse, .. } => {
                    let fw = if *browse { control_w - 46.0 } else { control_w };
                    let tr = Rect { x: cx, y: mid - 18.0, w: fw, h: 36.0 };
                    if *browse {
                        let br = Rect { x: cx + fw + 8.0, y: mid - 18.0, w: 38.0, h: 36.0 };
                        let busy = self.picking.is_some();
                        let bh = self.hover_fade.level(Hit::Browse(i), self.hover == Some(Hit::Browse(i)), style);
                        uikit::button(cr, br, "\u{2026}", ButtonKind::Outline, bh, !busy, &p);
                        self.hits.push((Hit::Browse(i), br));
                    }
                    let (text, caret) = match &self.editing {
                        Some((ei, q)) if *ei == i => (q.text.clone(), Some(q.caret())),
                        _ => (get(&draft), None),
                    };
                    uikit::text_field(cr, tr, &text, placeholder, caret, hov, self.invalid == Some(i), &p);
                    self.control_rects.push((i, tr));
                }
                Control::Combo { .. } if segments.is_some() => {
                    let Some((labels, widths, sel)) = segments else { break 'row };
                    let tr = Rect { x: cx, y: mid - 18.0, w: control_w, h: 36.0 };
                    fill_rounded_rect(cr, tr.x, tr.y, tr.w, tr.h, 18.0, (p.accent.0, p.accent.1, p.accent.2, 0.10 + 0.04 * hov));
                    // The pill springs to the chosen option, taking its width.
                    let to = [widths[..sel].iter().sum::<f64>(), widths[sel]];
                    let pill = self.segment_pills.entry(i).or_insert_with(|| to.map(SpringValue::new));
                    for (v, t) in pill.iter_mut().zip(to) {
                        if (v.target() - t).abs() > 1e-6 {
                            v.set(t, crate::ui::SPRING_KNOB, style);
                        }
                    }
                    let (px, pw) = (tr.x + pill[0].animated(0.2), pill[1].animated(0.2));
                    let held = (0..widths.len()).fold(0.0, |a: f64, n| a.max(self.press_fade.level(Hit::Segment(i, n), self.pressed == Some(Hit::Segment(i, n)), style)));
                    let inset = 3.0 + 1.5 * held;
                    fill_rounded_rect(cr, px + inset, tr.y + inset, (pw - 2.0 * inset).max(0.0), tr.h - 2.0 * inset, 18.0 - inset, p.accent);
                    let mut x = tr.x;
                    for (n, (label, w)) in labels.iter().zip(&widths).enumerate() {
                        let hit = Hit::Segment(i, n);
                        let hv = self.hover_fade.level(hit, self.hover == Some(hit) && n != sel, style);
                        if hv > 0.0 {
                            fill_rounded_rect(cr, x + 3.0, tr.y + 3.0, w - 6.0, tr.h - 6.0, 15.0, (p.fg.0, p.fg.1, p.fg.2, 0.10 * hv));
                        }
                        let on = crate::ui::coverage(px, pw, x, *w);
                        let color = crate::ui::mix((p.fg.0, p.fg.1, p.fg.2, 0.75 + 0.25 * hv), p.on_accent, on);
                        draw_in_box(cr, label, &TextStyle { family: &p.family, px: 13.0, bold: n == sel, color }, x + 8.0, tr.y, w - 16.0, tr.h, Align::Center);
                        self.hits.push((hit, Rect { x, w: *w, ..tr }));
                        x += w;
                    }
                    self.segments.insert(i, labels.len());
                    self.control_rects.push((i, tr));
                }
                Control::Combo { options, get, fonts, .. } => {
                    let tr = Rect { x: cx, y: mid - 18.0, w: control_w, h: 36.0 };
                    let cur = get(&draft);
                    let opts = options(&draft);
                    let label = opts.iter().find(|(_, v)| *v == cur).map(|(l, _)| l.clone()).unwrap_or_else(|| if cur.is_empty() { "—".into() } else { cur.clone() });
                    let open = self.combo.as_ref().map(|(ci, _)| *ci == i).unwrap_or(false);
                    let font = if *fonts && !cur.is_empty() { Some(cur.as_str()) } else { None };
                    // A new label rolls in from below.
                    let roll = self.rolls.entry(i).or_insert_with(|| (String::new(), label.clone(), SpringValue::new(1.0)));
                    if roll.1 != label {
                        roll.0 = std::mem::replace(&mut roll.1, label.clone());
                        roll.2.snap(0.0);
                        roll.2.set(1.0, (0.34, 0.85), style);
                    }
                    let t = roll.2.animated(0.004);
                    uikit::combo(cr, tr, if t == 1.0 { &label } else { "" }, open, hov, &p, font);
                    if t != 1.0 {
                        unsafe {
                            cairo_save(cr);
                            cairo_rectangle(cr, tr.x, tr.y, tr.w, tr.h);
                            cairo_clip(cr);
                        }
                        for (text, y, a) in [(&roll.0, -t, 1.0 - t), (&roll.1, 1.0 - t, t)] {
                            let st = TextStyle { family: &p.family, px: 13.0, bold: false, color: (p.fg.0, p.fg.1, p.fg.2, p.fg.3 * a.clamp(0.0, 1.0)) };
                            draw_in_box(cr, text, &st, tr.x + 14.0, tr.y + y * tr.h * 0.7, tr.w - 40.0, tr.h, Align::Start);
                        }
                        unsafe { cairo_restore(cr) };
                    }
                    if open {
                        open_combo_anchor = Some(tr);
                    }
                    self.control_rects.push((i, tr));
                }
                Control::Buttons(btns) => {
                    let places = flow(cr, &button_labels(r, &draft), &p.family, list.w);
                    let top = y + h - 14.0 - flow_height(&places);
                    for (b, ((label, _, kind), pl)) in btns.iter().zip(&places).enumerate() {
                        let br = Rect { x: list.x + pl.x, y: top + pl.y, w: pl.w, h: 34.0 };
                        let bh = self.hover_fade.level(Hit::Button(i, b), self.hover == Some(Hit::Button(i, b)), style);
                        let held = self.press_fade.level(Hit::Button(i, b), self.pressed == Some(Hit::Button(i, b)), style);
                        uikit::button(cr, squash(br, held), label, *kind, bh, true, &p);
                        self.hits.push((Hit::Button(i, b), br));
                    }
                }
                Control::Pills { options, get, .. } => {
                    let on = get(&self.config);
                    let options = options(&self.config);
                    let places = flow(cr, &button_labels(r, &draft), &p.family, list.w);
                    let top = y + h - 14.0 - flow_height(&places);
                    let dragged = self.pill_drag.as_ref().filter(|d| d.moved && d.row == i).map(|d| (d.b, d.pos));
                    for (&b, pl) in pill_order(&options, &on).iter().zip(&places) {
                        let (label, value) = (&options[b].0, &options[b].1);
                        let br = Rect { x: list.x + pl.x, y: top + pl.y, w: pl.w, h: 34.0 };
                        let bh = self.hover_fade.level(Hit::Button(i, b), self.hover == Some(Hit::Button(i, b)), style);
                        let kind = if on.iter().any(|v| v == value) { ButtonKind::Primary } else { ButtonKind::Outline };
                        // The dragged pill stays as a faint placeholder.
                        let ghost = dragged.is_some_and(|(d, _)| d == b);
                        if ghost {
                            unsafe { cairo_push_group(cr) };
                        }
                        let held = self.press_fade.level(Hit::Button(i, b), self.pressed == Some(Hit::Button(i, b)), style);
                        uikit::button(cr, squash(br, held), label, kind, bh, true, &p);
                        if ghost {
                            unsafe {
                                cairo_pop_group_to_source(cr);
                                cairo_paint_with_alpha(cr, 0.3);
                            }
                        }
                        self.hits.push((Hit::Button(i, b), br));
                        self.pills.push((i, b, br));
                    }
                    // Where the dragged pill would land.
                    if let Some((d, pos)) = dragged {
                        let others: Vec<Rect> = self.pills.iter().filter(|(row, k, _)| *row == i && *k != d).map(|(_, _, r)| *r).collect();
                        let slot = pill_slot(&others, pos);
                        let (mx, my) = match (others.get(slot), slot.checked_sub(1).and_then(|k| others.get(k))) {
                            (Some(n), Some(prev)) if (prev.y - n.y).abs() < 1.0 => ((prev.x + prev.w + n.x) / 2.0, n.y),
                            (Some(n), _) => (n.x - 5.0, n.y),
                            (None, Some(prev)) => (prev.x + prev.w + 5.0, prev.y),
                            (None, None) => (list.x, top),
                        };
                        fill_rounded_rect(cr, mx - 1.0, my, 2.0, 34.0, 1.0, p.accent);
                    }
                }
                Control::BarModules => {
                    let area = Rect { x: list.x, y: y + h - 14.0 - board_height(&draft.bar), w: list.w, h: board_height(&draft.bar) };
                    draw_board(cr, area, &draft.bar, &mut self.board, &p);
                }
                Control::BarStyles => {
                    let area = Rect { x: list.x, y: y + h - 14.0 - bar_styles_height(list.w), w: list.w, h: bar_styles_height(list.w) };
                    self.draw_bar_styles(cr, area, i, &draft, style, theme, &p);
                }
                Control::WidgetStyles => {
                    let area = Rect { x: list.x, y: y + h - 14.0 - widget_styles_height(list.w), w: list.w, h: widget_styles_height(list.w) };
                    self.draw_widget_styles(cr, area, i, &draft, style, theme, &p);
                }
                Control::Calendars => {
                    let labels = self.cals.labels();
                    let mut top = y + h - 14.0 - calendars_height(&self.cals);
                    let busy = self.cals.busy;
                    if self.cals.shown {
                        // One line per calendar: its name and Remove.
                        for (k, feed) in self.cals.list.iter().enumerate() {
                            let line = Rect { x: list.x, y: top, w: list.w, h: CAL_LINE_H };
                            fill_rounded_rect(cr, line.x, line.y, line.w, line.h, 10.0, (p.fg.0, p.fg.1, p.fg.2, 0.06));
                            let bw = 96.0;
                            draw_in_box(cr, &feed.name, &TextStyle { family: &p.family, px: 13.0, bold: true, color: p.fg }, line.x + 14.0, line.y, line.w - bw - 34.0, line.h, Align::Start);
                            let br = Rect { x: line.x + line.w - bw - 6.0, y: line.y + 5.0, w: bw, h: line.h - 10.0 };
                            let hit = Hit::Button(i, 1 + k);
                            let bh = self.hover_fade.level(hit, self.hover == Some(hit), style);
                            uikit::button(cr, br, &labels[1 + k], ButtonKind::Danger, bh, !busy, &p);
                            self.hits.push((hit, br));
                            top += CAL_LINE_H + CAL_GAP;
                        }
                    }
                    let (lw, _) = crate::desktop::text::measure(cr, &labels[0], &TextStyle { family: &p.family, px: 13.0, bold: true, color: p.fg });
                    let br = Rect { x: list.x, y: top, w: (lw + 36.0).max(140.0), h: 34.0 };
                    let hit = Hit::Button(i, crate::settings_calendars::MAIN);
                    let bh = self.hover_fade.level(hit, self.hover == Some(hit), style);
                    uikit::button(cr, br, &labels[0], ButtonKind::Primary, bh, !busy, &p);
                    self.hits.push((hit, br));
                }
                Control::Heading | Control::Note | Control::Preview(_) => {}
            }
            let last = here.is_none_or(|n| k + 1 >= sections[n].end);
            if !last {
                fill_rounded_rect(cr, list.x, y + h - 0.5, list.w, 1.0, 0.0, hex_to_rgba(&theme.outline_variant, 0.18));
            }
            });
            paint_row(cr, &layer, row_rect, enter_dy, heights[k], alpha);
            let drawn_clock = self.preview_drawn;
            self.preview_drawn = clock_before.or(drawn_clock);
            if leaving[k] {
                self.hits.truncate(before.0);
                self.control_rects.truncate(before.1);
                self.pills.truncate(before.2);
                self.board.chips.truncate(before.3);
                self.board.zones.truncate(before.4);
            }
            self.row_layers.insert(
                i,
                RowLayer {
                    layer,
                    y,
                    hits: self.hits[before.0..].to_vec(),
                    control_rects: self.control_rects[before.1..].to_vec(),
                    pills: self.pills[before.2..].to_vec(),
                    chips: self.board.chips[before.3..].to_vec(),
                    zones: self.board.zones[before.4..].to_vec(),
                    segments: self.segments.get(&i).copied(),
                    preview_drawn: drawn_clock,
                },
            );
        }
        if self.row_layers.len() > ROW_LAYERS {
            self.row_layers.retain(|i, _| visible.contains(i));
        }
        if let (true, Some(f)) = (self.focus_visible && !self.search_focus, self.focus) {
            let rect = match f {
                Hit::Control(i) => self.control_rects.iter().find(|(k, _)| *k == i).map(|(_, r)| *r),
                h => self.hits.iter().find(|(k, _)| *k == h).map(|(_, r)| *r),
            };
            if let Some(r) = rect {
                // The ring glides between controls (in content coordinates, so it scrolls along).
                let (gx, gw) = self.focus_glide.0.to(r.x, r.w, style);
                let (gy, gh) = self.focus_glide.1.to(r.y + scroll, r.h, style);
                let r = Rect { x: gx, y: gy - scroll, w: gw, h: gh };
                let rad = if matches!(f, Hit::Control(i) if matches!(self.rows[i].control, Control::Switch(..) | Control::Slider { .. })) { (r.h + 6.0) / 2.0 } else { 20.0 };
                stroke_rounded_rect(cr, r.x - 3.0, r.y - 3.0, r.w + 6.0, r.h + 6.0, rad.min((r.h + 6.0) / 2.0), p.accent, 2.0);
            }
        } else {
            self.focus_glide.0.reset();
            self.focus_glide.1.reset();
        }
        unsafe { cairo_restore(cr) };
        if self.content_h > list.h {
            let thumb_h = (list.h * list.h / self.content_h).max(30.0);
            let tyy = list.y + (list.h - thumb_h) * (scroll / (self.content_h - list.h)).clamp(0.0, 1.0);
            fill_rounded_rect(cr, pane.x + pane.w - 9.0, tyy, 3.0, thumb_h, 1.5, (p.fg.0, p.fg.1, p.fg.2, 0.3));
        }
        // Clip control hit rects to the visible list.
        self.control_rects.retain(|(_, r)| r.y + r.h > list.y && r.y < list.y + list.h);
        self.hits.retain(|(h, r)| !matches!(h, Hit::Button(..) | Hit::Reset(_) | Hit::Browse(_) | Hit::Segment(..) | Hit::Info(_)) || (r.y + r.h > list.y && r.y < list.y + list.h));

        draw_dragged_chip(cr, &self.board, &p);
        if let Some(d) = self.pill_drag.as_ref().filter(|d| d.moved) {
            if let Control::Pills { options, .. } = self.rows[d.row].control {
                let r = Rect { x: d.pos.0 - d.offset.0, y: d.pos.1 - d.offset.1, w: d.size.0, h: d.size.1 };
                if let Some((label, _)) = options(&self.config).get(d.b) {
                    uikit::button(cr, r, label, ButtonKind::Primary, 1.0, true, &p);
                }
            }
        }

        // The value over a slider being dragged.
        if let Some((x, y, label, t)) = bubble {
            let st = TextStyle { family: &p.family, px: 12.0, bold: true, color: (p.on_accent.0, p.on_accent.1, p.on_accent.2, t.min(1.0)) };
            let w = (measure(cr, &label, &st).0 + 22.0).max(44.0);
            let (by, h) = (y - 26.0 - 6.0 * t, 26.0);
            fill_rounded_rect(cr, x - w / 2.0, by, w, h, h / 2.0, (p.accent.0, p.accent.1, p.accent.2, t.min(1.0)));
            draw_in_box(cr, &label, &st, x - w / 2.0, by, w, h, Align::Center);
        }

        // The open (i) popover: the row's description, below the button (above when it would not
        // fit), inside the settings pane.
        self.info_rect = None;
        if let Some((i, ir)) = info_anchor {
            let text = row_info(&self.rows[i]);
            let st = TextStyle { family: &p.family, px: 12.5, bold: false, color: p.fg };
            let w = (list.w * 0.8).min(440.0);
            let th = wrapped(cr, text, &st, w - 28.0, None);
            let h = th + 24.0;
            let x = (ir.x - 14.0).clamp(list.x, (list.x + list.w - w).max(list.x));
            let below = ir.y + ir.h + 8.0;
            let y = if below + h <= list.y + list.h || ir.y - 8.0 - h < list.y { below } else { ir.y - 8.0 - h };
            let bg = (p.card.0, p.card.1, p.card.2, 0.98);
            drop_shadow(cr, x, y, w, h, 12.0, 14.0, 4.0, 0.45);
            fill_rounded_rect(cr, x, y, w, h, 12.0, bg);
            stroke_rounded_rect(cr, x + 0.5, y + 0.5, w - 1.0, h - 1.0, 12.0, p.outline, 1.0);
            wrapped(cr, text, &st, w - 28.0, Some((x + 14.0, y + 12.0)));
            self.info_rect = Some(Rect { x, y, w, h });
        } else if self.info.is_some() {
            // Its row scrolled out of view or was hidden.
            self.info = None;
        }

        // Open dropdown on top of everything else in the card.
        if self.combo.is_none() {
            self.combo_drawn = None;
        }
        if let (Some(anchor), Some((ci, dd))) = (open_combo_anchor, self.combo.as_mut()) {
            if let Control::Combo { options, get, fonts, .. } = &self.rows[*ci].control {
                let opts = options(&draft);
                let labels: Vec<String> = opts.iter().map(|(l, _)| l.clone()).collect();
                let cur = get(&draft);
                let sel = opts.iter().position(|(_, v)| *v == cur);
                // It springs open from its field.
                if self.combo_drawn != Some(*ci) {
                    self.combo_drawn = Some(*ci);
                    self.combo_in.snap(0.0);
                    self.combo_in.set(1.0, (0.28, 0.78), style);
                }
                let t = self.combo_in.animated(0.004);
                if t == 1.0 {
                    dd.draw(cr, anchor, card, &labels, sel, *fonts, &p);
                } else {
                    let (ay, s) = (anchor.y + anchor.h / 2.0, 0.6 + 0.4 * t);
                    unsafe {
                        cairo_save(cr);
                        cairo_push_group(cr);
                        cairo_translate(cr, 0.0, ay * (1.0 - s));
                        cairo_scale(cr, 1.0, s);
                        dd.draw(cr, anchor, card, &labels, sel, *fonts, &p);
                        cairo_pop_group_to_source(cr);
                        cairo_paint_with_alpha(cr, (1.6 * t).clamp(0.0, 1.0));
                        cairo_restore(cr);
                    }
                }
            }
        }

    }

    /// Search and the tabs; also notices a tab change and starts what enters with it.
    fn draw_sidebar(&mut self, cr: *mut Cairo, card: Rect, style: &Style, theme: &Theme, p: &Palette) {
        // ── Sidebar: search + tabs ──
        let sx = card.x + MARGIN;
        let sy = card.y + MARGIN;
        let search = Rect { x: sx, y: sy, w: SIDEBAR_W, h: 36.0 };
        fill_rounded_rect(cr, search.x, search.y, search.w, search.h, 18.0, (0.0, 0.0, 0.0, 0.0));
        let ring = if self.search_focus || self.hover == Some(Hit::Search) { (p.accent.0, p.accent.1, p.accent.2, 1.0) } else { (p.fg.0, p.fg.1, p.fg.2, 0.15) };
        stroke_rounded_rect(cr, search.x + 0.5, search.y + 0.5, search.w - 1.0, search.h - 1.0, 18.0, ring, 1.0);
        draw_in_box(cr, "\u{2315}", &TextStyle { family: &p.family, px: 15.0, bold: false, color: (p.fg.0, p.fg.1, p.fg.2, 0.5) }, search.x + 12.0, search.y, 16.0, search.h, Align::Start);
        let caret = self.search_focus.then(|| self.search.caret());
        if self.search.text.is_empty() && !self.search_focus {
            uikit::caret_text(cr, "Search", None, &search_style(p, (p.fg.0, p.fg.1, p.fg.2, 0.5)), search.x + 34.0, search.y, search.w - 46.0, search.h, p.accent);
        } else {
            uikit::caret_text(cr, &self.search.text, caret, &search_style(p, p.fg), search.x + 34.0, search.y, search.w - 46.0, search.h, p.accent);
        }
        self.search_rect = search;
        self.hits.push((Hit::Search, search));

        let area = Rect { x: sx, y: sy + 36.0 + 16.0, w: SIDEBAR_W, h: card.y + card.h - MARGIN - (sy + 36.0 + 16.0) };
        self.tab_area = area;
        let shown: Vec<usize> = (0..TABS.len()).filter(|&i| self.tab_matches(i)).collect();
        // Tops of the shown tabs; a group's name above its first one (not while searching).
        let searching = !self.query().is_empty();
        let mut tabs_h = 0.0;
        let mut group_names: Vec<(&str, f64)> = Vec::new();
        let tab_tops: Vec<(usize, f64)> = shown
            .iter()
            .map(|&i| {
                if let Some((name, _)) = sl::GROUPS.iter().find(|g| g.1 == i && !searching) {
                    group_names.push((name, tabs_h));
                    tabs_h += sl::GROUP_H;
                }
                tabs_h += TAB_H;
                (i, tabs_h - TAB_H)
            })
            .collect();
        self.tab_scroll.set_max(tabs_h - area.h, style);
        if self.tab != self.tab_shown {
            self.enter_from = if self.tab_shown < TABS.len() && self.tab < self.tab_shown { -1.0 } else { 1.0 };
            self.entered = std::time::Instant::now();
            self.section_in.clear();
            self.head_in.snap(0.0);
            self.head_in.set(1.0, (0.36, 0.78), style);
            self.row_glow = None;
            self.tab_shown = self.tab;
            if let Some((_, top)) = tab_tops.iter().find(|(i, _)| *i == self.tab) {
                self.tab_scroll.ensure_visible(*top, TAB_H, area.h);
            }
        }
        // Tabs with a setting changed since the window opened.
        let touched: Vec<usize> = if self.undo.is_empty() {
            Vec::new()
        } else {
            self.rows.iter().filter(|r| r.control.value(&self.config) != r.control.value(&self.baseline)).map(|r| r.tab).collect()
        };
        let tab_off = self.tab_scroll.pos();
        unsafe {
            cairo_save(cr);
            cairo_rectangle(cr, area.x, area.y, area.w, area.h);
            cairo_clip(cr);
        }
        for (name, top) in &group_names {
            draw_in_box(cr, &name.to_uppercase(), &TextStyle { family: &format!("{} Semi-Bold", p.family), px: 10.5, bold: false, color: (p.fg.0, p.fg.1, p.fg.2, 0.42) }, sx + 14.0, area.y - tab_off + top + 6.0, SIDEBAR_W - 28.0, sl::GROUP_H - 8.0, Align::Start);
        }
        // The selected tab's pill springs between tabs (drawn first, under the labels),
        // stretching with its speed.
        let tab_pill = match tab_tops.iter().find(|(i, _)| *i == self.tab && !searching) {
            Some((_, top)) => {
                let v = self.tab_y.get_or_insert_with(|| crate::ui::SpringValue::new(*top));
                if (v.target() - top).abs() > 1e-6 {
                    v.set(*top, crate::ui::SPRING_KNOB, style);
                }
                let stretch = (v.state().1.abs() / 90.0).min(16.0);
                let py = area.y - tab_off + v.animated(0.2) - stretch / 2.0 + 1.0;
                let ph = TAB_H - 2.0 + stretch;
                fill_rounded_rect(cr, sx + 4.0 + stretch / 8.0, py, SIDEBAR_W - 8.0 - stretch / 4.0, ph, 12.0, (p.fg.0, p.fg.1, p.fg.2, 0.88));
                Some((py, ph))
            }
            None => {
                self.tab_y = None;
                None
            }
        };
        for &(i, top) in &tab_tops {
            let name = TABS[i];
            let r = Rect { x: sx + 4.0, y: area.y - tab_off + top, w: SIDEBAR_W - 8.0, h: TAB_H };
            let sel = i == self.tab && !searching;
            let hv = self.hover_fade.level(Hit::Tab(i), self.hover == Some(Hit::Tab(i)) && !sel, style);
            if hv > 0.0 {
                fill_rounded_rect(cr, r.x, r.y + 1.0, r.w, r.h - 2.0, 12.0, (p.fg.0, p.fg.1, p.fg.2, 0.10 * hv));
            }
            let on = tab_pill.map_or(0.0, |(py, ph)| crate::ui::coverage(py, ph, r.y, r.h));
            let color = crate::ui::mix(p.fg, hex_to_rgba(&theme.inverse_primary, 1.0), on);
            let fam = if sel { format!("{} Semi-Bold", p.family) } else { p.family.clone() };
            // The icon leans in under the pointer and the pill.
            let lean = 3.0 * hv.max(on);
            let tint = crate::ui::mix((p.accent.0, p.accent.1, p.accent.2, 0.55 + 0.45 * hv), color, on);
            sl::icon(cr, i, r.x + 12.0 + lean, r.y + (r.h - 18.0) / 2.0, 18.0, tint);
            draw_in_box(cr, name, &TextStyle { family: &fam, px: 14.0, bold: false, color }, r.x + 42.0 + lean, r.y, r.w - 66.0, r.h, Align::Start);
            if touched.contains(&i) {
                fill_rounded_rect(cr, r.x + r.w - 18.0, r.y + r.h / 2.0 - 3.0, 6.0, 6.0, 3.0, crate::ui::mix(p.accent, color, on));
            }
            // Only the visible part of a tab takes clicks.
            let top = r.y.max(area.y);
            let bottom = (r.y + r.h).min(area.y + area.h);
            if bottom > top {
                self.hits.push((Hit::Tab(i), Rect { y: top, h: bottom - top, ..r }));
            }
        }
        unsafe { cairo_restore(cr) };
        if tabs_h > area.h {
            let thumb_h = (area.h * area.h / tabs_h).max(30.0);
            let thumb_y = area.y + (area.h - thumb_h) * (tab_off / (tabs_h - area.h)).clamp(0.0, 1.0);
            fill_rounded_rect(cr, area.x + area.w - 2.0, thumb_y, 3.0, thumb_h, 1.5, (p.fg.0, p.fg.1, p.fg.2, 0.3));
        }
    }

    // ── Input ─────────────────────────────────────────────────────────

    fn hit_at(&self, x: f64, y: f64) -> Option<Hit> {
        if let Some(h) = self.hits.iter().rev().find(|(_, r)| r.contains(x, y)).map(|(h, _)| *h) {
            return Some(h);
        }
        self.control_rects
            .iter()
            .find(|(i, r)| {
                // A slider's knob reaches past the track's ends by its radius.
                let k = if matches!(self.rows[*i].control, Control::Slider { .. }) { uikit::SLIDER_KNOB } else { 0.0 };
                Rect { x: r.x - k, y: r.y, w: r.w + 2.0 * k, h: r.h }.contains(x, y)
            })
            .map(|(i, _)| Hit::Control(*i))
    }

    /// Pointer motion; returns true if a redraw is needed.
    pub fn motion(&mut self, x: f64, y: f64, pressed: bool) -> bool {
        self.pointer = (x, y);
        if let Some(d) = self.pill_drag.as_mut() {
            d.pos = (x, y);
            d.moved |= (x - d.start.0).hypot(y - d.start.1) > 4.0;
            return true;
        }
        if let Some(d) = self.board.drag.as_mut() {
            d.pos = (x, y);
            d.moved |= (x - d.start.0).hypot(y - d.start.1) > 4.0;
            return true;
        }
        if let (Some(i), true) = (self.drag, pressed) {
            self.set_slider(i, x);
            return true;
        }
        if let Some((_, dd)) = self.combo.as_mut() {
            if dd.contains(x, y) {
                let h = dd.pick(x, y);
                if h != dd.hover {
                    dd.hover = h;
                    return true;
                }
                return false;
            }
        }
        let h = self.hit_at(x, y);
        let row = self.row_at(x, y, self.row_area);
        if h != self.hover || row != self.row_hover {
            self.hover = h;
            self.row_hover = row;
            return true;
        }
        false
    }

    /// What decides a row's picture; None while it must be drawn every frame (being typed in,
    /// dragged, its dropdown or description open).
    fn row_key(&self, i: usize, look: u64, r: Rect, style: &Style) -> Option<u64> {
        let of_row = |h: &Hit| matches!(h, Hit::Control(n) | Hit::Button(n, _) | Hit::Reset(n) | Hit::Browse(n) | Hit::Info(n) | Hit::Segment(n, _) if *n == i);
        let busy = self.editing.as_ref().is_some_and(|(n, _)| *n == i)
            || self.drag == Some(i)
            || self.combo.as_ref().is_some_and(|(n, _)| *n == i)
            || self.info == Some(i)
            || self.pill_drag.as_ref().is_some_and(|d| d.row == i)
            || (self.board.drag.is_some() && matches!(self.rows[i].control, Control::BarModules))
            || self.pulses.get(&i).is_some_and(|v| !v.settled(0.004));
        if busy {
            return None;
        }
        let control = &self.rows[i].control;
        // These show more than their own setting.
        let special = matches!(control, Control::Preview(_) | Control::WidgetStyles | Control::BarStyles | Control::BarModules | Control::Pills { .. } | Control::Calendars);
        let bg = [style.card_bg.0, style.card_bg.1, style.card_bg.2, style.card_bg.3, style.dim_opacity].map(f64::to_bits);
        let clock = matches!(control, Control::WidgetStyles).then(|| preview_clock(selected_widget())).flatten();
        let focused = self.focus_visible && self.focus.as_ref().is_some_and(of_row);
        Some(layers::key((
            (look, [r.x, r.w, r.h].map(f64::to_bits), self.epoch),
            (control.value(&self.config), self.hover.filter(of_row), self.row_hover == Some(i), self.pressed.filter(of_row), focused),
            (special.then_some((self.drag_epoch, bg)), clock),
        )))
    }

    /// The row at a point of the list `area`; the dropdown's or the dragged slider's row while
    /// there is one.
    fn row_at(&self, x: f64, y: f64, area: Rect) -> Option<usize> {
        if let Some(i) = self.drag.or(self.combo.as_ref().map(|(i, _)| *i)) {
            return Some(i);
        }
        if !area.contains(x, y) {
            return None;
        }
        self.row_rects.iter().find(|(_, r)| r.contains(x, y)).map(|(i, _)| *i)
    }

    /// The pointer left the card; true if a redraw is needed.
    pub fn leave(&mut self) -> bool {
        self.pointer = (-1.0, -1.0);
        self.hover = None;
        self.row_hover.take().is_some()
    }

    pub fn release(&mut self) -> bool {
        self.epoch += 1;
        let held = self.pressed.take().is_some();
        if let Some(d) = self.pill_drag.take() {
            if !d.moved {
                // A click turns it on or off.
                self.toggle_pill(d.row, d.b);
            } else if let Control::Pills { options, get, set } = self.rows[d.row].control {
                let others: Vec<Rect> = self.pills.iter().filter(|(row, k, _)| *row == d.row && *k != d.b).map(|(_, _, r)| *r).collect();
                let on = get(&self.config);
                let after_on = pills_after_move(&options(&self.config), &on, d.b, pill_slot(&others, d.pos));
                if after_on != on {
                    let before = self.config.clone();
                    let mut after = before.clone();
                    set(&mut after, after_on);
                    self.change(before, after);
                }
            }
            return true;
        }
        if let Some(d) = self.board.drag.take() {
            let before = self.config.clone();
            let mut after = before.clone();
            if !d.moved {
                // A click turns the module on (at the end of the right section) or off.
                let target = if after.bar.section_of(&d.id).is_some() { None } else { Some((2, usize::MAX)) };
                after.bar.place(&d.id, target);
            } else if let Some(target) = self.board.target(d.pos, &d.id) {
                after.bar.place(&d.id, target);
            }
            if after.bar != before.bar {
                self.change(before, after);
            }
            return true;
        }
        if self.drag.take().is_none() {
            return held;
        }
        if let Some(before) = self.drag_start.take() {
            let after = self.config.clone();
            self.change(before, after);
        }
        true
    }

    pub fn scroll(&mut self, x: f64, y: f64, delta: f64) -> bool {
        if let Some((_, dd)) = self.combo.as_mut() {
            if dd.contains(x, y) {
                dd.scroll_by(delta);
                return true;
            }
        }
        if self.pane.contains(x, y) {
            self.combo = None;
            self.info = None;
            return self.scroll.by(delta);
        }
        if self.tab_area.contains(x, y) {
            return self.tab_scroll.by(delta);
        }
        false
    }

    fn set_slider(&mut self, i: usize, x: f64) {
        self.drag_epoch += 1;
        let Some((_, r)) = self.control_rects.iter().find(|(k, _)| *k == i).copied() else { return };
        if let Control::Slider { min, max, step, set, .. } = &self.rows[i].control {
            let t = uikit::slider_value(r, x);
            let v = ((min + (max - min) * t) / step).round() * step;
            set(&mut self.config, v.clamp(*min, *max));
        }
    }

    fn commit_edit(&mut self) {
        if let Some((i, q)) = self.editing.take() {
            if let Control::Text { set, .. } = &self.rows[i].control {
                let mut after = self.config.clone();
                if set(&mut after, &q.text) {
                    self.invalid = None;
                    let before = self.config.clone();
                    self.change(before, after);
                    if self.rows[i].title == "Wallpaper Directory" {
                        let dir = expand_home(&self.config.wallpaper_dir);
                        if !dir.is_dir() {
                            self.message = Some((format!("{} does not exist yet", dir.display()), false));
                        }
                    }
                } else {
                    self.invalid = Some(i);
                    self.message = Some((format!("Invalid value for \"{}\"", self.rows[i].title), false));
                }
            }
        }
    }

    pub fn press(&mut self, x: f64, y: f64) -> Effect {
        self.epoch += 1;
        // An open (i) popover: a click inside it keeps it, any other click closes it (and still
        // does what it does; its own (i) only closes it).
        if let Some(open) = self.info {
            if self.info_rect.is_some_and(|r| r.contains(x, y)) {
                return Effect::Redraw;
            }
            self.info = None;
            if self.hit_at(x, y) == Some(Hit::Info(open)) {
                return Effect::Redraw;
            }
        }
        // An open dropdown takes the click first.
        if let Some((ci, dd)) = self.combo.as_ref() {
            let ci = *ci;
            if dd.contains(x, y) {
                if let Some(idx) = dd.pick(x, y) {
                    self.pick_option(ci, idx);
                    self.combo = None;
                }
                return Effect::Redraw;
            }
            self.combo = None;
            if self.hit_at(x, y) == Some(Hit::Control(ci)) {
                return Effect::Redraw; // clicking the combo again closes it
            }
        }
        if self.editing.as_ref().map(|(i, _)| self.hit_at(x, y) != Some(Hit::Control(*i))).unwrap_or(false) {
            self.commit_edit();
        }
        self.search_focus = false;
        self.focus_visible = false;
        if let Some(chip) = self.board.chips.iter().find(|c| c.rect.contains(x, y)) {
            self.board.drag = Some(ChipDrag { id: chip.id.clone(), start: (x, y), pos: (x, y), offset: (x - chip.rect.x, y - chip.rect.y), size: (chip.rect.w, chip.rect.h), moved: false });
            return Effect::Redraw;
        }
        let Some(hit) = self.hit_at(x, y) else { return Effect::Redraw };
        self.pressed = Some(hit);
        if matches!(hit, Hit::Control(_) | Hit::Button(..) | Hit::Browse(_)) {
            self.focus = Some(hit);
        }
        match hit {
            Hit::Search => {
                self.search_focus = true;
                if let Some(p) = self.last_palette.clone() {
                    let r = self.search_rect;
                    let ci = uikit::caret_index_at(&self.search.text, self.search.caret(), &search_style(&p, p.fg), r.x + 34.0, r.w - 46.0, x);
                    self.search.set_caret(ci);
                }
            }
            Hit::Tab(t) => {
                self.info = None;
                self.tab = t;
                self.search.clear();
                self.scroll.reset(0.0);
                self.focus = None;
            }
            Hit::Close => return self.request_close(),
            Hit::Reset(i) => {
                self.editing = None;
                self.invalid = None;
                let before = self.config.clone();
                let mut after = before.clone();
                self.rows[i].control.copy_value(&self.baseline, &mut after);
                self.change(before, after);
                self.message = Some((format!("\u{201C}{}\u{201D} reverted", self.rows[i].title), true));
            }
            Hit::Segment(i, k) => {
                self.focus = Some(Hit::Control(i));
                self.pick_option(i, k);
            }
            Hit::Browse(i) => self.browse(i),
            Hit::Info(i) => {
                self.combo = None;
                self.info = Some(i);
            }
            Hit::Undo => self.undo(),
            Hit::Redo => self.redo(),
            Hit::Button(i, b) => {
                if let Control::Buttons(btns) = &self.rows[i].control {
                    let action = btns[b].1;
                    return self.run_action(action);
                }
                if matches!(self.rows[i].control, Control::Calendars) {
                    self.cals.press(b);
                    return Effect::Redraw;
                }
                if matches!(self.rows[i].control, Control::WidgetStyles) {
                    self.pick_widget_style(b);
                    return Effect::Redraw;
                }
                if matches!(self.rows[i].control, Control::BarStyles) {
                    self.pick_bar_style(b);
                    return Effect::Redraw;
                }
                // Pills toggle on release, unless dragged to a new place.
                if let Some(r) = self.pills.iter().find(|(row, k, _)| *row == i && *k == b).map(|(_, _, r)| *r) {
                    self.pill_drag = Some(PillDrag { row: i, b, start: (x, y), pos: (x, y), offset: (x - r.x, y - r.y), size: (r.w, r.h), moved: false });
                }
            }
            Hit::Control(i) => match &self.rows[i].control {
                Control::Switch(get, set) => {
                    let mut after = self.config.clone();
                    set(&mut after, !get(&self.config));
                    let before = self.config.clone();
                    self.change(before, after);
                }
                Control::Slider { .. } => {
                    self.drag = Some(i);
                    self.drag_start = Some(self.config.clone());
                    self.set_slider(i, x);
                }
                Control::Text { get, .. } => {
                    if self.editing.as_ref().map(|(e, _)| *e != i).unwrap_or(true) {
                        self.editing = Some((i, crate::launcher::Query::with_text(&get(&self.config))));
                    }
                    // The caret goes where the field was clicked.
                    let rect = self.control_rects.iter().find(|(k, _)| *k == i).map(|(_, r)| *r);
                    if let (Some(r), Some(p), Some((_, q))) = (rect, self.last_palette.clone(), self.editing.as_mut()) {
                        let ci = uikit::field_index_at(r, &q.text, q.caret(), &p, x);
                        q.set_caret(ci);
                    }
                }
                Control::Combo { .. } if self.segments.contains_key(&i) => {}
                Control::Combo { .. } => self.combo = Some((i, Dropdown::default())),
                Control::Buttons(_) | Control::Pills { .. } | Control::BarModules | Control::Calendars | Control::WidgetStyles | Control::BarStyles | Control::Heading | Control::Note | Control::Preview(_) => {}
            },
        }
        Effect::Redraw
    }

    /// Esc / close button: close an open dropdown or edit first, else the window.
    /// Every change is already saved, so closing never asks.
    pub fn request_close(&mut self) -> Effect {
        if self.combo.take().is_some() {
            return Effect::Redraw;
        }
        if self.editing.take().is_some() {
            self.invalid = None;
            return Effect::Redraw;
        }
        self.release();
        Effect::Close
    }

    /// Keyboard input. `special`: evdev-style code of a non-text key (Esc 1, Backspace 14,
    /// Tab 15, Enter 28, arrows, paging) or 0; `typed`: the character for text keys
    /// (with `ctrl`, the plain letter of the shortcut).
    pub fn key(&mut self, special: u32, typed: Option<char>, shift: bool, ctrl: bool) -> Effect {
        self.epoch += 1;
        const ESC: u32 = 1;
        const BACKSPACE: u32 = 14;
        const TAB: u32 = 15;
        const ENTER: u32 = 28;
        const HOME: u32 = 102;
        const UP: u32 = 103;
        const PGUP: u32 = 104;
        const LEFT: u32 = 105;
        const RIGHT: u32 = 106;
        const END: u32 = 107;
        const DOWN: u32 = 108;
        const PGDN: u32 = 109;

        if special == ESC && self.info.take().is_some() {
            return Effect::Redraw;
        }
        // F1: the focused row's description (its (i) popover).
        const F1: u32 = 59;
        if special == F1 {
            let row = match self.focus {
                Some(Hit::Control(i)) | Some(Hit::Button(i, _)) | Some(Hit::Browse(i)) => Some(i),
                _ => None,
            };
            self.info = match (row, self.info) {
                (Some(i), Some(open)) if i == open => None,
                (Some(i), _) if !row_info(&self.rows[i]).is_empty() => Some(i),
                _ => None,
            };
            return Effect::Redraw;
        }
        if special == ESC {
            if self.combo.is_none() && self.editing.is_none() && !self.search.text.is_empty() {
                self.search.clear();
                self.search_focus = false;
                self.scroll.reset(0.0);
                return Effect::Redraw;
            }
            return self.request_close();
        }
        // Shortcuts: Ctrl+Z undo, Ctrl+Y / Ctrl+Shift+Z redo, Ctrl+F search, Ctrl+S save
        // (every change is already saved; this commits a field being edited),
        // Ctrl+PageUp/PageDown switch tabs.
        if ctrl {
            match typed {
                Some('z') if self.editing.is_none() => {
                    self.combo = None;
                    if shift { self.redo() } else { self.undo() }
                }
                Some('y') if self.editing.is_none() => {
                    self.combo = None;
                    self.redo();
                }
                Some('f') => {
                    self.commit_edit();
                    self.combo = None;
                    self.search_focus = true;
                    self.focus_visible = false;
                }
                Some('s') => {
                    self.commit_edit();
                    if self.invalid.is_none() {
                        self.message = Some(("All changes saved".into(), true));
                    }
                }
                // Other Ctrl+letters (Ctrl+V paste, Ctrl+U clear) belong to the field being
                // typed in: a setting, the search or a dropdown's filter.
                Some(_) if self.editing.is_some() || self.search_focus || self.combo.is_some() => {}
                Some(_) => return Effect::None,
                None => {}
            }
            if matches!(typed, Some('z' | 'y') if self.editing.is_none()) || matches!(typed, Some('f' | 's')) {
                return Effect::Redraw;
            }
        }
        if typed.is_some_and(|c| c.is_control()) {
            return Effect::None;
        }
        if ctrl && (special == PGUP || special == PGDN) {
            self.commit_edit();
            self.combo = None;
            self.search.clear();
            self.tab = if special == PGDN { (self.tab + 1) % TABS.len() } else { (self.tab + TABS.len() - 1) % TABS.len() };
            self.scroll.reset(0.0);
            self.focus = None;
            return Effect::Redraw;
        }

        // Open dropdown: arrows move, Enter picks, typing filters.
        if let Some((ci, dd)) = self.combo.as_mut() {
            let ci = *ci;
            let Control::Combo { options, .. } = &self.rows[ci].control else { return Effect::None };
            let labels: Vec<String> = options(&self.config).into_iter().map(|(l, _)| l).collect();
            match special {
                UP => dd.step(&labels, -1),
                DOWN => dd.step(&labels, 1),
                PGUP => dd.step(&labels, -8),
                PGDN => dd.step(&labels, 8),
                ENTER => {
                    if let Some(idx) = dd.current(&labels) {
                        self.pick_option(ci, idx);
                    }
                    self.combo = None;
                }
                TAB => self.combo = None,
                _ => return if dd.key(special, typed, ctrl) { Effect::Redraw } else { Effect::None },
            }
            return Effect::Redraw;
        }

        if let Some((_, q)) = self.editing.as_mut() {
            match special {
                ENTER => self.commit_edit(),
                TAB => {
                    self.commit_edit();
                    self.move_focus(if shift { -1 } else { 1 });
                }
                // Arrows, Home/End, Delete, Ctrl+Backspace move and edit inside the text.
                _ => {
                    if q.key(special, typed, ctrl).is_none() {
                        return Effect::None;
                    }
                }
            }
            return Effect::Redraw;
        }

        if self.search_focus {
            match (special, typed) {
                (DOWN | TAB | ENTER, _) => {
                    self.search_focus = false;
                    self.focus = None;
                    self.move_focus(1);
                }
                _ => match self.search.key(special, typed, ctrl) {
                    Some(true) => self.scroll.reset(0.0),
                    Some(false) => {}
                    None => return Effect::None,
                },
            }
            return Effect::Redraw;
        }

        // Navigating the rows.
        match (special, typed) {
            (TAB, _) => self.move_focus(if shift { -1 } else { 1 }),
            (DOWN, _) => self.move_focus(1),
            (UP, _) => {
                if self.focus_order.first() == self.focus.as_ref() {
                    self.focus = None;
                    self.search_focus = true;
                } else {
                    self.move_focus(-1);
                }
            }
            (LEFT | RIGHT, _) => {
                let dir = if special == RIGHT { 1 } else { -1 };
                match self.focus {
                    Some(Hit::Control(i)) => {
                        if let Control::Slider { min, max, step, get, set, .. } = self.rows[i].control {
                            let mut after = self.config.clone();
                            let v = (get(&self.config) + step * dir as f64).clamp(min, max);
                            set(&mut after, v);
                            let before = self.config.clone();
                            self.change(before, after);
                        } else if self.segments.contains_key(&i) {
                            self.step_segment(i, dir, false);
                        } else if let Control::Switch(get, set) = self.rows[i].control {
                            if get(&self.config) != (dir > 0) {
                                let mut after = self.config.clone();
                                set(&mut after, dir > 0);
                                let before = self.config.clone();
                                self.change(before, after);
                            }
                        }
                    }
                    Some(Hit::Button(..)) => self.move_focus(dir),
                    _ => self.move_focus(dir),
                }
                self.focus_visible = true;
            }
            (ENTER, _) | (_, Some(' ')) if self.focus.is_some() => return self.activate(),
            (PGUP | PGDN, _) => {
                let page = (self.pane.h - 160.0).max(100.0);
                self.scroll.to(self.scroll.target() + if special == PGDN { page } else { -page });
            }
            (HOME, _) => {
                self.focus = None;
                self.move_focus(1);
            }
            (END, _) => {
                self.focus = None;
                self.move_focus(-1);
            }
            (BACKSPACE, _) if !self.search.text.is_empty() => {
                self.search.set_caret(usize::MAX);
                self.search.key(BACKSPACE, None, ctrl);
                self.search_focus = true;
            }
            // Typing anywhere else goes to the search box (like the QML window).
            (_, Some(c)) if c != ' ' && !ctrl => {
                self.search_focus = true;
                self.focus_visible = false;
                self.search.set_caret(usize::MAX);
                self.search.key(0, Some(c), false);
                self.scroll.reset(0.0);
            }
            _ => return Effect::None,
        }
        Effect::Redraw
    }

    /// Move keyboard focus `delta` steps through the focusable controls, wrapping.
    fn move_focus(&mut self, delta: i32) {
        let n = self.focus_order.len() as i32;
        if n == 0 {
            self.focus = None;
            return;
        }
        let pos = self.focus.and_then(|f| self.focus_order.iter().position(|&h| h == f));
        let k = match pos {
            Some(p) => (p as i32 + delta).rem_euclid(n),
            None if delta > 0 => 0,
            None => n - 1,
        };
        self.focus = Some(self.focus_order[k as usize]);
        self.focus_visible = true;
        self.scroll_to_focus = true;
    }

    /// Turn pill `b` of row `i` on (after the others that are on) or off.
    fn toggle_pill(&mut self, i: usize, b: usize) {
        let Control::Pills { options, get, set } = self.rows[i].control else { return };
        let mut on = get(&self.config);
        let Some(v) = options(&self.config).get(b).map(|o| o.1.clone()) else { return };
        match on.iter().position(|x| *x == v) {
            Some(k) => {
                on.remove(k);
            }
            None => on.push(v),
        }
        let before = self.config.clone();
        let mut after = before.clone();
        set(&mut after, on);
        self.change(before, after);
    }

    /// Enter / Space on the focused control.
    fn activate(&mut self) -> Effect {
        match self.focus {
            Some(Hit::Browse(i)) => self.browse(i),
            Some(Hit::Button(i, b)) => {
                if let Control::Buttons(btns) = self.rows[i].control {
                    return self.run_action(btns[b].1);
                }
                if matches!(self.rows[i].control, Control::Calendars) {
                    self.cals.press(b);
                    return Effect::Redraw;
                }
                if matches!(self.rows[i].control, Control::WidgetStyles) {
                    self.pick_widget_style(b);
                    return Effect::Redraw;
                }
                if matches!(self.rows[i].control, Control::BarStyles) {
                    self.pick_bar_style(b);
                    return Effect::Redraw;
                }
                self.toggle_pill(i, b);
            }
            Some(Hit::Control(i)) => match &self.rows[i].control {
                Control::Switch(get, set) => {
                    let mut after = self.config.clone();
                    set(&mut after, !get(&self.config));
                    let before = self.config.clone();
                    self.change(before, after);
                }
                Control::Text { get, .. } => self.editing = Some((i, crate::launcher::Query::with_text(&get(&self.config)))),
                Control::Combo { .. } if self.segments.contains_key(&i) => self.step_segment(i, 1, true),
                Control::Combo { options, get, .. } => {
                    let cur = get(&self.config);
                    let dd = Dropdown { hover: options(&self.config).iter().position(|(_, v)| *v == cur), ..Dropdown::default() };
                    self.combo = Some((i, dd));
                }
                Control::Slider { .. } | Control::Buttons(_) | Control::Pills { .. } | Control::BarModules | Control::Calendars | Control::WidgetStyles | Control::BarStyles | Control::Heading | Control::Note | Control::Preview(_) => {}
            },
            _ => {}
        }
        Effect::Redraw
    }

    /// Open the system folder picker for a path row. The window is lowered below normal
    /// windows while the dialog is up (it would otherwise open underneath the overlay).
    fn browse(&mut self, i: usize) {
        if self.picking.is_some() {
            return;
        }
        let Control::Text { get, .. } = self.rows[i].control else { return };
        self.commit_edit();
        self.combo = None;
        let start = expand_home(&get(&self.config));
        let title = format!("Choose {}", self.rows[i].title);
        let tx = self.pick_tx.clone();
        let w = self.waker.clone();
        self.picking = Some(i);
        self.layer_request = Some(true);
        std::thread::spawn(move || {
            let _ = tx.send(crate::portal::pick_folder(&title, Some(&start)));
            w.wake();
        });
    }

    /// Ask for the video to play as the wallpaper. Cancelling leaves everything as it was.
    fn choose_video(&mut self, row: usize) {
        if self.picking.is_some() {
            return;
        }
        self.commit_edit();
        self.combo = None;
        let current = expand_home(&self.config.wallpaper_video);
        let start = current.parent().map(|p| p.to_path_buf()).filter(|p| p.is_dir()).unwrap_or_else(|| expand_home("~/Videos"));
        let tx = self.pick_tx.clone();
        let w = self.waker.clone();
        self.picking = Some(row);
        self.layer_request = Some(true);
        std::thread::spawn(move || {
            let _ = tx.send(crate::portal::pick_video("Choose Video Wallpaper", Some(&start)));
            w.wake();
        });
    }

    /// The still, palette and greeter copy follow the video wallpaper, off the UI thread.
    fn video_follow_up(&self, before: &Config, after: &Config) {
        let (was, now) = (before.video_wallpaper(), after.video_wallpaper());
        if was == now {
            return;
        }
        let (scheme, mode, daemon, tx, w) = (after.matugen_scheme.clone(), after.matugen_mode.clone(), after.wallpaper_daemon.clone(), self.bg_tx.clone(), self.waker.clone());
        std::thread::spawn(move || {
            let result = match &now {
                Some(video) => prism_common::wallpaper::set_video_wallpaper(video, Some(&scheme), Some(&mode)),
                None => prism_common::wallpaper::restore_still_wallpaper(&daemon, Some(&scheme), Some(&mode)),
            };
            if let Err(e) = result {
                let _ = tx.send((format!("Video wallpaper: {e}"), false));
                w.wake();
            }
        });
    }

    /// Ask for a sound file to add to the list of notification sounds.
    fn add_sound(&mut self, row: usize) {
        if self.picking.is_some() {
            return;
        }
        self.commit_edit();
        self.combo = None;
        let current = expand_home(&self.config.notification_sound_file);
        let start = current.parent().map(|p| p.to_path_buf()).filter(|p| p.is_dir()).unwrap_or_else(|| expand_home("~/Music"));
        let tx = self.pick_tx.clone();
        let w = self.waker.clone();
        self.picking = Some(row);
        self.layer_request = Some(true);
        std::thread::spawn(move || {
            let _ = tx.send(crate::portal::pick_audio("Add Notification Sound", Some(&start)));
            w.wake();
        });
    }

    /// True while the window is hidden for a polkit dialog.
    pub fn hidden(&self) -> bool {
        self.hidden
    }

    /// Some(true): lower the window for a dialog; Some(false): restore it.
    pub fn take_layer_request(&mut self) -> Option<bool> {
        self.layer_request.take()
    }

    /// How many of `n` style tiles to draw in this frame.
    fn next_tile(&mut self, of: &str, n: usize) -> usize {
        // The first of them once the tab has come to rest.
        if !self.tiles_shown.contains_key(of) && self.tab_since.elapsed() < previews::ENTER_TIME {
            crate::ui::keep_animating();
            return 0;
        }
        let shown = self.tiles_shown.entry(of.to_string()).or_default();
        if *shown < n {
            *shown += 1;
            crate::ui::keep_animating();
        }
        *shown
    }

    /// Settings > Widgets: one tile per style of the chosen widget, drawn by the desktop's own
    /// drawing code with sample data and scaled to fit; the widget's current style is ringed.
    #[allow(clippy::too_many_arguments)]
    fn draw_widget_styles(&mut self, cr: *mut Cairo, area: Rect, row: usize, draft: &Config, style: &Style, theme: &Theme, p: &Palette) {
        let id = selected_widget();
        let list = styles::styles(id);
        let base = id.cfg(&draft.desktop_layout).clone();
        let current = list.iter().position(|(_, v)| *v == base.style).unwrap_or(0);
        self.preview_drawn = preview_clock(id);
        let tiles = self.next_tile(&format!("{id:?}"), list.len());
        let look = crate::desktop::widgets::Look::new(style, theme);
        let backdrop = hex_to_rgba(&theme.background, 0.55);
        let tile_w = (area.w - STYLE_GAP * (STYLE_COLS - 1) as f64) / STYLE_COLS as f64;
        for (k, (label, value)) in list.iter().enumerate() {
            let tile = Rect { x: area.x + (k % STYLE_COLS) as f64 * (tile_w + STYLE_GAP), y: area.y + (k / STYLE_COLS) as f64 * (STYLE_TILE_H + STYLE_GAP), w: tile_w, h: STYLE_TILE_H };
            let hit = Hit::Button(row, k);
            let hov = self.hover_fade.level(hit, self.hover == Some(hit), style);
            let on = k == current;
            fill_rounded_rect(cr, tile.x, tile.y, tile.w, tile.h, 14.0, (p.fg.0, p.fg.1, p.fg.2, 0.05 + 0.05 * hov));
            // The preview sits on a dark well standing in for the wallpaper.
            let well = Rect { x: tile.x + 8.0, y: tile.y + 8.0, w: tile.w - 16.0, h: tile.h - 8.0 - STYLE_LABEL_H };
            fill_rounded_rect(cr, well.x, well.y, well.w, well.h, 10.0, backdrop);
            let (pw, ph) = styles::preview_size(id, value);
            let scale = ((well.w - 20.0) / pw).min((well.h - 20.0) / ph);
            unsafe {
                cairo_save(cr);
                cairo_translate(cr, well.x + (well.w - pw * scale) / 2.0, well.y + (well.h - ph * scale) / 2.0);
                cairo_scale(cr, scale, scale);
                if k < tiles {
                    styles::draw_preview(cr, id, value, &base, &look);
                }
                cairo_restore(cr);
            }
            let lc = if on { p.accent } else { (p.fg.0, p.fg.1, p.fg.2, 0.75 + 0.25 * hov) };
            draw_in_box(cr, label, &TextStyle { family: &p.family, px: 13.0, bold: on, color: lc }, tile.x, tile.y + tile.h - STYLE_LABEL_H, tile.w, STYLE_LABEL_H - 4.0, Align::Center);
            if on {
                stroke_rounded_rect(cr, tile.x + 1.0, tile.y + 1.0, tile.w - 2.0, tile.h - 2.0, 13.0, p.accent, 2.0);
            }
            self.hits.push((hit, tile));
        }
    }

    /// Settings > Bar: one strip per bar style, drawn by the bar's own code with sample data
    /// and scaled to the row's width; the current style is ringed.
    #[allow(clippy::too_many_arguments)]
    fn draw_bar_styles(&mut self, cr: *mut Cairo, area: Rect, row: usize, draft: &Config, style: &Style, theme: &Theme, p: &Palette) {
        let current = draft.bar.style_id();
        let tiles = self.next_tile("bar", bar::STYLES.len());
        let look = crate::desktop::widgets::Look::new(style, theme);
        let backdrop = hex_to_rgba(&theme.background, 0.55);
        let tile_h = bar_tile_h(area.w);
        self.bar_previews.resize_with(bar::STYLES.len(), Default::default);
        for (k, (label, value)) in bar::STYLES.iter().enumerate() {
            let tile = Rect { x: area.x, y: area.y + k as f64 * (tile_h + STYLE_GAP), w: area.w, h: tile_h };
            let hit = Hit::Button(row, k);
            let hov = self.hover_fade.level(hit, self.hover == Some(hit), style);
            let on = *value == current;
            fill_rounded_rect(cr, tile.x, tile.y, tile.w, tile.h, 14.0, (p.fg.0, p.fg.1, p.fg.2, 0.05 + 0.05 * hov));
            let well = Rect { x: tile.x + 8.0, y: tile.y + 8.0, w: tile.w - 16.0, h: tile.h - 8.0 - STYLE_LABEL_H };
            fill_rounded_rect(cr, well.x, well.y, well.w, well.h, 10.0, backdrop);
            let scale = (well.w - 20.0) / BAR_PREVIEW_W;
            unsafe {
                cairo_save(cr);
                cairo_translate(cr, well.x + 10.0, well.y + (well.h - BAR_PREVIEW_T * scale) / 2.0);
                cairo_scale(cr, scale, scale);
                if k < tiles {
                    bar::draw_preview(cr, BAR_PREVIEW_W, BAR_PREVIEW_T, &draft.bar, value, &look, style, &mut self.bar_previews[k]);
                }
                cairo_restore(cr);
            }
            let lc = if on { p.accent } else { (p.fg.0, p.fg.1, p.fg.2, 0.75 + 0.25 * hov) };
            draw_in_box(cr, label, &TextStyle { family: &p.family, px: 13.0, bold: on, color: lc }, tile.x, tile.y + tile.h - STYLE_LABEL_H, tile.w, STYLE_LABEL_H - 4.0, Align::Center);
            if on {
                stroke_rounded_rect(cr, tile.x + 1.0, tile.y + 1.0, tile.w - 2.0, tile.h - 2.0, 13.0, p.accent, 2.0);
            }
            self.hits.push((hit, tile));
        }
    }

    /// Settings > Bar: give the bar style `k` of the list.
    fn pick_bar_style(&mut self, k: usize) {
        let Some((_, v)) = bar::STYLES.get(k).copied() else { return };
        let before = self.config.clone();
        let mut after = before.clone();
        after.bar.set_style(v);
        self.change(before, after);
    }

    /// Settings > Widgets: give the chosen widget style `k` of its list.
    fn pick_widget_style(&mut self, k: usize) {
        let id = selected_widget();
        let Some((_, v)) = styles::styles(id).get(k).copied() else { return };
        let before = self.config.clone();
        let mut after = before.clone();
        id.cfg_mut(&mut after.desktop_layout).style = v.to_string();
        self.change(before, after);
    }

    /// Choose the option next to the chosen one of a row drawn as segments.
    fn step_segment(&mut self, row: usize, dir: i32, wrap: bool) {
        let Control::Combo { options, get, .. } = &self.rows[row].control else { return };
        let opts = options(&self.config);
        let cur = get(&self.config);
        let Some(at) = opts.iter().position(|(_, v)| *v == cur) else { return };
        let n = opts.len() as i32;
        let to = at as i32 + dir;
        let to = if wrap { to.rem_euclid(n) } else { to.clamp(0, n - 1) };
        if to != at as i32 {
            self.pick_option(row, to as usize);
        }
    }

    /// Light up the rows whose setting differs between two configs.
    fn pulse(&mut self, before: &Config, after: &Config) {
        for (i, r) in self.rows.iter().enumerate() {
            if r.control.value(before) != r.control.value(after) {
                let mut v = SpringValue::new(1.0);
                v.set_scaled(0.0, (0.9, 1.0), self.time_scale);
                self.pulses.insert(i, v);
            }
        }
        self.pulses.retain(|_, v| !v.settled(0.004));
    }

    fn pick_option(&mut self, row: usize, idx: usize) {
        if let Control::Combo { options, set, .. } = &self.rows[row].control {
            if let Some((_, v)) = options(&self.config).get(idx) {
                if v == ADD_SOUND {
                    return self.add_sound(row);
                }
                // A video wallpaper starts with choosing the video.
                if self.rows[row].title == WALLPAPER_DAEMON_ROW && v == "prism-video" && self.config.wallpaper_daemon != "prism-video" {
                    return self.choose_video(row);
                }
                let mut after = self.config.clone();
                set(&mut after, v);
                let before = self.config.clone();
                if self.segments.contains_key(&row) && self.rows[row].control.value(&before) == self.rows[row].control.value(&after) {
                    return; // the segment already chosen
                }
                self.change(before, after);
            }
        }
    }

    // ── Changes, undo & actions ───────────────────────────────────────

    /// Apply one user change: persist it, record it for undo, run follow-up work.
    /// Use Prism's Keyring changed: switch on a thread (crate::keyring_switch); when it fails or
    /// is cancelled the switch goes back to what is in effect.
    fn prism_keyring_follow_up(&mut self, on: bool) {
        let (tx, waker) = (self.bg_tx.clone(), self.waker.clone());
        self.message = Some((if on { "Switching to Prism's keyring\u{2026}" } else { "Switching back from Prism's keyring\u{2026}" }.into(), true));
        std::thread::spawn(move || {
            let result = if on { crate::keyring_switch::on() } else { crate::keyring_switch::off() };
            let msg = match result {
                Ok(m) => (m, true),
                Err(e) => (e, false),
            };
            let own = prism_secret::setup::is_on();
            let mut c = prism_common::Config::load();
            if c.prism_keyring != own || c.keyring_unlock_at_login != prism_common::keyring::greeter_unlocks() {
                c.prism_keyring = own;
                c.keyring_unlock_at_login = prism_common::keyring::greeter_unlocks();
                let _ = c.save();
                RELOAD_CONFIG.store(true, std::sync::atomic::Ordering::SeqCst);
            }
            let _ = tx.send(msg);
            waker.wake();
        });
    }

    /// Unlock Keyring at Login changed: rename the keyring (on) and edit greetd's PAM service
    /// through pkexec, on a thread. When that fails or is cancelled the switch goes back.
    fn keyring_login_follow_up(&mut self, on: bool) {
        use prism_common::keyring;
        let (tx, waker) = (self.bg_tx.clone(), self.waker.clone());
        self.message = Some((if on { "Setting up the keyring for login\u{2026}" } else { "Removing the keyring from login\u{2026}" }.into(), true));
        std::thread::spawn(move || {
            let result = (|| -> Result<String, String> {
                let mut note = String::new();
                let mut restarted = false;
                // Prism's keyring is unlocked by pam_prism_keyring; renaming is gnome-keyring's.
                let prism = prism_secret::setup::is_on() && keyring::prism_pam_installed();
                if on && !prism {
                    if let Some(backup) = keyring::make_login_default()? {
                        restarted = true;
                        note = format!(" Your keyring is now the login keyring (backup: {}).", backup.display());
                    }
                }
                keyring::set_greeter_unlocks(on)?;
                if restarted {
                    // The daemon restarted, so the keyring is locked: unlock it now (prompt).
                    let _ = keyring::unlock();
                }
                Ok(if on && prism {
                    "The greeter now unlocks Prism's keyring at login.".into()
                } else if on {
                    format!("The greeter now unlocks your keyring at login.{note} It needs your keyring password to be your login password.")
                } else {
                    "The greeter no longer unlocks your keyring.".into()
                })
            })();
            let msg = match result {
                Ok(m) => (m, true),
                Err(e) => {
                    // Put the switch back to what the system does.
                    let mut c = prism_common::Config::load();
                    c.keyring_unlock_at_login = keyring::greeter_unlocks();
                    let _ = c.save();
                    RELOAD_CONFIG.store(true, std::sync::atomic::Ordering::SeqCst);
                    (format!("Unlock Keyring at Login: {e}"), false)
                }
            };
            let _ = tx.send(msg);
            waker.wake();
        });
    }

    fn change(&mut self, before: Config, after: Config) {
        if self.commit(&before, &after) {
            self.pulse(&before, &after);
            self.undo.push(before);
            self.undo.truncate_front(UNDO_LIMIT);
            self.redo.clear();
        }
    }

    fn undo(&mut self) {
        self.commit_edit();
        if let Some(prev) = self.undo.pop() {
            let cur = self.config.clone();
            if self.commit(&cur, &prev) {
                self.pulse(&cur, &prev);
                self.redo.push(cur);
                self.message = Some(("Undone".into(), true));
            } else {
                self.undo.push(prev);
            }
        }
    }

    fn redo(&mut self) {
        self.commit_edit();
        if let Some(next) = self.redo.pop() {
            let cur = self.config.clone();
            if self.commit(&cur, &next) {
                self.pulse(&cur, &next);
                self.undo.push(cur);
                self.message = Some(("Redone".into(), true));
            } else {
                self.redo.push(next);
            }
        }
    }

    /// Write the fields that differ between `before` and `after` into config.json, keeping
    /// everything else as it is on disk. Updates `self.config` to the merged result.
    /// False if nothing changed or the write failed.
    fn commit(&mut self, before: &Config, after: &Config) -> bool {
        let (Ok(b), Ok(a)) = (serde_json::to_value(before), serde_json::to_value(after)) else { return false };
        if a == b {
            self.config = after.clone();
            return false;
        }
        let mut disk = serde_json::to_value(Config::load()).unwrap_or_else(|_| a.clone());
        merge_changes(&mut disk, &b, &a);
        let merged: Config = match serde_json::from_value(disk) {
            Ok(c) => c,
            Err(_) => after.clone(),
        };
        if !self.snapshotted {
            self.snapshotted = true;
            if let Err(e) = prism_common::config_history::snapshot() {
                eprintln!("[prism-settings] history: {e}");
            }
        }
        if let Err(e) = merged.save() {
            self.message = Some((format!("Save failed: {}", e), false));
            return false;
        }
        self.video_follow_up(before, after);
        if before.keyring_unlock_at_login != after.keyring_unlock_at_login {
            self.keyring_login_follow_up(after.keyring_unlock_at_login);
        }
        if before.prism_keyring != after.prism_keyring {
            self.prism_keyring_follow_up(after.prism_keyring);
        }
        let palette_changed = before.matugen_mode != after.matugen_mode || before.matugen_scheme != after.matugen_scheme;
        self.config = merged;
        self.message = None;
        if palette_changed {
            self.regenerate_palette();
        }
        true
    }

    fn spawn_job(&self, f: impl FnOnce() -> (String, bool) + Send + 'static) {
        let tx = self.bg_tx.clone();
        let w = self.waker.clone();
        std::thread::spawn(move || {
            let r = f();
            let _ = tx.send(r);
            w.wake();
        });
    }

    /// Re-run matugen on the current wallpaper with the saved mode/scheme (regenerate-theme.sh).
    fn regenerate_palette(&mut self) {
        let (mode, scheme) = (self.config.matugen_mode.clone(), self.config.matugen_scheme.clone());
        self.message = Some(("Regenerating colours…".into(), true));
        self.spawn_job(move || match prism_common::wallpaper::regenerate_palette(&scheme, &mode) {
            Ok(()) => ("Colours regenerated".into(), true),
            Err(e) => (e, false),
        });
    }

    fn run_action(&mut self, action: Action) -> Effect {
        match action {
            Action::CalendarAccounts => crate::settings_accounts::accounts(),
            Action::CalendarList => crate::settings_accounts::calendars(),
            Action::KeyringAccess => crate::keyring_switch::access(),
            Action::FirefoxExtension => {
                // Settings closes so the browser is not under it; a failure stays to be read.
                return match prism_common::apps::app_command("xdg-open", &[FIREFOX_EXTENSION_URL.to_string()]).spawn() {
                    Ok(c) => {
                        crate::reap(c);
                        Effect::Close
                    }
                    Err(e) => {
                        self.message = Some((format!("Cannot open the browser: {e}"), false));
                        Effect::Redraw
                    }
                };
            }
            Action::EditMode => {
                self.commit_edit();
                self.pending_edit_mode = true;
                return Effect::Close;
            }
            Action::ChooseVideoWallpaper => {
                if let Some(row) = self.rows.iter().position(|r| r.title == VIDEO_WALLPAPER_ROW) {
                    self.choose_video(row);
                }
            }
            Action::PlayNotificationSound => {
                self.commit_edit();
                let file = self.config.notification_sound_file.clone();
                std::thread::spawn(move || prism_common::sound::play(&file));
            }
            Action::RunGuide => {
                self.commit_edit();
                std::thread::spawn(|| {
                    std::thread::sleep(std::time::Duration::from_millis(300));
                    let _ = prism_common::ipc::request(&prism_common::IpcCommand::Setup);
                });
                return Effect::Close;
            }
            Action::EditShortcuts | Action::EditRules => {
                self.commit_edit();
                let rules = action == Action::EditRules;
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(300));
                    let _ = prism_common::ipc::request(&prism_common::IpcCommand::Keybinds(prism_common::ipc::KeybindsAction::Edit(rules)));
                });
                return Effect::Close;
            }
            Action::ExportConfig | Action::ImportConfig => {
                self.commit_edit();
                let export = action == Action::ExportConfig;
                // Hide the card while the file dialog is up.
                self.hidden = true;
                self.layer_request = Some(true);
                let (hide_tx, hide_waker) = (self.hide_tx.clone(), self.waker.clone());
                self.spawn_job(move || {
                    let picked = if export {
                        crate::portal::save_file("Export Prism Settings", &format!("prism-settings-{}.tar.gz", local_time_label(now_unix()).replace([' ', ',', ':'], "-").replace("--", "-")))
                    } else {
                        crate::portal::pick_backup("Import Prism Settings")
                    };
                    let _ = hide_tx.send(false);
                    hide_waker.wake();
                    match (picked, export) {
                        (Ok(None), _) => ("Cancelled".into(), true),
                        (Err(e), _) => (format!("File dialog: {e}"), false),
                        (Ok(Some(path)), true) => match prism_common::config_history::export(&path) {
                            Ok(()) => (format!("Exported to {}", path.display()), true),
                            Err(e) => (e, false),
                        },
                        (Ok(Some(path)), false) => match prism_common::config_history::import(&path) {
                            Ok(()) => {
                                RELOAD_CONFIG.store(true, std::sync::atomic::Ordering::SeqCst);
                                ("Settings imported (the ones before are under Earlier Settings)".into(), true)
                            }
                            Err(e) => (e, false),
                        },
                    }
                });
            }
            Action::OpenPhone => {
                self.commit_edit();
                std::thread::spawn(|| {
                    std::thread::sleep(std::time::Duration::from_millis(300));
                    let _ = prism_common::ipc::request(&prism_common::IpcCommand::PhoneCard("open".into()));
                });
                return Effect::Close;
            }
            Action::ResetLayout => {
                let before = self.config.clone();
                let mut after = before.clone();
                after.desktop_layout = prism_common::config::DesktopLayoutConfig::default();
                self.change(before, after);
                self.message = Some(("Desktop layout reset".into(), true));
            }
            Action::RebuildIndex => {
                self.message = Some(("Rebuilding file index…".into(), true));
                let waker = self.waker.clone();
                // Hide the window while the polkit dialog is up; show it again once it closes.
                self.hidden = true;
                self.layer_request = Some(true);
                let (hide_tx, hide_waker) = (self.hide_tx.clone(), self.waker.clone());
                self.spawn_job(move || {
                    let restore = move || {
                        let _ = hide_tx.send(false);
                        hide_waker.wake();
                    };
                    let r = match prism_common::files::rebuild_index(restore) {
                        Ok(()) => ("Index updated".into(), true),
                        Err(e) => (e, false),
                    };
                    refresh_index_time(waker);
                    r
                });
            }
            Action::DepthGenerate => {
                self.message = Some(("Generating depth mask…".into(), true));
                // prismd's depth worker generates and publishes the mask for the desktop.
                let cmd = prism_common::IpcCommand::Depth(prism_common::ipc::DepthAction::Generate);
                self.spawn_job(move || match prism_common::ipc::request(&cmd) {
                    Ok(_) => ("Generating depth mask; the widgets update when it is ready".into(), true),
                    Err(e) => (format!("Depth generation failed: {}", e), false),
                });
            }
            Action::DepthInstallCpu | Action::DepthInstallGpu => {
                let gpu = action == Action::DepthInstallGpu;
                self.message = Some((if gpu { "Installing GPU depth runtime (~1.5 GB)\u{2026}" } else { "Installing CPU depth runtime (~120 MB)\u{2026}" }.into(), true));
                let waker = self.waker.clone();
                self.spawn_job(move || {
                    let r = match prism_common::depth::script() {
                        None => ("wallpaper-depth.py not found".into(), false),
                        Some(script) => {
                            let mut c = std::process::Command::new("python3");
                            c.arg(script).arg("install");
                            if gpu {
                                c.arg("--gpu");
                            }
                            match c.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status() {
                                Ok(s) if s.success() => ("Depth runtime installed".into(), true),
                                Ok(_) => ("Depth runtime install failed".into(), false),
                                Err(e) => (format!("Depth runtime install failed: {e}"), false),
                            }
                        }
                    };
                    refresh_depth_status(waker);
                    r
                });
            }
            Action::DepthClear => {
                self.message = Some(match prism_common::depth::clear_depth() {
                    Ok(_) => ("Depth cache cleared".into(), true),
                    Err(e) => (format!("Clear failed: {}", e), false),
                });
            }
        }
        Effect::Redraw
    }

    /// True once if the window was closed to enter desktop edit mode.
    pub fn take_edit_mode(&mut self) -> bool {
        std::mem::take(&mut self.pending_edit_mode)
    }
}

trait TruncateFront {
    fn truncate_front(&mut self, max: usize);
}

impl<T> TruncateFront for Vec<T> {
    fn truncate_front(&mut self, max: usize) {
        if self.len() > max {
            self.drain(..self.len() - max);
        }
    }
}

/// Copy into `disk` every value that differs between `before` and `after`, recursing into
/// objects so a change to one widget's visibility leaves its position on disk alone.
fn merge_changes(disk: &mut serde_json::Value, before: &serde_json::Value, after: &serde_json::Value) {
    use serde_json::Value;
    match (disk, before, after) {
        (Value::Object(d), Value::Object(b), Value::Object(a)) => {
            for (k, av) in a {
                let bv = b.get(k);
                if bv == Some(av) {
                    continue;
                }
                match (d.get_mut(k), bv) {
                    (Some(dv), Some(bv)) if dv.is_object() && bv.is_object() && av.is_object() => merge_changes(dv, bv, av),
                    _ => {
                        d.insert(k.clone(), av.clone());
                    }
                }
            }
        }
        (d, _, a) => *d = a.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_video_wallpaper_hides_the_picture_designs() {
        let mut c = Config { lockscreen_theme: "rings".into(), ..Config::default() };
        c.wallpaper_daemon = "prism".into();
        assert!(lock_theme_options(&c).iter().any(|(_, v)| v == "rings"));
        assert_eq!(shown_theme(&c, &c.lockscreen_theme), "rings");
        c.wallpaper_daemon = "prism-video".into();
        let ids: Vec<String> = lock_theme_options(&c).into_iter().map(|(_, v)| v).collect();
        assert_eq!(ids, ["classic", "stencil", "sentence", "aperture", "fireflies"]);
        assert_eq!(shown_theme(&c, &c.lockscreen_theme), "classic");
    }

    #[test]
    fn pills_reorder() {
        let opts: &[(&str, &str)] = &[("A", "a"), ("B", "b"), ("C", "c"), ("D", "d")];
        let on = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(pill_order(opts, &on(&["c", "a"])), vec![2, 0, 1, 3]);
        // Move A (on) to the front: shown C A B D, others C B D.
        assert_eq!(pills_after_move(opts, &on(&["c", "a"]), 0, 0), on(&["a", "c"]));
        // Drop D (off) between C and A: turns on there.
        assert_eq!(pills_after_move(opts, &on(&["c", "a"]), 3, 1), on(&["c", "d", "a"]));
        // Drop B (off) after the on pills: stays off.
        assert_eq!(pills_after_move(opts, &on(&["c", "a"]), 1, 2), on(&["c", "a"]));
        // Drop C (on) among the off ones: stays on, last.
        assert_eq!(pills_after_move(opts, &on(&["c", "a"]), 2, 3), on(&["a", "c"]));
    }

    #[test]
    fn the_sound_list_ends_with_the_way_to_add_one() {
        *ADDED_SOUNDS.lock().unwrap() = vec!["~/Music/door-bell.ogg".to_string()];
        let list = sound_options();
        assert_eq!(list[0], ("Prism Chime".to_string(), String::new()));
        assert_eq!(list.last().unwrap().1, ADD_SOUND);
        assert_eq!(list.len(), 3);
        assert_eq!(list[1], ("Door Bell".to_string(), "~/Music/door-bell.ogg".to_string()));
    }

    #[test]
    fn a_sound_chosen_before_the_list_existed_stays_selectable() {
        let mut c = Config::default();
        c.notification_sound_file = "/tmp/old.wav".into();
        assert_eq!(added_sounds(&c), ["/tmp/old.wav"]);
        c.notification_sounds = vec!["/tmp/old.wav".into()];
        assert_eq!(added_sounds(&c), ["/tmp/old.wav"]);
    }
    use serde_json::json;

    #[test]
    fn merge_keeps_untouched_fields_from_disk() {
        let before = json!({"a": 1, "b": 2, "layout": {"clock": {"x": 0.1, "visible": true}}});
        let after = json!({"a": 5, "b": 2, "layout": {"clock": {"x": 0.1, "visible": false}}});
        // Meanwhile the clock moved and `b` changed on disk.
        let mut disk = json!({"a": 1, "b": 9, "layout": {"clock": {"x": 0.7, "visible": true}}});
        merge_changes(&mut disk, &before, &after);
        assert_eq!(disk, json!({"a": 5, "b": 9, "layout": {"clock": {"x": 0.7, "visible": false}}}));
    }

    #[test]
    fn undo_history_is_bounded() {
        let mut v: Vec<u32> = (0..10).collect();
        v.truncate_front(3);
        assert_eq!(v, vec![7, 8, 9]);
    }
}

fn now_unix() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

#[cfg(test)]
mod slider_tests {
    use super::*;

    /// A slider's knob takes clicks all over, also at either end of its track (it is centred on
    /// the ends), and its value label fits in front of the knob.
    #[test]
    fn slider_knobs_take_clicks_at_both_ends() {
        let before = std::fs::read(Config::config_path()).ok();
        let cfg = Config::default();
        let theme = Theme::default();
        let style = Style::new(&cfg, &theme);
        let mut view = SettingsView::new(&cfg, Waker::new().expect("waker"));
        view.tab = TABS.iter().position(|t| *t == "Downloads").expect("Downloads tab");
        unsafe {
            let surf = cairo_image_surface_create(0, 1480, 1000);
            let cr = cairo_create(surf);
            for _ in 0..3 {
                view.draw(cr, Rect { x: 0.0, y: 0.0, w: 1480.0, h: 1000.0 }, &style, &theme);
            }
            let sliders: Vec<(usize, Rect)> = view.control_rects.iter().copied().filter(|(i, _)| matches!(view.rows[*i].control, Control::Slider { .. })).collect();
            assert!(!sliders.is_empty(), "no sliders drawn");
            for (i, r) in sliders {
                let cy = r.y + r.h / 2.0;
                for end in [r.x, r.x + r.w] {
                    for dx in [-uikit::SLIDER_KNOB + 1.0, -4.0, 0.0, 4.0, uikit::SLIDER_KNOB - 1.0] {
                        assert_eq!(view.hit_at(end + dx, cy), Some(Hit::Control(i)), "{} at {dx:+} from an end", view.rows[i].title);
                    }
                }
                if let Control::Slider { min, max, fmt, .. } = &view.rows[i].control {
                    for v in [*min, *max] {
                        let (w, _) = measure_pango_text(cr, &fmt(v), &format!("{} Bold 12px", style.font_family), 1000, Some(1));
                        assert!((w as f64) <= SLIDER_LABEL_W, "{}: \"{}\" is {w} px wide", view.rows[i].title, fmt(v));
                    }
                }
            }
            cairo_destroy(cr);
            cairo_surface_destroy(surf);
        }
        assert_eq!(std::fs::read(Config::config_path()).ok(), before, "the test wrote config.json");
    }
}

#[cfg(test)]
mod look_tests {
    use super::*;

    /// Every tab as PNG (for a screen of PRISM_SETTINGS_SCREEN, e.g. 1920x1080, in design px):
    /// `PRISM_SETTINGS_DIR=<dir> cargo test --release -p prism-ui settings_png -- --ignored`
    #[test]
    #[ignore]
    fn settings_png() {
        let dir = std::env::var("PRISM_SETTINGS_DIR").unwrap_or_else(|_| "/tmp".into());
        let mut cfg = Config::load();
        // What `new` reads from the system, so that it has nothing to save.
        cfg.keyring_unlock_at_login = prism_common::keyring::greeter_unlocks();
        cfg.prism_keyring = prism_secret::setup::is_on();
        let theme = Theme::load();
        let style = Style::new(&cfg, &theme);
        let mut view = SettingsView::new(&cfg, Waker::new().expect("waker"));
        let screen = std::env::var("PRISM_SETTINGS_SCREEN").unwrap_or_default();
        let (sw, sh) = screen.split_once('x').and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?))).unwrap_or((2560.0, 1440.0));
        let (w, h) = sl::card_size(sw, sh);
        let shot = |view: &mut SettingsView, name: &str| unsafe {
            let surf = cairo_image_surface_create(0, w as i32, h as i32);
            let cr = cairo_create(surf);
            let bg = hex_to_rgba(&theme.background, 1.0);
            cairo_set_source_rgba(cr, bg.0, bg.1, bg.2, 1.0);
            cairo_paint(cr);
            let t = std::time::Instant::now();
            view.draw(cr, Rect { x: 0.0, y: 0.0, w, h }, &style, &theme);
            println!("{name}: {:.1} ms", t.elapsed().as_secs_f64() * 1000.0);
            let path = std::ffi::CString::new(format!("{dir}/{name}.png")).unwrap();
            cairo_surface_write_to_png(surf, path.as_ptr());
            cairo_destroy(cr);
            cairo_surface_destroy(surf);
        };
        let wait = |ms| std::thread::sleep(std::time::Duration::from_millis(ms));
        // Search results, as they come in, settled, and re-sorting as the query changes.
        for (n, q) in ["b", "bl", "blur"].iter().enumerate() {
            view.search = crate::launcher::Query::with_text(q);
            shot(&mut view, &format!("find-{n}"));
            wait(90);
            shot(&mut view, &format!("find-{n}-moving"));
            wait(900);
            shot(&mut view, &format!("find-{n}"));
        }
        view.search.clear();
        // Dependent rows, changed in memory only: nothing is saved.
        view.tab = 13;
        view.config.blue_light_enabled = true;
        for ms in [0, 600, 1200] {
            shot(&mut view, "rows-open");
            wait(ms);
        }
        let before = view.config.clone();
        view.config.blue_light_enabled = false;
        let after = view.config.clone();
        view.pulse(&before, &after);
        for (n, ms) in [0, 90, 900].into_iter().enumerate() {
            wait(ms);
            shot(&mut view, &format!("rows-closing-{n}"));
        }
        assert!(view.row_open.values().all(|v| v.target() == 1.0));
        view.config = before;
        // A slider held, and a dropdown opening.
        view.tab = 0;
        for ms in [0, 600, 1200] {
            shot(&mut view, "slider-held");
            wait(ms);
        }
        // Not on a screen so small that it is below the fold.
        let slider = view.control_rects.iter().map(|(i, _)| *i).find(|i| matches!(view.rows[*i].control, Control::Slider { .. }));
        if let Some(i) = slider {
            view.drag = Some(i);
            shot(&mut view, "slider-held");
            wait(500);
            shot(&mut view, "slider-held");
            view.drag = None;
        }
        let i = view.rows.iter().position(|r| matches!(r.control, Control::Combo { fonts: true, .. })).expect("fonts");
        view.combo = Some((i, Dropdown::default()));
        shot(&mut view, "dropdown-opening");
        wait(60);
        shot(&mut view, "dropdown-opening");
        wait(700);
        shot(&mut view, "dropdown-open");
        view.combo = None;
        for (tab, name) in TABS.iter().enumerate() {
            view.tab = tab;
            view.motion(-1.0, -1.0, false);
            view.poll();
            let name = name.to_lowercase().replace(' ', "-");
            shot(&mut view, &name);
            wait(130);
            println!("{name} segments: {:?}", view.segments.keys().map(|i| view.rows[*i].title).collect::<Vec<_>>());
            shot(&mut view, &format!("{name}-entering"));
            // The previews' workers; every section has started by then, and later settled.
            for _ in 0..6 {
                wait(250);
                view.poll();
                shot(&mut view, &name);
            }
            wait(500);
            shot(&mut view, &name);
            wait(1200);
            shot(&mut view, &name);
            // The pointer on a row.
            if let Some((_, r)) = view.row_rects.get(1).copied() {
                view.motion(r.x + 40.0, r.y + r.h / 2.0, false);
                shot(&mut view, &name);
                wait(600);
                shot(&mut view, &format!("{name}-hover"));
            }
        }
    }

    /// Where the time goes: opening, and steady frames of each tab (PRISM_SETTINGS_TAB for one).
    /// `cargo test --release -p prism-ui settings_speed -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn settings_speed() {
        let mut cfg = Config::load();
        cfg.keyring_unlock_at_login = prism_common::keyring::greeter_unlocks();
        cfg.prism_keyring = prism_secret::setup::is_on();
        let theme = Theme::load();
        let style = Style::new(&cfg, &theme);
        let t = std::time::Instant::now();
        let mut view = SettingsView::new(&cfg, Waker::new().expect("waker"));
        crate::cairo_backend::start_image_decoder(Waker::new().expect("waker"));
        let warm = std::time::Instant::now();
        warm_fonts(&style.font_family);
        println!("warm: {:.1} ms", warm.elapsed().as_secs_f64() * 1000.0);
        println!("new: {:.1} ms", t.elapsed().as_secs_f64() * 1000.0);
        let (w, h) = sl::card_size(2560.0, 1440.0);
        let only = std::env::var("PRISM_SETTINGS_TAB").ok().and_then(|t| t.parse::<usize>().ok());
        unsafe {
            let surf = cairo_image_surface_create(0, w as i32, h as i32);
            let cr = cairo_create(surf);
            let frame = |view: &mut SettingsView| {
                let t = std::time::Instant::now();
                cairo_save(cr);
                view.draw(cr, Rect { x: 0.0, y: 0.0, w, h }, &style, &theme);
                cairo_restore(cr);
                t.elapsed().as_secs_f64() * 1000.0
            };
            for tab in 0..TABS.len() {
                if only.is_some_and(|o| o != tab) {
                    continue;
                }
                view.tab = tab;
                let mut enter: Vec<f64> = Vec::new();
                let t = std::time::Instant::now();
                while t.elapsed().as_millis() < 900 {
                    crate::cairo_backend::drain_decoded();
                    view.poll();
                    enter.push(frame(&mut view));
                    std::thread::sleep(std::time::Duration::from_millis(7));
                }
                let first = enter[0];
                let worst = enter[1..].iter().copied().fold(0.0, f64::max);
                let mean = enter[1..].iter().sum::<f64>() / (enter.len() - 1) as f64;
                let n = if only.is_some() { 600 } else { 40 };
                let steady = (0..n).map(|_| frame(&mut view)).sum::<f64>() / n as f64;
                println!("{:14} first {first:6.1}  entering mean {mean:5.1} worst {worst:5.1}  steady {steady:5.1} ms", TABS[tab]);
            }
            cairo_destroy(cr);
            cairo_surface_destroy(surf);
        }
    }

    /// A frame made of kept pictures looks the same and has the same targets as one drawn anew,
    /// also after scrolling. `cargo test --release -p prism-ui kept_pictures -- --ignored`
    #[test]
    #[ignore]
    fn kept_pictures_match() {
        let cfg = Config::load();
        let theme = Theme::load();
        let style = Style::new(&cfg, &theme);
        for (w, h, zoom) in [(1481.0, 1001.0, 1.0), (1110.0, 750.0, 1.0), (1481.0, 1001.0, 0.75)] {
            let style = Style { scale: zoom, ..style.clone() };
            let mut view = SettingsView::new(&cfg, Waker::new().expect("waker"));
            unsafe {
                let (bw, bh) = ((w * zoom) as i32, (h * zoom) as i32);
                let surf = cairo_image_surface_create(0, bw, bh);
                let cr = cairo_create(surf);
                cairo_scale(cr, zoom, zoom);
                let frame = |view: &mut SettingsView| {
                    view.draw(cr, Rect { x: 0.0, y: 0.0, w, h }, &style, &theme);
                    crate::cairo_backend::cairo_surface_flush(surf);
                    let n = (cairo_image_surface_get_stride(surf) * bh) as usize;
                    std::slice::from_raw_parts(cairo_image_surface_get_data(surf), n).to_vec()
                };
                let settle = |view: &mut SettingsView| {
                    for _ in 0..110 {
                        view.poll();
                        frame(view);
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                };
                for tab in 0..TABS.len() {
                    view.tab = tab;
                    settle(&mut view);
                    view.scroll(w * 0.6, h * 0.5, 120.0);
                    settle(&mut view);
                    let kept = frame(&mut view);
                    let (hits, rects) = (format!("{:?}", view.hits), format!("{:?}", view.control_rects));
                    view.base_layer = None;
                    view.sidebar_layer = None;
                    view.row_layers.clear();
                    view.panel_layers.clear();
                    let fresh = frame(&mut view);
                    let off = kept.iter().zip(&fresh).filter(|(a, b)| a.abs_diff(**b) > 24).count();
                    let (hits2, rects2) = (format!("{:?}", view.hits), format!("{:?}", view.control_rects));
                    println!("{w}x{h} @{zoom} {:14} differing bytes {off}, targets equal {}", TABS[tab], hits == hits2 && rects == rects2);
                    // Positions may differ in the last digits of a float.
                    let names = |s: &str| s.split("Rect").map(|p| p.rsplit_once("}").map_or(p, |x| x.1).to_string()).collect::<Vec<_>>();
                    assert_eq!(names(&hits), names(&hits2), "{}", TABS[tab]);
                }
                cairo_destroy(cr);
                cairo_surface_destroy(surf);
            }
        }
    }
}
