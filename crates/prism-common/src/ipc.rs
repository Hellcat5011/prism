pub use crate::power::PowerAction;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Standard socket path resolution for Prism IPC.
///
/// `<runtime dir>/prism.sock` (see `runtime::dir`).
pub fn get_socket_path() -> PathBuf {
    crate::runtime::dir().join("prism.sock")
}

/// Socket path resolution for active notification popup overlay.
pub fn get_notif_socket_path() -> PathBuf {
    crate::runtime::dir().join("prism-notif-overlay.sock")
}

/// Socket path for the running OSD overlay. prismd writes `"<kind> <value>"` lines to it so a
/// visible OSD updates in place instead of a new process being spawned per key press.
pub fn get_osd_socket_path() -> PathBuf {
    crate::runtime::dir().join("prism-osd-overlay.sock")
}

/// Socket of the resident `prism-ui daemon` (all overlays, toasts, OSD, desktop widgets).
pub fn get_ui_socket_path() -> PathBuf {
    crate::runtime::dir().join("prism-ui.sock")
}

/// Commands from prismd to the resident UI process (one JSON object per line).
#[derive(Serialize, Deserialize, Debug, Clone)]
pub enum UiCommand {
    /// Open the modal overlay `mode` (launcher, search, wallpaper, clipboard, emoji, settings,
    /// power, keybinds, notif-center), or close it if it is already the open one.
    Toggle(String),
    /// Open `mode`, replacing any other modal overlay.
    Open(String),
    /// Close the open modal overlay (with its exit transition).
    Close,
    /// Show / update the volume or brightness OSD (value in percent).
    Osd { kind: String, value: f32 },
    /// Notification toasts.
    Notify(NotifOverlayMessage),
    /// Desktop edit mode: "toggle", "open" or "close".
    EditMode(String),
    /// Hold (true) or release an idle inhibitor (Caffeinate).
    Caffeinate(bool),
    /// Game mode: no animations and no blur while on.
    GameMode(bool),
    /// Nobody is watching: the screen dimmed for idle or the session is locked. Idle desktop
    /// animations (the sleeping cat) stop until it is false again.
    Away(bool),
    /// Screen colour picker: "toggle", "open" or "close".
    ColorPicker(String),
    /// Window switcher: "next", "prev" or "close".
    Switcher(String),
    /// Screen capture overlay and instant screenshots (prism-ui).
    Capture(CaptureAction),
    /// Recording state for the indicator: Some while prism-rec runs, None when it stopped.
    Recording(Option<crate::capture::RecordStatus>),
    /// Open the Trim card for this recording.
    Trim(String),
    /// Downloads in progress (the downloads pill); empty hides it.
    Downloads(Vec<DownloadProgress>),
    /// A download finished and its file arrived (named): the pill says so before it goes.
    DownloadDone(String),
    /// One of Prism's downloads failed (its name, why): the pill shows it.
    DownloadFailed { name: String, error: String },
    /// Show this wallpaper on the built-in background.
    Wallpaper(std::path::PathBuf),
    /// Open search with this text typed in (replacing any text it has).
    Search(String),
    /// Ask before a browser download starts (download_confirm.rs).
    DownloadConfirm(DownloadAsk),
    /// Open Settings on this tab (index into `SETTINGS_TABS`).
    SettingsTab(usize),
    /// Open the annotation editor on this screenshot (annotate.rs).
    Annotate(String),
    /// Show `text` as a QR code under `title`; an empty `text` shows the clipboard's text.
    Qr { title: String, text: String },
    /// Show the connected Wi-Fi network as a QR code (name and password, to join from a phone).
    WifiQr,
}

/// Messages sent to the running notification popup overlay.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub enum NotifOverlayMessage {
    Add {
        id: u32,
        app_name: String,
        summary: String,
        body: String,
        timeout_ms: u64,
        #[serde(default)]
        icon: Option<String>,
        #[serde(default)]
        image: Option<String>,
        #[serde(default = "normal_urgency")]
        urgency: u8,
        #[serde(default)]
        actions: Vec<(String, String)>,
        #[serde(default)]
        desktop_entry: String,
        /// Show `image` as a large preview (see Notification::preview).
        #[serde(default)]
        preview: bool,
        /// Progress in percent (see Notification::progress).
        #[serde(default)]
        progress: Option<u8>,
    },
    Dismiss {
        id: u32,
    },
}

/// Commands accepted by the Prism IPC server.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(tag = "target", content = "action")]
pub enum IpcCommand {
    #[serde(rename = "launcher")]
    Launcher(LauncherAction),

    #[serde(rename = "search")]
    Search(SearchAction),

    #[serde(rename = "wallpaper")]
    Wallpaper(WallpaperAction),
    /// Send files to a Bluetooth device over OBEX Object Push (prismd, obexd).
    BluetoothSend { address: String, files: Vec<PathBuf> },

    #[serde(rename = "media")]
    Media(MediaAction),

    #[serde(rename = "theme")]
    Theme(ThemeAction),

    #[serde(rename = "notif")]
    Notif(NotifAction),

    #[serde(rename = "osd")]
    Osd(OsdAction),

    #[serde(rename = "clipboard")]
    Clipboard(ClipboardAction),

    #[serde(rename = "emoji")]
    Emoji(EmojiAction),

    #[serde(rename = "colorpicker")]
    ColorPicker(ColorPickerAction),

    #[serde(rename = "power")]
    Power(PowerAction),

    #[serde(rename = "settings")]
    Settings(SettingsAction),

    #[serde(rename = "desktopedit")]
    DesktopEdit(DesktopEditAction),

    #[serde(rename = "keybinds")]
    Keybinds(KeybindsAction),

    #[serde(rename = "network")]
    Network(NetworkAction),

    #[serde(rename = "bluetooth")]
    Bluetooth(BluetoothAction),

    #[serde(rename = "lock")]
    Lock(LockAction),

    #[serde(rename = "bluelight")]
    BlueLight(BlueLightAction),

    #[serde(rename = "depth")]
    Depth(DepthAction),

    #[serde(rename = "index")]
    Index(IndexAction),

    #[serde(rename = "help")]
    Help,

    #[serde(rename = "ping")]
    Ping,

    /// Keep the session awake (idle inhibitor): on, off, or toggle (None).
    #[serde(rename = "caffeinate")]
    Caffeinate(Option<bool>),

    /// Game mode (silent, performance power profile, no animations or blur): on, off, toggle.
    #[serde(rename = "game_mode")]
    GameMode(Option<bool>),

    /// Read the evolution-data-server calendars again now (after Prism changed an event).
    #[serde(rename = "calendar_refresh")]
    CalendarRefresh,

    /// The Calendar card: "toggle", "open" or "close".
    #[serde(rename = "calendar")]
    Calendar(String),

    /// Window switcher (Alt+Tab): "next", "prev" or "close".
    #[serde(rename = "switcher")]
    Switcher(String),

    /// The Notes card: "toggle", "open" or "close".
    #[serde(rename = "notes")]
    Notes(String),
    /// Open the first-time setup guide.
    Setup,

    /// Prism's download manager (prismd `dl.rs`).
    #[serde(rename = "download")]
    Download(DownloadAction),

    /// Timer and stopwatch.
    #[serde(rename = "timer")]
    Timer(TimerAction),

    /// Show a QR code: of `text`, of the clipboard's text (empty), or of the connected Wi-Fi
    /// network ("wifi").
    #[serde(rename = "qr")]
    Qr(String),

    /// Phone sync: forwarded to prism-phoned.
    #[serde(rename = "phone")]
    Phone(crate::phone::PhoneCommand),

    /// The Phone card: "toggle", "open" or "close".
    #[serde(rename = "phone_card")]
    PhoneCard(String),

    /// Screenshots and screen recording (SCREEN_CAPTURE_PLAN.md).
    #[serde(rename = "screenshot")]
    Capture(CaptureAction),
}

/// `prism-ctl screenshot ...`
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum CaptureAction {
    /// Overlay in the last used mode (closes it when open).
    Toggle,
    Close,
    /// Overlay starting in "region", "window" or "screen".
    Open(String),
    /// Whole output at once, no overlay.
    Screen { save: bool, clipboard: bool },
    /// Overlay in recording mode, or stop the running recording.
    Record,
    /// Stop the running recording, else record the focused "screen" or "window" at once, or
    /// choose a "region" in the overlay. `pick`: choose in the overlay in any case.
    RecordKind { kind: String, #[serde(default)] pick: bool },
    Stop,
    Status,
    /// Start recording (sent by prism-ui's overlay to prismd).
    Start(crate::capture::RecordJob),
    /// Replay buffer: "save" the last seconds, or turn it "on", "off" or "toggle".
    Replay(String),
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum LauncherAction {
    Toggle,
    Open,
    Close,
    Query(String),
    Run(String),
    List,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum ClipboardAction {
    Toggle,
    Open,
    Close,
    List,
    Get(usize),
    Add(String),
    AddImage(Vec<u8>),
    /// Put history entry `n` back on the clipboard (prismd owns it, so prism-ctl may exit).
    Copy(usize),
    Clear,
    /// Pin (true) or unpin the entry with this id.
    Pin(String, bool),
    /// Delete the entry with this id.
    Remove(String),
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum WallpaperAction {
    Set {
        path: PathBuf,
        scheme: Option<String>,
        mode: Option<String>,
    },
    Get,
    Toggle,
    Open,
    Close,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum MediaAction {
    Status,
    PlayPause,
    Next,
    Previous,
    Stop,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum TargetAction {
    Toggle,
    Open,
    Close,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum SearchAction {
    Toggle,
    Open,
    Close,
    /// Open search with this text typed in.
    SetQuery(String),
    /// Print the apps and files matching this text, without opening search.
    GetResults(String),
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum ThemeAction {
    Reload,
    GetPalette,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum NotifAction {
    Toggle,
    Open,
    Close,
    List,
    Clear,
    Send {
        app_name: String,
        summary: String,
        body: String,
    },
    Dismiss(u32),
    /// Silent mode (no popups except critical ones): on, off, or toggle (None).
    Silent(Option<bool>),
    /// Remove every notification of one app (case-insensitive app name).
    ClearApp(String),
    /// JSON `DaemonFlags` for the control centre.
    State,
    /// The user picked an action of a notification (sent to the app as ActionInvoked).
    Invoke { id: u32, action: String },
    /// The user typed an inline reply (sent to the app as NotificationReplied).
    Reply { id: u32, text: String },
    /// Hide a notification for `secs` seconds, then show it again.
    Snooze { id: u32, secs: u64 },
    /// prism-ui: silent for a reason of its own (screen sharing, a fullscreen window); kept
    /// apart from the user's silent switch.
    AutoSilent(bool),
}

fn normal_urgency() -> u8 {
    1
}

/// Daemon-side switches shown in the control centre.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, Default, PartialEq)]
pub struct DaemonFlags {
    pub silent: bool,
    pub caffeinate: bool,
    #[serde(default)]
    pub game_mode: bool,
    /// Silent because of screen sharing or a fullscreen window (Focus).
    #[serde(default)]
    pub auto_silent: bool,
    #[serde(default)]
    pub timer: TimerState,
}

/// The timer and stopwatch (kept by prismd; times are Unix milliseconds, so every reader
/// counts the same way).
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Default)]
pub struct TimerState {
    /// A running countdown ends at this time.
    pub end_ms: Option<i64>,
    /// A paused countdown has this much left.
    pub paused_ms: Option<i64>,
    /// The countdown's length (for progress).
    pub total_ms: i64,
    /// The stopwatch runs since this time ...
    pub sw_start_ms: Option<i64>,
    /// ... on top of what it counted before (pauses).
    pub sw_acc_ms: i64,
    /// The countdown is a Pomodoro session.
    #[serde(default)]
    pub pomo: Option<Pomodoro>,
}

/// A Pomodoro cycle: focus sessions with short breaks between them and a long break after
/// every `long_every` sessions.
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Pomodoro {
    pub phase: PomoPhase,
    /// Focus sessions finished in this cycle.
    pub done: u32,
    /// Focus sessions before a long break.
    pub long_every: u32,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum PomoPhase {
    #[default]
    Focus,
    ShortBreak,
    LongBreak,
}

impl PomoPhase {
    pub fn label(self) -> &'static str {
        match self {
            PomoPhase::Focus => "Focus",
            PomoPhase::ShortBreak => "Short break",
            PomoPhase::LongBreak => "Long break",
        }
    }
}

impl Pomodoro {
    /// The phase after this one ends (with `done` counted on).
    pub fn next(self) -> Pomodoro {
        let every = self.long_every.max(1);
        match self.phase {
            PomoPhase::Focus => {
                let done = self.done + 1;
                let phase = if done.is_multiple_of(every) { PomoPhase::LongBreak } else { PomoPhase::ShortBreak };
                Pomodoro { phase, done, long_every: every }
            }
            PomoPhase::ShortBreak => Pomodoro { phase: PomoPhase::Focus, ..self },
            // A long break ends the cycle: the count starts over.
            PomoPhase::LongBreak => Pomodoro { phase: PomoPhase::Focus, done: 0, long_every: every },
        }
    }

    /// "Focus 2 of 4": the session in progress (or the one a break leads to).
    pub fn round_text(self) -> String {
        let every = self.long_every.max(1);
        match self.phase {
            PomoPhase::Focus => format!("Focus {} of {every}", self.done % every + 1),
            PomoPhase::ShortBreak => format!("Break \u{b7} {} of {every} done", self.done % every),
            PomoPhase::LongBreak => "Long break".into(),
        }
    }
}

impl TimerState {
    /// Countdown time left, if one is set (running or paused).
    pub fn remaining(&self, now_ms: i64) -> Option<i64> {
        self.end_ms.map(|e| (e - now_ms).max(0)).or(self.paused_ms)
    }

    pub fn stopwatch(&self, now_ms: i64) -> i64 {
        self.sw_acc_ms + self.sw_start_ms.map(|s| (now_ms - s).max(0)).unwrap_or(0)
    }

    /// Something is counting (the view redraws every second).
    pub fn ticking(&self) -> bool {
        self.end_ms.is_some() || self.sw_start_ms.is_some()
    }
}

/// "mm:ss", or "h:mm:ss" from an hour.
pub fn clock_text(ms: i64) -> String {
    let s = (ms.max(0) + 999) / 1000;
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{:02}:{:02}", s / 60, s % 60) }
}

/// "5m", "90s", "1h30m", "2:30" or a bare number of minutes, in seconds.
pub fn parse_duration(s: &str) -> Option<u64> {
    let s = s.trim().to_lowercase();
    if let Some((m, sec)) = s.split_once(':') {
        return Some(m.parse::<u64>().ok()? * 60 + sec.parse::<u64>().ok()?);
    }
    if let Ok(m) = s.parse::<u64>() {
        return Some(m * 60);
    }
    let (mut total, mut num) = (0u64, String::new());
    for c in s.chars() {
        if c.is_ascii_digit() {
            num.push(c);
        } else {
            let n: u64 = num.parse().ok()?;
            num.clear();
            total += n * match c {
                'h' => 3600,
                'm' => 60,
                's' => 1,
                _ => return None,
            };
        }
    }
    num.is_empty().then_some(total).filter(|t| *t > 0)
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum TimerAction {
    /// Count down this many seconds.
    Start(u64),
    /// Add (or take off) seconds.
    Add(i64),
    Pause,
    Resume,
    Cancel,
    /// Start or pause the stopwatch.
    StopwatchToggle,
    StopwatchReset,
    /// Start a Pomodoro cycle with a focus session.
    PomodoroStart,
    /// End the current Pomodoro phase now and go on to the next.
    PomodoroSkip,
    /// JSON `TimerState`.
    State,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum OsdAction {
    Volume(String),
    VolumeDelta(i32),
    VolumeMute,
    Brightness(String),
    BrightnessDelta(i32),
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum EmojiAction {
    Toggle,
    Open,
    Close,
    List,
    Search(String),
    Copy(String),
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum ColorPickerAction {
    Toggle,
    Open,
    Close,
    Pick,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum KeybindsAction {
    Toggle,
    Open,
    Close,
    List,
    /// The Shortcuts editor, or (true) its Window Rules tab.
    Edit(bool),
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum NetworkAction {
    Status,
    ToggleWifi,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum BluetoothAction {
    Status,
    Toggle,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum SettingsAction {
    Toggle,
    Open,
    Close,
    OpenTab(u32),
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum DownloadAction {
    /// Start a download (or, with `ask`, offer it in the confirmation card first); answers its id.
    Add(DownloadRequest),
    /// The confirmation card's Download: start it, with this name and folder when given.
    Start { id: u64, name: Option<String>, dir: Option<String> },
    /// The confirmation card closed without Download: forget it if it still waits.
    Decline(u64),
    Pause(u64),
    /// Continue a paused or failed download.
    Resume(u64),
    /// Stop and delete what was fetched; the entry stays as cancelled.
    Cancel(u64),
    /// Forget an entry (cancels it first when it runs). The file stays.
    Remove(u64),
    /// Every download, newest first, as JSON `[DownloadInfo]`.
    List,
    /// Forget finished, failed and cancelled entries.
    Clear,
    /// Open a finished download with its default app.
    Open(u64),
    /// Show a download in the file manager.
    Show(u64),
    /// The Downloads card: "toggle", "open" or "close".
    Card(String),
    /// Read an HLS playlist with the request's headers (for the extension, whose own reads
    /// some hosts refuse): JSON `{"variants": [{"url", "height", "bandwidth"}], "duration"}`.
    Inspect(DownloadRequest),
}

/// A download as the browser (or a script) would fetch it.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
pub struct DownloadRequest {
    pub url: String,
    #[serde(default)]
    pub referer: Option<String>,
    /// `Cookie` header for the URL.
    #[serde(default)]
    pub cookie: Option<String>,
    #[serde(default)]
    pub user_agent: Option<String>,
    /// File name to use instead of the server's.
    #[serde(default)]
    pub name: Option<String>,
    /// Folder instead of `download_dir`.
    #[serde(default)]
    pub dir: Option<String>,
    #[serde(default)]
    pub headers: Vec<(String, String)>,
    /// Show the confirmation card first (browser downloads; Settings `download_confirm`).
    #[serde(default)]
    pub ask: bool,
    /// "hls": `url` is an HLS playlist, saved as one MP4. Empty: a plain file.
    #[serde(default)]
    pub kind: String,
    /// HLS: the variant playlist to fetch from the master playlist at `url` (else the best).
    #[serde(default)]
    pub variant: Option<String>,
}

/// What the confirmation card shows (prismd to prism-ui).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
pub struct DownloadAsk {
    pub id: u64,
    pub name: String,
    pub size: Option<u64>,
    pub url: String,
    /// The folder it would go to.
    pub dir: String,
    /// The server could not be asked about the file (the card says so; it can still start).
    pub error: Option<String>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Default)]
pub struct DownloadInfo {
    pub id: u64,
    /// File name (final, or the one it will get).
    pub name: String,
    /// Full path once known.
    pub path: String,
    pub url: String,
    /// queued, probing, running, paused, done, failed, cancelled.
    pub state: String,
    pub done: u64,
    pub size: Option<u64>,
    /// Bytes per second now.
    pub rate: u64,
    pub connections: u32,
    pub error: Option<String>,
    /// Unix seconds.
    pub added: i64,
}

/// The Settings card's tabs, in order (prism-ui draws them; prism-ctl resolves names).
pub const SETTINGS_TABS: [&str; 19] = ["Appearance", "Wallpaper", "Desktop", "Widgets", "Calendar", "Bar", "Dock", "Launcher", "Search", "Notifications", "Lock Screen", "Greeter", "Power", "Display", "Connections", "Phone", "Capture", "Downloads", "System"];

/// A Settings tab by name (case, spaces and hyphens ignored; a unique prefix is enough) or by
/// its number counted from 1.
pub fn settings_tab(arg: &str) -> Option<usize> {
    if let Ok(n) = arg.parse::<usize>() {
        return (1..=SETTINGS_TABS.len()).contains(&n).then(|| n - 1);
    }
    let norm = |s: &str| s.chars().filter(|c| c.is_alphanumeric()).collect::<String>().to_lowercase();
    let want = norm(arg);
    if want.is_empty() {
        return None;
    }
    if let Some(i) = SETTINGS_TABS.iter().position(|t| norm(t) == want) {
        return Some(i);
    }
    let mut hits = SETTINGS_TABS.iter().enumerate().filter(|(_, t)| norm(t).starts_with(&want));
    match (hits.next(), hits.next()) {
        (Some((i, _)), None) => Some(i),
        _ => None,
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum DesktopEditAction {
    Toggle,
    Open,
    Close,
    Save,
    Discard,
    Status,
    Reset,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum LockAction {
    Lock,
    Status,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum BlueLightAction {
    Toggle,
    ManualToggle,
    SetFixedTime { start: String, end: String },
    SetSunsetSunriseManual { lat: String, lon: String },
    SetSunsetSunriseIp,
    SetTransitionMinutes(u32),
    Dump,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum DepthAction {
    Status,
    Generate,
    Clear,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum IndexAction {
    Rebuild,
    Status,
    Message,
    LastError,
    LastIndexed,
}

/// Structured IPC response returned to clients.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
#[serde(tag = "status", content = "data")]
pub enum IpcResponse {
    #[serde(rename = "ok")]
    Ok(Option<String>),

    #[serde(rename = "error")]
    Error(String),
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_tab_names() {
        assert_eq!(settings_tab("1"), Some(0));
        assert_eq!(settings_tab("19"), Some(18));
        assert_eq!(settings_tab("0"), None);
        assert_eq!(settings_tab("20"), None);
        assert_eq!(settings_tab("lock-screen"), Some(10));
        assert_eq!(settings_tab("Lock Screen"), Some(10));
        assert_eq!(settings_tab("wall"), Some(1));
        assert_eq!(settings_tab("cal"), Some(4));
        assert_eq!(settings_tab("dis"), Some(13));
        assert_eq!(settings_tab("wid"), Some(3));
        assert_eq!(settings_tab("down"), Some(17));
        // "D" is Desktop, Dock, Display or Downloads; "s" is Search or System.
        assert_eq!(settings_tab("d"), None);
        assert_eq!(settings_tab("s"), None);
        assert_eq!(settings_tab(""), None);
    }

    #[test]
    fn test_ipc_command_serialization() {
        let cmd = IpcCommand::Launcher(LauncherAction::Toggle);
        let serialized = serde_json::to_string(&cmd).unwrap();
        let deserialized: IpcCommand = serde_json::from_str(&serialized).unwrap();
        assert_eq!(cmd, deserialized);

        let lock_cmd = IpcCommand::Lock(LockAction::Lock);
        let lock_str = serde_json::to_string(&lock_cmd).unwrap();
        let lock_deser: IpcCommand = serde_json::from_str(&lock_str).unwrap();
        assert_eq!(lock_cmd, lock_deser);

        let ping_cmd = IpcCommand::Ping;
        let ping_str = serde_json::to_string(&ping_cmd).unwrap();
        let ping_deser: IpcCommand = serde_json::from_str(&ping_str).unwrap();
        assert_eq!(ping_cmd, ping_deser);

        let media_cmd = IpcCommand::Media(MediaAction::PlayPause);
        let media_str = serde_json::to_string(&media_cmd).unwrap();
        let media_deser: IpcCommand = serde_json::from_str(&media_str).unwrap();
        assert_eq!(media_cmd, media_deser);

        let wp_cmd = IpcCommand::Wallpaper(WallpaperAction::Get);
        let wp_str = serde_json::to_string(&wp_cmd).unwrap();
        let wp_deser: IpcCommand = serde_json::from_str(&wp_str).unwrap();
        assert_eq!(wp_cmd, wp_deser);

        let notif_cmd = IpcCommand::Notif(NotifAction::List);
        let notif_str = serde_json::to_string(&notif_cmd).unwrap();
        let notif_deser: IpcCommand = serde_json::from_str(&notif_str).unwrap();
        assert_eq!(notif_cmd, notif_deser);

        let osd_cmd = IpcCommand::Osd(OsdAction::VolumeDelta(5));
        let osd_str = serde_json::to_string(&osd_cmd).unwrap();
        let osd_deser: IpcCommand = serde_json::from_str(&osd_str).unwrap();
        assert_eq!(osd_cmd, osd_deser);

        let power_cmd = IpcCommand::Power(PowerAction::Reboot);
        let power_str = serde_json::to_string(&power_cmd).unwrap();
        let power_deser: IpcCommand = serde_json::from_str(&power_str).unwrap();
        assert_eq!(power_cmd, power_deser);

        let emoji_cmd = IpcCommand::Emoji(EmojiAction::Search("smile".to_string()));
        let emoji_str = serde_json::to_string(&emoji_cmd).unwrap();
        let emoji_deser: IpcCommand = serde_json::from_str(&emoji_str).unwrap();
        assert_eq!(emoji_cmd, emoji_deser);

        let net_cmd = IpcCommand::Network(NetworkAction::Status);
        let net_str = serde_json::to_string(&net_cmd).unwrap();
        let net_deser: IpcCommand = serde_json::from_str(&net_str).unwrap();
        assert_eq!(net_cmd, net_deser);

        let kb_cmd = IpcCommand::Keybinds(KeybindsAction::List);
        let kb_str = serde_json::to_string(&kb_cmd).unwrap();
        let kb_deser: IpcCommand = serde_json::from_str(&kb_str).unwrap();
        assert_eq!(kb_cmd, kb_deser);
    }

    #[test]
    fn test_ipc_response_serialization() {
        let resp = IpcResponse::Ok(Some("pong".to_string()));
        let s = serde_json::to_string(&resp).unwrap();
        let deser: IpcResponse = serde_json::from_str(&s).unwrap();
        assert_eq!(resp, deser);
    }
}

/// Send one command to prismd and wait for its reply (blocking; call off the render path).
pub fn request(cmd: &IpcCommand) -> Result<Option<String>, String> {
    use std::io::{BufRead, BufReader, Write};
    let mut stream = std::os::unix::net::UnixStream::connect(get_socket_path()).map_err(|e| e.to_string())?;
    stream.set_read_timeout(Some(std::time::Duration::from_secs(5))).ok();
    let mut payload = serde_json::to_string(cmd).map_err(|e| e.to_string())?;
    payload.push('\n');
    stream.write_all(payload.as_bytes()).map_err(|e| e.to_string())?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).map_err(|e| e.to_string())?;
    match serde_json::from_str::<IpcResponse>(&line).map_err(|e| e.to_string())? {
        IpcResponse::Ok(v) => Ok(v),
        IpcResponse::Error(e) => Err(e),
    }
}

#[cfg(test)]
mod timer_tests {
    use super::*;

    #[test]
    fn pomodoro_cycle() {
        let mut p = Pomodoro { phase: PomoPhase::Focus, done: 0, long_every: 3 };
        let mut seen = Vec::new();
        for _ in 0..7 {
            p = p.next();
            seen.push((p.phase, p.done));
        }
        use PomoPhase::*;
        assert_eq!(seen, vec![(ShortBreak, 1), (Focus, 1), (ShortBreak, 2), (Focus, 2), (LongBreak, 3), (Focus, 0), (ShortBreak, 1)]);
        assert_eq!(Pomodoro { phase: Focus, done: 1, long_every: 4 }.round_text(), "Focus 2 of 4");
        // Older prismd state without the field still reads.
        let t: TimerState = serde_json::from_str(r#"{"end_ms":null,"paused_ms":null,"total_ms":0,"sw_start_ms":null,"sw_acc_ms":0}"#).unwrap();
        assert!(t.pomo.is_none());
    }

    #[test]
    fn durations() {
        assert_eq!(parse_duration("5m"), Some(300));
        assert_eq!(parse_duration("90s"), Some(90));
        assert_eq!(parse_duration("1h30m"), Some(5400));
        assert_eq!(parse_duration("2:30"), Some(150));
        assert_eq!(parse_duration("10"), Some(600));
        assert_eq!(parse_duration("x"), None);
        assert_eq!(clock_text(61_000), "01:01");
        assert_eq!(clock_text(3_600_000), "1:00:00");
    }
}

/// A download being written in the Downloads folder (prismd's downloads watcher).
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct DownloadProgress {
    pub name: String,
    /// Bytes on disk so far.
    pub bytes: u64,
    /// Bytes per second over the last few seconds.
    pub rate: u64,
    /// How far along (0 to 1) when the browser says (its dock progress), else unknown.
    #[serde(default)]
    pub progress: Option<f64>,
    /// Prism's own downloads (dl.rs): the id for `prism-ctl download cancel`.
    #[serde(default)]
    pub id: Option<u64>,
}
