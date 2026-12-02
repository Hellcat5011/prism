//! How Settings is laid out: the tabs' icons, groups and header lines, and the section panels.

use prism_common::Config;

use crate::cairo_backend::Cairo;
use crate::desktop::layout::Rect;
use crate::svg;

/// Sidebar groups: name and first tab (the tabs of a group are next to each other).
pub const GROUPS: [(&str, usize); 6] = [("Look", 0), ("Desktop", 2), ("Panels & Search", 5), ("Lock & Power", 10), ("Devices", 13), ("Tools", 16)];
/// Height of a group's name in the sidebar.
pub const GROUP_H: f64 = 28.0;

/// Padding inside a section panel, the gap between panels, and the title's height in one.
pub const PAD: f64 = 20.0;
pub const GAP: f64 = 16.0;
pub const TITLE_H: f64 = 48.0;
/// Space above and below a panel's rows.
const PANEL_V: f64 = 4.0;
/// Two columns from this width; a lone narrow column is at most this wide.
const TWO_COLUMNS: f64 = 1080.0;
const LONE_W: f64 = 960.0;

/// A tab's icon (24x24, stroked).
fn icon_path(tab: usize) -> &'static str {
    match tab {
        // Appearance: palette
        0 => "M12 3a9 9 0 1 0 0 18c1.2 0 1.8-.8 1.8-1.7 0-1.3-1-1.6-1-2.7 0-.9.7-1.6 1.7-1.6H17a4 4 0 0 0 4-4c0-4.4-4-8-9-8zM7.5 11.5h.01M10 7.5h.01M14.5 7.5h.01M17 11h.01",
        // Wallpaper: picture
        1 => "M5 4h14a2 2 0 0 1 2 2v12a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2zM3 16l5-5 4 4 3-3 6 6M15.5 8.5h.01",
        // Desktop: screen
        2 => "M4 4h16a1 1 0 0 1 1 1v11a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1V5a1 1 0 0 1 1-1zM8 21h8M12 17v4",
        // Widgets: four tiles
        3 => "M4 4h6v6H4zM14 4h6v6h-6zM4 14h6v6H4zM14 14h6v6h-6z",
        // Calendar
        4 => "M5 5h14a1 1 0 0 1 1 1v13a1 1 0 0 1-1 1H5a1 1 0 0 1-1-1V6a1 1 0 0 1 1-1zM4 10h16M8 3v4M16 3v4",
        // Bar
        5 => "M4 4h16a1 1 0 0 1 1 1v14a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1V5a1 1 0 0 1 1-1zM3 9h18M6 6.5h3M15 6.5h3",
        // Dock
        6 => "M4 4h16a1 1 0 0 1 1 1v14a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1V5a1 1 0 0 1 1-1zM7 16h2M11 16h2M15 16h2",
        // Launcher: rocket-like arrow
        7 => "M12 3c3.5 2.5 5 6 5 10l-2 3H9l-2-3c0-4 1.500-7.500 5-10zM9 16l-2 4M15 16l2 4M12 9.500h.01M12 16v5",
        // Search
        8 => "M11 4a7 7 0 1 0 0 14 7 7 0 0 0 0-14zM16 16l5 5",
        // Notifications: bell
        9 => "M6 9a6 6 0 0 1 12 0c0 6 2.500 7 2.500 7h-17S6 15 6 9zM10 20a2 2 0 0 0 4 0",
        // Lock Screen
        10 => "M6 11h12a1 1 0 0 1 1 1v8a1 1 0 0 1-1 1H6a1 1 0 0 1-1-1v-8a1 1 0 0 1 1-1zM8 11V8a4 4 0 0 1 8 0v3M12 15v2",
        // Greeter: person
        11 => "M12 4a4 4 0 1 0 0 8 4 4 0 0 0 0-8zM4 21c0-4 3.500-6 8-6s8 2 8 6",
        // Power
        12 => "M12 3v9M6.500 7a8 8 0 1 0 11 0",
        // Display: sun
        13 => "M12 8a4 4 0 1 0 0 8 4 4 0 0 0 0-8zM12 2v2M12 20v2M4.900 4.900l1.400 1.400M17.700 17.700l1.400 1.400M2 12h2M20 12h2M4.900 19.100l1.400-1.400M17.700 6.300l1.400-1.400",
        // Connections: waves
        14 => "M2 9c6-5.500 14-5.500 20 0M5 13c4-3.700 10-3.700 14 0M8.500 16.500c2-1.800 5-1.800 7 0M12 20h.01",
        // Phone
        15 => "M8 2h8a2 2 0 0 1 2 2v16a2 2 0 0 1-2 2H8a2 2 0 0 1-2-2V4a2 2 0 0 1 2-2zM11 18h2",
        // Capture: camera
        16 => "M4 7h4l2-3h4l2 3h4a1 1 0 0 1 1 1v11a1 1 0 0 1-1 1H4a1 1 0 0 1-1-1V8a1 1 0 0 1 1-1zM12 9.500a3.500 3.500 0 1 0 0 7 3.500 3.500 0 0 0 0-7z",
        // Downloads
        17 => "M12 3v12M7 10l5 5 5-5M4 20h16",
        // System: sliders
        _ => "M4 6h10M18 6h2M4 12h2M10 12h10M4 18h8M16 18h4M14 4v4M6 10v4M16 16v4M8 10v4",
    }
}

pub fn icon(cr: *mut Cairo, tab: usize, x: f64, y: f64, size: f64, color: (f64, f64, f64, f64)) {
    svg::draw_path(cr, icon_path(tab), x, y, size, color, Some(1.8));
}

fn title_case(s: &str) -> String {
    s.split(['-', '_']).filter(|w| !w.is_empty()).map(|w| w[..1].to_uppercase() + &w[1..]).collect::<Vec<_>>().join(" ")
}

fn on_off(label: &str, on: bool) -> String {
    format!("{label} {}", if on { "on" } else { "off" })
}

/// The line under a tab's name: how things are set now.
pub fn summary(tab: usize, c: &Config) -> String {
    let parts: Vec<String> = match tab {
        0 => vec![title_case(&c.matugen_mode), on_off("Blur", c.blur_enabled), on_off("Shadows", c.shadows_enabled), on_off("Animations", c.animations_enabled)],
        1 => vec![if c.wallpaper_daemon == "prism-video" { "Video wallpaper".into() } else { "Still wallpaper".into() }, on_off("Depth effect", c.depth_enabled)],
        2 => vec!["Layout and hot corners".into()],
        3 => vec!["What the desktop shows, and how".into()],
        4 => vec!["Accounts, feeds and reminders".into()],
        5 if !c.bar.enabled => vec!["Off".into()],
        5 => vec![title_case(c.bar.style_id()), title_case(&c.bar.position), on_off("Auto-hide", c.bar.autohide)],
        6 if !c.dock.enabled => vec!["Off".into()],
        6 => vec![title_case(&c.dock.position), format!("{} px icons", c.dock.icon_size)],
        7 => vec![format!("{} design", title_case(&c.launcher_theme))],
        8 => {
            let mut on = Vec::new();
            for (name, set) in [("Apps", c.search_enable_apps), ("Files", c.search_enable_files), ("Folders", c.search_enable_folders), ("Quick answers", c.quick_answers)] {
                if set {
                    on.push(name.to_string());
                }
            }
            if on.is_empty() { vec!["Nothing is searched".into()] } else { on }
        }
        9 => vec![format!("Popups {}", c.notification_popup_position.replace(['-', '_'], " ")), on_off("Sound", c.notification_sound)],
        10 => vec![format!("{} design", title_case(&c.lockscreen_theme)), if c.manage_idle { "Locks when idle".into() } else { "Idle not managed".into() }],
        11 => vec![if c.greeter_theme == "mirror" { "Same as the lock screen".into() } else { format!("{} design", title_case(&c.greeter_theme)) }],
        12 => vec![format!("{} menu", title_case(&c.power_theme)), on_off("Hold to confirm", c.power_hold_to_confirm)],
        13 => vec![on_off("Blue light filter", c.blue_light_enabled)],
        14 => vec!["Network and Bluetooth".into()],
        15 => vec![on_off("Phone sync", c.phone_enabled)],
        16 => vec![format!("{} FPS", c.capture_fps), c.capture_container.to_uppercase(), on_off("Replay buffer", c.replay_enabled)],
        17 => vec![format!("{} at once", c.download_max_active), format!("{} connections", c.download_connections)],
        _ => vec![format!("Prism {}", env!("CARGO_PKG_VERSION"))],
    };
    parts.join("  \u{00B7}  ")
}

/// One section: its rows are `start..end` of the shown rows.
pub struct Section {
    pub start: usize,
    pub end: usize,
    /// Needs the whole width (style previews, pills, the module board).
    pub wide: bool,
    /// Rows it has in all, shown or not: picks its column, so that a row appearing or
    /// disappearing does not move other sections across.
    pub weight: usize,
    /// Drawn above its first row (search results: the tab's name).
    pub title: Option<&'static str>,
    pub panel: Rect,
}

/// Give every section its panel's x and width (y and height follow from `stack`).
/// `lone`: one centred column (search results).
pub fn columns(sections: &mut [Section], list: Rect, lone: bool) {
    let two = !lone && list.w >= TWO_COLUMNS;
    let col_w = (list.w - GAP) / 2.0;
    let any_wide = sections.iter().any(|s| s.wide);
    let whole = if two && sections.len() > 1 || any_wide { list.w } else { list.w.min(LONE_W) };
    let full = (list.x + (list.w - whole) / 2.0, whole);
    let mut k = 0;
    while k < sections.len() {
        let run = sections[k..].iter().take_while(|s| !s.wide).count();
        if run < 2 || !two {
            let n = run.max(1);
            for s in &mut sections[k..k + n] {
                (s.panel.x, s.panel.w) = full;
            }
            k += n;
            continue;
        }
        let mut weight = [0usize; 2];
        for s in &mut sections[k..k + run] {
            let c = usize::from(weight[1] < weight[0]);
            // The title and padding weigh about as much as a row.
            weight[c] += s.weight + 1;
            (s.panel.x, s.panel.w) = (list.x + c as f64 * (col_w + GAP), col_w);
        }
        k += run;
    }
}

/// Stack the panels (tops from 0) and return each row's top and the whole height.
pub fn stack(sections: &mut [Section], heights: &[f64]) -> (Vec<f64>, f64) {
    let mut tops = vec![0.0; heights.len()];
    // The panels placed so far, to find the lowest edge above a new one.
    let mut placed: Vec<Rect> = Vec::new();
    for s in sections.iter_mut() {
        let y = placed.iter().filter(|r| r.x < s.panel.x + s.panel.w && s.panel.x < r.x + r.w).map(|r| r.y + r.h + GAP).fold(0.0, f64::max);
        let mut at = y + PANEL_V + if s.title.is_some() { TITLE_H - 8.0 } else { 0.0 };
        for k in s.start..s.end {
            tops[k] = at;
            at += heights[k];
        }
        s.panel.y = y;
        s.panel.h = at + PANEL_V - y;
        placed.push(s.panel);
    }
    (tops, placed.iter().map(|r| r.y + r.h).fold(0.0, f64::max))
}

/// Width of a row's control in a panel whose rows are `w` wide.
pub fn control_w(w: f64) -> f64 {
    (w * 0.40).clamp(200.0, 360.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn section(wide: bool, weight: usize, k: usize) -> Section {
        Section { start: k, end: k + 1, wide, weight, title: None, panel: Rect::default() }
    }

    #[test]
    fn panels_never_overlap() {
        let list = Rect { x: 10.0, y: 0.0, w: 1356.0, h: 900.0 };
        let mut s: Vec<Section> = [(false, 5), (false, 2), (true, 3), (false, 1), (true, 1), (false, 4), (false, 4), (false, 1)].iter().enumerate().map(|(k, (w, n))| section(*w, *n, k)).collect();
        columns(&mut s, list, false);
        let (_, h) = stack(&mut s, &[300.0, 90.0, 200.0, 50.0, 60.0, 120.0, 70.0, 80.0]);
        for (a, x) in s.iter().enumerate() {
            assert!(x.panel.x >= list.x && x.panel.x + x.panel.w <= list.x + list.w + 0.01 && x.panel.y + x.panel.h <= h + 0.01);
            for y in &s[a + 1..] {
                let (p, q) = (x.panel, y.panel);
                assert!(p.x + p.w <= q.x || q.x + q.w <= p.x || p.y + p.h <= q.y || q.y + q.h <= p.y);
            }
        }
    }

    #[test]
    fn every_tab_has_a_group() {
        assert!(GROUPS.windows(2).all(|g| g[0].1 < g[1].1) && GROUPS[0].1 == 0 && GROUPS[5].1 < prism_common::ipc::SETTINGS_TABS.len());
    }
}
