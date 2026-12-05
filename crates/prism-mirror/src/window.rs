//! The mirror window: an xdg toplevel whose own buffer is the background and a navigation
//! bar (Back, Home, Recents, volume), with the phone's picture on a subsurface scaled by
//! wp_viewporter to fit (letterboxed, aspect kept). Mouse and touch go to the phone as
//! touches, the wheel as scrolling, keys as text or Android key codes. Right click = Back,
//! middle click = Home. Ctrl+V pastes this computer's clipboard on the phone; what the
//! phone copies lands on this computer's clipboard.

use crate::control::*;
use crate::keys::{self, android_keycode};
use crate::video::{Pool, VideoMsg, FREE, SHOWN, SLOTS};
use std::collections::HashMap;
use std::os::fd::{AsFd, AsRawFd};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};
use wayland_client::protocol::{
    wl_buffer::{self, WlBuffer},
    wl_callback::{self, WlCallback},
    wl_compositor::WlCompositor,
    wl_keyboard::{self, WlKeyboard},
    wl_pointer::{self, WlPointer},
    wl_registry::{self, WlRegistry},
    wl_seat::{self, WlSeat},
    wl_shm::{self, WlShm},
    wl_shm_pool::WlShmPool,
    wl_subcompositor::WlSubcompositor,
    wl_subsurface::WlSubsurface,
    wl_surface::{self, WlSurface},
    wl_touch::{self, WlTouch},
};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, WEnum};
use wayland_protocols::wp::viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter};
use wayland_protocols::xdg::decoration::zv1::client::{
    zxdg_decoration_manager_v1::ZxdgDecorationManagerV1,
    zxdg_toplevel_decoration_v1::{self, ZxdgToplevelDecorationV1},
};
use wayland_protocols::xdg::shell::client::{
    xdg_surface::{self, XdgSurface},
    xdg_toplevel::{self, XdgToplevel},
    xdg_wm_base::{self, XdgWmBase},
};
use xkbcommon::xkb;

/// Height of the navigation bar (logical pixels).
const NAV: i32 = 44;
const BTN_LEFT: u32 = 0x110;
const BTN_RIGHT: u32 = 0x111;
const BTN_MIDDLE: u32 = 0x112;
const BTN_SIDE: u32 = 0x113;
const BTN_EXTRA: u32 = 0x114;

#[derive(Clone, Copy, PartialEq, Debug)]
enum NavButton {
    VolumeDown,
    Back,
    Home,
    Recents,
    VolumeUp,
}

const NAV_BUTTONS: [NavButton; 5] = [NavButton::VolumeDown, NavButton::Back, NavButton::Home, NavButton::Recents, NavButton::VolumeUp];

pub enum Ui {
    Video(VideoMsg),
    Ended(String),
}

struct Buffers {
    pool: Arc<Pool>,
    wl_pool: WlShmPool,
    bufs: Vec<WlBuffer>,
}

struct State {
    compositor: Option<WlCompositor>,
    subcompositor: Option<WlSubcompositor>,
    shm: Option<WlShm>,
    wm: Option<XdgWmBase>,
    viewporter: Option<WpViewporter>,
    decorations: Option<ZxdgDecorationManagerV1>,
    seat: Option<WlSeat>,
    pointer: Option<WlPointer>,
    keyboard: Option<WlKeyboard>,
    touch: Option<WlTouch>,

    surface: Option<WlSurface>,
    xdg_surface: Option<XdgSurface>,
    toplevel: Option<XdgToplevel>,
    video_surface: Option<WlSurface>,
    subsurface: Option<WlSubsurface>,
    video_viewport: Option<WpViewport>,
    main_viewport: Option<WpViewport>,

    /// Window size (logical), from configure; 0 = ours to pick.
    width: i32,
    height: i32,
    configured: bool,
    scale: i32,
    /// The navigation bar buffer (redrawn on resize or hover).
    nav_buf: Option<(WlBuffer, WlShmPool, i32, i32)>,
    nav_dirty: bool,
    hover: Option<NavButton>,
    pressed_nav: Option<NavButton>,
    colors: Colors,

    pools: Vec<Buffers>,
    current_pool: u64,
    /// A decoded frame waiting for the next frame callback.
    pending: Option<usize>,
    frame_pending: bool,
    /// Picture rectangle in the window (logical).
    video_rect: (i32, i32, i32, i32),

    // Input.
    on_video: bool,
    on_main: bool,
    px: f64,
    py: f64,
    buttons: u32,
    xkb_ctx: xkb::Context,
    xkb_state: Option<xkb::State>,
    repeat_rate: i32,
    repeat_delay: i32,
    repeat: Option<(u32, Vec<Control>, Instant)>,
    /// Keys sent as key codes, so their release goes too.
    keys_down: HashMap<u32, (u32, u32)>,
    touches: HashMap<i32, (f64, f64)>,
    scroll_acc: (f64, f64),
    clip_seq: u64,

    control: Sender<Control>,
    closed: bool,
}

#[derive(Clone, Copy)]
struct Colors {
    bg: [u8; 4],
    nav: [u8; 4],
    icon: [u8; 4],
    hover: [u8; 4],
}

fn parse_hex(s: &str, alpha: u8) -> [u8; 4] {
    let s = s.trim_start_matches('#');
    let v = u32::from_str_radix(s.get(0..6).unwrap_or("202020"), 16).unwrap_or(0x202020);
    // BGRA (premultiplied; alpha is 255 or applied by the caller).
    [(v & 0xff) as u8, ((v >> 8) & 0xff) as u8, ((v >> 16) & 0xff) as u8, alpha]
}

fn theme_colors() -> Colors {
    let t = prism_common::Theme::load();
    Colors { bg: [0, 0, 0, 255], nav: parse_hex(&t.surface, 255), icon: parse_hex(&t.on_surface, 255), hover: parse_hex(&t.surface_variant, 255) }
}

pub fn run(title: &str, ui: Receiver<Ui>, wake_fd: std::os::fd::OwnedFd, control: Sender<Control>) -> Result<String, String> {
    let conn = Connection::connect_to_env().map_err(|e| format!("Wayland: {e}"))?;
    let mut queue: EventQueue<State> = conn.new_event_queue();
    let qh = queue.handle();
    conn.display().get_registry(&qh, ());
    let mut st = State {
        compositor: None,
        subcompositor: None,
        shm: None,
        wm: None,
        viewporter: None,
        decorations: None,
        seat: None,
        pointer: None,
        keyboard: None,
        touch: None,
        surface: None,
        xdg_surface: None,
        toplevel: None,
        video_surface: None,
        subsurface: None,
        video_viewport: None,
        main_viewport: None,
        width: 0,
        height: 0,
        configured: false,
        scale: 1,
        nav_buf: None,
        nav_dirty: true,
        hover: None,
        pressed_nav: None,
        colors: theme_colors(),
        pools: Vec::new(),
        current_pool: 0,
        pending: None,
        frame_pending: false,
        video_rect: (0, 0, 0, 0),
        on_video: false,
        on_main: false,
        px: 0.0,
        py: 0.0,
        buttons: 0,
        xkb_ctx: xkb::Context::new(xkb::CONTEXT_NO_FLAGS),
        xkb_state: None,
        repeat_rate: 25,
        repeat_delay: 600,
        repeat: None,
        keys_down: HashMap::new(),
        touches: HashMap::new(),
        scroll_acc: (0.0, 0.0),
        clip_seq: 1,
        control,
        closed: false,
    };
    queue.roundtrip(&mut st).map_err(|e| e.to_string())?;
    let (Some(compositor), Some(sub), Some(wm), Some(vp)) = (st.compositor.clone(), st.subcompositor.clone(), st.wm.clone(), st.viewporter.clone()) else {
        return Err("the compositor lacks xdg-shell, subsurfaces or wp_viewporter".into());
    };
    if st.shm.is_none() {
        return Err("the compositor has no wl_shm".into());
    }
    let surface = compositor.create_surface(&qh, ());
    let xdg_surface = wm.get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg_surface.get_toplevel(&qh, ());
    toplevel.set_title(title.to_string());
    toplevel.set_app_id("prism-mirror".to_string());
    toplevel.set_min_size(160, 240);
    if let Some(dm) = &st.decorations {
        let d = dm.get_toplevel_decoration(&toplevel, &qh, ());
        d.set_mode(zxdg_toplevel_decoration_v1::Mode::ServerSide);
    }
    let video_surface = compositor.create_surface(&qh, ());
    let subsurface = sub.get_subsurface(&video_surface, &surface, &qh, ());
    subsurface.set_desync();
    st.video_viewport = Some(vp.get_viewport(&video_surface, &qh, ()));
    st.main_viewport = Some(vp.get_viewport(&surface, &qh, ()));
    surface.commit();
    st.surface = Some(surface);
    st.xdg_surface = Some(xdg_surface);
    st.toplevel = Some(toplevel);
    st.video_surface = Some(video_surface);
    st.subsurface = Some(subsurface);

    let wl_fd = conn.as_fd().as_raw_fd();
    let mut ended: Option<String> = None;
    while !st.closed && ended.is_none() {
        conn.flush().ok();
        let guard = queue.prepare_read();
        let timeout = st.repeat.as_ref().map(|(_, _, at)| at.saturating_duration_since(Instant::now()).as_millis() as i32).unwrap_or(-1);
        let mut fds = [libc::pollfd { fd: wl_fd, events: libc::POLLIN, revents: 0 }, libc::pollfd { fd: wake_fd.as_raw_fd(), events: libc::POLLIN, revents: 0 }];
        let n = unsafe { libc::poll(fds.as_mut_ptr(), 2, timeout) };
        if let Some(g) = guard {
            if n > 0 && fds[0].revents & libc::POLLIN != 0 {
                if let Err(e) = g.read() {
                    if !matches!(&e, wayland_client::backend::WaylandError::Io(io) if io.kind() == std::io::ErrorKind::WouldBlock) {
                        return Err(format!("Wayland: {e}"));
                    }
                }
            } else {
                drop(g);
            }
        }
        queue.dispatch_pending(&mut st).map_err(|e| e.to_string())?;
        if fds[1].revents & libc::POLLIN != 0 {
            let mut b = [0u8; 256];
            unsafe { libc::read(wake_fd.as_raw_fd(), b.as_mut_ptr() as *mut libc::c_void, b.len()) };
        }
        while let Ok(m) = ui.try_recv() {
            match m {
                Ui::Video(VideoMsg::Pool(p)) => st.add_pool(p, &qh),
                Ui::Video(VideoMsg::Frame { pool, slot }) => st.on_frame(pool, slot, &qh),
                Ui::Video(VideoMsg::Ended(e)) | Ui::Ended(e) => ended = Some(e),
            }
        }
        st.key_repeat();
        if st.configured && st.nav_dirty {
            st.draw_main(&qh);
        }
    }
    Ok(ended.unwrap_or_else(|| "closed".into()))
}

impl State {
    fn add_pool(&mut self, pool: Arc<Pool>, qh: &QueueHandle<State>) {
        let shm = self.shm.as_ref().unwrap();
        let wl_pool = shm.create_pool(pool.fd.as_fd(), pool.total_size() as i32, qh, ());
        let bufs = (0..SLOTS)
            .map(|i| wl_pool.create_buffer((i * pool.slot_size()) as i32, pool.w as i32, pool.h as i32, pool.stride as i32, wl_shm::Format::Argb8888, qh, (pool.id, i)))
            .collect();
        self.current_pool = pool.id;
        self.pools.push(Buffers { pool, wl_pool, bufs });
        // Keep only the newest two pools (the older one may still be on screen).
        while self.pools.len() > 2 {
            let old = self.pools.remove(0);
            for b in old.bufs {
                b.destroy();
            }
            old.wl_pool.destroy();
        }
        // Lay out again for the new picture size.
        self.nav_dirty = true;
    }

    fn pool(&self, id: u64) -> Option<&Buffers> {
        self.pools.iter().find(|p| p.pool.id == id)
    }

    fn on_frame(&mut self, pool: u64, slot: usize, _qh: &QueueHandle<State>) {
        if pool != self.current_pool {
            if let Some(p) = self.pool(pool) {
                p.pool.state[slot].store(FREE, Ordering::Release);
            }
            return;
        }
        if let Some(old) = self.pending.replace(slot) {
            if let Some(p) = self.pool(pool) {
                p.pool.state[old].store(FREE, Ordering::Release);
            }
        }
        if !self.frame_pending && self.configured {
            self.present(_qh);
        }
    }

    fn present(&mut self, qh: &QueueHandle<State>) {
        let Some(slot) = self.pending.take() else { return };
        let Some(b) = self.pools.iter().find(|p| p.pool.id == self.current_pool) else { return };
        let vs = self.video_surface.as_ref().unwrap();
        b.pool.state[slot].store(SHOWN, Ordering::Release);
        vs.attach(Some(&b.bufs[slot]), 0, 0);
        vs.damage_buffer(0, 0, i32::MAX, i32::MAX);
        vs.frame(qh, ());
        self.frame_pending = true;
        vs.commit();
    }

    fn video_size(&self) -> (u32, u32) {
        self.pools.iter().find(|p| p.pool.id == self.current_pool).map(|p| (p.pool.w, p.pool.h)).unwrap_or((1080, 2340))
    }

    /// Window size: the compositor's, else one that fits the picture at a comfortable height.
    fn window_size(&self) -> (i32, i32) {
        if self.width > 0 && self.height > 0 {
            return (self.width, self.height);
        }
        let (vw, vh) = self.video_size();
        let h = 860;
        ((h as f64 * vw as f64 / vh as f64).round() as i32, h + NAV)
    }

    fn layout(&mut self) {
        let (w, h) = self.window_size();
        let (vw, vh) = self.video_size();
        let area_h = (h - NAV).max(1);
        let k = (w as f64 / vw as f64).min(area_h as f64 / vh as f64);
        let (dw, dh) = (((vw as f64 * k).round() as i32).max(1), ((vh as f64 * k).round() as i32).max(1));
        let (x, y) = ((w - dw) / 2, (area_h - dh) / 2);
        self.video_rect = (x, y, dw, dh);
        if let (Some(ss), Some(vp)) = (&self.subsurface, &self.video_viewport) {
            ss.set_position(x, y);
            vp.set_destination(dw, dh);
        }
    }

    fn nav_rects(&self) -> Vec<(NavButton, i32, i32, i32)> {
        let (w, h) = self.window_size();
        let bw = 56.min(w / NAV_BUTTONS.len() as i32);
        let total = bw * NAV_BUTTONS.len() as i32;
        let x0 = (w - total) / 2;
        NAV_BUTTONS.iter().enumerate().map(|(i, b)| (*b, x0 + i as i32 * bw, h - NAV, bw)).collect()
    }

    fn nav_at(&self, x: f64, y: f64) -> Option<NavButton> {
        self.nav_rects().into_iter().find(|(_, bx, by, bw)| x >= *bx as f64 && x < (*bx + *bw) as f64 && y >= *by as f64).map(|(b, ..)| b)
    }

    /// Draw the window's own buffer: black behind the picture, the bar below.
    fn draw_main(&mut self, qh: &QueueHandle<State>) {
        self.nav_dirty = false;
        self.layout();
        let (w, h) = self.window_size();
        let s = self.scale.max(1);
        let (pw, ph) = (w * s, h * s);
        let stride = pw * 4;
        let size = (stride * ph) as usize;
        let fd = unsafe { libc::memfd_create(c"prism-mirror-ui".as_ptr(), libc::MFD_CLOEXEC) };
        if fd < 0 || unsafe { libc::ftruncate(fd, size as libc::off_t) } < 0 {
            return;
        }
        let fd = unsafe { <std::os::fd::OwnedFd as std::os::fd::FromRawFd>::from_raw_fd(fd) };
        let map = unsafe { libc::mmap(std::ptr::null_mut(), size, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_SHARED, fd.as_raw_fd(), 0) };
        if map == libc::MAP_FAILED {
            return;
        }
        let px = unsafe { std::slice::from_raw_parts_mut(map as *mut u8, size) };
        let c = self.colors;
        let nav_top = (h - NAV) * s;
        for y in 0..ph {
            let col = if y >= nav_top { c.nav } else { c.bg };
            let row = &mut px[(y * stride) as usize..((y + 1) * stride) as usize];
            for p in row.as_chunks_mut::<4>().0 {
                p.copy_from_slice(&col);
            }
        }
        for (b, bx, by, bw) in self.nav_rects() {
            let (cx, cy) = ((bx as f64 + bw as f64 / 2.0) * s as f64, (by as f64 + NAV as f64 / 2.0) * s as f64);
            if self.hover == Some(b) || self.pressed_nav == Some(b) {
                let r = 17.0 * s as f64;
                let col = c.hover;
                shade(px, stride, pw, ph, cx, cy, r + 1.0, |x, y| r - ((x - cx).hypot(y - cy)), col);
            }
            draw_icon(px, stride, pw, ph, b, cx, cy, s as f64, c.icon);
        }
        unsafe { libc::munmap(map, size) };
        let shm = self.shm.as_ref().unwrap();
        let pool = shm.create_pool(fd.as_fd(), size as i32, qh, ());
        let buf = pool.create_buffer(0, pw, ph, stride, wl_shm::Format::Argb8888, qh, (0u64, usize::MAX));
        let surface = self.surface.as_ref().unwrap();
        surface.attach(Some(&buf), 0, 0);
        if let Some(vp) = &self.main_viewport {
            vp.set_destination(w, h);
        }
        surface.damage_buffer(0, 0, pw, ph);
        surface.commit();
        if let Some((ob, op, ..)) = self.nav_buf.replace((buf, pool, pw, ph)) {
            ob.destroy();
            op.destroy();
        }
    }

    fn video_pos(&self, x: f64, y: f64) -> Position {
        let (vw, vh) = self.video_size();
        let (_, _, dw, dh) = self.video_rect;
        let fx = (x / dw.max(1) as f64 * vw as f64).clamp(0.0, vw as f64 - 1.0);
        let fy = (y / dh.max(1) as f64 * vh as f64).clamp(0.0, vh as f64 - 1.0);
        Position { x: fx as i32, y: fy as i32, w: vw as u16, h: vh as u16 }
    }

    fn send(&self, c: Control) {
        let _ = self.control.send(c);
    }

    fn key_tap(&self, keycode: u32) {
        self.send(Control::Key { action: ACTION_DOWN, keycode, repeat: 0, meta: 0 });
        self.send(Control::Key { action: ACTION_UP, keycode, repeat: 0, meta: 0 });
    }

    fn nav_press(&self, b: NavButton) {
        match b {
            NavButton::Back => {
                self.send(Control::BackOrScreenOn { action: ACTION_DOWN });
                self.send(Control::BackOrScreenOn { action: ACTION_UP });
            }
            NavButton::Home => self.key_tap(keys::KEYCODE_HOME),
            NavButton::Recents => self.key_tap(keys::KEYCODE_APP_SWITCH),
            NavButton::VolumeDown => self.key_tap(keys::KEYCODE_VOLUME_DOWN),
            NavButton::VolumeUp => self.key_tap(keys::KEYCODE_VOLUME_UP),
        }
    }

    fn meta(&self) -> (u32, bool) {
        let Some(s) = &self.xkb_state else { return (0, false) };
        let on = |m: &str| s.mod_name_is_active(m, xkb::STATE_MODS_EFFECTIVE);
        let mut meta = 0;
        if on(xkb::MOD_NAME_SHIFT) {
            meta |= keys::META_SHIFT;
        }
        if on(xkb::MOD_NAME_CTRL) {
            meta |= keys::META_CTRL;
        }
        if on(xkb::MOD_NAME_ALT) {
            meta |= keys::META_ALT;
        }
        if on(xkb::MOD_NAME_LOGO) {
            meta |= keys::META_META;
        }
        (meta, meta & (keys::META_CTRL | keys::META_ALT | keys::META_META) != 0)
    }

    fn key_press(&mut self, key: u32) {
        let Some(st) = &self.xkb_state else { return };
        let code = xkb::Keycode::new(key + 8);
        let sym = st.key_get_one_sym(code).raw();
        let text = st.key_get_utf8(code);
        let (meta, chord) = self.meta();
        // Ctrl+V: this computer's clipboard to the phone, pasted there.
        if chord && meta & keys::META_CTRL != 0 && meta & (keys::META_ALT | keys::META_META) == 0 && (sym == xkb::keysyms::KEY_v || sym == xkb::keysyms::KEY_V) {
            if let Some(t) = prism_common::wlclip::paste_text() {
                self.clip_seq += 1;
                self.send(Control::SetClipboard { sequence: self.clip_seq, paste: true, text: t });
            }
            return;
        }
        let printable = !text.is_empty() && !text.chars().any(|c| c.is_control());
        let msgs = if printable && !chord {
            vec![Control::Text(text)]
        } else if let Some(kc) = android_keycode(sym) {
            self.keys_down.insert(key, (kc, meta));
            vec![Control::Key { action: ACTION_DOWN, keycode: kc, repeat: 0, meta }]
        } else {
            return;
        };
        for m in &msgs {
            self.send(m.clone());
        }
        let repeats = self.keymap_repeats(key);
        if repeats && self.repeat_rate > 0 {
            self.repeat = Some((key, msgs, Instant::now() + Duration::from_millis(self.repeat_delay.max(0) as u64)));
        }
    }

    fn keymap_repeats(&self, key: u32) -> bool {
        self.xkb_state.as_ref().map(|s| s.get_keymap().key_repeats(xkb::Keycode::new(key + 8))).unwrap_or(false)
    }

    fn key_release(&mut self, key: u32) {
        if self.repeat.as_ref().is_some_and(|(k, ..)| *k == key) {
            self.repeat = None;
        }
        if let Some((kc, meta)) = self.keys_down.remove(&key) {
            self.send(Control::Key { action: ACTION_UP, keycode: kc, repeat: 0, meta });
        }
    }

    fn key_repeat(&mut self) {
        let Some((_, msgs, at)) = &mut self.repeat else { return };
        if Instant::now() < *at {
            return;
        }
        *at = Instant::now() + Duration::from_millis((1000 / self.repeat_rate.max(1)) as u64);
        let msgs: Vec<Control> = msgs
            .iter()
            .map(|m| match m {
                Control::Key { keycode, meta, .. } => Control::Key { action: ACTION_DOWN, keycode: *keycode, repeat: 1, meta: *meta },
                other => other.clone(),
            })
            .collect();
        for m in msgs {
            self.send(m);
        }
    }

    fn pointer_button(&mut self, button: u32, pressed: bool) {
        if self.on_main && !self.on_video {
            if button == BTN_LEFT {
                let hit = self.nav_at(self.px, self.py);
                if pressed {
                    self.pressed_nav = hit;
                } else {
                    if let (Some(a), Some(b)) = (self.pressed_nav, hit) {
                        if a == b {
                            self.nav_press(a);
                        }
                    }
                    self.pressed_nav = None;
                }
                self.nav_dirty = true;
            }
            return;
        }
        let pos = self.video_pos(self.px, self.py);
        match button {
            BTN_LEFT => {
                let action = if pressed { ACTION_DOWN } else { ACTION_UP };
                if pressed {
                    self.buttons |= BUTTON_PRIMARY;
                } else {
                    self.buttons &= !BUTTON_PRIMARY;
                }
                self.send(Control::Touch { action, pointer: POINTER_MOUSE, pos, pressure: if pressed { 1.0 } else { 0.0 }, action_button: BUTTON_PRIMARY, buttons: self.buttons });
            }
            BTN_RIGHT => self.send(Control::BackOrScreenOn { action: if pressed { ACTION_DOWN } else { ACTION_UP } }),
            BTN_MIDDLE => self.send(Control::Key { action: if pressed { ACTION_DOWN } else { ACTION_UP }, keycode: keys::KEYCODE_HOME, repeat: 0, meta: 0 }),
            BTN_SIDE => self.send(Control::Key { action: if pressed { ACTION_DOWN } else { ACTION_UP }, keycode: keys::KEYCODE_APP_SWITCH, repeat: 0, meta: 0 }),
            BTN_EXTRA if pressed => self.send(Control::ExpandNotifications),
            _ => {}
        }
    }

    fn pointer_motion(&mut self) {
        if self.on_video && self.buttons & BUTTON_PRIMARY != 0 {
            let pos = self.video_pos(self.px, self.py);
            self.send(Control::Touch { action: ACTION_MOVE, pointer: POINTER_MOUSE, pos, pressure: 1.0, action_button: 0, buttons: self.buttons });
        } else if self.on_main && !self.on_video {
            let h = self.nav_at(self.px, self.py);
            if h != self.hover {
                self.hover = h;
                self.nav_dirty = true;
            }
        }
    }
}

/// Fill pixels where `coverage(x, y)` (signed distance in px, positive inside) > 0.
fn shade(px: &mut [u8], stride: i32, pw: i32, ph: i32, cx: f64, cy: f64, r: f64, coverage: impl Fn(f64, f64) -> f64, col: [u8; 4]) {
    let (x0, x1) = (((cx - r).floor() as i32).max(0), ((cx + r).ceil() as i32).min(pw - 1));
    let (y0, y1) = (((cy - r).floor() as i32).max(0), ((cy + r).ceil() as i32).min(ph - 1));
    for y in y0..=y1 {
        for x in x0..=x1 {
            let a = coverage(x as f64 + 0.5, y as f64 + 0.5).clamp(0.0, 1.0);
            if a <= 0.0 {
                continue;
            }
            let i = (y * stride + x * 4) as usize;
            for c in 0..4 {
                px[i + c] = (px[i + c] as f64 * (1.0 - a) + col[c] as f64 * a).round() as u8;
            }
        }
    }
}

fn seg_dist(px: f64, py: f64, ax: f64, ay: f64, bx: f64, by: f64) -> f64 {
    let (dx, dy) = (bx - ax, by - ay);
    let t = (((px - ax) * dx + (py - ay) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
    (px - ax - t * dx).hypot(py - ay - t * dy)
}

/// Line icons as distance fields: ◁ ○ ▢ − +, 2 px strokes.
fn draw_icon(px: &mut [u8], stride: i32, pw: i32, ph: i32, b: NavButton, cx: f64, cy: f64, s: f64, col: [u8; 4]) {
    let half = 1.0 * s;
    let r = 9.0 * s;
    let line = |segs: Vec<(f64, f64, f64, f64)>| move |x: f64, y: f64| half + 0.5 - segs.iter().map(|&(ax, ay, bx, by)| seg_dist(x, y, ax, ay, bx, by)).fold(f64::MAX, f64::min);
    match b {
        NavButton::Back => {
            let (l, t, bt) = (cx - r * 0.7, cy - r, cy + r);
            let rx = cx + r * 0.7;
            shade(px, stride, pw, ph, cx, cy, r + 3.0, line(vec![(rx, t, l, cy), (l, cy, rx, bt), (rx, bt, rx, t)]), col);
        }
        NavButton::Home => shade(px, stride, pw, ph, cx, cy, r + 3.0, |x, y| half + 0.5 - ((x - cx).hypot(y - cy) - r * 0.85).abs(), col),
        NavButton::Recents => {
            let e = r * 0.8;
            shade(px, stride, pw, ph, cx, cy, r + 3.0, line(vec![(cx - e, cy - e, cx + e, cy - e), (cx + e, cy - e, cx + e, cy + e), (cx + e, cy + e, cx - e, cy + e), (cx - e, cy + e, cx - e, cy - e)]), col);
        }
        NavButton::VolumeDown => shade(px, stride, pw, ph, cx, cy, r + 3.0, line(vec![(cx - r * 0.7, cy, cx + r * 0.7, cy)]), col),
        NavButton::VolumeUp => shade(px, stride, pw, ph, cx, cy, r + 3.0, line(vec![(cx - r * 0.7, cy, cx + r * 0.7, cy), (cx, cy - r * 0.7, cx, cy + r * 0.7)]), col),
    }
}

// ── Wayland plumbing ──

impl Dispatch<WlRegistry, ()> for State {
    fn event(st: &mut State, reg: &WlRegistry, ev: wl_registry::Event, _: &(), _: &Connection, qh: &QueueHandle<State>) {
        if let wl_registry::Event::Global { name, interface, version } = ev {
            match interface.as_str() {
                "wl_compositor" => st.compositor = Some(reg.bind(name, version.min(6), qh, ())),
                "wl_subcompositor" => st.subcompositor = Some(reg.bind(name, 1, qh, ())),
                "wl_shm" => st.shm = Some(reg.bind(name, 1, qh, ())),
                "xdg_wm_base" => st.wm = Some(reg.bind(name, version.min(5), qh, ())),
                "wp_viewporter" => st.viewporter = Some(reg.bind(name, 1, qh, ())),
                "zxdg_decoration_manager_v1" => st.decorations = Some(reg.bind(name, 1, qh, ())),
                "wl_seat" if st.seat.is_none() => st.seat = Some(reg.bind(name, version.min(8), qh, ())),
                _ => {}
            }
        }
    }
}

impl Dispatch<XdgWmBase, ()> for State {
    fn event(_: &mut State, wm: &XdgWmBase, ev: xdg_wm_base::Event, _: &(), _: &Connection, _: &QueueHandle<State>) {
        if let xdg_wm_base::Event::Ping { serial } = ev {
            wm.pong(serial);
        }
    }
}

impl Dispatch<XdgSurface, ()> for State {
    fn event(st: &mut State, s: &XdgSurface, ev: xdg_surface::Event, _: &(), _: &Connection, qh: &QueueHandle<State>) {
        if let xdg_surface::Event::Configure { serial } = ev {
            s.ack_configure(serial);
            if !st.configured {
                eprintln!("[prism-mirror] window shown");
            }
            st.configured = true;
            st.draw_main(qh);
            if !st.frame_pending {
                st.present(qh);
            }
        }
    }
}

impl Dispatch<XdgToplevel, ()> for State {
    fn event(st: &mut State, _: &XdgToplevel, ev: xdg_toplevel::Event, _: &(), _: &Connection, _: &QueueHandle<State>) {
        match ev {
            xdg_toplevel::Event::Configure { width, height, .. } => {
                if (width, height) != (st.width, st.height) {
                    st.width = width;
                    st.height = height;
                    st.nav_dirty = true;
                }
            }
            xdg_toplevel::Event::Close => st.closed = true,
            _ => {}
        }
    }
}

impl Dispatch<WlSurface, ()> for State {
    fn event(st: &mut State, s: &WlSurface, ev: wl_surface::Event, _: &(), _: &Connection, _: &QueueHandle<State>) {
        if let wl_surface::Event::PreferredBufferScale { factor } = ev {
            if Some(s) == st.surface.as_ref() && factor != st.scale {
                st.scale = factor.max(1);
                st.nav_dirty = true;
            }
        }
    }
}

impl Dispatch<WlCallback, ()> for State {
    fn event(st: &mut State, _: &WlCallback, ev: wl_callback::Event, _: &(), _: &Connection, qh: &QueueHandle<State>) {
        if let wl_callback::Event::Done { .. } = ev {
            st.frame_pending = false;
            st.present(qh);
        }
    }
}

impl Dispatch<WlBuffer, (u64, usize)> for State {
    fn event(st: &mut State, _: &WlBuffer, ev: wl_buffer::Event, data: &(u64, usize), _: &Connection, _: &QueueHandle<State>) {
        if let wl_buffer::Event::Release = ev {
            let (pool, slot) = *data;
            if slot == usize::MAX {
                return;
            }
            if let Some(p) = st.pool(pool) {
                // Only a shown slot goes back; a queued one is waiting for its turn.
                let _ = p.pool.state[slot].compare_exchange(SHOWN, FREE, Ordering::AcqRel, Ordering::Acquire);
            }
        }
    }
}

impl Dispatch<WlSeat, ()> for State {
    fn event(st: &mut State, seat: &WlSeat, ev: wl_seat::Event, _: &(), _: &Connection, qh: &QueueHandle<State>) {
        if let wl_seat::Event::Capabilities { capabilities: WEnum::Value(caps) } = ev {
            if caps.contains(wl_seat::Capability::Pointer) && st.pointer.is_none() {
                st.pointer = Some(seat.get_pointer(qh, ()));
            }
            if caps.contains(wl_seat::Capability::Keyboard) && st.keyboard.is_none() {
                st.keyboard = Some(seat.get_keyboard(qh, ()));
            }
            if caps.contains(wl_seat::Capability::Touch) && st.touch.is_none() {
                st.touch = Some(seat.get_touch(qh, ()));
            }
        }
    }
}

impl Dispatch<WlPointer, ()> for State {
    fn event(st: &mut State, _: &WlPointer, ev: wl_pointer::Event, _: &(), _: &Connection, _: &QueueHandle<State>) {
        match ev {
            wl_pointer::Event::Enter { surface, surface_x, surface_y, .. } => {
                st.on_video = Some(&surface) == st.video_surface.as_ref();
                st.on_main = Some(&surface) == st.surface.as_ref();
                st.px = surface_x;
                st.py = surface_y;
                st.pointer_motion();
            }
            wl_pointer::Event::Leave { .. } => {
                // A drag keeps the pointer (implicit grab), so this is a real leave.
                if st.buttons & BUTTON_PRIMARY != 0 {
                    let pos = st.video_pos(st.px, st.py);
                    st.buttons = 0;
                    st.send(Control::Touch { action: ACTION_UP, pointer: POINTER_MOUSE, pos, pressure: 0.0, action_button: BUTTON_PRIMARY, buttons: 0 });
                }
                st.on_video = false;
                st.on_main = false;
                if st.hover.take().is_some() {
                    st.nav_dirty = true;
                }
            }
            wl_pointer::Event::Motion { surface_x, surface_y, .. } => {
                st.px = surface_x;
                st.py = surface_y;
                st.pointer_motion();
            }
            wl_pointer::Event::Button { button, state, .. } => {
                st.pointer_button(button, state == WEnum::Value(wl_pointer::ButtonState::Pressed));
            }
            wl_pointer::Event::Axis { axis, value, .. } => {
                if !st.on_video {
                    return;
                }
                // About 10 units per wheel notch / touchpad step; send whole notches.
                let acc = if axis == WEnum::Value(wl_pointer::Axis::VerticalScroll) { &mut st.scroll_acc.1 } else { &mut st.scroll_acc.0 };
                *acc += value / 10.0;
                let (h, v) = (st.scroll_acc.0.trunc(), st.scroll_acc.1.trunc());
                if h != 0.0 || v != 0.0 {
                    st.scroll_acc.0 -= h;
                    st.scroll_acc.1 -= v;
                    let pos = st.video_pos(st.px, st.py);
                    st.send(Control::Scroll { pos, h: -h as f32, v: -v as f32, buttons: 0 });
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<WlKeyboard, ()> for State {
    fn event(st: &mut State, _: &WlKeyboard, ev: wl_keyboard::Event, _: &(), _: &Connection, _: &QueueHandle<State>) {
        match ev {
            wl_keyboard::Event::Keymap { format: WEnum::Value(wl_keyboard::KeymapFormat::XkbV1), fd, size } => {
                let km = unsafe { xkb::Keymap::new_from_fd(&st.xkb_ctx, fd, size as usize, xkb::KEYMAP_FORMAT_TEXT_V1, xkb::KEYMAP_COMPILE_NO_FLAGS) };
                if let Ok(Some(km)) = km {
                    st.xkb_state = Some(xkb::State::new(&km));
                }
            }
            wl_keyboard::Event::Modifiers { mods_depressed, mods_latched, mods_locked, group, .. } => {
                if let Some(s) = &mut st.xkb_state {
                    s.update_mask(mods_depressed, mods_latched, mods_locked, 0, 0, group);
                }
            }
            wl_keyboard::Event::Key { key, state, .. } => {
                if state == WEnum::Value(wl_keyboard::KeyState::Pressed) {
                    st.key_press(key);
                } else {
                    st.key_release(key);
                }
            }
            wl_keyboard::Event::RepeatInfo { rate, delay } => {
                st.repeat_rate = rate;
                st.repeat_delay = delay;
            }
            wl_keyboard::Event::Leave { .. } => {
                st.repeat = None;
                let downs: Vec<u32> = st.keys_down.keys().copied().collect();
                for k in downs {
                    st.key_release(k);
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<WlTouch, ()> for State {
    fn event(st: &mut State, _: &WlTouch, ev: wl_touch::Event, _: &(), _: &Connection, _: &QueueHandle<State>) {
        match ev {
            wl_touch::Event::Down { surface, id, x, y, .. } => {
                if Some(&surface) == st.video_surface.as_ref() {
                    st.touches.insert(id, (x, y));
                    let pos = st.video_pos(x, y);
                    st.send(Control::Touch { action: ACTION_DOWN, pointer: id as u64, pos, pressure: 1.0, action_button: 0, buttons: 0 });
                } else if Some(&surface) == st.surface.as_ref() {
                    if let Some(b) = st.nav_at(x, y) {
                        st.nav_press(b);
                    }
                }
            }
            wl_touch::Event::Motion { id, x, y, .. } => {
                if let Some(t) = st.touches.get_mut(&id) {
                    *t = (x, y);
                    let pos = st.video_pos(x, y);
                    st.send(Control::Touch { action: ACTION_MOVE, pointer: id as u64, pos, pressure: 1.0, action_button: 0, buttons: 0 });
                }
            }
            wl_touch::Event::Up { id, .. } => {
                if let Some((x, y)) = st.touches.remove(&id) {
                    let pos = st.video_pos(x, y);
                    st.send(Control::Touch { action: ACTION_UP, pointer: id as u64, pos, pressure: 0.0, action_button: 0, buttons: 0 });
                }
            }
            wl_touch::Event::Cancel => {
                let all: Vec<(i32, (f64, f64))> = st.touches.drain().collect();
                for (id, (x, y)) in all {
                    let pos = st.video_pos(x, y);
                    st.send(Control::Touch { action: ACTION_UP, pointer: id as u64, pos, pressure: 0.0, action_button: 0, buttons: 0 });
                }
            }
            _ => {}
        }
    }
}

macro_rules! no_events {
    ($($t:ty),*) => {$(
        impl Dispatch<$t, ()> for State {
            fn event(_: &mut State, _: &$t, _: <$t as wayland_client::Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<State>) {}
        }
    )*};
}
no_events!(WlCompositor, WlSubcompositor, WlSubsurface, WlShm, WlShmPool, WpViewporter, WpViewport, ZxdgDecorationManagerV1, ZxdgToplevelDecorationV1);
