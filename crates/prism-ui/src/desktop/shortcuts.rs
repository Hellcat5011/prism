// ─────────────────────────────────────────────────────────────────────────
// desktop/shortcuts.rs — what the Shortcuts widget's buttons can be
//
// Built-in buttons open Prism's cards, run an action or flip a mode (game
// mode, caffeine: drawn lit while on; Record: a red dot while recording);
// custom ones start an application or a command. The order and choice
// live in `ShortcutsConfig::items` ("launcher", ..., "custom:<id>").
// The mode and recording states come from the run loop (`set_*`), which
// hears them from prismd, and from one query of prismd at start.
// ─────────────────────────────────────────────────────────────────────────

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use prism_common::config::{CustomShortcut, WidgetPosition};

/// What a built-in button shows while something is on.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Plain,
    /// The Prism logo instead of an icon.
    Logo,
    /// Red while recording; the click stops it.
    Record,
    GameMode,
    Caffeine,
}

pub struct Builtin {
    pub id: &'static str,
    pub label: &'static str,
    /// SVG path on the 24 px grid, stroked.
    pub icon: &'static str,
    /// prism-ctl arguments.
    pub args: &'static [&'static str],
    pub kind: Kind,
}

const ICON_BELL: &str = "M6 8a6 6 0 0 1 12 0c0 7 3 9 3 9H3s3-2 3-9M10.3 21a1.94 1.94 0 0 0 3.4 0";
const ICON_GEAR: &str = "M12 15a3 3 0 1 0 0-6 3 3 0 0 0 0 6zM19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 1 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 1 1-4 0v-.09A1.65 1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 1 1-2.83-2.83l.06-.06A1.65 1.65 0 0 0 4.68 15a1.65 1.65 0 0 0-1.51-1H3a2 2 0 1 1 0-4h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 1 1 2.83-2.83l.06.06A1.65 1.65 0 0 0 9 4.68a1.65 1.65 0 0 0 1-1.51V3a2 2 0 1 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 1 1 2.83 2.83l-.06.06A1.65 1.65 0 0 0 19.4 9a1.65 1.65 0 0 0 1.51 1H21a2 2 0 1 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1z";
const ICON_POWER: &str = "M12 2v10M18.4 6.6a9 9 0 1 1-12.77.04";
const ICON_SEARCH: &str = "M11 3a8 8 0 1 0 0 16 8 8 0 0 0 0-16zM21 21l-4.3-4.3";
const ICON_CLIPBOARD: &str = "M9 2h6a1 1 0 0 1 1 1v2a1 1 0 0 1-1 1H9a1 1 0 0 1-1-1V3a1 1 0 0 1 1-1zM16 4h2a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2h2";
const ICON_NOTE: &str = "M15.5 3H5a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h14a2 2 0 0 0 2-2V8.5zM15 3v6h6";
const ICON_CALENDAR: &str = "M5 4h14a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2zM16 2v4M8 2v4M3 10h18";
const ICON_DOWNLOAD: &str = "M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4M7 10l5 5 5-5M12 15V3";
const ICON_KEYBOARD: &str = "M4 5h16a2 2 0 0 1 2 2v10a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V7a2 2 0 0 1 2-2zM6 9h.01M10 9h.01M14 9h.01M18 9h.01M8 13h.01M12 13h.01M16 13h.01M7 16h10";
const ICON_RECORD: &str = "M12 3a9 9 0 1 0 0 18 9 9 0 0 0 0-18z";
const ICON_PIPETTE: &str = "M2 22l1-1h3l9-9M3 21v-3l9-9M15 6l3.4-3.4a2.1 2.1 0 1 1 3 3L18 9l.4.4a2.1 2.1 0 1 1-3 3l-3.8-3.8a2.1 2.1 0 1 1 3-3l.4.4z";
const ICON_LOCK: &str = "M5 11h14a2 2 0 0 1 2 2v7a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-7a2 2 0 0 1 2-2zM7 11V7a5 5 0 0 1 10 0v4";
const ICON_GAMEPAD: &str = "M6 11h4M8 9v4M15 12h.01M18 10h.01M17.32 5H6.68a4 4 0 0 0-3.98 3.59l-.98 8.84A2.5 2.5 0 0 0 4.2 20.2c.83 0 1.6-.44 2.03-1.15L7.5 17h9l1.27 2.05A2.35 2.35 0 0 0 19.8 20.2a2.5 2.5 0 0 0 2.48-2.77l-.98-8.84A4 4 0 0 0 17.32 5z";
const ICON_COFFEE: &str = "M10 2v2M14 2v2M6 2v2M16 8a1 1 0 0 1 1 1v8a4 4 0 0 1-4 4H7a4 4 0 0 1-4-4V9a1 1 0 0 1 1-1h14a4 4 0 1 1 0 8h-1";
/// A command of the user's own without an icon.
pub const ICON_TERMINAL: &str = "M4 17l6-6-6-6M12 19h8";

pub const BUILTINS: &[Builtin] = &[
    Builtin { id: "launcher", label: "App Launcher", icon: "", args: &["launcher", "toggle"], kind: Kind::Logo },
    Builtin { id: "search", label: "Search", icon: ICON_SEARCH, args: &["search", "toggle"], kind: Kind::Plain },
    Builtin { id: "notifications", label: "Notifications", icon: ICON_BELL, args: &["notif", "toggle"], kind: Kind::Plain },
    Builtin { id: "clipboard", label: "Clipboard", icon: ICON_CLIPBOARD, args: &["clipboard", "toggle"], kind: Kind::Plain },
    Builtin { id: "notes", label: "Notes", icon: ICON_NOTE, args: &["notes", "toggle"], kind: Kind::Plain },
    Builtin { id: "calendar", label: "Calendar", icon: ICON_CALENDAR, args: &["calendar", "toggle"], kind: Kind::Plain },
    Builtin { id: "downloads", label: "Downloads", icon: ICON_DOWNLOAD, args: &["download", "toggle"], kind: Kind::Plain },
    Builtin { id: "keybinds", label: "Keybinds", icon: ICON_KEYBOARD, args: &["keybinds", "toggle"], kind: Kind::Plain },
    Builtin { id: "phone", label: "Phone", icon: crate::phone::ICON_PHONE, args: &["phone", "toggle"], kind: Kind::Plain },
    Builtin { id: "record", label: "Record", icon: ICON_RECORD, args: &["screenshot", "record"], kind: Kind::Record },
    Builtin { id: "colorpicker", label: "Colour Picker", icon: ICON_PIPETTE, args: &["colorpicker", "pick"], kind: Kind::Plain },
    Builtin { id: "lock", label: "Lock", icon: ICON_LOCK, args: &["lock", "lock"], kind: Kind::Plain },
    Builtin { id: "gamemode", label: "Game Mode", icon: ICON_GAMEPAD, args: &["gamemode"], kind: Kind::GameMode },
    Builtin { id: "caffeinate", label: "Caffeine", icon: ICON_COFFEE, args: &["caffeinate"], kind: Kind::Caffeine },
    Builtin { id: "settings", label: "Settings", icon: ICON_GEAR, args: &["settings", "toggle"], kind: Kind::Plain },
    Builtin { id: "power", label: "Power", icon: ICON_POWER, args: &["power", "toggle"], kind: Kind::Plain },
];

pub fn builtin(id: &str) -> Option<&'static Builtin> {
    BUILTINS.iter().find(|b| b.id == id)
}

static CAFFEINE: AtomicBool = AtomicBool::new(false);
static GAME_MODE: AtomicBool = AtomicBool::new(false);
static RECORDING: AtomicBool = AtomicBool::new(false);
static GENERATION: AtomicU64 = AtomicU64::new(0);

fn store(flag: &AtomicBool, on: bool) {
    if flag.swap(on, Ordering::Relaxed) != on {
        GENERATION.fetch_add(1, Ordering::Relaxed);
    }
}

pub fn set_caffeine(on: bool) {
    store(&CAFFEINE, on);
}

pub fn set_game_mode(on: bool) {
    store(&GAME_MODE, on);
}

pub fn set_recording(on: bool) {
    store(&RECORDING, on);
}

/// Changes when a mode or recording turned on or off (the widget redraws).
pub fn generation() -> u64 {
    GENERATION.load(Ordering::Relaxed)
}

/// Whether a built-in button's mode is on.
pub fn lit(kind: Kind) -> bool {
    match kind {
        Kind::Record => RECORDING.load(Ordering::Relaxed),
        Kind::GameMode => GAME_MODE.load(Ordering::Relaxed),
        Kind::Caffeine => CAFFEINE.load(Ordering::Relaxed),
        Kind::Plain | Kind::Logo => false,
    }
}

/// Ask prismd once for caffeine and game mode (later changes arrive as UI commands).
pub fn query_modes(waker: crate::waker::Waker) {
    std::thread::spawn(move || {
        let Ok(Some(json)) = prism_common::ipc::request(&prism_common::ipc::IpcCommand::Notif(prism_common::ipc::NotifAction::State)) else { return };
        if let Ok(f) = serde_json::from_str::<prism_common::ipc::DaemonFlags>(&json) {
            set_caffeine(f.caffeinate);
            set_game_mode(f.game_mode);
            waker.wake();
        }
    });
}

/// One shown button.
pub enum Item<'a> {
    Builtin(&'static Builtin),
    Custom(&'a CustomShortcut),
}

/// The widget's buttons, in order: unknown ids and the Phone button while phone sync is off
/// are left out.
pub fn shown(p: &WidgetPosition) -> Vec<Item<'_>> {
    let phone_sync = super::widgets::PHONE_SYNC.load(Ordering::Relaxed);
    p.shortcuts
        .order()
        .iter()
        .filter_map(|id| match p.shortcuts.custom_for(id) {
            Some(c) => Some(Item::Custom(c)),
            None => builtin(id).filter(|b| b.id != "phone" || phone_sync).map(Item::Builtin),
        })
        .collect()
}

fn ctl(args: &[&str]) {
    if let Ok(c) = std::process::Command::new("prism-ctl").args(args).spawn() {
        crate::reap(c);
    }
}

/// Run button `k` of the widget.
pub fn activate(p: &WidgetPosition, k: usize) {
    match shown(p).get(k) {
        Some(Item::Builtin(b)) => match b.kind {
            Kind::Record if lit(Kind::Record) => ctl(&["screenshot", "stop"]),
            _ => ctl(b.args),
        },
        Some(Item::Custom(c)) => run_custom((*c).clone()),
        None => {}
    }
}

/// Start a custom shortcut's app (from its desktop entry) or command, off the UI thread.
pub fn run_custom(c: CustomShortcut) {
    std::thread::spawn(move || {
        let child = if !c.app.is_empty() {
            match prism_common::apps::load_all_desktop_apps().into_iter().find(|a| a.id == c.app) {
                Some(app) => app.launch(),
                None => {
                    eprintln!("[prism-ui] shortcut {}: application {} not found", c.name, c.app);
                    return;
                }
            }
        } else if !c.command.trim().is_empty() {
            prism_common::apps::app_command("sh", &["-c".to_string(), c.command.clone()]).spawn()
        } else {
            return;
        };
        match child {
            Ok(child) => crate::reap(child),
            Err(e) => eprintln!("[prism-ui] shortcut {}: {e}", c.name),
        }
    });
}

/// "Name: command" from Settings' text field, as a custom shortcut.
pub fn parse_command(text: &str) -> Option<CustomShortcut> {
    let (name, command) = text.split_once(':')?;
    let (name, command) = (name.trim(), command.trim());
    (!name.is_empty() && !command.is_empty()).then(|| CustomShortcut { name: name.into(), command: command.into(), ..Default::default() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn custom_command_text() {
        let c = parse_command("Files: nautilus --new-window").unwrap();
        assert_eq!((c.name.as_str(), c.command.as_str()), ("Files", "nautilus --new-window"));
        assert!(parse_command("nautilus").is_none());
        assert!(parse_command(" : ls").is_none());
    }

    #[test]
    fn order_from_old_switches() {
        let mut s = prism_common::config::ShortcutsConfig { notifications: false, ..Default::default() };
        assert_eq!(s.order(), ["launcher", "phone", "settings", "power"]);
        s.add_custom(CustomShortcut { name: "Files".into(), command: "nautilus".into(), ..Default::default() });
        assert_eq!(s.order(), ["launcher", "phone", "settings", "power", "custom:1"]);
        assert_eq!(s.custom_for("custom:1").map(|c| c.name.as_str()), Some("Files"));
    }
}

thread_local! {
    /// Icon theme lookups of custom shortcuts' icons (each looked up once).
    static ICONS: std::cell::RefCell<std::collections::HashMap<String, Option<String>>> = std::cell::RefCell::new(std::collections::HashMap::new());
}

/// The image file for a custom shortcut's icon: a path as given, else from the icon theme.
pub fn icon_file(icon: &str) -> Option<String> {
    if icon.is_empty() {
        return None;
    }
    if icon.starts_with('/') {
        return Some(icon.to_string());
    }
    ICONS.with(|m| m.borrow_mut().entry(icon.to_string()).or_insert_with(|| crate::icons::lookup(icon, 96).map(|p| p.to_string_lossy().into_owned())).clone())
}
