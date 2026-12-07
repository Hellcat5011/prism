//! The lockscreen and greeter designs other than Classic (which is `App::paint` in main.rs).
//!
//! * Stencil: solid colour with the time cut out of it; unlocking flies through a digit.
//! * Sentence: the state of the machine as one line of text; words leave one by one.
//! * Aperture: a round window onto the wallpaper that opens as you type.
//! * Tide: a grey wallpaper that keys splash colour onto; unlocking spreads it over everything.
//! * Ink: a paper-white wallpaper that keys drop bleeding ink blots onto; unlocking floods it.
//! * Rings: the wallpaper cut into concentric rings turned out of line; each key turns them, and
//!   unlocking turns every ring on until the picture lines up.
//! * Slits: the wallpaper, zoomed in, cut into tall strips slid up and down out of line;
//!   each key slides one strip (its neighbours follow a little), and unlocking slides them all
//!   back together while the zoom eases out.
//! * Fireflies: the wallpaper at night, lit by a firefly per key; unlocking swarms into daylight.
//!   Over a video each firefly is a soft hole in the night.
//! * Halftone: the wallpaper as a dot screen whose dots swell and merge as you type; unlocking merges them into it.
//! * Bounce: the clock, over a disc with the date cut out of it, drifts and bounces off the screen
//!   edges, changing colour at each wall; each key throws a ball out of it and speeds it up.
//!   Checking gathers the balls round the clock, a failure drops them, and unlocking calls them
//!   home before the disc grows over the screen with the wallpaper in it. Not offered over a
//!   video wallpaper (its veil would hide the video).
//!
//! Everything is drawn with cairo into wl_shm buffers, so the designs behave the same on any
//! compositor (cage included). Expensive pictures are baked once per size in `Layers`; frames
//! only blit them and fill small areas. All motion is closed-form springs on the wall clock.

use std::cell::Cell;
use std::time::Instant;

use super::cairo_backend::{self as cb, Cairo, CairoSurface};
use super::{draw_spaced, spaced_width, text_size, Hit, Look, Mode, Rgba};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum LockTheme {
    Classic,
    Stencil,
    Sentence,
    Aperture,
    Tide,
    Ink,
    Rings,
    Fireflies,
    Halftone,
    Slits,
    Bounce,
}

impl LockTheme {
    pub fn from_id(id: &str) -> LockTheme {
        match id {
            "stencil" => LockTheme::Stencil,
            "sentence" => LockTheme::Sentence,
            "aperture" => LockTheme::Aperture,
            "tide" => LockTheme::Tide,
            "ink" => LockTheme::Ink,
            "rings" => LockTheme::Rings,
            "fireflies" => LockTheme::Fireflies,
            "halftone" => LockTheme::Halftone,
            "slits" => LockTheme::Slits,
            "bounce" => LockTheme::Bounce,
            _ => LockTheme::Classic,
        }
    }

    /// How long the unlock animation runs.
    pub fn closing_ms(self) -> f64 {
        match self {
            LockTheme::Classic => super::FADE_OUT_MS,
            LockTheme::Stencil => 850.0,
            LockTheme::Sentence => 950.0,
            LockTheme::Aperture => 800.0,
            LockTheme::Tide => 1200.0,
            LockTheme::Ink => 1300.0,
            LockTheme::Rings => 1500.0,
            LockTheme::Fireflies => 1300.0,
            LockTheme::Halftone => 1000.0,
            LockTheme::Slits => 1200.0,
            LockTheme::Bounce => 1100.0,
        }
    }

    /// The design reworks the wallpaper picture itself, which a video wallpaper does not allow.
    /// Bounce too: its dark veil would leave a video barely visible.
    pub fn needs_picture(self) -> bool {
        matches!(self, LockTheme::Tide | LockTheme::Ink | LockTheme::Halftone | LockTheme::Rings | LockTheme::Slits | LockTheme::Bounce)
    }


    /// Each key adds a mark (a splash, blot or firefly) to `Fx::splashes`.
    fn marks(self) -> bool {
        matches!(self, LockTheme::Tide | LockTheme::Ink | LockTheme::Fireflies)
    }
}

// ── Springs ──────────────────────────────────────────────────────────────

/// (response s, damping ratio).
type Params = (f64, f64);
const SPRING_LEVEL: Params = (0.34, 0.72);
const SPRING_SPLASH: Params = (0.42, 0.68);
const SPRING_SHUT: Params = (0.12, 1.0);
const SPRING_REOPEN: Params = (0.55, 0.8);
const SPRING_FIREFLY: Params = (0.7, 0.75);
const SPRING_RING: Params = (0.5, 0.78);
const SPRING_RING_HOME: Params = (0.6, 0.72);
const SPRING_RING_DONE: Params = (0.75, 0.9);
/// Rings: how many rings the wallpaper is cut into.
const RINGS: usize = 8;
/// Slits: a key's strip, its neighbours (softer, so they trail it), the way back after a
/// failure (a little bounce) and the unlock (every strip at once).
const SPRING_SLIT: Params = (0.45, 0.74);
const SPRING_SLIT_NEAR: Params = (0.62, 0.78);
const SPRING_SLIT_HOME: Params = (0.6, 0.55);
const SPRING_SLIT_DONE: Params = (0.8, 0.86);
/// Slits: how many strips, how far the wallpaper is zoomed (the strips slide within the extra
/// height), and how much of a key's slide its neighbours take.
const SLITS: usize = 13;
const SLIT_ZOOM: f64 = 1.4;
const SLIT_RIPPLE: f64 = 0.3;
/// Ink: how long a blot keeps bleeding outward (s).
const BLEED_S: f64 = 4.0;
/// Halftone: how long a failure shakes the dots (s).
const SHUDDER_S: f64 = 0.6;
/// Fireflies: at most this many are drawn.
const MAX_FIREFLIES: usize = 24;

/// Position and velocity after `t` seconds, starting at `x0` with `v0` and heading for `to`.
fn spring_at((response, zeta): Params, x0: f64, v0: f64, to: f64, t: f64) -> (f64, f64) {
    let w = std::f64::consts::TAU / response.max(0.001);
    let d = x0 - to;
    let e = (-zeta * w * t).exp();
    if zeta < 1.0 {
        let wd = w * (1.0 - zeta * zeta).sqrt();
        let (s, c) = (wd * t).sin_cos();
        (to + e * (d * c + (v0 + zeta * w * d) / wd * s), e * (v0 * c - (zeta * w * v0 + w * w * d) / wd * s))
    } else {
        (to + e * (d + (v0 + w * d) * t), e * (v0 - w * (v0 + w * d) * t))
    }
}

/// A 0 to 1 progress after `t` seconds.
fn progress(p: Params, t: f64) -> f64 {
    if t <= 0.0 { 0.0 } else { spring_at(p, 0.0, 0.0, 1.0, t).0 }
}

#[derive(Clone, Copy)]
struct Spring {
    x0: f64,
    v0: f64,
    to: f64,
    start: Instant,
    params: Params,
}

impl Spring {
    fn new(value: f64, now: Instant, params: Params) -> Spring {
        Spring { x0: value, v0: 0.0, to: value, start: now, params }
    }

    fn sample(&self, now: Instant) -> (f64, f64) {
        spring_at(self.params, self.x0, self.v0, self.to, now.saturating_duration_since(self.start).as_secs_f64())
    }

    fn value(&self, now: Instant) -> f64 {
        self.sample(now).0
    }

    fn set(&mut self, to: f64, now: Instant, params: Params) {
        let (x0, v0) = self.sample(now);
        *self = Spring { x0, v0, to, start: now, params };
    }

    fn settled(&self, now: Instant) -> bool {
        let (x, v) = self.sample(now);
        (x - self.to).abs() < 0.002 && v.abs() < 0.01
    }
}

// ── Animation state ──────────────────────────────────────────────────────

/// A mark made by a key: a splash of colour (Tide), an ink blot or a firefly. Position in 0..1
/// screen fractions.
struct Splash {
    x: f64,
    y: f64,
    radius: f64,
    seed: u64,
    grow: Spring,
    dying: bool,
    born: Instant,
}

impl Splash {
    fn age(&self, now: Instant) -> f64 {
        now.saturating_duration_since(self.born).as_secs_f64()
    }
}

/// What the designs animate between frames, driven by the App's state (`sync`).
pub struct Fx {
    theme: LockTheme,
    typed: usize,
    level: Spring,
    shut: Spring,
    splashes: Vec<Splash>,
    rng: u64,
    /// Fixed for the whole lock: what must not change between frames (the Rings' turns).
    seed: u64,
    failed_at: Option<Instant>,
    closing: bool,
    /// Stencil: the point inside a digit that the unlock flies through.
    pivot: Cell<Option<(f64, f64)>>,
    /// Sentence: what it says without notifications, chosen once per lock.
    idle_line: &'static str,
    /// Rings: each ring's turn (radians) as a spring, the scrambled turn it rests at, and how far
    /// one key turns it. Slits: each strip's slide (-1 to 1 of the room the zoom leaves), the
    /// same for the rest.
    turns: Vec<Spring>,
    home: Vec<f64>,
    steps: Vec<f64>,
    /// Rings: which ring the n-th key turns (every ring once, in a random order, then again).
    /// Slits: which strip the n-th key slides.
    order: Vec<usize>,
    /// Slits: the strips' edges (0 to 1 across the screen), and what each key moved (strip,
    /// slide) so backspace takes exactly that back.
    slit_edges: Vec<f64>,
    moves: Vec<Vec<(usize, f64)>>,
    /// Bounce: the clock's flight and the balls.
    bounce: Option<Bounce>,
}

/// Sentence: the second line when no notifications are waiting.
const IDLE_LINES: [&str; 14] = [
    "You don't have any pending notifications.",
    "You're all caught up.",
    "All quiet for now.",
    "No news is good news.",
    "All clear, take your time.",
    "Everything's taken care of.",
    "You're free to relax.",
    "A perfectly peaceful moment.",
    "All good here.",
    "Enjoy the calm.",
    "Peace and quiet, just for you.",
    "Not a single thing to worry about.",
    "Time to breathe.",
    "Welcome back, all is well.",
];

/// The idle line for a random `seed`.
fn idle_line(seed: u64) -> &'static str {
    IDLE_LINES[(noise(seed, 11) * IDLE_LINES.len() as f64) as usize % IDLE_LINES.len()]
}

/// A repeatable 0..1 number for (`seed`, `i`).
fn noise(seed: u64, i: u64) -> f64 {
    let mut x = seed.wrapping_add(i.wrapping_mul(0x9E37_79B9_7F4A_7C15)) | 1;
    x ^= x >> 12;
    x ^= x << 25;
    x ^= x >> 27;
    (x.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11) as f64 / (1u64 << 53) as f64
}

impl Fx {
    pub fn new(theme: LockTheme, now: Instant) -> Fx {
        let rng = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(1) | 1;
        Fx {
            theme,
            typed: 0,
            level: Spring::new(0.0, now, SPRING_LEVEL),
            shut: Spring::new(1.0, now, SPRING_REOPEN),
            splashes: Vec::new(),
            rng,
            seed: rng,
            idle_line: idle_line(rng),
            turns: Vec::new(),
            home: Vec::new(),
            steps: Vec::new(),
            order: Vec::new(),
            slit_edges: Vec::new(),
            moves: Vec::new(),
            bounce: None,
            failed_at: None,
            closing: false,
            pivot: Cell::new(None),
        }
        .with_rings(now)
        .with_slits(now)
        .with_bounce(now)
    }

    /// Slits: strips of slightly uneven widths, each slid out of line (neighbours mostly the
    /// other way); a key slides one by its own step.
    fn with_slits(mut self, now: Instant) -> Fx {
        if self.theme == LockTheme::Slits {
            let widths: Vec<f64> = (0..SLITS as u64).map(|i| 0.8 + 0.4 * noise(self.seed, 80 + i)).collect();
            let total: f64 = widths.iter().sum();
            let mut x = 0.0;
            self.slit_edges.push(0.0);
            for wd in &widths {
                x += wd / total;
                self.slit_edges.push(x);
            }
            *self.slit_edges.last_mut().unwrap() = 1.0;
            for i in 0..SLITS as u64 {
                let alt = if i % 2 == 0 { 1.0 } else { -1.0 };
                let side = if noise(self.seed, 90 + i) < 0.25 { -alt } else { alt };
                let home = side * (0.6 + 0.4 * noise(self.seed, 100 + i));
                self.home.push(home);
                self.turns.push(Spring::new(home, now, SPRING_SLIT));
                let dir = if noise(self.seed, 110 + i) < 0.5 { -1.0 } else { 1.0 };
                self.steps.push(dir * (0.55 + 0.35 * noise(self.seed, 120 + i)));
            }
            let mut order: Vec<usize> = (0..SLITS).collect();
            order.sort_by(|a, b| noise(self.seed, 130 + *a as u64).total_cmp(&noise(self.seed, 130 + *b as u64)));
            self.order = order;
        }
        self
    }

    /// Slits: slide strip `i` by up to `by` (kept within the room), returning how far it went.
    fn slide(&mut self, i: usize, by: f64, now: Instant, params: Params) -> f64 {
        let from = self.turns[i].to;
        let to = (from + by).clamp(-1.0, 1.0);
        self.turns[i].set(to, now, params);
        to - from
    }

    /// Slits: one key's slide, its strip by its step (turned back at the edge of the room) and
    /// each neighbour a share of that.
    fn slide_key(&mut self, k: usize, now: Instant) {
        let i = self.order[k % self.order.len()];
        let step = self.steps[i];
        let by = if (self.turns[i].to + step).abs() > 1.0 { -step } else { step };
        let d = self.slide(i, by, now, SPRING_SLIT);
        let mut moved = vec![(i, d)];
        for n in [i.wrapping_sub(1), i + 1] {
            if n < SLITS {
                moved.push((n, self.slide(n, d * SLIT_RIPPLE, now, SPRING_SLIT_NEAR)));
            }
        }
        self.moves.push(moved);
    }

    /// Rings: every ring turned out of line, by at least a little, alternately one way and the
    /// other; a key turns one ring on by its own step (a dial's worth).
    fn with_rings(mut self, now: Instant) -> Fx {
        if self.theme == LockTheme::Rings {
            for i in 0..RINGS as u64 {
                let side = if noise(self.seed, 40 + i) < 0.5 { -1.0 } else { 1.0 };
                let home = side * (0.45 + 2.2 * noise(self.seed, 50 + i));
                self.home.push(home);
                self.turns.push(Spring::new(home, now, SPRING_RING));
                let dir = if i % 2 == 0 { 1.0 } else { -1.0 };
                self.steps.push(dir * (0.6 + 0.5 * noise(self.seed, 60 + i)));
            }
            let mut order: Vec<usize> = (0..RINGS).collect();
            order.sort_by(|a, b| noise(self.seed, 70 + *a as u64).total_cmp(&noise(self.seed, 70 + *b as u64)));
            self.order = order;
        }
        self
    }

    /// Bounce: a random start somewhere on the screen, heading off at a slant.
    fn with_bounce(mut self, now: Instant) -> Fx {
        if self.theme == LockTheme::Bounce {
            let (x0, y0) = (self.next(), self.next());
            let quarter = (self.next() * 4.0).floor();
            let angle = quarter * std::f64::consts::FRAC_PI_2 + (0.55 + 0.47 * self.next());
            self.bounce = Some(Bounce { start: now, angle, x0, y0, kicks: Vec::new(), banked: 0.0, balls: Vec::new(), checking: None, frozen: None });
        }
        self
    }

    /// Rings: each ring's turn now.
    fn ring_turns(&self, now: Instant) -> Vec<f64> {
        self.turns.iter().map(|t| t.value(now)).collect()
    }

    fn next(&mut self) -> f64 {
        self.rng = self.rng.wrapping_add(1);
        noise(self.rng, 7)
    }

    /// A new splash, away from the others (the farthest of a few random spots).
    fn add_splash(&mut self, now: Instant) {
        let live: Vec<(f64, f64)> = self.splashes.iter().filter(|s| !s.dying).map(|s| (s.x, s.y)).collect();
        let mut best = (0.5, 0.5, -1.0);
        for _ in 0..7 {
            let (x, y) = (0.06 + 0.88 * self.next(), 0.08 + 0.84 * self.next());
            let d = live.iter().map(|p| (p.0 - x).powi(2) + (p.1 - y).powi(2)).fold(f64::MAX, f64::min);
            if d > best.2 {
                best = (x, y, d);
            }
        }
        let radius = 0.09 + 0.11 * self.next();
        let seed = (self.next() * 1e15) as u64;
        let params = if self.theme == LockTheme::Fireflies { SPRING_FIREFLY } else { SPRING_SPLASH };
        let mut grow = Spring::new(0.0, now, params);
        grow.set(1.0, now, params);
        self.splashes.push(Splash { x: best.0, y: best.1, radius, seed, grow, dying: false, born: now });
    }

    fn drop_splashes(&mut self, keep: usize, now: Instant) {
        let mut live = 0;
        for s in self.splashes.iter_mut().filter(|s| !s.dying) {
            live += 1;
            if live > keep {
                s.dying = true;
                s.grow.set(0.0, now, SPRING_SPLASH);
            }
        }
    }

    /// Follow the App: characters typed, a failed attempt, the unlock.
    pub fn sync(&mut self, typed: usize, checking: bool, failed_at: Option<Instant>, closing: bool, now: Instant) {
        if closing && !self.closing {
            self.closing = true;
            // Enough to spread from (colour, ink, a swarm), however short the password was.
            let least = match self.theme {
                LockTheme::Tide | LockTheme::Ink => 6,
                LockTheme::Fireflies => 5,
                _ => 0,
            };
            while self.splashes.iter().filter(|s| !s.dying).count() < least {
                self.add_splash(now);
            }
            // Bounce: the clock stops and the balls fly home.
            if let Some(b) = self.bounce.as_mut() {
                b.close(now);
            }
            // Slits: every strip slides home at the same moment.
            if self.theme == LockTheme::Slits {
                for turn in self.turns.iter_mut() {
                    turn.set(0.0, now, SPRING_SLIT_DONE);
                }
            }
            // Rings: each ring keeps turning the way it was going until it lines up, the inner
            // ones first.
            let tau = std::f64::consts::TAU;
            for (i, turn) in self.turns.iter_mut().enumerate().filter(|_| self.theme == LockTheme::Rings) {
                let (x, v) = turn.sample(now);
                let dir = if v.abs() > 0.05 { v.signum() } else { self.steps[i].signum() };
                let mut to = if dir > 0.0 { (x / tau).ceil() * tau } else { (x / tau).floor() * tau };
                if (to - x).abs() < 0.6 {
                    to += dir * tau;
                }
                let start = now + std::time::Duration::from_secs_f64(0.05 * i as f64);
                *turn = Spring { x0: x, v0: v, to, start, params: SPRING_RING_DONE };
            }
        }
        if failed_at != self.failed_at {
            self.failed_at = failed_at;
            if failed_at.is_some() {
                self.shut.set(0.08, now, SPRING_SHUT);
                self.drop_splashes(0, now);
                if self.bounce.is_some() {
                    let kicks: Vec<(f64, f64)> = (0..MAX_BALLS * 2).map(|_| (self.next(), self.next())).collect();
                    self.bounce.as_mut().unwrap().drop_balls(now, &kicks);
                }
                // Rings: back to their scrambled turns, one after another in a random order.
                // Slits: the same, with a little bounce.
                let tau = std::f64::consts::TAU;
                let salt = self.next();
                let slits = self.theme == LockTheme::Slits;
                for (i, turn) in self.turns.iter_mut().enumerate() {
                    let (x, v) = turn.sample(now);
                    let home = if slits { self.home[i] } else { self.home[i] + tau * ((x - self.home[i]) / tau).round() };
                    let start = now + std::time::Duration::from_secs_f64(if slits { 0.35 } else { 0.5 } * noise((salt * 1e15) as u64, i as u64));
                    *turn = Spring { x0: x, v0: v, to: home, start, params: if slits { SPRING_SLIT_HOME } else { SPRING_RING_HOME } };
                }
                self.moves.clear();
            }
        }
        // The aperture opens again once it has snapped shut.
        if self.shut.to < 1.0 && self.shut.value(now) < 0.14 {
            self.shut.set(1.0, now, SPRING_REOPEN);
        }
        if typed != self.typed && !checking && !self.closing {
            // Rings: each key turns one ring a step; backspace turns that ring back. The password
            // being cleared after a failure is not a turn: the rings are already going home.
            let cleared = typed == 0 && self.failed_at.is_some_and(|t| now.saturating_duration_since(t).as_secs_f64() < 1.5);
            // Slits: each key slides a strip and nudges its neighbours; backspace slides exactly
            // those back.
            if !cleared && self.theme == LockTheme::Slits {
                if typed > self.typed {
                    for k in self.typed..typed {
                        self.slide_key(k, now);
                    }
                } else {
                    for _ in typed..self.typed {
                        for (j, (i, d)) in self.moves.pop().unwrap_or_default().into_iter().enumerate() {
                            let params = if j == 0 { SPRING_SLIT } else { SPRING_SLIT_NEAR };
                            let to = self.turns[i].to - d;
                            self.turns[i].set(to, now, params);
                        }
                    }
                }
            } else if !cleared && !self.order.is_empty() {
                let (keys, sign) = if typed > self.typed { (self.typed..typed, 1.0) } else { (typed..self.typed, -1.0) };
                for k in keys {
                    let i = self.order[k % self.order.len()];
                    let to = self.turns[i].to + sign * self.steps[i];
                    self.turns[i].set(to, now, SPRING_RING);
                }
            }
            if !cleared && self.bounce.is_some() {
                let throws: Vec<(f64, f64)> = (self.typed..typed).map(|_| (self.next(), self.next())).collect();
                let b = self.bounce.as_mut().unwrap();
                if typed > self.typed {
                    for (k, (a, v)) in (self.typed..typed).zip(throws) {
                        b.throw(k, a, v, now);
                    }
                } else {
                    for _ in typed..self.typed {
                        b.call_back(now);
                    }
                }
            }
            if self.theme.marks() {
                for _ in self.typed..typed {
                    self.add_splash(now);
                }
                self.drop_splashes(typed, now);
            }
            self.typed = typed;
            self.level.set(typed as f64, now, SPRING_LEVEL);
        }
        self.splashes.retain(|s| !(s.dying && s.grow.settled(now)));
        if let Some(b) = self.bounce.as_mut() {
            b.set_checking(checking && !self.closing, now);
            b.tidy(now);
        }
    }

    pub fn animating(&self, now: Instant) -> bool {
        let moving = match self.theme {
            LockTheme::Ink => self.splashes.iter().any(|s| s.age(now) < BLEED_S),
            LockTheme::Rings | LockTheme::Slits => self.turns.iter().any(|t| !t.settled(now)),
            // Fireflies never stop wandering.
            LockTheme::Fireflies => !self.splashes.is_empty(),
            LockTheme::Halftone => self.shudder(now) > 0.0,
            // The clock never stops bouncing.
            LockTheme::Bounce => true,
            _ => false,
        };
        moving || !self.level.settled(now) || !self.shut.settled(now) || self.splashes.iter().any(|s| !s.grow.settled(now))
    }

    /// Halftone: how far into the shake after a failure (0 when not shaking).
    fn shudder(&self, now: Instant) -> f64 {
        self.failed_at.map_or(0.0, |t| {
            let a = now.saturating_duration_since(t).as_secs_f64();
            if a < SHUDDER_S { a.max(1e-6) } else { 0.0 }
        })
    }

    fn level(&self, now: Instant) -> f64 {
        self.level.value(now).max(0.0)
    }
}

// ── Baked pictures ───────────────────────────────────────────────────────

/// The pictures a design needs at one output size.
pub struct Layers {
    pub size: (i32, i32),
    wall: *mut CairoSurface,
    /// The dimmed or greyed wallpaper the design sits on.
    base: Option<*mut CairoSurface>,
    /// Tide: the wallpaper with stronger colour, what the splashes are made of. Ink: the ink.
    vivid: Option<*mut CairoSurface>,
    /// Halftone: the dot screen it was drawn from, and the dots as last swollen (`merged_at`).
    dots: Option<Dots>,
    merged: Option<*mut CairoSurface>,
    merged_at: Cell<f64>,
    /// Halftone: the dots with the picture coming through, and how far through and over which
    /// dots (`cleared_at`: clear and merge).
    cleared: Option<*mut CairoSurface>,
    cleared_at: Cell<(f64, f64)>,
    /// Rings: which ring each pixel is in, and the scrambled picture as last drawn (`turned_at`).
    rings: Option<RingMap>,
    turned: Option<*mut CairoSurface>,
    turned_at: std::cell::RefCell<Vec<f64>>,
    /// Slits: the wallpaper zoomed by `SLIT_ZOOM` about the middle, cut to the screen's width
    /// and the zoomed height (`zoom_pad` rows above and below the screen), so a strip at rest is
    /// a plain copy.
    zoomed: Option<*mut CairoSurface>,
    zoom_pad: i32,
    /// Bounce: the clock's mark for the time shown.
    logo: std::cell::RefCell<Option<BounceLogo>>,
}

/// Halftone: one dot per cell, coloured from the wallpaper.
struct Dots {
    cell: f64,
    cols: usize,
    rows: usize,
    /// Colour and radius per cell, row by row.
    dot: Vec<(Rgba, f64)>,
}

/// Halftone: the colour behind the dots.
const DOT_BG: Rgba = (0.035, 0.035, 0.045, 1.0);

impl Drop for Layers {
    fn drop(&mut self) {
        unsafe {
            cb::cairo_surface_destroy(self.wall);
            for s in [self.base, self.vivid, self.merged, self.cleared, self.turned, self.zoomed].into_iter().flatten() {
                cb::cairo_surface_destroy(s);
            }
        }
    }
}

impl Layers {
    pub fn render(look: &Look, w: i32, h: i32) -> Layers {
        unsafe {
            let wall = cb::cairo_image_surface_create(cb::CAIRO_FORMAT_ARGB32, w, h);
            let cr = cb::cairo_create(wall);
            // With a video the wallpaper is clear: the video plays underneath this surface.
            if look.video.is_none() {
                let bg = look.background;
                cb::cairo_set_source_rgba(cr, bg.0, bg.1, bg.2, 1.0);
                cb::cairo_paint(cr);
                if let Some(p) = &look.wallpaper {
                    cb::draw_image_cover(cr, p, 0.0, 0.0, w as f64, h as f64, 0.0);
                }
            }
            cb::cairo_destroy(cr);
            cb::cairo_surface_flush(wall);
            let dots = (look.theme == LockTheme::Halftone).then(|| dot_screen(wall, w, h));
            let base = match look.theme {
                LockTheme::Sentence => Some(veiled(wall, w, h, 0.62)),
                LockTheme::Tide => Some(greyed(wall, w, h)),
                LockTheme::Ink => Some(recoloured(wall, w, h, PAPER_DARK, PAPER)),
                LockTheme::Fireflies => Some(veiled(wall, w, h, 0.86)),
                LockTheme::Bounce => Some(veiled(wall, w, h, 0.84)),
                LockTheme::Halftone => dots.as_ref().map(|d| draw_dots(d, w, h)),
                _ => None,
            };
            let vivid = match look.theme {
                LockTheme::Tide => Some(saturated(wall, w, h)),
                LockTheme::Ink => {
                    let c = look.container;
                    let dark = (c.0 * 0.25, c.1 * 0.25, c.2 * 0.25, 1.0);
                    let light = (c.0 + (1.0 - c.0) * 0.45, c.1 + (1.0 - c.1) * 0.45, c.2 + (1.0 - c.2) * 0.45, 1.0);
                    Some(recoloured(wall, w, h, dark, light))
                }
                LockTheme::Fireflies => Some(warmed(wall, w, h)),
                _ => None,
            };
            let sc = (h as f64 / super::DESIGN_H).max(0.1);
            let rings = (look.theme == LockTheme::Rings).then(|| RingMap::new(w as usize, h as usize, sc));
            let turned = rings.is_some().then(|| cb::cairo_image_surface_create(cb::CAIRO_FORMAT_ARGB32, w, h));
            let merged = dots.is_some().then(|| cb::cairo_image_surface_create(cb::CAIRO_FORMAT_ARGB32, w, h));
            let cleared = dots.is_some().then(|| cb::cairo_image_surface_create(cb::CAIRO_FORMAT_ARGB32, w, h));
            let zoom_pad = slit_room(h as f64).ceil() as i32;
            let zoomed = (look.theme == LockTheme::Slits).then(|| zoomed(wall, w, h, zoom_pad));
            Layers { size: (w, h), wall, base, vivid, dots, merged, merged_at: Cell::new(f64::NAN), cleared, cleared_at: Cell::new((f64::NAN, 0.0)), rings, turned, turned_at: Default::default(), zoomed, zoom_pad, logo: Default::default() }
        }
    }
}

unsafe fn veiled(wall: *mut CairoSurface, w: i32, h: i32, veil: f64) -> *mut CairoSurface {
    unsafe {
        let s = cb::cairo_image_surface_create(cb::CAIRO_FORMAT_ARGB32, w, h);
        let cr = cb::cairo_create(s);
        cb::cairo_set_source_surface(cr, wall, 0.0, 0.0);
        cb::cairo_paint(cr);
        cb::cairo_set_source_rgba(cr, 0.0, 0.0, 0.0, veil);
        cb::cairo_paint(cr);
        cb::cairo_destroy(cr);
        s
    }
}

/// The wallpaper without colour, a little darker so text and splashes stand out.
unsafe fn greyed(wall: *mut CairoSurface, w: i32, h: i32) -> *mut CairoSurface {
    unsafe {
        let s = veiled(wall, w, h, 0.18);
        cb::cairo_surface_flush(s);
        let (data, stride) = (cb::cairo_image_surface_get_data(s), cb::cairo_image_surface_get_stride(s) as usize);
        for y in 0..h as usize {
            let row = std::slice::from_raw_parts_mut(data.add(y * stride) as *mut u32, w as usize);
            for p in row {
                let v = *p;
                let l = (54 * ((v >> 16) & 255) + 183 * ((v >> 8) & 255) + 19 * (v & 255)) >> 8;
                *p = 0xFF00_0000 | l << 16 | l << 8 | l;
            }
        }
        cb::cairo_surface_mark_dirty(s);
        s
    }
}

/// Ink: the paper, and the darkest the paper gets where the wallpaper is black.
const PAPER: Rgba = (0.965, 0.95, 0.915, 1.0);
const PAPER_DARK: Rgba = (0.80, 0.78, 0.74, 1.0);

/// The wallpaper's brightness mapped from `dark` (black) to `light` (white).
unsafe fn recoloured(wall: *mut CairoSurface, w: i32, h: i32, dark: Rgba, light: Rgba) -> *mut CairoSurface {
    unsafe {
        let s = veiled(wall, w, h, 0.0);
        cb::cairo_surface_flush(s);
        let ramp: Vec<u32> = (0..256u32)
            .map(|l| {
                let t = l as f64 / 255.0;
                let ch = |a: f64, b: f64| ((a + (b - a) * t) * 255.0).round().clamp(0.0, 255.0) as u32;
                0xFF00_0000 | ch(dark.0, light.0) << 16 | ch(dark.1, light.1) << 8 | ch(dark.2, light.2)
            })
            .collect();
        let (data, stride) = (cb::cairo_image_surface_get_data(s), cb::cairo_image_surface_get_stride(s) as usize);
        for y in 0..h as usize {
            let row = std::slice::from_raw_parts_mut(data.add(y * stride) as *mut u32, w as usize);
            for p in row {
                let v = *p;
                *p = ramp[((54 * ((v >> 16) & 255) + 183 * ((v >> 8) & 255) + 19 * (v & 255)) >> 8) as usize];
            }
        }
        cb::cairo_surface_mark_dirty(s);
        s
    }
}

/// `src` drawn at `factor` of its size into a new surface (bilinear when growing).
unsafe fn rescaled(src: *mut CairoSurface, w: i32, h: i32, factor: f64) -> *mut CairoSurface {
    unsafe {
        let s = cb::cairo_image_surface_create(cb::CAIRO_FORMAT_ARGB32, w, h);
        let cr = cb::cairo_create(s);
        cb::cairo_scale(cr, factor, factor);
        cb::cairo_set_source_surface(cr, src, 0.0, 0.0);
        cb::cairo_pattern_set_filter(cb::cairo_get_source(cr), cb::CAIRO_FILTER_BILINEAR);
        // Repeat the edge pixels rather than blend in the transparent outside.
        cb::cairo_pattern_set_extend(cb::cairo_get_source(cr), 3);
        cb::cairo_paint(cr);
        cb::cairo_destroy(cr);
        s
    }
}

/// Halftone: the cells and their dots, sampled from the wallpaper shrunk to one pixel per cell.
unsafe fn dot_screen(wall: *mut CairoSurface, w: i32, h: i32) -> Dots {
    let cell = (18.0 * h as f64 / super::DESIGN_H).round().max(6.0);
    let (cols, rows) = ((w as f64 / cell).ceil() as usize, (h as f64 / cell).ceil() as usize);
    let mut dot = Vec::with_capacity(cols * rows);
    unsafe {
        let small = rescaled(wall, cols as i32, rows as i32, 1.0 / cell);
        cb::cairo_surface_flush(small);
        let (data, stride) = (cb::cairo_image_surface_get_data(small), cb::cairo_image_surface_get_stride(small) as usize);
        for y in 0..rows {
            let row = std::slice::from_raw_parts(data.add(y * stride) as *const u32, cols);
            for &v in row {
                let (r, g, b) = (((v >> 16) & 255) as f64 / 255.0, ((v >> 8) & 255) as f64 / 255.0, (v & 255) as f64 / 255.0);
                let l = 0.2126 * r + 0.7152 * g + 0.0722 * b;
                // Colour pushed from grey and lifted, so even dark parts read as dots.
                let push = |c: f64| (l + (c - l) * 1.6).clamp(0.0, 1.0);
                let lift = |c: f64| 0.18 + 0.82 * c;
                dot.push(((lift(push(r)), lift(push(g)), lift(push(b)), 1.0), cell * 0.5 * (0.22 + 0.78 * l.sqrt())));
            }
        }
        cb::cairo_surface_destroy(small);
    }
    Dots { cell, cols, rows, dot }
}

unsafe fn draw_dots(d: &Dots, w: i32, h: i32) -> *mut CairoSurface {
    unsafe {
        let s = cb::cairo_image_surface_create(cb::CAIRO_FORMAT_ARGB32, w, h);
        let cr = cb::cairo_create(s);
        cb::cairo_set_source_rgba(cr, DOT_BG.0, DOT_BG.1, DOT_BG.2, 1.0);
        cb::cairo_paint(cr);
        for (i, (c, r)) in d.dot.iter().enumerate() {
            let (x, y) = ((i % d.cols) as f64 + 0.5, (i / d.cols) as f64 + 0.5);
            cb::fill_circle(cr, x * d.cell, y * d.cell, *r, *c);
        }
        cb::cairo_destroy(cr);
        s
    }
}

/// Fireflies: the lights are drawn at 1/this of the screen's size (they are soft anyway): many
/// large lights at full size cost a frame its time, most of all as they grow on the unlock.
const LIGHT_SCALE: f64 = 4.0;
/// Fireflies: the radius of a firefly's light, as a fraction of the shorter screen side.
const FIREFLY_LIGHT: f64 = 0.24;

/// Fireflies: the wallpaper as a firefly lights it, brighter and a little warm.
unsafe fn warmed(wall: *mut CairoSurface, w: i32, h: i32) -> *mut CairoSurface {
    unsafe {
        let s = veiled(wall, w, h, 0.0);
        let cr = cb::cairo_create(s);
        cb::cairo_set_source_rgba(cr, 1.0, 0.86, 0.45, 0.16);
        cb::cairo_paint(cr);
        cb::cairo_destroy(cr);
        s
    }
}

/// The wallpaper with its colours pushed away from grey.
unsafe fn saturated(wall: *mut CairoSurface, w: i32, h: i32) -> *mut CairoSurface {
    unsafe {
        let s = veiled(wall, w, h, 0.0);
        cb::cairo_surface_flush(s);
        let (data, stride) = (cb::cairo_image_surface_get_data(s), cb::cairo_image_surface_get_stride(s) as usize);
        for y in 0..h as usize {
            let row = std::slice::from_raw_parts_mut(data.add(y * stride) as *mut u32, w as usize);
            for p in row {
                let (r, g, b) = (((*p >> 16) & 255) as i32, ((*p >> 8) & 255) as i32, (*p & 255) as i32);
                let l = (54 * r + 183 * g + 19 * b) >> 8;
                let push = |c: i32| (l + (c - l) * 19 / 8).clamp(0, 255) as u32;
                *p = 0xFF00_0000 | push(r) << 16 | push(g) << 8 | push(b);
            }
        }
        cb::cairo_surface_mark_dirty(s);
        s
    }
}

// ── Frame ────────────────────────────────────────────────────────────────

/// What a frame shows, read from the App.
pub struct Scene {
    pub mode: Mode,
    pub now: Instant,
    pub opened: Instant,
    pub closing: Option<Instant>,
    /// "11:42" and "WEDNESDAY / NOVEMBER 18".
    pub clock: String,
    pub date: String,
    pub weekday: String,
    pub user: String,
    pub entering_user: bool,
    /// The name being typed (greeter user entry).
    pub typed_name: String,
    pub typed: usize,
    pub status: String,
    pub status_error: bool,
    pub caps_lock: bool,
    /// Lock screen only.
    pub notifications: usize,
    pub session: String,
    pub power_buttons: bool,
    pub hover: Option<Hit>,
    pub preview: bool,
}

type HitRect = (Hit, f64, f64, f64, f64);

const WHITE: Rgba = (1.0, 1.0, 1.0, 1.0);

fn alpha(c: Rgba, a: f64) -> Rgba {
    (c.0, c.1, c.2, c.3 * a)
}

/// `c` lifted until it reads on a dark picture.
fn bright(c: Rgba) -> Rgba {
    let luma = 0.2126 * c.0 + 0.7152 * c.1 + 0.0722 * c.2;
    let t = ((0.62 - luma) / (1.0 - luma).max(0.01)).clamp(0.0, 1.0);
    (c.0 + (1.0 - c.0) * t, c.1 + (1.0 - c.1) * t, c.2 + (1.0 - c.2) * t, c.3)
}

#[derive(Clone, Copy, PartialEq)]
enum Align {
    Left,
    Center,
    /// `x` is the right edge.
    Right,
}

impl Align {
    /// Where text `tw` wide starts when aligned at `x`.
    fn start(self, x: f64, tw: f64) -> f64 {
        match self {
            Align::Left => x,
            Align::Center => x - tw / 2.0,
            Align::Right => x - tw,
        }
    }
}

struct Ctx<'a> {
    cr: *mut Cairo,
    l: &'a Look,
    s: &'a Scene,
    fx: &'a Fx,
    w: f64,
    h: f64,
    sc: f64,
    hits: Vec<HitRect>,
}

impl Ctx<'_> {
    fn px(&self, v: f64) -> f64 {
        (v * self.sc).round()
    }

    /// Where the clock block sits (Settings > Lock Screen > Alignment).
    fn side(&self) -> Align {
        if self.l.center {
            Align::Center
        } else if self.l.right {
            Align::Right
        } else {
            Align::Left
        }
    }

    /// `margin` in from the edge of that side; the middle of the screen when centred.
    fn edge(&self, margin: f64) -> f64 {
        match self.side() {
            Align::Left => margin,
            Align::Center => self.w / 2.0,
            Align::Right => self.w - margin,
        }
    }

    /// `text` aligned at `x`.
    fn text_at(&self, x: f64, y: f64, align: Align, text: &str, font: &str, color: Rgba, shadow: bool) {
        let tw = if align == Align::Left { 0.0 } else { text_size(self.cr, text, font).0 };
        self.text(align.start(x, tw), y, text, font, color, shadow);
    }

    fn text(&self, x: f64, y: f64, text: &str, font: &str, color: Rgba, shadow: bool) {
        if shadow {
            cb::draw_pango_text(self.cr, x + 1.0, y + 1.5, text, font, (0.0, 0.0, 0.0, 0.55 * color.3), None);
        }
        cb::draw_pango_text(self.cr, x, y, text, font, color, None);
    }

    fn spaced(&self, x: f64, y: f64, text: &str, font: &str, color: Rgba, spacing: f64, shadow: bool) {
        if shadow {
            draw_spaced(self.cr, x + 1.0, y + 1.5, text, font, (0.0, 0.0, 0.0, 0.55 * color.3), spacing);
        }
        draw_spaced(self.cr, x, y, text, font, color, spacing);
    }

    fn spaced_at(&self, x: f64, y: f64, align: Align, text: &str, font: &str, color: Rgba, spacing: f64, shadow: bool) {
        let tw = if align == Align::Left { 0.0 } else { spaced_width(self.cr, text, font, spacing) };
        self.spaced(align.start(x, tw), y, text, font, color, spacing, shadow);
    }

    /// The password dots, the typed user name, or a hint; then the status line under them.
    fn prompt(&self, x: f64, y: f64, align: Align, ink: Rgba, shadow: bool) {
        let s = self.s;
        let small = self.l.f("Bold", self.px(11.0));
        let gap = self.px(3.0);
        if s.entering_user {
            let font = self.l.f("Medium", self.px(24.0));
            let shown = if s.typed_name.is_empty() { "WHO GOES THERE" } else { &s.typed_name };
            let (tw, th) = text_size(self.cr, shown, &font);
            self.text(align.start(x, tw), y - th / 2.0, shown, &font, alpha(ink, if s.typed_name.is_empty() { 0.55 } else { 1.0 }), shadow);
        } else if s.typed > 0 && self.l.theme == LockTheme::Bounce {
            // The balls are the dots.
            if s.status.is_empty() {
                let (_, th) = text_size(self.cr, "ENTER", &small);
                self.spaced_at(x, y - th / 2.0, align, "ENTER TO UNLOCK", &small, alpha(ink, 0.6), gap, shadow);
            }
        } else if s.typed > 0 {
            let (r, step) = (self.px(5.0), self.px(20.0));
            let n = s.typed.min(32);
            let total = (n - 1) as f64 * step;
            let x0 = match align {
                Align::Left => x + r,
                Align::Center => x - total / 2.0,
                Align::Right => x - r - total,
            };
            for i in 0..n {
                let cx = x0 + i as f64 * step;
                if shadow {
                    cb::fill_circle(self.cr, cx + 1.0, y + 1.5, r, (0.0, 0.0, 0.0, 0.5 * ink.3));
                }
                cb::fill_circle(self.cr, cx, y, r, ink);
            }
        } else if s.status.is_empty() {
            let hint = if s.mode == Mode::Greeter { "TYPE TO SIGN IN" } else { "TYPE TO UNLOCK" };
            let (_, th) = text_size(self.cr, hint, &small);
            self.spaced_at(x, y - th / 2.0, align, hint, &small, alpha(ink, 0.6), gap, shadow);
        }
        let line = y + self.px(24.0);
        let warn = bright(self.l.primary);
        if !s.status.is_empty() {
            let font = self.l.f("Medium", self.px(14.0));
            let c = if s.status_error { bright(self.l.error) } else { alpha(ink, 0.75) };
            self.text_at(x, line, align, &s.status, &font, alpha(c, ink.3), shadow);
        } else if s.caps_lock {
            self.spaced_at(x, line, align, "CAPS LOCK IS ON", &small, alpha(warn, ink.3), gap, shadow);
        }
    }

    /// Bottom row: user, session and power buttons. On the greeter a click on the user or the
    /// session steps to the next one; on the lock screen those two are labels.
    fn footer(&mut self, ink: Rgba, shadow: bool) {
        let s = self.s;
        let greeter = s.mode == Mode::Greeter;
        let mut items: Vec<(Hit, String)> = Vec::new();
        if !s.user.is_empty() {
            items.push((Hit::User, s.user.to_uppercase()));
        }
        if greeter || s.power_buttons {
            items.push((Hit::Session, s.session.clone()));
            items.push((Hit::Shutdown, "SHUTDOWN".to_string()));
            items.push((Hit::Reboot, "REBOOT".to_string()));
        }
        if items.is_empty() {
            return;
        }
        let font = self.l.f("Bold", self.px(12.0));
        let (spacing, gap) = (self.px(2.5), self.px(36.0));
        let widths: Vec<f64> = items.iter().map(|(_, t)| spaced_width(self.cr, t, &font, spacing)).collect();
        let mut x = (self.w - widths.iter().sum::<f64>() - gap * (items.len() - 1) as f64) / 2.0;
        let (_, th) = text_size(self.cr, "A", &font);
        let y = self.h - self.px(64.0);
        for (i, (hit, label)) in items.iter().enumerate() {
            let clickable = greeter || !matches!(hit, Hit::User | Hit::Session);
            let c = if clickable && s.hover == Some(*hit) { alpha(bright(self.l.primary), ink.3) } else { alpha(ink, 0.72) };
            self.spaced(x, y, label, &font, c, spacing, shadow);
            if clickable {
                self.hits.push((*hit, x - self.px(12.0), y - self.px(12.0), widths[i] + self.px(24.0), th + self.px(24.0)));
            }
            x += widths[i] + gap;
        }
    }

    fn preview_banner(&self, ink: Rgba) {
        if self.s.preview {
            let font = self.l.f("Bold", self.px(12.0));
            self.spaced_at(self.w / 2.0, self.px(28.0), Align::Center, "GREETER PREVIEW  ·  ESC TO CLOSE", &font, ink, self.px(2.0), true);
        }
    }

    /// Seconds since the unlock began.
    fn closing_t(&self) -> Option<f64> {
        self.s.closing.map(|t| self.s.now.saturating_duration_since(t).as_secs_f64())
    }

    /// Bring the wallpaper back over what is drawn, `a` of the way.
    fn reveal_wallpaper(&self, layers: &Layers, a: f64) {
        if self.l.video.is_none() {
            return self.paint_surface(layers.wall, a);
        }
        unsafe {
            cb::cairo_save(self.cr);
            cb::cairo_set_operator(self.cr, cb::CAIRO_OPERATOR_DEST_OUT);
            cb::cairo_set_source_rgba(self.cr, 0.0, 0.0, 0.0, a.clamp(0.0, 1.0));
            cb::cairo_paint(self.cr);
            cb::cairo_restore(self.cr);
        }
    }

    fn paint_surface(&self, s: *mut CairoSurface, a: f64) {
        unsafe {
            cb::cairo_set_source_surface(self.cr, s, 0.0, 0.0);
            if a >= 1.0 { cb::cairo_paint(self.cr) } else { cb::cairo_paint_with_alpha(self.cr, a) }
        }
    }
}

/// Draw one frame of the design in `look.theme`; returns the hit rectangles.
pub unsafe fn paint(cr: *mut Cairo, look: &Look, scene: &Scene, fx: &Fx, layers: &Layers, w: i32, h: i32) -> Vec<HitRect> {
    let mut c = Ctx { cr, l: look, s: scene, fx, w: w as f64, h: h as f64, sc: (h as f64 / super::DESIGN_H).max(0.1), hits: Vec::new() };
    unsafe {
        if look.video.is_some() {
            // The buffer is reused: what is not drawn this frame must show the video.
            cb::cairo_set_operator(cr, cb::CAIRO_OPERATOR_CLEAR);
            cb::cairo_paint(cr);
            cb::cairo_set_operator(cr, cb::CAIRO_OPERATOR_OVER);
        }
        match look.theme {
            LockTheme::Stencil => stencil(&mut c, layers),
            LockTheme::Sentence => sentence(&mut c, layers),
            LockTheme::Aperture => aperture(&mut c, layers),
            LockTheme::Tide => tide(&mut c, layers),
            LockTheme::Ink => ink(&mut c, layers),
            LockTheme::Rings => rings(&mut c, layers),
            LockTheme::Fireflies => fireflies(&mut c, layers),
            LockTheme::Halftone => halftone(&mut c, layers),
            LockTheme::Slits => slits(&mut c, layers),
            LockTheme::Bounce => bounce(&mut c, layers),
            LockTheme::Classic => {}
        }
        let fade = progress((0.5, 1.0), scene.now.saturating_duration_since(scene.opened).as_secs_f64());
        if fade < 0.995 {
            let b = look.background;
            cb::cairo_set_source_rgba(cr, b.0, b.1, b.2, 1.0 - fade);
            cb::cairo_paint(cr);
        }
    }
    c.hits
}

// ── Stencil ──────────────────────────────────────────────────────────────

/// A point deep inside a digit of the text path now in `cr`, near its middle.
unsafe fn deep_point(cr: *mut Cairo, tw: f64, th: f64) -> (f64, f64) {
    const DIRS: [(f64, f64); 8] = [(1.0, 0.0), (-1.0, 0.0), (0.0, 1.0), (0.0, -1.0), (0.7, 0.7), (-0.7, 0.7), (0.7, -0.7), (-0.7, -0.7)];
    unsafe {
        for r in [0.075, 0.055, 0.04, 0.025] {
            let r = r * th;
            let mut best: Option<(f64, f64, f64)> = None;
            for j in 0..14 {
                for i in 0..36 {
                    let (x, y) = (tw * (i as f64 + 0.5) / 36.0, th * (j as f64 + 0.5) / 14.0);
                    if cb::cairo_in_fill(cr, x, y) != 0 && DIRS.iter().all(|d| cb::cairo_in_fill(cr, x + d.0 * r, y + d.1 * r) != 0) {
                        let d = (x - tw / 2.0).powi(2) + (y - th / 2.0).powi(2);
                        if best.is_none_or(|b| d < b.2) {
                            best = Some((x, y, d));
                        }
                    }
                }
            }
            if let Some((x, y, _)) = best {
                return (x, y);
            }
        }
    }
    (tw / 2.0, th / 2.0)
}

unsafe fn stencil(c: &mut Ctx, layers: &Layers) {
    let (cr, s, l) = (c.cr, c.s, c.l);
    let (w, h) = (c.w, c.h);
    let probe = l.f("Black", 300.0);
    let (pw, ph) = text_size(cr, &s.clock, &probe);
    let size = (300.0 * (0.76 * w / pw).min(0.54 * h / ph)).round();
    let font = l.f("Black", size);
    let (tw, th) = text_size(cr, &s.clock, &font);
    let side = c.side();
    let edge = c.edge(c.px(120.0)).clamp(0.0, w);
    let (ox, oy) = (side.start(edge, tw).clamp(0.0, (w - tw).max(0.0)), h * 0.44 - th / 2.0);
    let level = c.fx.level(s.now).min(16.0);
    let closing = c.closing_t();
    let fly = closing.map_or(0.0, |t| progress((0.62, 1.0), t));
    unsafe {
        cb::cairo_set_source_rgba(cr, l.container.0, l.container.1, l.container.2, 1.0);
        cb::cairo_paint(cr);

        // Where the zoom is anchored: the middle of the time, then a digit it can fly through.
        let mut anchor = (ox + tw / 2.0, h * 0.44);
        if closing.is_some() {
            let p = c.fx.pivot.get().unwrap_or_else(|| {
                cb::cairo_new_path(cr);
                cb::cairo_move_to(cr, 0.0, 0.0);
                cb::text_path(cr, &s.clock, &font);
                let p = deep_point(cr, tw, th);
                c.fx.pivot.set(Some(p));
                p
            });
            anchor = (ox + p.0, oy + p.1);
        }
        let screen_mid = (w / 2.0, h / 2.0);
        let target = (anchor.0 + (screen_mid.0 - anchor.0) * fly, anchor.1 + (screen_mid.1 - anchor.1) * fly);
        let zoom = (1.0 + 0.008 * level) * (fly * 95f64.ln()).exp();

        // The wallpaper shows through the digits, which swell a little with each key.
        cb::cairo_new_path(cr);
        cb::cairo_save(cr);
        cb::cairo_translate(cr, target.0 + zoom * (ox - anchor.0), target.1 + zoom * (oy - anchor.1));
        cb::cairo_scale(cr, zoom, zoom);
        cb::cairo_move_to(cr, 0.0, 0.0);
        cb::text_path(cr, &s.clock, &font);
        cb::cairo_restore(cr);
        cb::cairo_set_source_surface(cr, layers.wall, 0.0, 0.0);
        cb::cairo_set_operator(cr, cb::CAIRO_OPERATOR_SOURCE);
        cb::cairo_set_line_join(cr, 1);
        cb::cairo_fill_preserve(cr);
        cb::cairo_set_line_width(cr, c.sc * zoom * 1.5 * level);
        cb::cairo_stroke(cr);
        cb::cairo_set_operator(cr, cb::CAIRO_OPERATOR_OVER);
        cb::cairo_new_path(cr);

        // Text leaves first; the end of the flight is the plain wallpaper.
        let ink = alpha(l.fg, (1.0 - fly * 4.0).clamp(0.0, 1.0));
        if ink.3 > 0.0 {
            let df = l.f("Bold", c.px(17.0));
            let y = oy + th + c.px(6.0);
            let x = match side {
                Align::Left => ox,
                Align::Center => ox + tw / 2.0,
                Align::Right => ox + tw,
            };
            c.spaced_at(x, y, side, &s.date, &df, alpha(ink, 0.85), c.px(7.0), false);
            c.prompt(x, y + c.px(74.0), side, ink, false);
            c.footer(ink, false);
            c.preview_banner(ink);
        }
        if fly > 0.8 {
            c.reveal_wallpaper(layers, ((fly - 0.8) / 0.18).clamp(0.0, 1.0));
        }
    }
}

// ── Sentence ─────────────────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq)]
enum Word {
    Plain,
    Value,
    /// The greeter's user name: clicking it switches user.
    User,
}

unsafe fn sentence(c: &mut Ctx, layers: &Layers) {
    let (cr, s, l) = (c.cr, c.s, c.l);
    let time = s.clock.trim_start_matches('0').to_string();
    let first = vec![("It's".to_string(), Word::Plain), (time, Word::Value), ("on".to_string(), Word::Plain), (format!("{},", s.weekday), Word::Value)];
    let plain = |t: &str| t.split(' ').map(|w| (w.to_string(), Word::Plain)).collect::<Vec<_>>();
    let second: Vec<(String, Word)> = match (s.mode, s.entering_user) {
        (Mode::Greeter, true) => plain("who goes there?"),
        (Mode::Greeter, false) => {
            let mut v = plain("welcome back,");
            v.push((format!("{}.", s.user.to_lowercase()), Word::User));
            v
        }
        (Mode::Lock, _) if s.notifications == 0 => plain(c.fx.idle_line),
        (Mode::Lock, _) => {
            let mut v = plain("and you have");
            v.push((s.notifications.to_string(), Word::Value));
            v.push((if s.notifications == 1 { "notification." } else { "notifications." }.to_string(), Word::Plain));
            v
        }
    };

    // The largest size at which the longest line fits.
    let margin = c.px(150.0);
    let room = c.w - 2.0 * margin;
    let line_width = |font: &str, words: &[(String, Word)]| {
        let joined = words.iter().map(|w| w.0.as_str()).collect::<Vec<_>>().join(" ");
        text_size(cr, &joined, font).0
    };
    let probe = l.f("Light", 100.0);
    let widest = line_width(&probe, &first).max(line_width(&probe, &second));
    let size = (100.0 * room / widest).min(c.px(92.0)).round();
    let font = l.f("Light", size);
    let (space, line_h) = (text_size(cr, "n n", &font).0 - text_size(cr, "nn", &font).0, text_size(cr, "Ag", &font).1);
    let top = c.h * 0.40 - line_h;

    let closing = c.closing_t();
    let accent = bright(l.primary);
    let hide = (c.fx.level(s.now) * 1.6).clamp(0.0, 1.0);
    let leave = |i: usize| closing.map_or(1.0, |t| 1.0 - progress((0.3, 1.0), t - i as f64 * 0.06));
    if let Some(b) = layers.base {
        c.paint_surface(b, 1.0);
    }
    if let Some(t) = closing {
        c.reveal_wallpaper(layers, progress((0.75, 1.0), t - 0.15));
    }
    let mut index = 0;
    let (side, edge) = (c.side(), c.edge(margin));
    for (row, words) in [&first, &second].into_iter().enumerate() {
        let mut x = side.start(edge, line_width(&font, words));
        let y = top + row as f64 * line_h * 1.12;
        // The password replaces the second half of the sentence.
        let row_alpha = if row == 1 && !s.entering_user { 1.0 - hide } else { 1.0 };
        for (word, kind) in words {
            let (tw, th) = text_size(cr, word, &font);
            let hovered = *kind == Word::User && s.hover == Some(Hit::User);
            let col = if *kind == Word::Plain && !hovered { WHITE } else { accent };
            c.text(x, y, word, &font, alpha(col, row_alpha * leave(index)), true);
            if *kind == Word::User && row_alpha > 0.5 {
                c.hits.push((Hit::User, x, y, tw, th));
            }
            x += tw + space;
            index += 1;
        }
    }
    let ink = alpha(WHITE, leave(index));
    let below = top + 2.0 * line_h * 1.12 + c.px(30.0);
    if s.entering_user {
        c.prompt(edge, below, side, ink, true);
    } else if s.typed > 0 {
        let (r, step) = (size * 0.13, size * 0.46);
        let y = top + line_h * 1.12 + line_h / 2.0;
        let n = s.typed.min(28);
        let x0 = side.start(edge, 2.0 * r + (n - 1) as f64 * step) + r;
        for i in 0..n {
            cb::fill_circle(cr, x0 + i as f64 * step, y, r, alpha(accent, hide * leave(index)));
        }
        sentence_status(c, edge, side, below, ink);
    } else {
        c.prompt(edge, below, side, ink, true);
    }
    c.footer(ink, true);
    c.preview_banner(ink);
}

fn sentence_status(c: &Ctx, x: f64, align: Align, y: f64, ink: Rgba) {
    let s = c.s;
    if !s.status.is_empty() {
        let font = c.l.f("Medium", c.px(15.0));
        let col = if s.status_error { bright(c.l.error) } else { alpha(ink, 0.75) };
        c.text_at(x, y, align, &s.status, &font, alpha(col, ink.3), true);
    } else if s.caps_lock {
        let font = c.l.f("Bold", c.px(11.0));
        c.spaced_at(x, y, align, "CAPS LOCK IS ON", &font, alpha(bright(c.l.primary), ink.3), c.px(3.0), true);
    }
}

// ── Aperture ─────────────────────────────────────────────────────────────

unsafe fn aperture(c: &mut Ctx, layers: &Layers) {
    let (cr, s, l) = (c.cr, c.s, c.l);
    let (w, h) = (c.w, c.h);
    // The window stays in the middle; only the time, date and prompt follow the alignment.
    let (cx, cy) = (w / 2.0, h * 0.40);
    let base = h * 0.235;
    let closing = c.closing_t();
    let open = closing.map_or(0.0, |t| progress((0.62, 1.0), t));
    let far = (w * w + h * h).sqrt();
    let r = (base * (1.0 + 0.055 * c.fx.level(s.now).min(9.0)) * c.fx.shut.value(s.now).max(0.0) + open * far).max(1.0);
    let feather = c.px(26.0).min(r);
    let tau = std::f64::consts::TAU;
    unsafe {
        cb::cairo_set_source_rgba(cr, 0.024, 0.024, 0.03, 1.0);
        cb::cairo_paint(cr);
        cb::cairo_new_path(cr);
        cb::cairo_arc(cr, cx, cy, r, 0.0, tau);
        cb::cairo_set_source_surface(cr, layers.wall, 0.0, 0.0);
        cb::cairo_set_operator(cr, cb::CAIRO_OPERATOR_SOURCE);
        cb::cairo_fill(cr);
        cb::cairo_set_operator(cr, cb::CAIRO_OPERATOR_OVER);
        // A soft edge: only the thin ring is a gradient.
        let ring = cb::cairo_pattern_create_radial(cx, cy, r - feather, cx, cy, r + 0.5);
        cb::cairo_pattern_add_color_stop_rgba(ring, 0.0, 0.024, 0.024, 0.03, 0.0);
        cb::cairo_pattern_add_color_stop_rgba(ring, 1.0, 0.024, 0.024, 0.03, 1.0);
        cb::cairo_new_path(cr);
        cb::cairo_arc(cr, cx, cy, r + 1.0, 0.0, tau);
        cb::cairo_new_sub_path(cr);
        cb::cairo_arc_negative(cr, cx, cy, r - feather, tau, 0.0);
        cb::cairo_set_source(cr, ring);
        cb::cairo_fill(cr);
        cb::cairo_pattern_destroy(ring);
    }
    let ink = alpha(WHITE, (1.0 - open * 5.0).clamp(0.0, 1.0));
    if ink.3 > 0.0 {
        let y = h * 0.775;
        let cf = l.f("Medium", c.px(40.0));
        let (_, th) = text_size(cr, &s.clock, &cf);
        let (side, x) = (c.side(), c.edge(c.px(96.0)));
        c.text_at(x, y, side, &s.clock, &cf, ink, false);
        let df = l.f("Bold", c.px(11.0));
        c.spaced_at(x, y + th + c.px(4.0), side, &s.date, &df, alpha(ink, 0.6), c.px(4.0), false);
        c.prompt(x, y + th + c.px(52.0), side, ink, false);
        c.footer(ink, false);
        c.preview_banner(ink);
    }
}

// ── Tide ─────────────────────────────────────────────────────────────────

/// Adds a splash outline to the path: a wobbly blob and the droplets thrown around it.
unsafe fn splash_path(cr: *mut Cairo, x: f64, y: f64, r: f64, seed: u64) {
    const LOBES: usize = 16;
    let tau = std::f64::consts::TAU;
    let point = |i: usize| {
        let a = tau * i as f64 / LOBES as f64;
        let k = r * (0.74 + 0.5 * noise(seed, (i % LOBES) as u64));
        (x + a.cos() * k, y + a.sin() * k)
    };
    let mid = |a: (f64, f64), b: (f64, f64)| ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0);
    unsafe {
        let start = mid(point(0), point(1));
        cb::cairo_new_sub_path(cr);
        cb::cairo_move_to(cr, start.0, start.1);
        for i in 1..=LOBES {
            let (p, end) = (point(i), mid(point(i), point(i + 1)));
            let from = mid(point(i - 1), p);
            let ctl = |a: f64, b: f64| a + (b - a) * 2.0 / 3.0;
            cb::cairo_curve_to(cr, ctl(from.0, p.0), ctl(from.1, p.1), ctl(end.0, p.0), ctl(end.1, p.1), end.0, end.1);
        }
        cb::cairo_close_path(cr);
        for i in 0..9u64 {
            let a = tau * noise(seed, 100 + i);
            let d = r * (1.2 + 0.85 * noise(seed, 200 + i));
            let dr = r * (0.03 + 0.1 * noise(seed, 300 + i));
            cb::cairo_new_sub_path(cr);
            cb::cairo_arc(cr, x + a.cos() * d, y + a.sin() * d, dr, 0.0, tau);
        }
    }
}

unsafe fn tide(c: &mut Ctx, layers: &Layers) {
    let (cr, s) = (c.cr, c.s);
    let (w, h) = (c.w, c.h);
    let closing = c.closing_t();
    let far = (w * w + h * h).sqrt();
    let unit = w.min(h);
    unsafe {
        if let Some(b) = layers.base {
            c.paint_surface(b, 1.0);
        }
        cb::cairo_new_path(cr);
        for (i, sp) in c.fx.splashes.iter().enumerate() {
            let mut r = sp.radius * unit * sp.grow.value(s.now).max(0.0);
            if let Some(t) = closing {
                // Each splash spreads a moment after the one before it, until they all meet.
                r += far * 1.3 * progress((0.8, 1.0), t - (i % 12) as f64 * 0.035).powi(2);
            }
            if r > 0.5 {
                splash_path(cr, sp.x * w, sp.y * h, r, sp.seed);
            }
        }
        cb::cairo_set_source_surface(cr, layers.vivid.unwrap_or(layers.wall), 0.0, 0.0);
        cb::cairo_fill(cr);
        // The colours settle into the real wallpaper.
        if let Some(t) = closing {
            let whole = ((t - 0.85) / 0.3).clamp(0.0, 1.0);
            if whole > 0.0 {
                c.paint_surface(layers.wall, whole);
            }
        }
    }
    let ink = alpha(WHITE, closing.map_or(1.0, |t| (1.0 - t * 5.0).clamp(0.0, 1.0)));
    if ink.3 > 0.0 {
        corner_block(c, ink, true);
    }
}

/// Time, date and prompt at the bottom on the aligned side, then the footer.
fn corner_block(c: &mut Ctx, ink: Rgba, shadow: bool) {
    let (s, l) = (c.s, c.l);
    let (side, x, mut y) = (c.side(), c.edge(c.px(96.0)), c.h - c.px(300.0));
    let cf = l.f("Bold", c.px(72.0));
    let (_, th) = text_size(c.cr, &s.clock, &cf);
    c.text_at(x, y, side, &s.clock, &cf, ink, shadow);
    y += th + c.px(2.0);
    let df = l.f("Bold", c.px(12.0));
    c.spaced_at(x, y, side, &s.date, &df, alpha(ink, 0.85), c.px(4.0), shadow);
    c.prompt(x, y + c.px(52.0), side, ink, shadow);
    c.footer(ink, shadow);
    c.preview_banner(ink);
}

/// A large light time with its middle at height `y` on the aligned side, the date and prompt
/// under it, then the footer.
fn center_block(c: &mut Ctx, y: f64, ink: Rgba, shadow: bool) {
    let (s, l) = (c.s, c.l);
    let (side, x) = (c.side(), c.edge(c.px(150.0)));
    let cf = l.f("Light", c.px(112.0));
    let (_, th) = text_size(c.cr, &s.clock, &cf);
    c.text_at(x, y - th / 2.0, side, &s.clock, &cf, ink, shadow);
    let df = l.f("Bold", c.px(13.0));
    let dy = y + th / 2.0 + c.px(2.0);
    c.spaced_at(x, dy, side, &s.date, &df, alpha(ink, 0.85), c.px(5.0), shadow);
    c.prompt(x, dy + c.px(70.0), side, ink, shadow);
    c.footer(ink, shadow);
    c.preview_banner(ink);
}

/// Text fades out over the first fifth of a second of the unlock.
fn text_fade(closing: Option<f64>) -> f64 {
    closing.map_or(1.0, |t| (1.0 - t * 5.0).clamp(0.0, 1.0))
}

// ── Ink ──────────────────────────────────────────────────────────────────

/// The blots as one path: each grows with its spring, keeps bleeding for a few seconds, and
/// on the unlock floods outward a moment after the one before.
unsafe fn ink_path(c: &Ctx) {
    let (s, w, h) = (c.s, c.w, c.h);
    let unit = w.min(h);
    let far = (w * w + h * h).sqrt();
    unsafe {
        cb::cairo_new_path(c.cr);
        for (i, sp) in c.fx.splashes.iter().enumerate() {
            let bleed = 1.0 + 0.4 * (1.0 - (-sp.age(s.now) / 1.6).exp());
            let mut r = sp.radius * 0.7 * unit * sp.grow.value(s.now).max(0.0) * bleed;
            if let Some(t) = c.closing_t() {
                r += far * 1.3 * progress((0.95, 1.0), t - (i % 12) as f64 * 0.05).powi(2);
            }
            if r > 0.5 {
                splash_path(c.cr, sp.x * w, sp.y * h, r, sp.seed);
            }
        }
    }
}

unsafe fn ink(c: &mut Ctx, layers: &Layers) {
    let cr = c.cr;
    let closing = c.closing_t();
    unsafe {
        if let Some(b) = layers.base {
            c.paint_surface(b, 1.0);
        }
        ink_path(c);
        cb::cairo_set_source_surface(cr, layers.vivid.unwrap_or(layers.wall), 0.0, 0.0);
        cb::cairo_fill(cr);
        let fade = text_fade(closing);
        if fade > 0.0 {
            // Dark ink on the paper, paper colour where a blot runs under the text.
            let y = c.h * 0.36;
            let dark = (0.10, 0.10, 0.14, fade);
            center_block(c, y, dark, false);
            let kept = c.hits.len();
            cb::cairo_save(cr);
            ink_path(c);
            cb::cairo_clip(cr);
            center_block(c, y, alpha(PAPER, fade), false);
            cb::cairo_restore(cr);
            c.hits.truncate(kept);
        }
        if let Some(t) = closing {
            let whole = ((t - 0.95) / 0.3).clamp(0.0, 1.0);
            if whole > 0.0 {
                c.paint_surface(layers.wall, whole);
            }
        }
    }
}

// ── Rings ────────────────────────────────────────────────────────────────

/// Rings: which ring every pixel lies in (rings of equal width out to the screen's corners), the
/// rows each ring reaches, and the seams between the rings drawn once (`seams`, premultiplied).
struct RingMap {
    w: usize,
    h: usize,
    ring: Vec<u8>,
    rows: [(usize, usize); RINGS],
    seams: *mut CairoSurface,
    /// The seams' pixels that are not clear, row by row (`seam_rows[y]..seam_rows[y + 1]`).
    seam_px: Vec<(u32, u32)>,
    seam_rows: Vec<usize>,
    /// Each row as runs of one ring (start, end, ring), row by row (`run_rows[y]..run_rows[y + 1]`).
    runs: Vec<(u32, u32, u8)>,
    run_rows: Vec<usize>,
}

impl RingMap {
    fn new(w: usize, h: usize, sc: f64) -> RingMap {
        let (cx, cy) = (w as f64 / 2.0, h as f64 / 2.0);
        let reach = (cx * cx + cy * cy).sqrt();
        let mut ring = Vec::with_capacity(w * h);
        let mut rows = [(usize::MAX, 0); RINGS];
        for y in 0..h {
            for x in 0..w {
                let r = (x as f64 + 0.5 - cx).hypot(y as f64 + 0.5 - cy);
                let i = ((r / reach * RINGS as f64) as usize).min(RINGS - 1);
                rows[i] = (rows[i].0.min(y), rows[i].1.max(y + 1));
                ring.push(i as u8);
            }
        }
        for r in &mut rows {
            r.0 = r.0.min(r.1);
        }
        let (mut runs, mut run_rows) = (Vec::new(), vec![0]);
        for line in ring.chunks(w.max(1)) {
            let mut x0 = 0;
            for x in 1..=line.len() {
                if x == line.len() || line[x] != line[x0] {
                    runs.push((x0 as u32, x as u32, line[x0]));
                    x0 = x;
                }
            }
            run_rows.push(runs.len());
        }
        let mut map = RingMap { w, h, ring, rows, seams: std::ptr::null_mut(), seam_px: Vec::new(), seam_rows: vec![0], runs, run_rows };
        // Stroking every circle each frame cost as much as turning the picture.
        unsafe {
            let seams = cb::cairo_image_surface_create(cb::CAIRO_FORMAT_ARGB32, w as i32, h as i32);
            let cr = cb::cairo_create(seams);
            for i in 0..RINGS - 1 {
                cb::cairo_new_sub_path(cr);
                cb::cairo_arc(cr, cx, cy, map.radius(i), 0.0, std::f64::consts::TAU);
            }
            cb::cairo_set_source_rgba(cr, 0.0, 0.0, 0.0, 0.45);
            cb::cairo_set_line_width(cr, (3.0 * sc).round().max(1.5));
            cb::cairo_stroke_preserve(cr);
            cb::cairo_set_source_rgba(cr, 1.0, 1.0, 1.0, 0.12);
            cb::cairo_set_line_width(cr, (1.0 * sc).round().max(0.75));
            cb::cairo_stroke(cr);
            cb::cairo_destroy(cr);
            cb::cairo_surface_flush(seams);
            let stride = cb::cairo_image_surface_get_stride(seams) as usize / 4;
            let data = std::slice::from_raw_parts(cb::cairo_image_surface_get_data(seams) as *const u32, stride * h);
            for y in 0..h {
                map.seam_px.extend(data[y * stride..y * stride + w].iter().enumerate().filter(|p| *p.1 != 0).map(|(x, &p)| (x as u32, p)));
                map.seam_rows.push(map.seam_px.len());
            }
            map.seams = seams;
        }
        map
    }

    /// The outer radius of ring `i`.
    fn radius(&self, i: usize) -> f64 {
        (self.w as f64).hypot(self.h as f64) / 2.0 * (i + 1) as f64 / RINGS as f64
    }
}

impl Drop for RingMap {
    fn drop(&mut self) {
        unsafe { cb::cairo_surface_destroy(self.seams) };
    }
}

/// Rings: the rings marked in `dirty` of the wallpaper, each turned by its `turns`, drawn straight
/// into `dst` (bilinear, in bands on several threads: cairo would resample the whole screen once
/// per ring), with the seams over them at `seam` strength. The other rings are left as they are.
/// Points that turn in from beyond the screen's edge take the edge's colour.
unsafe fn raster_rings(dst: *mut CairoSurface, wall: *mut CairoSurface, map: &RingMap, turns: &[f64], dirty: &[bool], seam: f64) {
    let (w, h) = (map.w, map.h);
    let (lo, hi) = (0..RINGS).filter(|&i| dirty[i]).fold((h, 0), |(lo, hi), i| (lo.min(map.rows[i].0), hi.max(map.rows[i].1)));
    if lo >= hi {
        return;
    }
    unsafe {
        cb::cairo_surface_flush(wall);
        cb::cairo_surface_flush(dst);
    }
    let src_stride = unsafe { cb::cairo_image_surface_get_stride(wall) as usize } / 4;
    let dst_stride = unsafe { cb::cairo_image_surface_get_stride(dst) as usize } / 4;
    let src = unsafe { std::slice::from_raw_parts(cb::cairo_image_surface_get_data(wall) as *const u32, src_stride * h) };
    let out = unsafe { std::slice::from_raw_parts_mut(cb::cairo_image_surface_get_data(dst) as *mut u32, dst_stride * h) };
    let out = &mut out[lo * dst_stride..hi * dst_stride];
    // Positions in 1/65536 px, stepped along each run of a row: x' = cx + c dx + s dy,
    // y' = cy - s dx + c dy.
    const ONE: f64 = 65536.0;
    let rot: Vec<(f64, f64)> = turns.iter().map(|a| (a.cos(), a.sin())).collect();
    let step: Vec<(i32, i32)> = rot.iter().map(|&(c, s)| ((c * ONE) as i32, (-s * ONE) as i32)).collect();
    let (cx, cy) = (w as f64 / 2.0, h as f64 / 2.0);
    // In 1/256 px; past the screen's edge the edge pixels carry on.
    let (max_x, max_y) = (((w - 1) * 256) as i32, ((h - 1) * 256) as i32);
    let seam = (seam.clamp(0.0, 1.0) * 256.0) as u32;
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(1, 8);
    let band = (hi - lo).div_ceil(threads);
    std::thread::scope(|scope| {
        for (k, rows) in out.chunks_mut(band * dst_stride).enumerate() {
            let (rot, step, map) = (&rot, &step, (&map.ring, &map.runs, &map.run_rows, &map.seam_px, &map.seam_rows));
            scope.spawn(move || {
                let (ring_of, runs, run_rows, seam_px, seam_rows) = map;
                for (r, line) in rows.chunks_mut(dst_stride).enumerate() {
                    let y = lo + k * band + r;
                    if y >= hi {
                        break;
                    }
                    let line = &mut line[..w];
                    let dy = y as f64 + 0.5 - cy;
                    for &(x0, x1, ring) in &runs[run_rows[y]..run_rows[y + 1]] {
                        let ring = ring as usize;
                        if !dirty[ring] {
                            continue;
                        }
                        let ((c, s), (sx_step, sy_step)) = (rot[ring], step[ring]);
                        let dx = x0 as f64 + 0.5 - cx;
                        let mut sx = ((cx + c * dx + s * dy - 0.5) * ONE) as i32;
                        let mut sy = ((cy - s * dx + c * dy - 0.5) * ONE) as i32;
                        for p in &mut line[x0 as usize..x1 as usize] {
                            let (fx, fy) = ((sx >> 8).clamp(0, max_x), (sy >> 8).clamp(0, max_y));
                            sx += sx_step;
                            sy += sy_step;
                            let (px0, py0) = ((fx >> 8) as usize, (fy >> 8) as usize);
                            let (px1, py1) = ((px0 + 1).min(w - 1), (py0 + 1).min(h - 1));
                            let (r0, r1) = (py0 * src_stride, py1 * src_stride);
                            // SAFETY: px0, px1 < w and py0, py1 < h (clamped above), and every row
                            // of `src` holds `src_stride` >= w pixels.
                            let (a, b, c, d) = unsafe { (*src.get_unchecked(r0 + px0), *src.get_unchecked(r0 + px1), *src.get_unchecked(r1 + px0), *src.get_unchecked(r1 + px1)) };
                            let (fx, fy) = ((fx & 255) as u32, (fy & 255) as u32);
                            *p = 0xFF00_0000 | mix_argb(mix_argb(a, b, fx), mix_argb(c, d, fx), fy);
                        }
                    }
                    // The seams over the rings just drawn.
                    if seam > 0 {
                        for &(x, over) in &seam_px[seam_rows[y]..seam_rows[y + 1]] {
                            let x = x as usize;
                            if dirty[ring_of[y * w + x] as usize] {
                                let over = scale_argb(over, seam);
                                line[x] = 0xFF00_0000 | ((over + scale_argb(line[x], 256 - (over >> 24))) & 0x00FF_FFFF);
                            }
                        }
                    }
                }
            });
        }
    });
    unsafe { cb::cairo_surface_mark_dirty(dst) };
}

/// Two RGB pixels mixed `f`/256 of the way from `a` to `b` (two channels per multiply).
#[inline]
fn mix_argb(a: u32, b: u32, f: u32) -> u32 {
    let g = 256 - f;
    let rb = (((a & 0x00FF_00FF) * g + (b & 0x00FF_00FF) * f) >> 8) & 0x00FF_00FF;
    let gg = (((a & 0x0000_FF00) * g + (b & 0x0000_FF00) * f) >> 8) & 0x0000_FF00;
    rb | gg
}

/// All four channels of `a` times `f`/256.
#[inline]
fn scale_argb(a: u32, f: u32) -> u32 {
    let rb = (((a & 0x00FF_00FF) * f) >> 8) & 0x00FF_00FF;
    let ag = (((a >> 8) & 0x00FF_00FF) * f) & 0xFF00_FF00;
    rb | ag
}

unsafe fn rings(c: &mut Ctx, layers: &Layers) {
    let closing = c.closing_t();
    let tau = std::f64::consts::TAU;
    let (Some(map), Some(turned)) = (layers.rings.as_ref(), layers.turned) else { return };
    let turns = c.fx.ring_turns(c.s.now);
    // How far the rings are from lining up (radians), the furthest one.
    let off = turns.iter().map(|a| { let r = a.rem_euclid(tau); r.min(tau - r) }).fold(0.0, f64::max);
    // Fine seams between the rings, gone once the picture is whole again.
    let seam = if closing.is_some() { (off / 0.35).min(1.0) } else { 1.0 };
    let seam = if seam > 0.01 { seam } else { 0.0 };
    unsafe {
        if off < 0.0005 {
            c.paint_surface(layers.wall, 1.0);
            if seam > 0.0 {
                c.paint_surface(map.seams, seam);
            }
        } else {
            // Only the rings that turned since the last frame (a key turns one) are drawn again.
            // `turned_at`: each ring's turn and the seams as last drawn, then 1 when the cache
            // missed that drawing (it went straight to the screen).
            let mut last = layers.turned_at.borrow_mut();
            let known = last.len() == turns.len() + 2;
            let seams_changed = known && (last[turns.len()] - seam).abs() > 1e-3;
            let moved: Vec<bool> = turns.iter().enumerate().map(|(i, t)| !known || seams_changed || (last[i] - t).abs() > 1e-4).collect();
            let target = cb::cairo_get_target(c.cr);
            let same_size = |a: *mut CairoSurface, b: *mut CairoSurface| cb::cairo_image_surface_get_width(a) == cb::cairo_image_surface_get_width(b) && cb::cairo_image_surface_get_height(a) == cb::cairo_image_surface_get_height(b);
            if known && moved.iter().all(|&m| m) && same_size(turned, target) {
                // Every ring moves (unlocking): drawn straight onto the screen's image, not
                // into the cache and then copied.
                raster_rings(target, layers.wall, map, &turns, &moved, seam);
                *last = turns.iter().copied().chain([seam, 1.0]).collect();
            } else {
                let stale = !known || last[turns.len() + 1] > 0.0;
                let dirty: Vec<bool> = moved.iter().map(|&m| m || stale).collect();
                if dirty.iter().any(|&d| d) {
                    raster_rings(turned, layers.wall, map, &turns, &dirty, seam);
                    *last = turns.iter().copied().chain([seam, 0.0]).collect();
                }
                c.paint_surface(turned, 1.0);
            }
        }
    }
    let ink = alpha(WHITE, text_fade(closing));
    if ink.3 > 0.0 {
        corner_block(c, ink, true);
    }
}

// ── Slits ────────────────────────────────────────────────────────────────

/// Slits: how far (pixels) a strip may slide either way on a screen `h` high: the room the zoom
/// leaves above and below.
fn slit_room(h: f64) -> f64 {
    (SLIT_ZOOM - 1.0) / 2.0 * h
}

/// Puts the wallpaper on `cr`'s source zoomed by `zoom` about the screen's middle and slid down
/// by `dy`, edge pixels repeated beyond it.
unsafe fn zoomed_source(cr: *mut Cairo, wall: *mut CairoSurface, w: f64, h: f64, zoom: f64, dy: f64) {
    unsafe {
        cb::cairo_translate(cr, w / 2.0, h / 2.0 + dy);
        cb::cairo_scale(cr, zoom, zoom);
        cb::cairo_translate(cr, -w / 2.0, -h / 2.0);
        cb::cairo_set_source_surface(cr, wall, 0.0, 0.0);
        cb::cairo_pattern_set_filter(cb::cairo_get_source(cr), cb::CAIRO_FILTER_BILINEAR);
        cb::cairo_pattern_set_extend(cb::cairo_get_source(cr), 3);
    }
}

/// Slits: the wallpaper zoomed by `SLIT_ZOOM`, `pad` rows taller than the screen above and below.
unsafe fn zoomed(wall: *mut CairoSurface, w: i32, h: i32, pad: i32) -> *mut CairoSurface {
    unsafe {
        let s = cb::cairo_image_surface_create(cb::CAIRO_FORMAT_ARGB32, w, h + 2 * pad);
        let cr = cb::cairo_create(s);
        cb::cairo_translate(cr, 0.0, pad as f64);
        zoomed_source(cr, wall, w as f64, h as f64, SLIT_ZOOM, 0.0);
        cb::cairo_set_operator(cr, cb::CAIRO_OPERATOR_SOURCE);
        cb::cairo_paint(cr);
        cb::cairo_destroy(cr);
        cb::cairo_surface_flush(s);
        s
    }
}

unsafe fn slits(c: &mut Ctx, layers: &Layers) {
    let closing = c.closing_t();
    let (w, h, cr) = (c.w, c.h, c.cr);
    let room = slit_room(h);
    let slides = c.fx.ring_turns(c.s.now);
    let edges: Vec<f64> = c.fx.slit_edges.iter().map(|e| (e * w).round()).collect();
    // The zoom eases out with the unlock, so the last frame is the wallpaper as it is.
    let done = closing.map_or(0.0, |t| progress(SPRING_SLIT_DONE, t).clamp(0.0, 1.0));
    let zoom = 1.0 + (SLIT_ZOOM - 1.0) * (1.0 - done);
    // Seams fade as the strips come into line.
    let off = slides.iter().fold(0.0f64, |m, s| m.max(s.abs()));
    let seam = if closing.is_some() { (off / 0.15).min(1.0) * (1.0 - done) } else { 1.0 };
    unsafe {
        for (i, s) in slides.iter().enumerate() {
            let (x0, x1) = (edges[i], edges[i + 1]);
            if x1 <= x0 {
                continue;
            }
            cb::cairo_save(cr);
            cb::cairo_rectangle(cr, x0, 0.0, x1 - x0, h);
            cb::cairo_clip(cr);
            cb::cairo_set_operator(cr, cb::CAIRO_OPERATOR_SOURCE);
            match layers.zoomed.filter(|_| closing.is_none()) {
                // At rest and while typing: a copy of the baked zoom, whole pixels.
                Some(z) => {
                    cb::cairo_set_source_surface(cr, z, 0.0, (s * room).round() - layers.zoom_pad as f64);
                    cb::cairo_pattern_set_extend(cb::cairo_get_source(cr), 3);
                }
                None => zoomed_source(cr, layers.wall, w, h, zoom, s * room),
            }
            cb::cairo_paint(cr);
            cb::cairo_restore(cr);
        }
        slit_seams(c, &edges, seam);
    }
    let ink = alpha(WHITE, text_fade(closing));
    if ink.3 > 0.0 {
        corner_block(c, ink, true);
    }
}

/// Slits: the cuts at `edges` (pixels; the screen's sides left out), at `seam` strength.
unsafe fn slit_seams(c: &Ctx, edges: &[f64], seam: f64) {
    let (h, cr) = (c.h, c.cr);
    unsafe {
        if seam > 0.01 {
            let sc = c.sc;
            for &x in &edges[1..edges.len() - 1] {
                // A soft shadow either side, then the cut: dark with a fine lit line.
                let spread = 14.0 * sc;
                let g = cb::cairo_pattern_create_linear(x - spread, 0.0, x + spread, 0.0);
                cb::cairo_pattern_add_color_stop_rgba(g, 0.0, 0.0, 0.0, 0.0, 0.0);
                cb::cairo_pattern_add_color_stop_rgba(g, 0.5, 0.0, 0.0, 0.0, 0.22 * seam);
                cb::cairo_pattern_add_color_stop_rgba(g, 1.0, 0.0, 0.0, 0.0, 0.0);
                cb::cairo_set_source(cr, g);
                cb::cairo_rectangle(cr, x - spread, 0.0, 2.0 * spread, h);
                cb::cairo_fill(cr);
                cb::cairo_pattern_destroy(g);
                let line = (3.0 * sc).round().max(1.5);
                cb::cairo_set_source_rgba(cr, 0.0, 0.0, 0.0, 0.45 * seam);
                cb::cairo_rectangle(cr, x - line / 2.0, 0.0, line, h);
                cb::cairo_fill(cr);
                let lit = (1.0 * sc).round().max(1.0);
                cb::cairo_set_source_rgba(cr, 1.0, 1.0, 1.0, 0.12 * seam);
                cb::cairo_rectangle(cr, x - lit / 2.0, 0.0, lit, h);
                cb::cairo_fill(cr);
            }
        }
    }
}

// ── Fireflies ────────────────────────────────────────────────────────────

/// Fireflies: how lit each point is (0 to 255), at 1/`LIGHT_SCALE` of the screen's size.
struct LightMap {
    w: usize,
    h: usize,
    a: Vec<u8>,
}

/// The lights of `glows` (x, y, radius, brightness in screen pixels) on one small map: each a
/// soft disc, brightest in the middle; where they overlap the light adds up toward full.
fn light_map(sw: f64, sh: f64, glows: &[(f64, f64, f64, f64)]) -> LightMap {
    let (w, h) = ((sw / LIGHT_SCALE).ceil() as usize, (sh / LIGHT_SCALE).ceil() as usize);
    // The falloff by squared distance (0 to 1 in 1/1024 steps), so no square root per point.
    let lut: Vec<f32> = (0..=1024).map(|i| falloff((i as f32 / 1024.0).sqrt())).collect();
    let glows: Vec<(f32, f32, f32, f32)> = glows.iter().map(|&(x, y, r, b)| ((x / LIGHT_SCALE) as f32, (y / LIGHT_SCALE) as f32, (r / LIGHT_SCALE).max(1.0) as f32, b.min(1.0) as f32)).collect();
    // How dark each point stays (1 - light), multiplied over the lights; rows in bands on threads.
    let mut dark = vec![1.0f32; w * h];
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(1, 8);
    let band = h.div_ceil(threads).max(1);
    std::thread::scope(|scope| {
        for (k, chunk) in dark.chunks_mut(band * w).enumerate() {
            let (glows, lut) = (&glows, &lut);
            scope.spawn(move || {
                let (top, rows) = (k * band, chunk.len() / w);
                for &(x, y, r, b) in glows {
                    let (x0, x1) = (((x - r).floor().max(0.0)) as usize, ((x + r).ceil().max(0.0) as usize).min(w));
                    let (y0, y1) = (((y - r).floor().max(top as f32)) as usize, ((y + r).ceil().max(0.0) as usize).min(top + rows));
                    let inv = 1.0 / (r * r);
                    for py in y0..y1 {
                        let dy = py as f32 + 0.5 - y;
                        let row = &mut chunk[(py - top) * w..(py - top + 1) * w];
                        for (px, d) in (x0..x1).zip(row[x0..x1].iter_mut()) {
                            let dx = px as f32 + 0.5 - x;
                            let t2 = (dx * dx + dy * dy) * inv;
                            if t2 < 1.0 {
                                *d *= 1.0 - b * lut[(t2 * 1024.0) as usize];
                            }
                        }
                    }
                }
            });
        }
    });
    LightMap { w, h, a: dark.into_iter().map(|d| ((1.0 - d) * 255.0 + 0.5) as u8).collect() }
}

/// A firefly's light from its middle (0) to its edge (1): full, 75% at 0.3, 25% at 0.65, none.
fn falloff(t: f32) -> f32 {
    const STOPS: [(f32, f32); 4] = [(0.0, 1.0), (0.3, 0.75), (0.65, 0.25), (1.0, 0.0)];
    for k in 1..STOPS.len() {
        let ((t0, a0), (t1, a1)) = (STOPS[k - 1], STOPS[k]);
        if t <= t1 {
            return a0 + (a1 - a0) * (t - t0) / (t1 - t0);
        }
    }
    0.0
}

/// Fireflies: light `dst` through the light map `map`, enlarged bilinearly as it goes, in bands on several threads (cairo's enlarged mask
/// costs far more than a frame). With `lit` (the wallpaper as the lights show it) each pixel moves
/// toward it as far as the light reaches; without (a video plays underneath) the night opens
/// there instead, a little warm.
///
/// With `under` (the same size as `dst`) the pixels start from it instead of from `dst`: the
/// picture under the lights is not copied in first.
unsafe fn raster_lights(dst: *mut CairoSurface, map: &LightMap, lit: Option<*mut CairoSurface>, under: Option<*mut CairoSurface>) {
    let size = |s: *mut CairoSurface| unsafe { (cb::cairo_image_surface_get_width(s) as usize, cb::cairo_image_surface_get_height(s) as usize, cb::cairo_image_surface_get_stride(s) as usize / 4) };
    let (w, h, stride) = size(dst);
    let (mw, mh, mstride, lights) = (map.w, map.h, map.w, &map.a);
    unsafe { cb::cairo_surface_flush(dst) };
    let out = unsafe { std::slice::from_raw_parts_mut(cb::cairo_image_surface_get_data(dst) as *mut u32, stride * h) };
    let pixels = |s: *mut CairoSurface| unsafe {
        cb::cairo_surface_flush(s);
        (std::slice::from_raw_parts(cb::cairo_image_surface_get_data(s) as *const u32, size(s).2 * h), size(s).2)
    };
    let lit = lit.filter(|s| size(*s).0 == w && size(*s).1 == h).map(pixels);
    let under = under.filter(|s| size(*s).0 == w && size(*s).1 == h).map(pixels);
    // Where each column and row samples the map: the two neighbours and the weight (of 256).
    let axis = |n: usize, m: usize| -> Vec<(usize, usize, u32)> {
        (0..n)
            .map(|i| {
                let p = ((i as f64 + 0.5) / LIGHT_SCALE - 0.5).clamp(0.0, (m - 1) as f64);
                let i0 = p.floor() as usize;
                (i0, (i0 + 1).min(m - 1), ((p - i0 as f64) * 256.0) as u32)
            })
            .collect()
    };
    let (cols, rows) = (axis(w, mw), axis(h, mh));
    // The warm tint over a video: (1, 0.86, 0.45) at 6% where fully lit, premultiplied.
    let warm = [255.0 * 0.06, 219.0 * 0.06, 115.0 * 0.06];
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(1, 8);
    let band = h.div_ceil(threads);
    std::thread::scope(|scope| {
        for (k, chunk) in out.chunks_mut(band * stride).enumerate() {
            let (cols, rows, lit, under) = (&cols, &rows, &lit, &under);
            scope.spawn(move || {
                for (j, line) in chunk.chunks_mut(stride).enumerate() {
                    let y = k * band + j;
                    if y >= h {
                        break;
                    }
                    let (y0, y1, fy) = rows[y];
                    let (r0, r1) = (&lights[y0 * mstride..y0 * mstride + mw], &lights[y1 * mstride..y1 * mstride + mw]);
                    if let Some((src, sstride)) = under {
                        line[..w].copy_from_slice(&src[y * sstride..y * sstride + w]);
                    }
                    for (x, p) in line[..w].iter_mut().enumerate() {
                        let (x0, x1, fx) = cols[x];
                        let top = r0[x0] as u32 * (256 - fx) + r0[x1] as u32 * fx;
                        let bottom = r1[x0] as u32 * (256 - fx) + r1[x1] as u32 * fx;
                        // 0..=255 (from 0..=255 * 65536).
                        let a = (top * (256 - fy) + bottom * fy) >> 16;
                        if a == 0 {
                            continue;
                        }
                        match lit {
                            Some((src, sstride)) => *p = 0xFF00_0000 | mix_argb(*p, src[y * sstride + x], a + (a >> 7)),
                            None => {
                                let keep = 255 - a;
                                let t = a as f32 / 255.0;
                                let ch = |v: u32, sh: u32, add: f32| ((((v >> sh) & 255) * keep / 255) as f32 + add * t).min(255.0) as u32;
                                let alpha = ((*p >> 24) * keep / 255 + (255.0 * 0.06 * t) as u32).min(255);
                                *p = alpha << 24 | ch(*p, 16, warm[0]) << 16 | ch(*p, 8, warm[1]) << 8 | ch(*p, 0, warm[2]);
                            }
                        }
                    }
                }
            });
        }
    });
    unsafe { cb::cairo_surface_mark_dirty(dst) };
}

unsafe fn fireflies(c: &mut Ctx, layers: &Layers) {
    let (cr, s) = (c.cr, c.s);
    let (w, h) = (c.w, c.h);
    let unit = w.min(h);
    let tau = std::f64::consts::TAU;
    let closing = c.closing_t();
    let flies = c.fx.splashes.len().saturating_sub(MAX_FIREFLIES);
    unsafe {
        let mut glows = Vec::new();
        for (i, sp) in c.fx.splashes.iter().enumerate().skip(flies) {
            let (age, g) = (sp.age(s.now), sp.grow.value(s.now).clamp(0.0, 1.2));
            // A slow wander around where it was born, rising in as it appears.
            let f = |k: u64| 0.07 + 0.09 * noise(sp.seed, k);
            let mut x = sp.x + 0.045 * (age * tau * f(1) + tau * noise(sp.seed, 2)).sin();
            let mut y = sp.y + 0.035 * (age * tau * f(3) + tau * noise(sp.seed, 4)).sin() + 0.08 * (1.0 - g.min(1.0));
            if sp.dying {
                // Scattered away from the middle of the screen.
                let (dx, dy) = (x - 0.5, y - 0.5);
                let d = (dx * dx + dy * dy).sqrt().max(0.05);
                x += dx / d * 0.25 * (1.0 - g);
                y += dy / d * 0.25 * (1.0 - g);
            }
            let flicker = 0.78 + 0.22 * (age * tau * (0.5 + 0.6 * noise(sp.seed, 5))).sin();
            let mut light = unit * FIREFLY_LIGHT * (0.8 + 0.2 * noise(sp.seed, 6));
            let mut bright = g.min(1.0) * flicker;
            if let Some(t) = closing {
                let gather = progress((0.7, 1.0), t);
                x += (0.5 - x) * gather;
                y += (0.45 - y) * gather;
                light *= 1.0 + 0.8 * progress((0.8, 1.0), t - 0.2 - (i % 8) as f64 * 0.03);
                bright = bright.max(gather);
            }
            if bright > 0.01 {
                glows.push((x * w, y * h, light, bright));
            }
        }
        // Daylight comes back once the swarm has gathered.
        let day = closing.map_or(0.0, |t| ((t - 0.5) / 0.5).clamp(0.0, 1.0));
        // Each firefly lights the wallpaper around it: every light (a soft disc) goes into one
        // small light map, which then lights the wallpaper (or opens the night over a video) in a
        // single pass.
        let video = c.l.video.is_some();
        let target = cb::cairo_get_target(cr);
        // The lights pass starts from the night picture itself (no copy first) when that is
        // the size of the image drawn on.
        let lights = day < 1.0 && !glows.is_empty();
        let direct = lights && !video && layers.base.is_some_and(|b| {
            cb::cairo_image_surface_get_width(b) == cb::cairo_image_surface_get_width(target) && cb::cairo_image_surface_get_height(b) == cb::cairo_image_surface_get_height(target)
        });
        if !direct {
            if let Some(b) = layers.base {
                c.paint_surface(b, 1.0);
            }
        }
        if lights {
            let map = light_map(w, h, &glows);
            raster_lights(target, &map, if video { None } else { Some(layers.vivid.unwrap_or(layers.wall)) }, if direct { layers.base } else { None });
        }
        if day > 0.0 {
            c.reveal_wallpaper(layers, day);
        }
        // And glows itself: a soft halo round a bright core.
        let fly = (0.86, 1.0, 0.55);
        for &(x, y, _, b) in &glows {
            let b = b * (1.0 - day);
            let halo = c.px(30.0);
            let p = cb::cairo_pattern_create_radial(x, y, 0.0, x, y, halo);
            cb::cairo_pattern_add_color_stop_rgba(p, 0.0, fly.0, fly.1, fly.2, 0.75 * b);
            cb::cairo_pattern_add_color_stop_rgba(p, 1.0, fly.0, fly.1, fly.2, 0.0);
            cb::cairo_new_path(cr);
            cb::cairo_arc(cr, x, y, halo, 0.0, tau);
            cb::cairo_set_source(cr, p);
            cb::cairo_fill(cr);
            cb::cairo_pattern_destroy(p);
            cb::fill_circle(cr, x, y, c.px(3.0), (1.0, 1.0, 0.85, b));
        }
    }
    let ink = alpha(WHITE, text_fade(closing));
    if ink.3 > 0.0 {
        center_block(c, h * 0.3, ink, true);
    }
}

// ── Bounce ───────────────────────────────────────────────────────────────

/// Bounce (design px at 1440p and seconds): the clock's speed, what a key adds to it (times the
/// speed, at most `KICK_MAX` at once) and how fast that wears off.
const BOUNCE_SPEED: f64 = 380.0;
const KICK: f64 = 0.35;
const KICK_MAX: f64 = 2.2;
const KICK_TAU: f64 = 0.8;
/// A ball: its size, the speed it settles to after being thrown, and how fast it slows down.
const BALL_R: f64 = 14.0;
const BALL_CRUISE: f64 = 220.0;
const BALL_TAU: f64 = 0.35;
/// How long a ball takes to fly home, falls after a failure (with `GRAVITY`), and how fast
/// the balls go round the clock while the password is checked.
const BALL_HOME_S: f64 = 0.35;
const BALL_FALL_S: f64 = 1.6;
const GRAVITY: f64 = 3400.0;
const ORBIT_SPIN: f64 = 2.4;
/// At most this many balls (the prompt shows as many dots).
const MAX_BALLS: usize = 32;
/// The room left at the bottom for the prompt and the footer.
const BOUNCE_FLOOR: f64 = 210.0;
/// A corner hit's burst, and the unlock's disc growing over the screen (from, to: seconds).
const CORNER_S: f64 = 1.2;
const BOUNCE_GROW: (f64, f64) = (0.45, 1.05);
/// The trail: this many ghosts, this far apart in time.
const GHOSTS: usize = 5;
const GHOST_STEP: f64 = 0.035;

/// A ball thrown by a key. Times are seconds from `Bounce::start`; the path is worked out from
/// them each frame (closed form), never stepped.
struct Ball {
    born: f64,
    angle: f64,
    speed: f64,
    /// Checking: since when it circles the clock, and its place in the ring (index, count).
    orbit: Option<(f64, usize, usize)>,
    /// A failure: when it started to fall and the throw it fell with (design px/s).
    fall: Option<(f64, f64, f64)>,
    /// Backspace or the unlock: when it started to fly back into the clock.
    home: Option<f64>,
}

struct Bounce {
    start: Instant,
    /// Direction of flight, and where it started (fractions of the room it moves in).
    angle: f64,
    x0: f64,
    y0: f64,
    /// Each key's kick (time, amount); kicks long worn off are added up in `banked`.
    kicks: Vec<(f64, f64)>,
    banked: f64,
    balls: Vec<Ball>,
    checking: Option<f64>,
    /// The unlock: the clock stops here.
    frozen: Option<f64>,
}

impl Bounce {
    fn t(&self, now: Instant) -> f64 {
        now.saturating_duration_since(self.start).as_secs_f64()
    }

    /// How much faster than its own speed the clock goes at `t`.
    fn boost(&self, t: f64) -> f64 {
        self.kicks.iter().filter(|k| t >= k.0).map(|(tk, k)| k * (-(t - tk) / KICK_TAU).exp()).sum()
    }

    /// How far the clock has flown by `t` (design px): its speed and every kick, integrated.
    fn dist(&self, t: f64) -> f64 {
        let t = self.frozen.map_or(t, |f| t.min(f)).max(0.0);
        let kicked: f64 = self.kicks.iter().filter(|k| t > k.0).map(|(tk, k)| k * (1.0 - (-(t - tk) / KICK_TAU).exp())).sum();
        BOUNCE_SPEED * (t + KICK_TAU * (self.banked + kicked))
    }

    fn live(&self) -> impl Iterator<Item = &Ball> {
        self.balls.iter().filter(|b| b.fall.is_none() && b.home.is_none())
    }

    /// A key: a kick, and a ball thrown out of the clock (`a`, `v`: random 0..1).
    fn throw(&mut self, _key: usize, a: f64, v: f64, now: Instant) {
        let t = self.t(now);
        let k = KICK.min(KICK_MAX - self.boost(t)).max(0.0);
        let worn: f64 = self.kicks.iter().filter(|k| t - k.0 > 10.0 * KICK_TAU).map(|k| k.1).sum();
        self.banked += worn;
        self.kicks.retain(|k| t - k.0 <= 10.0 * KICK_TAU);
        self.kicks.push((t, k));
        if self.live().count() < MAX_BALLS {
            self.balls.push(Ball { born: t, angle: a * std::f64::consts::TAU, speed: 850.0 + 350.0 * v, orbit: None, fall: None, home: None });
        }
    }

    /// Backspace: the newest ball flies back in.
    fn call_back(&mut self, now: Instant) {
        let t = self.t(now);
        if let Some(b) = self.balls.iter_mut().rev().find(|b| b.fall.is_none() && b.home.is_none()) {
            b.home = Some(t);
        }
    }

    fn set_checking(&mut self, on: bool, now: Instant) {
        let t = self.t(now);
        if on && self.checking.is_none() {
            self.checking = Some(t);
            let n = self.live().count();
            for (i, b) in self.balls.iter_mut().filter(|b| b.fall.is_none() && b.home.is_none()).enumerate() {
                b.orbit = Some((t, i, n));
            }
        } else if !on {
            self.checking = None;
        }
    }

    /// A failure: every ball drops off the screen (`r`: random 0..1 pairs for the throws).
    fn drop_balls(&mut self, now: Instant, r: &[(f64, f64)]) {
        let t = self.t(now);
        for (i, b) in self.balls.iter_mut().filter(|b| b.fall.is_none() && b.home.is_none()).enumerate() {
            let (rx, ry) = r.get(i).copied().unwrap_or((0.5, 0.5));
            b.fall = Some((t, (rx - 0.5) * 500.0, -150.0 - 400.0 * ry));
        }
    }

    /// The unlock: the clock stops, the balls fly home.
    fn close(&mut self, now: Instant) {
        let t = self.t(now);
        self.frozen = Some(t);
        for b in self.balls.iter_mut().filter(|b| b.fall.is_none() && b.home.is_none()) {
            b.home = Some(t);
        }
    }

    fn tidy(&mut self, now: Instant) {
        let t = self.t(now);
        self.balls.retain(|b| !b.home.is_some_and(|h| t - h > BALL_HOME_S) && !b.fall.is_some_and(|f| t - f.0 > BALL_FALL_S));
    }
}

/// `u` (distance along one axis, unfolded) folded into 0..`span` like a ball between two walls:
/// the position, how many walls it has hit, how far it has gone since the last one (infinite
/// before the first) and which way it now goes.
fn fold(u: f64, span: f64, heading: f64) -> (f64, u64, f64, f64) {
    if span <= 1.0 {
        return (0.0, 0, f64::INFINITY, 1.0);
    }
    let n = (u / span).floor();
    let m = u - n * span;
    let even = (n as i64).rem_euclid(2) == 0;
    let pos = if even { m } else { span - m };
    let hits = n.abs() as u64;
    let since = if hits == 0 { f64::INFINITY } else if heading >= 0.0 { m } else { span - m };
    (pos, hits, since, if even { heading.signum() } else { -heading.signum() })
}

/// The clock's mark, drawn once per text and size as an alpha mask: heavy italic digits over a
/// flat disc with the date cut out of it.
pub struct BounceLogo {
    key: String,
    surf: *mut CairoSurface,
    w: f64,
    h: f64,
    /// The disc's middle (from the top) and radii.
    disc_y: f64,
    disc_rx: f64,
    disc_ry: f64,
}

impl Drop for BounceLogo {
    fn drop(&mut self) {
        unsafe { cb::cairo_surface_destroy(self.surf) };
    }
}

/// "WEDNESDAY / NOVEMBER 18" as "WED 18 NOV".
fn short_date(date: &str) -> String {
    let words: Vec<&str> = date.split_whitespace().filter(|w| *w != "/").collect();
    let three = |w: &str| w.chars().take(3).collect::<String>();
    match words.as_slice() {
        [day, month, n] => format!("{}  {}  {}", three(day), n, three(month)),
        _ => date.to_string(),
    }
}

unsafe fn bounce_logo(c: &Ctx) -> BounceLogo {
    let (s, l) = (c.s, c.l);
    let label = short_date(&s.date);
    let df = l.f("Heavy Italic", c.px(150.0));
    let lf = l.f("Black Italic", c.px(22.0));
    let (tw, th) = text_size(c.cr, &s.clock, &df);
    let pad = c.px(28.0);
    // Inter's digits fill about 0.2 to 0.8 of the line; the layout is moved up so they start at
    // the top.
    let lift = th * 0.19;
    let (rx, ry) = (tw * 0.5, c.px(34.0));
    let disc_y = th * 0.62 + c.px(16.0) + ry;
    let (w, h) = ((tw + 2.0 * pad).ceil(), (disc_y + ry + c.px(6.0)).ceil());
    unsafe {
        let surf = cb::cairo_image_surface_create(cb::CAIRO_FORMAT_ARGB32, w as i32, h as i32);
        let cr = cb::cairo_create(surf);
        cb::draw_pango_text(cr, pad, -lift, &s.clock, &df, WHITE, None);
        cb::cairo_save(cr);
        cb::cairo_translate(cr, w / 2.0, disc_y);
        cb::cairo_scale(cr, rx, ry);
        cb::cairo_new_path(cr);
        cb::cairo_arc(cr, 0.0, 0.0, 1.0, 0.0, std::f64::consts::TAU);
        cb::cairo_restore(cr);
        cb::cairo_set_source_rgba(cr, 1.0, 1.0, 1.0, 1.0);
        cb::cairo_fill(cr);
        cb::cairo_set_operator(cr, cb::CAIRO_OPERATOR_DEST_OUT);
        let (lw, lh) = text_size(cr, &label, &lf);
        cb::draw_pango_text(cr, (w - lw) / 2.0, disc_y - lh / 2.0, &label, &lf, WHITE, None);
        cb::cairo_destroy(cr);
        cb::cairo_surface_flush(surf);
        BounceLogo { key: String::new(), surf, w, h, disc_y, disc_rx: rx, disc_ry: ry }
    }
}

/// The mark centred at (`x`, `y`), squashed by (`sx`, `sy`), in `col`.
unsafe fn draw_logo(cr: *mut Cairo, logo: &BounceLogo, x: f64, y: f64, sx: f64, sy: f64, col: Rgba) {
    unsafe {
        cb::cairo_save(cr);
        cb::cairo_translate(cr, x, y);
        cb::cairo_scale(cr, sx, sy);
        cb::cairo_set_source_rgba(cr, col.0, col.1, col.2, col.3);
        cb::cairo_mask_surface(cr, logo.surf, -logo.w / 2.0, -logo.h / 2.0);
        cb::cairo_restore(cr);
    }
}

/// The `n`-th colour: the theme's primary turned round the colour wheel, light enough to
/// read on the dark night.
fn bounce_hue(primary: Rgba, n: u64) -> Rgba {
    let (r, g, b) = (primary.0, primary.1, primary.2);
    let (mx, mn) = (r.max(g).max(b), r.min(g).min(b));
    let d = mx - mn;
    let h = if d < 1e-6 {
        0.9
    } else if mx == r {
        ((g - b) / d).rem_euclid(6.0) / 6.0
    } else if mx == g {
        ((b - r) / d + 2.0) / 6.0
    } else {
        ((r - g) / d + 4.0) / 6.0
    };
    let h = (h + n as f64 * 0.137).fract();
    let (l, s) = (0.78, 0.55);
    let q = if l < 0.5 { l * (1.0 + s) } else { l + s - l * s };
    let p = 2.0 * l - q;
    let ch = |t: f64| {
        let t = t.rem_euclid(1.0);
        if t < 1.0 / 6.0 {
            p + (q - p) * 6.0 * t
        } else if t < 0.5 {
            q
        } else if t < 2.0 / 3.0 {
            p + (q - p) * (2.0 / 3.0 - t) * 6.0
        } else {
            p
        }
    };
    (ch(h + 1.0 / 3.0), ch(h), ch(h - 1.0 / 3.0), 1.0)
}

/// Where the clock is at a moment: its middle, walls hit on each axis, seconds since the last
/// hit on each, and which way it goes.
struct Flight {
    x: f64,
    y: f64,
    hits: u64,
    since: (f64, f64),
    dir: (f64, f64),
}

/// The room the clock flies in on this screen.
struct Arena<'a> {
    b: &'a Bounce,
    sc: f64,
    w: f64,
    h: f64,
    lw: f64,
    lh: f64,
}

impl Arena<'_> {
    fn span(&self) -> (f64, f64) {
        (self.w - self.lw, self.h - self.sc * BOUNCE_FLOOR - self.lh)
    }

    fn flight(&self, t: f64) -> Flight {
        let b = self.b;
        let (sx, sy) = self.span();
        let d = b.dist(t) * self.sc;
        let (cos, sin) = (b.angle.cos(), b.angle.sin());
        let (x, hx, dx, vx) = fold(b.x0 * sx.max(0.0) + d * cos, sx, cos);
        let (y, hy, dy, vy) = fold(b.y0 * sy.max(0.0) + d * sin, sy, sin);
        // Distance since a wall into seconds, at the speed now (close enough for a short while).
        let moving = b.frozen.is_none_or(|f| t < f);
        let v = BOUNCE_SPEED * self.sc * (1.0 + b.boost(t));
        let secs = |dist: f64, part: f64| if moving { dist / (v * part.abs()).max(1.0) } else { f64::INFINITY };
        Flight { x: x + self.lw / 2.0, y: y + self.lh / 2.0, hits: hx + hy, since: (secs(dx, cos), secs(dy, sin)), dir: (vx, vy) }
    }

    /// A ball's free path: thrown from the clock, slowing to its cruise, bouncing off every edge.
    fn free(&self, ball: &Ball, t: f64) -> (f64, f64) {
        let from = self.flight(ball.born);
        let dt = (t - ball.born).max(0.0);
        let d = self.sc * (BALL_CRUISE * dt + (ball.speed - BALL_CRUISE) * BALL_TAU * (1.0 - (-dt / BALL_TAU).exp()));
        let r = self.sc * BALL_R;
        let (cos, sin) = (ball.angle.cos(), ball.angle.sin());
        let x = fold((from.x - r).max(0.0) + d * cos, self.w - 2.0 * r, cos).0 + r;
        let y = fold((from.y - r).max(0.0) + d * sin, self.h - 2.0 * r, sin).0 + r;
        (x, y)
    }

    /// Free, drawn into its place round the clock while the password is checked.
    fn held(&self, ball: &Ball, t: f64) -> (f64, f64) {
        let p = self.free(ball, t);
        let Some((since, i, n)) = ball.orbit else { return p };
        let f = 1.0 - (-(t - since).max(0.0) * 9.0).exp();
        let c = self.flight(t);
        let a = i as f64 / n.max(1) as f64 * std::f64::consts::TAU + (t - since) * ORBIT_SPIN;
        let (ox, oy) = (c.x + a.cos() * self.lw * 0.62, c.y + a.sin() * self.lh * 0.85);
        (p.0 + (ox - p.0) * f, p.1 + (oy - p.1) * f)
    }

    fn ball(&self, ball: &Ball, t: f64) -> (f64, f64) {
        let fallen = |t: f64| match ball.fall {
            Some((at, vx, vy)) if t > at => {
                let p = self.held(ball, at);
                let d = t - at;
                (p.0 + self.sc * vx * d, p.1 + self.sc * (vy * d + GRAVITY * d * d / 2.0))
            }
            _ => self.held(ball, t),
        };
        match ball.home {
            Some(at) if t > at => {
                let p = fallen(at);
                let k = ((t - at) / BALL_HOME_S).clamp(0.0, 1.0);
                let e = 1.0 - (1.0 - k).powi(3);
                let c = self.flight(t);
                (p.0 + (c.x - p.0) * e, p.1 + (c.y - p.1) * e)
            }
            _ => fallen(t),
        }
    }
}

unsafe fn bounce(c: &mut Ctx, layers: &Layers) {
    let Some(b) = c.fx.bounce.as_ref() else { return };
    let (cr, s, l) = (c.cr, c.s, c.l);
    let (w, h, sc) = (c.w, c.h, c.sc);
    let tau = std::f64::consts::TAU;
    let t = b.t(s.now);
    let closing = c.closing_t();
    let key = format!("{}|{}|{}", s.clock, s.date, sc);
    unsafe {
        if layers.logo.borrow().as_ref().is_none_or(|g| g.key != key) {
            let mut g = bounce_logo(c);
            g.key = key;
            *layers.logo.borrow_mut() = Some(g);
        }
        let logo = layers.logo.borrow();
        let logo = logo.as_ref().unwrap();
        let arena = Arena { b, sc, w, h, lw: logo.w, lh: logo.h };
        if let Some(base) = layers.base {
            c.paint_surface(base, 1.0);
        }
        let now = arena.flight(t);
        let col = bounce_hue(l.primary, now.hits);
        let boost = b.boost(t);

        // A corner: both walls at once, the moment everyone waits for.
        let (tx, ty) = now.since;
        if tx.is_finite() && ty.is_finite() && (tx - ty).abs() < 0.05 && tx.max(ty) < CORNER_S {
            let d = tx.max(ty);
            let (_, floor_h) = arena.span();
            let kx = if now.dir.0 > 0.0 { 0.0 } else { w };
            let ky = if now.dir.1 > 0.0 { 0.0 } else { floor_h + logo.h };
            cb::cairo_set_source_rgba(cr, 1.0, 1.0, 1.0, 0.12 * (-d * 5.0).exp());
            cb::cairo_paint(cr);
            let fade = 1.0 - d / CORNER_S;
            for i in 0..70u64 {
                let a = noise(now.hits, i) * tau / 4.0;
                let v = sc * (300.0 + 1000.0 * noise(now.hits, 100 + i));
                let r = v * (1.0 - (-d * 3.0).exp()) / 1.6;
                let x = kx + if kx == 0.0 { 1.0 } else { -1.0 } * a.cos() * r;
                let y = ky + if ky == 0.0 { 1.0 } else { -1.0 } * a.sin() * r;
                cb::fill_circle(cr, x, y, sc * (5.0 + 7.0 * noise(now.hits, 200 + i)) * fade, alpha(bounce_hue(l.primary, i), fade));
            }
        }

        // The balls, under the clock.
        let gone = closing.map_or(0.0, |ct| progress((0.5, 1.0), ct - BOUNCE_GROW.0));
        for ball in &b.balls {
            let (x, y) = arena.ball(ball, t);
            let bc = bounce_hue(l.primary, arena.flight(ball.born).hits + (ball.born * 7.0) as u64 % 3);
            let mut r = sc * BALL_R;
            let age = t - ball.born;
            if age < 0.15 {
                r *= 0.4 + 0.6 * age / 0.15;
            }
            if let Some(at) = ball.home {
                r *= 1.0 - 0.5 * ((t - at) / BALL_HOME_S).clamp(0.0, 1.0);
            }
            let a = 1.0 - gone;
            cb::fill_circle(cr, x, y, r + sc * 5.0, alpha(bc, 0.18 * a));
            cb::fill_circle(cr, x, y, r, alpha(bc, a));
            cb::fill_circle(cr, x - r * 0.3, y - r * 0.35, r * 0.35, (1.0, 1.0, 1.0, 0.5 * a));
        }

        // A failure shakes the clock.
        let shake = c.fx.failed_at.map_or(0.0, |f| {
            let d = s.now.saturating_duration_since(f).as_secs_f64();
            if d < 0.8 { sc * 18.0 * (-d * 5.0).exp() * (d * 55.0).sin() } else { 0.0 }
        });

        let grow = closing.map_or(0.0, |ct| {
            let k = ((ct - BOUNCE_GROW.0) / (BOUNCE_GROW.1 - BOUNCE_GROW.0)).clamp(0.0, 1.0);
            1.0 - (1.0 - k).powi(3)
        });
        if grow > 0.0 {
            // The disc grows from under the digits until the wallpaper fills the screen.
            let (ex, ey) = (now.x, now.y - logo.h / 2.0 + logo.disc_y);
            let far = (w * w + h * h).sqrt() * 1.1;
            let (rx, ry) = (logo.disc_rx + (far - logo.disc_rx) * grow, logo.disc_ry + (far - logo.disc_ry) * grow);
            let ellipse = || {
                cb::cairo_save(cr);
                cb::cairo_translate(cr, ex, ey);
                cb::cairo_scale(cr, rx, ry);
                cb::cairo_new_path(cr);
                cb::cairo_arc(cr, 0.0, 0.0, 1.0, 0.0, tau);
                cb::cairo_restore(cr);
            };
            cb::cairo_save(cr);
            if l.video.is_some() {
                ellipse();
                cb::cairo_set_operator(cr, cb::CAIRO_OPERATOR_DEST_OUT);
                cb::cairo_set_source_rgba(cr, 0.0, 0.0, 0.0, 1.0);
                cb::cairo_fill(cr);
                cb::cairo_set_operator(cr, cb::CAIRO_OPERATOR_OVER);
            } else {
                ellipse();
                cb::cairo_clip(cr);
                c.paint_surface(layers.wall, 1.0);
            }
            cb::cairo_restore(cr);
            if grow < 1.0 {
                ellipse();
                cb::cairo_set_source_rgba(cr, col.0, col.1, col.2, 0.45 * (1.0 - grow));
                cb::cairo_fill(cr);
            }
            if grow < 0.5 {
                draw_logo(cr, logo, now.x, now.y, 1.0 + grow, 1.0 + grow, alpha(col, 1.0 - grow / 0.5));
            }
        } else {
            // A short trail of ghosts, stronger while the keys speed it up.
            if b.frozen.is_none() {
                let strength = 0.35 + 0.65 * boost.min(1.0);
                for k in (1..=GHOSTS).rev() {
                    let g = arena.flight(t - k as f64 * GHOST_STEP);
                    let a = 0.16 * strength * (1.0 - k as f64 / (GHOSTS + 1) as f64);
                    draw_logo(cr, logo, g.x + shake, g.y, 1.0, 1.0, alpha(bounce_hue(l.primary, g.hits), a));
                }
            }
            // Squash against the wall just hit, and a little pulse on each key.
            let (mut sx, mut sy) = (1.0, 1.0);
            for (since, horizontal) in [(now.since.0, true), (now.since.1, false)] {
                if since < 0.6 {
                    let amp = 0.16 * (-since * 7.0).exp() * (since * 26.0).cos();
                    if horizontal {
                        sx -= amp;
                        sy += amp * 0.6;
                    } else {
                        sy -= amp;
                        sx += amp * 0.6;
                    }
                }
            }
            if let Some(&(tk, _)) = b.kicks.last() {
                let d = t - tk;
                if (0.0..0.5).contains(&d) {
                    let p = 0.07 * (-d * 9.0).exp() * (d * 30.0).cos();
                    sx += p;
                    sy += p;
                }
            }
            draw_logo(cr, logo, now.x + shake + sc * 2.0, now.y + sc * 7.0, sx, sy, (0.0, 0.0, 0.0, 0.45));
            draw_logo(cr, logo, now.x + shake, now.y, sx, sy, col);
        }
    }
    let ink = alpha(WHITE, text_fade(closing));
    if ink.3 > 0.0 {
        c.prompt(w / 2.0, h - c.px(140.0), Align::Center, ink, true);
        c.footer(ink, true);
        c.preview_banner(ink);
    }
}

// ── Halftone ─────────────────────────────────────────────────────────────

/// Halftone: every dot `merge` (0 to 1) of the way from its own size to one that overlaps its
/// neighbours, rasterised straight into `s` (anti-aliased, in bands on several threads: thousands
/// of cairo arcs per frame would be far too slow).
unsafe fn raster_dots(s: *mut CairoSurface, d: &Dots, merge: f64) {
    let (w, h) = unsafe { (cb::cairo_image_surface_get_width(s) as usize, cb::cairo_image_surface_get_height(s) as usize) };
    let stride = unsafe { cb::cairo_image_surface_get_stride(s) as usize } / 4;
    unsafe { cb::cairo_surface_flush(s) };
    let data = unsafe { std::slice::from_raw_parts_mut(cb::cairo_image_surface_get_data(s) as *mut u32, stride * h) };
    let full = d.cell * 0.75;
    let bg = |c: f64| (c * 255.0).round() as u32;
    let bg = 0xFF00_0000 | bg(DOT_BG.0) << 16 | bg(DOT_BG.1) << 8 | bg(DOT_BG.2);
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(1, 8);
    let band = h.div_ceil(threads);
    std::thread::scope(|scope| {
        for (k, rows) in data.chunks_mut(band * stride).enumerate() {
            scope.spawn(move || {
                let (y0, y1) = (k * band, (k * band + rows.len() / stride).min(h));
                rows.fill(bg);
                let reach = full + 1.0;
                let first = (((y0 as f64 - reach) / d.cell).floor().max(0.0)) as usize;
                let last = ((((y1 as f64 + reach) / d.cell).ceil()) as usize).min(d.rows);
                for row in first..last {
                    let cy = (row as f64 + 0.5) * d.cell;
                    for col in 0..d.cols {
                        let (c, r0) = d.dot[row * d.cols + col];
                        let r = r0 + (full - r0) * merge;
                        let cx = (col as f64 + 0.5) * d.cell;
                        let solid = 0xFF00_0000 | ((c.0 * 255.0).round() as u32) << 16 | ((c.1 * 255.0).round() as u32) << 8 | (c.2 * 255.0).round() as u32;
                        // Pixels this far in are fully covered; only the rim needs blending.
                        let (inner, outer) = ((r - 0.5).max(0.0).powi(2), (r + 0.5).powi(2));
                        let py0 = ((cy - r - 1.0).floor().max(y0 as f64)) as usize;
                        let py1 = ((cy + r + 1.0).ceil() as usize).min(y1);
                        let px0 = (cx - r - 1.0).floor().max(0.0) as usize;
                        let px1 = ((cx + r + 1.0).ceil() as usize).min(w);
                        // The last column of cells can lie (partly) past the right edge.
                        if px0 >= px1 {
                            continue;
                        }
                        for py in py0..py1 {
                            let dy = py as f64 + 0.5 - cy;
                            let line = &mut rows[(py - y0) * stride + px0..(py - y0) * stride + px1];
                            // The middle of the row, a pixel short of the rim on each side, is
                            // certainly covered: filled at once, only the rest is tested.
                            let mut solid_run = 0..0;
                            if dy * dy < inner {
                                let half = (inner - dy * dy).sqrt();
                                let lo = ((cx - half - 0.5).ceil() + 1.0).max(px0 as f64) as usize;
                                let hi = ((cx + half - 0.5).floor() - 1.0).min(px1 as f64 - 1.0);
                                if hi >= lo as f64 {
                                    solid_run = lo - px0..hi as usize + 1 - px0;
                                    line[solid_run.clone()].fill(solid);
                                }
                            }
                            // Outside the outer circle's span nothing is touched.
                            if dy * dy >= outer {
                                continue;
                            }
                            let half = (outer - dy * dy).sqrt();
                            let span = |x: f64| (x.max(px0 as f64) as usize).min(px1) - px0;
                            let (a, b) = (span((cx - half - 0.5).floor() - 1.0), span((cx + half - 0.5).ceil() + 2.0));
                            for (i, (px, p)) in (px0 + a..).zip(line[a..b.max(a)].iter_mut()).enumerate() {
                                if solid_run.contains(&(i + a)) {
                                    continue;
                                }
                                let dx = px as f64 + 0.5 - cx;
                                let d2 = dx * dx + dy * dy;
                                if d2 >= outer {
                                    continue;
                                }
                                if d2 <= inner {
                                    *p = solid;
                                    continue;
                                }
                                let cover = (r - d2.sqrt() + 0.5).clamp(0.0, 1.0);
                                *p = 0xFF00_0000 | mix_argb(*p, solid, (cover * 256.0) as u32);
                            }
                        }
                    }
                }
            });
        }
    });
    unsafe { cb::cairo_surface_mark_dirty(s) };
}

/// `dst` = `a` mixed `f` (0 to 1) of the way to `b`, opaque, in bands on several threads (a
/// full-screen `cairo_paint_with_alpha` takes several times longer).
unsafe fn mix_surfaces(dst: *mut CairoSurface, a: *mut CairoSurface, b: *mut CairoSurface, f: f64) {
    let (w, h) = unsafe { (cb::cairo_image_surface_get_width(dst) as usize, cb::cairo_image_surface_get_height(dst) as usize) };
    let rows_of = |s: *mut CairoSurface| unsafe {
        cb::cairo_surface_flush(s);
        let stride = cb::cairo_image_surface_get_stride(s) as usize / 4;
        (cb::cairo_image_surface_get_data(s) as *mut u32, stride)
    };
    let ((pa, sa), (pb, sb), (pd, sd)) = (rows_of(a), rows_of(b), rows_of(dst));
    let (a, b) = unsafe { (std::slice::from_raw_parts(pa as *const u32, sa * h), std::slice::from_raw_parts(pb as *const u32, sb * h)) };
    let out = unsafe { std::slice::from_raw_parts_mut(pd, sd * h) };
    let f = (f.clamp(0.0, 1.0) * 256.0) as u32;
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(1, 8);
    let band = h.div_ceil(threads).max(1);
    std::thread::scope(|scope| {
        for (k, rows) in out.chunks_mut(band * sd).enumerate() {
            scope.spawn(move || {
                for (r, line) in rows.chunks_mut(sd).enumerate() {
                    let y = k * band + r;
                    if y >= h {
                        break;
                    }
                    for ((p, &x), &z) in line[..w].iter_mut().zip(&a[y * sa..y * sa + w]).zip(&b[y * sb..y * sb + w]) {
                        *p = 0xFF00_0000 | mix_argb(x, z, f);
                    }
                }
            });
        }
    });
    unsafe { cb::cairo_surface_mark_dirty(dst) };
}

unsafe fn halftone(c: &mut Ctx, layers: &Layers) {
    let (cr, s) = (c.cr, c.s);
    let closing = c.closing_t();
    let (Some(base), Some(d)) = (layers.base, layers.dots.as_ref()) else { return };
    // Typing swells the dots until they merge into a mosaic, then the picture itself comes through.
    let level = c.fx.level(s.now);
    let ease = |x: f64| { let x = x.clamp(0.0, 1.0); x * x * (3.0 - 2.0 * x) };
    let (mut merge, mut clear) = (ease(level / 8.0), 0.8 * ease((level - 3.0) / 9.0));
    // Unlocking finishes the same motion: the dots swell until they merge, and the mosaic
    // settles into the wallpaper.
    if let Some(t) = closing {
        merge += (1.0 - merge) * progress((0.45, 1.0), t);
        clear += (1.0 - clear) * progress((0.55, 1.0), t - 0.15);
    }
    // After a failure the whole screen shudders sideways.
    let a = c.fx.shudder(s.now);
    let dx = if a > 0.0 { c.px(16.0) * (a * std::f64::consts::TAU * 7.0).sin() * (-a * 7.0).exp() } else { 0.0 };
    unsafe {
        // The dots as swollen now (`swell`: how far, -1 for the unswollen screen).
        let (dots_drawn, swell) = match layers.merged {
            Some(m) if merge >= 0.002 => {
                if (layers.merged_at.get() - merge).abs() > 0.001 || layers.merged_at.get().is_nan() {
                    raster_dots(m, d, merge);
                    layers.merged_at.set(merge);
                }
                (m, layers.merged_at.get())
            }
            _ => (base, -1.0),
        };
        // The picture coming through, mixed once per change rather than painted every frame.
        let shown = match layers.cleared {
            Some(out) if clear > 0.0 => {
                let (at_clear, at_swell) = layers.cleared_at.get();
                if (at_clear - clear).abs() > 0.001 || at_swell != swell || at_clear.is_nan() {
                    mix_surfaces(out, dots_drawn, layers.wall, clear);
                    layers.cleared_at.set((clear, swell));
                }
                out
            }
            _ => dots_drawn,
        };
        let dots = |dx: f64| {
            cb::cairo_set_source_surface(cr, shown, dx, 0.0);
            cb::cairo_paint(cr);
        };
        if clear >= 0.999 {
            c.paint_surface(layers.wall, 1.0);
        } else {
            if dx != 0.0 {
                cb::cairo_set_source_rgba(cr, DOT_BG.0, DOT_BG.1, DOT_BG.2, 1.0);
                cb::cairo_paint(cr);
            }
            dots(dx);
        }
    }
    let ink = alpha(WHITE, text_fade(closing));
    if ink.3 > 0.0 {
        corner_block(c, ink, true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    const THEMES: [(LockTheme, &str); 10] = [
        (LockTheme::Stencil, "stencil"),
        (LockTheme::Sentence, "sentence"),
        (LockTheme::Aperture, "aperture"),
        (LockTheme::Tide, "tide"),
        (LockTheme::Ink, "ink"),
        (LockTheme::Rings, "rings"),
        (LockTheme::Fireflies, "fireflies"),
        (LockTheme::Halftone, "halftone"),
        (LockTheme::Slits, "slits"),
        (LockTheme::Bounce, "bounce"),
    ];

    fn look(theme: LockTheme) -> Look {
        Look {
            fg: (0.9, 0.85, 0.95, 1.0),
            primary: (0.8, 0.5, 0.9, 1.0),
            error: (0.95, 0.4, 0.4, 1.0),
            outline: (1.0, 1.0, 1.0, 0.4),
            background: (0.07, 0.06, 0.09, 1.0),
            container: (0.28, 0.16, 0.36, 1.0),
            right: true,
            center: false,
            session_controls: true,
            font: "Inter".into(),
            wallpaper: std::env::var("PRISM_LOCK_RENDER_WALL").ok(),
            video: None,
            video_smooth: false,
            theme,
        }
    }

    fn scene(now: Instant, opened: Instant, closing: Option<Instant>, typed: usize, mode: Mode) -> Scene {
        Scene {
            mode,
            now,
            opened,
            closing,
            clock: "11:42".into(),
            date: "WEDNESDAY / NOVEMBER 18".into(),
            weekday: "Wednesday".into(),
            user: "operative".into(),
            entering_user: false,
            typed_name: String::new(),
            typed,
            status: String::new(),
            status_error: false,
            caps_lock: false,
            notifications: 3,
            session: "MANGO".into(),
            power_buttons: true,
            hover: None,
            preview: false,
        }
    }

    /// Paints the states every design goes through, 1440p like the design size. With
    /// PRISM_LOCK_RENDER_DIR set the frames are written there as PNGs and frame times printed.
    #[test]
    fn every_design_paints_every_state() {
        let dir = std::env::var("PRISM_LOCK_RENDER_DIR").ok();
        let (w, h) = (2560, 1440);
        for (theme, name) in THEMES {
            let l = look(theme);
            let layers = Layers::render(&l, w, h);
            let t0 = Instant::now();
            let mut fx = Fx::new(theme, t0);
            let settled = t0 + Duration::from_secs(4);
            for n in 1..=7 {
                fx.sync(n, false, None, false, t0 + Duration::from_millis(1000 + n as u64 * 200));
            }
            let close_at = settled + Duration::from_secs(1);
            let frames: [(&str, Instant, Option<Instant>, usize); 6] = [
                ("idle", settled, None, 0),
                ("typing", settled, None, 7),
                // A moment after the last key, while its mark is still moving.
                ("typing-live", t0 + Duration::from_millis(1000 + 7 * 200 + 350), None, 7),
                ("unlock-early", close_at + Duration::from_millis(180), Some(close_at), 7),
                ("unlock-mid", close_at + Duration::from_millis(380), Some(close_at), 7),
                ("unlock-end", close_at + Duration::from_millis(theme.closing_ms() as u64), Some(close_at), 7),
            ];
            for (state, now, closing, typed) in frames {
                let mut sc = scene(now, t0, closing, typed, Mode::Lock);
                if state == "idle" {
                    sc.typed = 0;
                }
                let mut f = Fx::new(theme, t0);
                for n in 1..=typed {
                    f.sync(n, false, None, false, t0 + Duration::from_millis(1000 + n as u64 * 200));
                }
                if closing.is_some() {
                    f.sync(typed, false, None, true, close_at);
                }
                let img = unsafe { cb::cairo_image_surface_create(cb::CAIRO_FORMAT_ARGB32, w, h) };
                let cr = unsafe { cb::cairo_create(img) };
                let started = Instant::now();
                let hits = unsafe { paint(cr, &l, &sc, &f, &layers, w, h) };
                let ms = started.elapsed().as_secs_f64() * 1000.0;
                if closing.is_none() {
                    assert!(hits.iter().any(|h| h.0 == Hit::Shutdown), "{name} {state}");
                }
                unsafe { cb::cairo_destroy(cr) };
                if let Some(d) = &dir {
                    println!("{name:9} {state:13} {ms:6.1} ms");
                    let path = std::ffi::CString::new(format!("{d}/{name}-{state}.png")).unwrap();
                    unsafe { cb::cairo_surface_write_to_png(img, path.as_ptr()) };
                }
                unsafe { cb::cairo_surface_destroy(img) };
            }
            drop(fx);
        }
    }

    /// Bounce through checking, a failure, a backspace and a corner hit: every ball stays a real
    /// point and the frames paint. With PRISM_LOCK_RENDER_DIR set they are written as PNGs.
    #[test]
    fn bounce_states_paint() {
        let dir = std::env::var("PRISM_LOCK_RENDER_DIR").ok();
        let (w, h) = (2560, 1440);
        let l = look(LockTheme::Bounce);
        let layers = Layers::render(&l, w, h);
        let ms = |t0: Instant, m: u64| t0 + Duration::from_millis(m);
        let paint_at = |name: &str, f: &Fx, now: Instant, t0: Instant, typed: usize, failed: bool| {
            let b = f.bounce.as_ref().unwrap();
            let logo = layers.logo.borrow();
            if let Some(g) = logo.as_ref() {
                let arena = Arena { b, sc: h as f64 / super::super::DESIGN_H, w: w as f64, h: h as f64, lw: g.w, lh: g.h };
                let t = b.t(now);
                for ball in &b.balls {
                    let (x, y) = arena.ball(ball, t);
                    assert!(x.is_finite() && y.is_finite(), "{name}");
                }
            }
            drop(logo);
            let mut sc = scene(now, t0, None, typed, Mode::Lock);
            if failed {
                sc.status = "WRONG PASSWORD".into();
                sc.status_error = true;
            }
            let img = unsafe { cb::cairo_image_surface_create(cb::CAIRO_FORMAT_ARGB32, w, h) };
            let cr = unsafe { cb::cairo_create(img) };
            unsafe { paint(cr, &l, &sc, f, &layers, w, h) };
            unsafe { cb::cairo_destroy(cr) };
            if let Some(d) = &dir {
                let path = std::ffi::CString::new(format!("{d}/bounce-{name}.png")).unwrap();
                unsafe { cb::cairo_surface_write_to_png(img, path.as_ptr()) };
            }
            unsafe { cb::cairo_surface_destroy(img) };
        };
        let t0 = Instant::now();
        let mut f = Fx::new(LockTheme::Bounce, t0);
        paint_at("warmup", &f, ms(t0, 100), t0, 0, false);
        for n in 1..=8 {
            f.sync(n, false, None, false, ms(t0, 1000 + n as u64 * 180));
        }
        f.sync(7, false, None, false, ms(t0, 2700));
        paint_at("backspace", &f, ms(t0, 2850), t0, 7, false);
        f.sync(7, true, None, false, ms(t0, 3200));
        paint_at("checking", &f, ms(t0, 3900), t0, 7, false);
        let failed = ms(t0, 4300);
        f.sync(7, false, Some(failed), false, failed);
        f.sync(0, false, Some(failed), false, ms(t0, 4350));
        paint_at("wrong", &f, ms(t0, 4600), t0, 0, true);
        f.sync(0, false, Some(failed), false, ms(t0, 6200));
        assert!(f.bounce.as_ref().unwrap().balls.is_empty(), "fallen balls are dropped");

        // A corner: aimed so both walls come at the same moment.
        let mut f = Fx::new(LockTheme::Bounce, t0);
        {
            let b = f.bounce.as_mut().unwrap();
            b.angle = std::f64::consts::FRAC_PI_4 + std::f64::consts::PI;
            let g = layers.logo.borrow();
            let g = g.as_ref().unwrap();
            let sc = h as f64 / super::super::DESIGN_H;
            let (sx, sy) = (w as f64 - g.w, h as f64 - sc * BOUNCE_FLOOR - g.h);
            let d = sx.min(sy) * 0.5;
            b.x0 = d / sx;
            b.y0 = d / sy;
        }
        let hit = (h as f64 / super::super::DESIGN_H * BOUNCE_SPEED).recip() * {
            let b = f.bounce.as_ref().unwrap();
            let g = layers.logo.borrow();
            let g = g.as_ref().unwrap();
            b.x0 * (w as f64 - g.w) * std::f64::consts::SQRT_2
        };
        paint_at("corner", &f, t0 + Duration::from_secs_f64(hit + 0.12), t0, 0, false);
    }

    /// The swollen dots reach past the screen edges at any size (a dot off the right edge once
    /// panicked the lock screen).
    /// Over a video only the design is drawn: it must leave see-through places while locked
    /// and nothing at all once unlocked.
    #[test]
    fn video_designs_cut_holes_and_clear_on_unlock() {
        let dir = std::env::var("PRISM_LOCK_RENDER_DIR").ok();
        let (w, h) = (1280, 720);
        for (theme, name) in [(LockTheme::Fireflies, "fireflies")] {
            assert!(!theme.needs_picture(), "{name}");
            let mut l = look(theme);
            l.video = Some("video.mp4".into());
            let layers = Layers::render(&l, w, h);
            let t0 = Instant::now();
            let close_at = t0 + Duration::from_secs(5);
            for (state, now, closing) in [("typing", close_at, None), ("unlock-end", close_at + Duration::from_millis(theme.closing_ms() as u64), Some(close_at))] {
                let mut f = Fx::new(theme, t0);
                for n in 1..=6 {
                    f.sync(n, false, None, false, t0 + Duration::from_millis(1000 + n as u64 * 200));
                }
                if closing.is_some() {
                    f.sync(6, false, None, true, close_at);
                }
                let sc = scene(now, t0, closing, 6, Mode::Lock);
                let img = unsafe { cb::cairo_image_surface_create(cb::CAIRO_FORMAT_ARGB32, w, h) };
                let cr = unsafe { cb::cairo_create(img) };
                unsafe { paint(cr, &l, &sc, &f, &layers, w, h) };
                unsafe { cb::cairo_destroy(cr) };
                unsafe { cb::cairo_surface_flush(img) };
                let stride = unsafe { cb::cairo_image_surface_get_stride(img) } as usize / 4;
                let px = unsafe { std::slice::from_raw_parts(cb::cairo_image_surface_get_data(img) as *const u32, stride * h as usize) };
                let (clear, dark) = px.iter().fold((0usize, 0usize), |(c, d), p| (c + (p >> 24 < 128) as usize, d + (p >> 24 > 200) as usize));
                if let Some(d) = &dir {
                    let path = std::ffi::CString::new(format!("{d}/{name}-video-{state}.png")).unwrap();
                    unsafe { cb::cairo_surface_write_to_png(img, path.as_ptr()) };
                }
                unsafe { cb::cairo_surface_destroy(img) };
                let total = (w * h) as usize;
                if closing.is_none() {
                    assert!(clear > total / 100 && dark > total / 4, "{name} {state}: {clear} clear, {dark} dark");
                } else {
                    assert_eq!(clear, total, "{name} {state}");
                }
            }
        }
    }

    #[test]
    fn halftone_merges_at_any_screen_size() {
        let l = look(LockTheme::Halftone);
        for (w, h) in [(3840, 2160), (1920, 1080), (2560, 1440), (1366, 768), (1707, 1067), (3440, 1440), (1001, 613), (64, 37)] {
            let layers = Layers::render(&l, w, h);
            let d = layers.dots.as_ref().unwrap();
            for merge in [0.0, 0.3, 0.7, 1.0] {
                unsafe { raster_dots(layers.merged.unwrap(), d, merge) };
            }
        }
    }

    /// Rings start out of line, keys turn them, a failure sends them back, and the unlock lines
    /// every ring up.
    #[test]
    fn rings_scramble_turn_and_line_up() {
        let tau = std::f64::consts::TAU;
        let off = |a: f64| { let r = a.rem_euclid(tau); r.min(tau - r) };
        let t0 = Instant::now();
        let mut fx = Fx::new(LockTheme::Rings, t0);
        let start = fx.ring_turns(t0);
        assert!(start.iter().all(|a| off(*a) > 0.4));
        fx.sync(3, false, None, false, t0);
        let later = t0 + Duration::from_secs(3);
        let moved = fx.ring_turns(later).iter().zip(&start).filter(|(a, b)| (*a - *b).abs() > 0.5).count();
        assert_eq!(moved, 3, "one ring per key");
        fx.sync(2, false, None, false, later);
        let back = later + Duration::from_secs(3);
        let moved = fx.ring_turns(back).iter().zip(&start).filter(|(a, b)| (*a - *b).abs() > 0.5).count();
        assert_eq!(moved, 2, "backspace turns the last ring back");
        let later = back;
        fx.sync(0, false, Some(later), false, later);
        let home = later + Duration::from_secs(4);
        assert!(fx.ring_turns(home).iter().zip(&start).all(|(a, b)| off(a - b) < 0.01));
        fx.sync(5, false, None, false, home);
        fx.sync(5, false, None, true, home);
        let done = home + Duration::from_millis(LockTheme::Rings.closing_ms() as u64);
        assert!(fx.ring_turns(done).iter().all(|a| off(*a) < 0.01), "{:?}", fx.ring_turns(done));
    }

    /// Slits start out of line, a key slides one strip and nudges its neighbours, backspace
    /// takes exactly that back, a failure sends them home and the unlock lines every strip up
    /// at once.
    #[test]
    fn slits_scramble_ripple_and_line_up() {
        let t0 = Instant::now();
        let mut fx = Fx::new(LockTheme::Slits, t0);
        let start = fx.ring_turns(t0);
        assert_eq!(start.len(), SLITS);
        assert_eq!(fx.slit_edges.len(), SLITS + 1);
        assert!(fx.slit_edges.windows(2).all(|e| e[1] > e[0]));
        assert!(start.iter().all(|s| s.abs() > 0.35 && s.abs() <= 1.0));
        fx.sync(1, false, None, false, t0);
        let later = t0 + Duration::from_secs(3);
        let now = fx.ring_turns(later);
        let moved: Vec<f64> = now.iter().zip(&start).map(|(a, b)| (a - b).abs()).collect();
        let key = fx.order[0];
        assert!(moved[key] > 0.3, "{moved:?}");
        for (i, m) in moved.iter().enumerate() {
            let near = i + 1 == key || i == key + 1;
            if near {
                assert!(*m > 0.0 && *m <= moved[key] * SLIT_RIPPLE + 1e-6, "{i}: {moved:?}");
            } else if i != key {
                assert!(*m < 1e-6, "{i}: {moved:?}");
            }
        }
        assert!(now.iter().all(|s| s.abs() <= 1.0 + 1e-3));
        fx.sync(0, false, None, false, later);
        let back = later + Duration::from_secs(3);
        assert!(fx.ring_turns(back).iter().zip(&start).all(|(a, b)| (a - b).abs() < 0.01), "backspace undoes the ripple");
        for n in 1..=12 {
            fx.sync(n, false, None, false, back);
        }
        assert!(fx.turns.iter().all(|t| t.to.abs() <= 1.0));
        fx.sync(0, false, Some(back), false, back);
        let home = back + Duration::from_secs(4);
        assert!(fx.ring_turns(home).iter().zip(&start).all(|(a, b)| (a - b).abs() < 0.01));
        fx.sync(4, false, None, false, home);
        fx.sync(4, false, None, true, home);
        assert!(fx.turns.iter().all(|t| t.start == home), "every strip starts home at once");
        let done = home + Duration::from_millis(LockTheme::Slits.closing_ms() as u64);
        assert!(fx.ring_turns(done).iter().all(|s| s.abs() < 0.01), "{:?}", fx.ring_turns(done));
    }

    /// The strips draw at any screen size, at rest (copies of the baked zoom) and while
    /// unlocking (zoomed from the wallpaper each frame).
    #[test]
    fn slits_draw_at_any_screen_size() {
        let mut l = look(LockTheme::Slits);
        l.wallpaper = None;
        for (w, h) in [(2560, 1440), (1366, 768), (1001, 613), (64, 37)] {
            let layers = Layers::render(&l, w, h);
            assert!(layers.zoomed.is_some());
            let t0 = Instant::now();
            let mut fx = Fx::new(LockTheme::Slits, t0);
            fx.sync(3, false, None, false, t0 + Duration::from_millis(2900));
            for closing in [None, Some(t0 + Duration::from_secs(3))] {
                let sc = scene(t0 + Duration::from_secs(3), t0, closing, 0, Mode::Lock);
                let img = unsafe { cb::cairo_image_surface_create(cb::CAIRO_FORMAT_ARGB32, w, h) };
                let cr = unsafe { cb::cairo_create(img) };
                let started = Instant::now();
                unsafe { paint(cr, &l, &sc, &fx, &layers, w, h) };
                let ms = started.elapsed().as_secs_f64() * 1000.0;
                unsafe {
                    cb::cairo_destroy(cr);
                    cb::cairo_surface_destroy(img);
                }
                if std::env::var("PRISM_LOCK_RENDER_DIR").is_ok() {
                    println!("slits {w}x{h} closing={} {ms:.1} ms", closing.is_some());
                }
            }
        }
    }

    #[test]
    fn rings_turn_at_any_screen_size() {
        let l = look(LockTheme::Rings);
        for (w, h) in [(2560, 1440), (1920, 1080), (1366, 768), (1001, 613), (64, 37)] {
            let layers = Layers::render(&l, w, h);
            let turns: Vec<f64> = (0..RINGS).map(|i| i as f64 * 0.7 - 2.0).collect();
            let (turned, map) = (layers.turned.unwrap(), layers.rings.as_ref().unwrap());
            // Once before timing: the first pass also faults the new surface's pages in.
            unsafe { raster_rings(turned, layers.wall, map, &turns, &[true; RINGS], 1.0) };
            let t = Instant::now();
            unsafe { raster_rings(turned, layers.wall, map, &turns, &[true; RINGS], 1.0) };
            let all_ms = t.elapsed().as_secs_f64() * 1000.0;
            // One ring turned again matches the whole picture drawn afresh with that turn.
            let mut moved = turns.clone();
            moved[RINGS / 2] += 0.3;
            let mut one = [false; RINGS];
            one[RINGS / 2] = true;
            let t = Instant::now();
            unsafe { raster_rings(turned, layers.wall, map, &moved, &one, 1.0) };
            let one_ms = t.elapsed().as_secs_f64() * 1000.0;
            let fresh = unsafe { cb::cairo_image_surface_create(cb::CAIRO_FORMAT_ARGB32, w, h) };
            unsafe { raster_rings(fresh, layers.wall, map, &moved, &[true; RINGS], 1.0) };
            let pixels = |s: *mut CairoSurface| unsafe {
                cb::cairo_surface_flush(s);
                let n = cb::cairo_image_surface_get_stride(s) as usize * h as usize;
                std::slice::from_raw_parts(cb::cairo_image_surface_get_data(s), n).to_vec()
            };
            assert!(pixels(turned) == pixels(fresh), "{w}x{h}: one ring redrawn differs from all redrawn");
            unsafe { cb::cairo_surface_destroy(fresh) };
            if std::env::var("PRISM_LOCK_RENDER_DIR").is_ok() {
                println!("rings raster {w}x{h} all {all_ms:.1} ms, one ring {one_ms:.1} ms");
            }
        }
    }

    #[test]
    fn every_idle_line_can_be_chosen() {
        let seen: std::collections::HashSet<&str> = (0..2000).map(idle_line).collect();
        assert_eq!(seen.len(), IDLE_LINES.len());
        assert!(IDLE_LINES.contains(&"You don't have any pending notifications."));
    }

    #[test]
    fn the_greeter_always_offers_session_and_power() {
        let (w, h) = (1280, 720);
        for (theme, name) in THEMES {
            let l = look(theme);
            let layers = Layers::render(&l, w, h);
            let t0 = Instant::now();
            let fx = Fx::new(theme, t0);
            let mut sc = scene(t0 + Duration::from_secs(3), t0, None, 0, Mode::Greeter);
            sc.power_buttons = false;
            let img = unsafe { cb::cairo_image_surface_create(cb::CAIRO_FORMAT_ARGB32, w, h) };
            let cr = unsafe { cb::cairo_create(img) };
            let hits = unsafe { paint(cr, &l, &sc, &fx, &layers, w, h) };
            unsafe {
                cb::cairo_destroy(cr);
                cb::cairo_surface_destroy(img);
            }
            for want in [Hit::User, Hit::Session, Hit::Shutdown, Hit::Reboot] {
                assert!(hits.iter().any(|h| h.0 == want), "{name} {want:?}");
            }
        }
    }

    #[test]
    fn the_lock_screen_shows_user_and_session_as_labels() {
        let (w, h) = (1280, 720);
        for (theme, name) in THEMES {
            let l = look(theme);
            let layers = Layers::render(&l, w, h);
            let t0 = Instant::now();
            let fx = Fx::new(theme, t0);
            let sc = scene(t0 + Duration::from_secs(3), t0, None, 0, Mode::Lock);
            let img = unsafe { cb::cairo_image_surface_create(cb::CAIRO_FORMAT_ARGB32, w, h) };
            let cr = unsafe { cb::cairo_create(img) };
            let hits = unsafe { paint(cr, &l, &sc, &fx, &layers, w, h) };
            unsafe {
                cb::cairo_destroy(cr);
                cb::cairo_surface_destroy(img);
            }
            assert!(!hits.iter().any(|h| matches!(h.0, Hit::User | Hit::Session)), "{name}");
            assert!(hits.iter().any(|h| h.0 == Hit::Reboot), "{name}");
        }
    }

    #[test]
    fn typing_adds_splashes_and_a_failure_clears_them() {
        let t0 = Instant::now();
        let mut fx = Fx::new(LockTheme::Tide, t0);
        fx.sync(4, false, None, false, t0);
        assert_eq!(fx.splashes.iter().filter(|s| !s.dying).count(), 4);
        fx.sync(3, false, None, false, t0);
        assert_eq!(fx.splashes.iter().filter(|s| !s.dying).count(), 3);
        fx.sync(0, false, Some(t0), false, t0);
        assert_eq!(fx.splashes.iter().filter(|s| !s.dying).count(), 0);
    }

    #[test]
    fn the_unlock_always_has_colour_to_spread() {
        let t0 = Instant::now();
        let mut fx = Fx::new(LockTheme::Tide, t0);
        fx.sync(0, false, None, true, t0);
        assert!(fx.splashes.len() >= 6);
    }
}
