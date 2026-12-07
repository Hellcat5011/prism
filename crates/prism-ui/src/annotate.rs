//! Screenshot annotation (the Annotate action of the screenshot notification,
//! `UiCommand::Annotate`): pen, highlighter, arrow, box, text, numbered markers, pixelate and
//! crop over the picture, with undo and redo. Shapes are kept in image pixels and drawn by
//! one function for the preview and the result. Save opens a menu: Save as Copy writes
//! `<name>_annotated.png` beside the screenshot (a screenshot that was only copied goes to the
//! screenshot folder), Save and Replace writes over the screenshot; both post the usual
//! screenshot notification. Copy puts the result on the clipboard; Copy Text reads the text in
//! it (tesseract, `capture::copy_text_from`). The toolbar's buttons have tooltips.
//!
//! Keys: P pen, H highlighter, A arrow, R box, T text, N number, B pixelate, C crop, 1-3 size,
//! Ctrl+Z undo, Ctrl+Shift+Z / Ctrl+Y redo, Ctrl+C copy, Ctrl+T copy text, Enter the save menu,
//! Ctrl+S save as copy, Ctrl+Shift+S save and replace, Esc cancels.

use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use prism_common::Theme;

use crate::cairo_backend::{self as cb, Cairo, CairoSurface};
use crate::desktop::layout::Rect;
use crate::launcher::{BACKSPACE, DOWN, ENTER, ESC, UP};
use crate::ui::Style;
use crate::uikit::{self, ButtonKind, Palette};
use crate::view::{CardView, Effect};
use crate::waker::Waker;

pub const CARD_W: f64 = 1280.0;
pub const CARD_H: f64 = 880.0;
const PAD: f64 = 20.0;
const TOOLBAR_H: f64 = 40.0;
const BUTTONS_H: f64 = 44.0;
/// Hover time before a toolbar tooltip shows.
const TIP_DELAY: Duration = Duration::from_millis(450);
const MENU_W: f64 = 260.0;
const MENU_ROW: f64 = 52.0;

extern "C" {
    fn cairo_image_surface_create_from_png(filename: *const std::os::raw::c_char) -> *mut CairoSurface;
    fn cairo_surface_status(surface: *mut CairoSurface) -> i32;
}

/// The screenshot the next card opens.
static PENDING: Mutex<Option<PathBuf>> = Mutex::new(None);

pub fn set_pending(path: PathBuf) {
    *PENDING.lock().unwrap() = Some(path);
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Tool {
    Pen,
    Highlighter,
    Arrow,
    Box,
    Text,
    Number,
    Pixelate,
    Crop,
}

const TOOLS: [(Tool, &str, &str); 8] = [
    (Tool::Pen, "pen", "Pen (P)"),
    (Tool::Highlighter, "highlighter", "Highlighter (H)"),
    (Tool::Arrow, "arrow", "Arrow (A)"),
    (Tool::Box, "square", "Box (R)"),
    (Tool::Text, "type", "Text (T)"),
    (Tool::Number, "counter", "Numbered marker (N)"),
    (Tool::Pixelate, "pixelate", "Pixelate (B)"),
    (Tool::Crop, "crop", "Crop (C)"),
];

const COLOR_NAMES: [&str; 6] = ["Red", "Yellow", "Green", "Blue", "White", "Black"];
const SIZE_NAMES: [&str; 3] = ["Thin (1)", "Medium (2)", "Thick (3)"];
const COLORS: [(f64, f64, f64); 6] = [(0.93, 0.22, 0.24), (1.0, 0.78, 0.1), (0.2, 0.78, 0.4), (0.2, 0.55, 1.0), (1.0, 1.0, 1.0), (0.08, 0.08, 0.1)];
/// Stroke widths (screen pixels while drawing; kept in image pixels).
const SIZES: [f64; 3] = [3.0, 6.0, 11.0];

type Rgb = (f64, f64, f64);
type Pt = (f64, f64);

/// One mark, in image pixels.
#[derive(Clone, Debug, PartialEq)]
enum Shape {
    Stroke { pts: Vec<Pt>, color: Rgb, width: f64, highlight: bool },
    Arrow { a: Pt, b: Pt, color: Rgb, width: f64 },
    Box { a: Pt, b: Pt, color: Rgb, width: f64 },
    Text { at: Pt, text: String, color: Rgb, px: f64 },
    Number { at: Pt, n: u32, color: Rgb, r: f64 },
    Pixelate { a: Pt, b: Pt },
}

/// Everything undo steps through.
#[derive(Clone, Debug, Default, PartialEq)]
struct Doc {
    shapes: Vec<Shape>,
    /// Crop rectangle (x, y, w, h) in image pixels.
    crop: Option<(f64, f64, f64, f64)>,
}

/// The text being typed (not yet a shape).
struct Typing {
    at: Pt,
    text: String,
    color: Rgb,
    px: f64,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Ctl {
    Tool(Tool),
    Color(usize),
    Size(usize),
    Undo,
    Redo,
    Cancel,
    CopyText,
    Copy,
    /// Opens the save menu.
    Save,
    SaveCopy,
    SaveReplace,
    /// Fade key of the save menu (never a hit target).
    Menu,
}

/// What Copy, Copy Text and the save menu do with the result.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Finish {
    Copy,
    CopyText,
    SaveCopy,
    Replace,
}

impl Ctl {
    /// Tooltip of a toolbar button.
    fn tip(self) -> Option<String> {
        Some(match self {
            Ctl::Tool(t) => TOOLS.iter().find(|(x, _, _)| *x == t)?.2.to_string(),
            Ctl::Color(i) => COLOR_NAMES.get(i)?.to_string(),
            Ctl::Size(i) => SIZE_NAMES.get(i)?.to_string(),
            Ctl::Undo => "Undo (Ctrl+Z)".into(),
            Ctl::Redo => "Redo (Ctrl+Shift+Z)".into(),
            _ => return None,
        })
    }
}

/// A decoded PNG handed from the decoding thread.
struct Decoded(*mut CairoSurface);
// SAFETY: the surface is created on the worker and only used by the receiving thread after.
unsafe impl Send for Decoded {}

pub struct AnnotateView {
    path: PathBuf,
    rx: Receiver<Result<Decoded, String>>,
    image: *mut CairoSurface,
    img_w: f64,
    img_h: f64,
    error: Option<String>,
    doc: Doc,
    undo: Vec<Doc>,
    redo: Vec<Doc>,
    tool: Tool,
    color: usize,
    size: usize,
    /// The shape being drawn (pointer down).
    drawing: Option<Shape>,
    /// The crop rectangle being dragged: start corner.
    crop_from: Option<Pt>,
    typing: Option<Typing>,
    /// Canvas: where the picture is drawn and its scale (screen px per image px).
    canvas: Rect,
    origin: Pt,
    scale: f64,
    /// The picture scaled for the canvas (rebuilt when the canvas size changes).
    preview: Option<(*mut CairoSurface, i32, i32)>,
    hits: Vec<(Ctl, Rect)>,
    fades: crate::ui::Fades<Ctl>,
    pointer: (f64, f64),
    busy: bool,
    /// The toolbar button under the pointer and since when (tooltip delay).
    tip_since: Option<(Ctl, Instant)>,
    /// The tooltip of `tip_since` has been drawn once its delay passed.
    tip_shown: bool,
    tip_fades: crate::ui::Fades<Ctl>,
    /// The save menu is open, with this row highlighted.
    save_menu: Option<usize>,
    /// A line in the hint's place ("Reading text…").
    status: Option<String>,
}

impl AnnotateView {
    pub fn new(waker: Waker) -> Self {
        let path = PENDING.lock().unwrap().take().unwrap_or_default();
        let (tx, rx) = channel();
        let p = path.clone();
        std::thread::spawn(move || {
            let r = (|| {
                let c = std::ffi::CString::new(p.to_string_lossy().as_bytes()).map_err(|e| e.to_string())?;
                unsafe {
                    let s = cairo_image_surface_create_from_png(c.as_ptr());
                    if cairo_surface_status(s) != 0 {
                        cb::cairo_surface_destroy(s);
                        return Err(format!("Could not read {}", p.display()));
                    }
                    Ok(Decoded(s))
                }
            })();
            let _ = tx.send(r);
            waker.wake();
        });
        Self::blank(path, rx)
    }

    fn blank(path: PathBuf, rx: Receiver<Result<Decoded, String>>) -> Self {
        AnnotateView {
            path,
            rx,
            image: std::ptr::null_mut(),
            img_w: 0.0,
            img_h: 0.0,
            error: None,
            doc: Doc::default(),
            undo: Vec::new(),
            redo: Vec::new(),
            tool: Tool::Arrow,
            color: 0,
            size: 1,
            drawing: None,
            crop_from: None,
            typing: None,
            canvas: Rect::default(),
            origin: (0.0, 0.0),
            scale: 1.0,
            preview: None,
            hits: Vec::new(),
            fades: Default::default(),
            pointer: (0.0, 0.0),
            busy: false,
            tip_since: None,
            tip_shown: false,
            tip_fades: Default::default(),
            save_menu: None,
            status: None,
        }
    }

    /// Save and Replace needs a screenshot file to replace (not one only copied, which lives
    /// in the runtime dir).
    fn can_replace(&self) -> bool {
        self.path.parent().is_some_and(|d| !d.starts_with(prism_common::runtime::dir())) && self.path.is_file()
    }


    fn loaded(&self) -> bool {
        !self.image.is_null()
    }

    fn to_img(&self, x: f64, y: f64) -> Pt {
        (((x - self.origin.0) / self.scale).clamp(0.0, self.img_w), ((y - self.origin.1) / self.scale).clamp(0.0, self.img_h))
    }

    fn color(&self) -> Rgb {
        COLORS[self.color]
    }

    /// Stroke width in image pixels for the chosen size.
    fn width(&self) -> f64 {
        SIZES[self.size] / self.scale
    }

    /// Record the document before a change.
    fn checkpoint(&mut self) {
        self.status = None;
        self.undo.push(self.doc.clone());
        if self.undo.len() > 200 {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    fn do_undo(&mut self) {
        self.commit_text();
        if let Some(d) = self.undo.pop() {
            self.redo.push(std::mem::replace(&mut self.doc, d));
        }
    }

    fn do_redo(&mut self) {
        if let Some(d) = self.redo.pop() {
            self.undo.push(std::mem::replace(&mut self.doc, d));
        }
    }

    fn commit_text(&mut self) {
        if let Some(t) = self.typing.take() {
            if !t.text.trim().is_empty() {
                self.checkpoint();
                self.doc.shapes.push(Shape::Text { at: t.at, text: t.text, color: t.color, px: t.px });
            }
        }
    }

    fn next_number(&self) -> u32 {
        self.doc.shapes.iter().filter_map(|s| if let Shape::Number { n, .. } = s { Some(*n) } else { None }).max().unwrap_or(0) + 1
    }

    /// The finished picture (crop applied) as a new surface.
    fn render_result(&self) -> *mut CairoSurface {
        let (cx, cy, cw, ch) = self.doc.crop.unwrap_or((0.0, 0.0, self.img_w, self.img_h));
        let (w, h) = (cw.round().max(1.0) as i32, ch.round().max(1.0) as i32);
        unsafe {
            let out = cb::cairo_image_surface_create(cb::CAIRO_FORMAT_ARGB32, w, h);
            let cr = cb::cairo_create(out);
            cb::cairo_translate(cr, -cx.round(), -cy.round());
            cb::cairo_set_source_surface(cr, self.image, 0.0, 0.0);
            cb::cairo_paint(cr);
            draw_shapes(cr, self.image, &self.doc.shapes, self.img_w.max(self.img_h));
            cb::cairo_destroy(cr);
            cb::cairo_surface_flush(out);
            out
        }
    }

    /// Copy, read the text of, or save the result; the PNG is written on a worker thread. Copy
    /// Text keeps the card open.
    fn finish(&mut self, how: Finish) -> Effect {
        if !self.loaded() || self.busy || (how == Finish::Replace && !self.can_replace()) {
            return Effect::None;
        }
        self.commit_text();
        self.save_menu = None;
        let out = Decoded(self.render_result());
        let src = self.path.clone();
        let runtime = prism_common::runtime::dir();
        let target = match how {
            Finish::Copy | Finish::CopyText => runtime.join(format!("prism-annotated-{}-{}.png", std::process::id(), unix_nanos())),
            // Written beside the screenshot, then renamed over it.
            Finish::Replace => src.with_file_name(format!(".{}.prism-tmp.png", src.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default())),
            Finish::SaveCopy => PathBuf::new(),
        };
        std::thread::spawn(move || {
            let out = out;
            let cfg = prism_common::Config::load();
            let target = if how == Finish::SaveCopy {
                let stem = src.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "Screenshot".into());
                let stem = stem.trim_end_matches("_annotated").to_string();
                // A screenshot that was only copied lives in the runtime dir: save to the folder.
                let dir = match src.parent() {
                    Some(d) if !d.starts_with(&runtime) => d.to_path_buf(),
                    _ => prism_common::config::expand_home(&cfg.capture_screenshot_dir),
                };
                let _ = std::fs::create_dir_all(&dir);
                let mut t = dir.join(format!("{stem}_annotated.png"));
                let mut n = 2;
                while t.exists() {
                    t = dir.join(format!("{stem}_annotated_{n}.png"));
                    n += 1;
                }
                t
            } else {
                target
            };
            let (w, h) = unsafe { (cb::cairo_image_surface_get_width(out.0) as u32, cb::cairo_image_surface_get_height(out.0) as u32) };
            let written = std::ffi::CString::new(target.to_string_lossy().as_bytes()).ok().map(|c| unsafe { cb::cairo_surface_write_to_png(out.0, c.as_ptr()) } == 0).unwrap_or(false);
            unsafe { cb::cairo_surface_destroy(out.0) };
            if !written {
                eprintln!("[prism-ui] annotate: could not write {}", target.display());
                let _ = std::fs::remove_file(&target);
                return;
            }
            if how == Finish::CopyText {
                crate::capture::copy_text_from(target, cfg.ocr_language, true);
                return;
            }
            let saved = match how {
                Finish::Replace => {
                    if let Err(e) = std::fs::rename(&target, &src) {
                        eprintln!("[prism-ui] annotate: could not replace {}: {e}", src.display());
                        let _ = std::fs::remove_file(&target);
                        return;
                    }
                    Some(src)
                }
                Finish::SaveCopy => Some(target.clone()),
                _ => None,
            };
            let copy = saved.is_none() || cfg.capture_copy_to_clipboard;
            if copy {
                if let Ok(bytes) = std::fs::read(saved.as_ref().unwrap_or(&target)) {
                    prism_common::wlclip::copy(&["image/png"], bytes, true);
                }
            }
            match saved {
                Some(path) => crate::capture::notify(&path, true, copy, w, h),
                None => {
                    let _ = std::fs::remove_file(&target);
                }
            }
        });
        if how == Finish::CopyText {
            self.status = Some("Reading the text\u{2026} it goes to the clipboard".into());
            return Effect::Redraw;
        }
        self.busy = true;
        Effect::Close
    }

    fn palette(style: &Style, theme: &Theme) -> Palette {
        Palette {
            fg: style.fg,
            accent: style.accent,
            card: style.card_bg,
            on_accent: cb::hex_to_rgba(&theme.on_primary, 1.0),
            outline: cb::hex_to_rgba(&theme.outline_variant, 1.0),
            error: cb::hex_to_rgba(&theme.error, 1.0),
            family: style.font_family.clone(),
        }
    }

    fn press(&mut self, c: Ctl) -> Effect {
        match c {
            Ctl::Tool(t) => {
                self.commit_text();
                self.tool = t;
            }
            Ctl::Color(i) => {
                self.color = i;
                if let Some(t) = self.typing.as_mut() {
                    t.color = COLORS[i];
                }
            }
            Ctl::Size(i) => {
                self.size = i;
                let px = text_px(i) / self.scale;
                if let Some(t) = self.typing.as_mut() {
                    t.px = px;
                }
            }
            Ctl::Undo => self.do_undo(),
            Ctl::Redo => self.do_redo(),
            Ctl::Cancel => return Effect::Close,
            Ctl::CopyText => return self.finish(Finish::CopyText),
            Ctl::Copy => return self.finish(Finish::Copy),
            Ctl::Save => {
                self.commit_text();
                self.save_menu = if self.save_menu.is_some() { None } else { Some(0) };
            }
            Ctl::SaveCopy => return self.finish(Finish::SaveCopy),
            Ctl::SaveReplace => return self.finish(Finish::Replace),
            Ctl::Menu => {}
        }
        Effect::Redraw
    }

    /// The picture scaled for the canvas, made once per canvas size.
    fn preview_surface(&mut self, w: i32, h: i32) -> *mut CairoSurface {
        if let Some((s, pw, ph)) = self.preview {
            if pw == w && ph == h {
                return s;
            }
            unsafe { cb::cairo_surface_destroy(s) };
        }
        unsafe {
            let s = cb::cairo_image_surface_create(cb::CAIRO_FORMAT_ARGB32, w, h);
            let cr = cb::cairo_create(s);
            cb::cairo_scale(cr, w as f64 / self.img_w, h as f64 / self.img_h);
            cb::cairo_set_source_surface(cr, self.image, 0.0, 0.0);
            cb::cairo_pattern_set_filter(cb::cairo_get_source(cr), 1); // CAIRO_FILTER_GOOD
            cb::cairo_paint(cr);
            cb::cairo_destroy(cr);
            self.preview = Some((s, w, h));
            s
        }
    }
}

impl Drop for AnnotateView {
    fn drop(&mut self) {
        unsafe {
            if let Some((s, _, _)) = self.preview.take() {
                cb::cairo_surface_destroy(s);
            }
            if !self.image.is_null() {
                cb::cairo_surface_destroy(self.image);
            }
        }
    }
}

fn unix_nanos() -> u128 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)
}

/// Text size (screen px) for a size choice.
fn text_px(size: usize) -> f64 {
    [18.0, 26.0, 40.0][size.min(2)]
}

fn norm(a: Pt, b: Pt) -> (f64, f64, f64, f64) {
    (a.0.min(b.0), a.1.min(b.1), (a.0 - b.0).abs(), (a.1 - b.1).abs())
}

/// Draw `shapes` in image coordinates (the caller sets the transform). `image` is sampled
/// for pixelation; `long_side` sets the pixel block size.
unsafe fn draw_shapes(cr: *mut Cairo, image: *mut CairoSurface, shapes: &[Shape], long_side: f64) {
    for s in shapes {
        draw_shape(cr, image, s, long_side);
    }
}

unsafe fn draw_shape(cr: *mut Cairo, image: *mut CairoSurface, s: &Shape, long_side: f64) {
    cb::cairo_save(cr);
    cb::cairo_set_line_cap(cr, 1); // round
    cb::cairo_set_line_join(cr, 1);
    match s {
        Shape::Stroke { pts, color, width, highlight } => {
            if let Some(first) = pts.first() {
                cb::cairo_new_path(cr);
                cb::cairo_move_to(cr, first.0, first.1);
                if pts.len() == 1 {
                    cb::cairo_line_to(cr, first.0 + 0.01, first.1);
                }
                for p in &pts[1..] {
                    cb::cairo_line_to(cr, p.0, p.1);
                }
                let (w, a) = if *highlight { (width * 3.5, 0.42) } else { (*width, 1.0) };
                if *highlight {
                    cb::cairo_set_line_cap(cr, 2); // square
                }
                cb::cairo_set_line_width(cr, w);
                cb::cairo_set_source_rgba(cr, color.0, color.1, color.2, a);
                cb::cairo_stroke(cr);
            }
        }
        Shape::Arrow { a, b, color, width } => {
            let (dx, dy) = (b.0 - a.0, b.1 - a.1);
            let len = (dx * dx + dy * dy).sqrt();
            if len >= 1.0 {
                let (ux, uy) = (dx / len, dy / len);
                let head = (width * 4.5 + 6.0).min(len * 0.6);
                let base = (b.0 - ux * head * 0.8, b.1 - uy * head * 0.8);
                cb::cairo_new_path(cr);
                cb::cairo_move_to(cr, a.0, a.1);
                cb::cairo_line_to(cr, base.0, base.1);
                cb::cairo_set_line_width(cr, *width);
                cb::cairo_set_source_rgba(cr, color.0, color.1, color.2, 1.0);
                cb::cairo_stroke(cr);
                let (px, py) = (-uy * head * 0.55, ux * head * 0.55);
                let back = (b.0 - ux * head, b.1 - uy * head);
                cb::cairo_new_path(cr);
                cb::cairo_move_to(cr, b.0, b.1);
                cb::cairo_line_to(cr, back.0 + px, back.1 + py);
                cb::cairo_line_to(cr, back.0 - px, back.1 - py);
                cb::cairo_close_path(cr);
                cb::cairo_fill_preserve(cr);
                cb::cairo_set_line_width(cr, width * 0.5);
                cb::cairo_stroke(cr);
            }
        }
        Shape::Box { a, b, color, width } => {
            let (x, y, w, h) = norm(*a, *b);
            cb::cairo_new_path(cr);
            cb::rounded_rect_path(cr, x, y, w, h, (width * 1.2).min(w / 2.0).min(h / 2.0));
            cb::cairo_set_line_width(cr, *width);
            cb::cairo_set_source_rgba(cr, color.0, color.1, color.2, 1.0);
            cb::cairo_stroke(cr);
        }
        Shape::Text { at, text, color, px } => {
            draw_label(cr, at.0, at.1, text, *color, *px);
        }
        Shape::Number { at, n, color, r } => {
            cb::fill_circle(cr, at.0, at.1, *r, (color.0, color.1, color.2, 1.0));
            cb::stroke_circle(cr, at.0, at.1, *r, (1.0, 1.0, 1.0, 0.9), (r * 0.12).max(1.0));
            let label = n.to_string();
            let font = format!("Inter, Sans Bold {:.1}px", r * 1.1);
            let fg = if luminance(*color) > 0.6 { (0.05, 0.05, 0.05, 1.0) } else { (1.0, 1.0, 1.0, 1.0) };
            let (tw, th) = cb::measure_pango_text(cr, &label, &font, 4000, Some(1));
            cb::draw_pango_text(cr, at.0 - tw as f64 / 2.0, at.1 - th as f64 / 2.0, &label, &font, fg, None);
        }
        Shape::Pixelate { a, b } => {
            let (x, y, w, h) = norm(*a, *b);
            pixelate(cr, image, x, y, w, h, (long_side / 110.0).max(6.0));
        }
    }
    cb::cairo_restore(cr);
}

fn luminance(c: Rgb) -> f64 {
    0.2126 * c.0 + 0.7152 * c.1 + 0.0722 * c.2
}

/// Text with a thin contrasting outline so it reads on any background.
unsafe fn draw_label(cr: *mut Cairo, x: f64, y: f64, text: &str, color: Rgb, px: f64) {
    let font = format!("Inter, Sans Bold {px:.1}px");
    let outline = if luminance(color) > 0.5 { (0.0, 0.0, 0.0, 0.55) } else { (1.0, 1.0, 1.0, 0.7) };
    let o = (px / 18.0).max(1.0);
    for (dx, dy) in [(-o, 0.0), (o, 0.0), (0.0, -o), (0.0, o)] {
        cb::draw_pango_text_wrapped(cr, x + dx, y + dy, text, &font, outline, 100_000, None);
    }
    cb::draw_pango_text_wrapped(cr, x, y, text, &font, (color.0, color.1, color.2, 1.0), 100_000, None);
}

/// Replace (x, y, w, h) of `image` with blocks of `block` pixels (averaged by scaling down).
unsafe fn pixelate(cr: *mut Cairo, image: *mut CairoSurface, x: f64, y: f64, w: f64, h: f64, block: f64) {
    if w < 1.0 || h < 1.0 {
        return;
    }
    let (sw, sh) = ((w / block).ceil().max(1.0) as i32, (h / block).ceil().max(1.0) as i32);
    let small = cb::cairo_image_surface_create(cb::CAIRO_FORMAT_ARGB32, sw, sh);
    let sc = cb::cairo_create(small);
    cb::cairo_scale(sc, sw as f64 / w, sh as f64 / h);
    cb::cairo_translate(sc, -x, -y);
    cb::cairo_set_source_surface(sc, image, 0.0, 0.0);
    cb::cairo_pattern_set_filter(cb::cairo_get_source(sc), 1); // GOOD: averages when shrinking
    cb::cairo_paint(sc);
    cb::cairo_destroy(sc);
    cb::cairo_save(cr);
    cb::cairo_new_path(cr);
    cb::cairo_rectangle(cr, x, y, w, h);
    cb::cairo_clip(cr);
    cb::cairo_translate(cr, x, y);
    cb::cairo_scale(cr, w / sw as f64, h / sh as f64);
    cb::cairo_set_source_surface(cr, small, 0.0, 0.0);
    cb::cairo_pattern_set_filter(cb::cairo_get_source(cr), cb::CAIRO_FILTER_NEAREST);
    cb::cairo_paint(cr);
    cb::cairo_restore(cr);
    cb::cairo_surface_destroy(small);
}

impl CardView for AnnotateView {
    fn draw(&mut self, cr: *mut Cairo, card: Rect, style: &Style, theme: &Theme) {
        crate::ui::card_surface(cr, card.x, card.y, card.w, card.h, style);
        let p = Self::palette(style, theme);
        let fg = style.fg;
        self.hits.clear();
        let x0 = card.x + PAD;
        let w = card.w - 2.0 * PAD;
        let top = card.y + PAD;
        let hov = |r: Rect, ptr: (f64, f64)| r.contains(ptr.0, ptr.1);

        // Toolbar: tools, colours, sizes; undo and redo on the right.
        let mut x = x0;
        let bs = TOOLBAR_H;
        for (t, icon, _) in TOOLS {
            let r = Rect { x, y: top, w: bs, h: bs };
            let on = self.tool == t;
            let lvl = self.fades.level(Ctl::Tool(t), hov(r, self.pointer), style);
            if on {
                cb::fill_rounded_rect(cr, r.x, r.y, r.w, r.h, 10.0, (p.accent.0, p.accent.1, p.accent.2, 0.9));
            } else if lvl > 0.0 {
                cb::fill_rounded_rect(cr, r.x, r.y, r.w, r.h, 10.0, (fg.0, fg.1, fg.2, 0.1 * lvl));
            }
            let ic = if on { p.on_accent } else { fg };
            crate::svg::icon(cr, icon, r.x + 9.0, r.y + 9.0, 22.0, ic, false);
            self.hits.push((Ctl::Tool(t), r));
            x += bs + 4.0;
        }
        x += 14.0;
        cb::fill_rounded_rect(cr, x, top + 8.0, 1.0, bs - 16.0, 0.0, (fg.0, fg.1, fg.2, 0.2));
        x += 15.0;
        for (i, c) in COLORS.iter().enumerate() {
            let r = Rect { x, y: top + 4.0, w: 32.0, h: 32.0 };
            let lvl = self.fades.level(Ctl::Color(i), hov(r, self.pointer), style);
            let rad = 10.0 + 1.5 * lvl;
            if self.color == i {
                cb::stroke_circle(cr, r.x + 16.0, r.y + 16.0, 14.0, p.accent, 2.5);
            }
            cb::fill_circle(cr, r.x + 16.0, r.y + 16.0, rad, (c.0, c.1, c.2, 1.0));
            cb::stroke_circle(cr, r.x + 16.0, r.y + 16.0, rad, (fg.0, fg.1, fg.2, 0.25), 1.0);
            self.hits.push((Ctl::Color(i), r));
            x += 34.0;
        }
        x += 12.0;
        cb::fill_rounded_rect(cr, x, top + 8.0, 1.0, bs - 16.0, 0.0, (fg.0, fg.1, fg.2, 0.2));
        x += 13.0;
        for (i, s) in SIZES.iter().enumerate() {
            let r = Rect { x, y: top, w: bs, h: bs };
            let on = self.size == i;
            let lvl = self.fades.level(Ctl::Size(i), hov(r, self.pointer), style);
            if on {
                cb::fill_rounded_rect(cr, r.x, r.y, r.w, r.h, 10.0, (fg.0, fg.1, fg.2, 0.16));
            } else if lvl > 0.0 {
                cb::fill_rounded_rect(cr, r.x, r.y, r.w, r.h, 10.0, (fg.0, fg.1, fg.2, 0.08 * lvl));
            }
            cb::fill_circle(cr, r.x + bs / 2.0, r.y + bs / 2.0, s / 2.0 + 1.5, fg);
            self.hits.push((Ctl::Size(i), r));
            x += bs + 2.0;
        }
        let mut rx = x0 + w;
        for (c, icon, enabled) in [(Ctl::Redo, "redo", !self.redo.is_empty()), (Ctl::Undo, "undo", !self.undo.is_empty() || self.typing.is_some())] {
            rx -= bs;
            let r = Rect { x: rx, y: top, w: bs, h: bs };
            let lvl = self.fades.level(c, enabled && hov(r, self.pointer), style);
            if lvl > 0.0 {
                cb::fill_rounded_rect(cr, r.x, r.y, r.w, r.h, 10.0, (fg.0, fg.1, fg.2, 0.1 * lvl));
            }
            crate::svg::icon(cr, icon, r.x + 9.0, r.y + 9.0, 22.0, (fg.0, fg.1, fg.2, if enabled { 1.0 } else { 0.3 }), false);
            if enabled {
                self.hits.push((c, r));
            }
            rx -= 4.0;
        }

        // Canvas.
        let by = card.y + card.h - PAD - BUTTONS_H;
        let ctop = top + TOOLBAR_H + 14.0;
        self.canvas = Rect { x: x0, y: ctop, w, h: by - 14.0 - ctop };
        let cv = self.canvas;
        cb::fill_rounded_rect(cr, cv.x, cv.y, cv.w, cv.h, 12.0, (0.0, 0.0, 0.0, 0.3));
        if self.loaded() {
            let s = (cv.w / self.img_w).min(cv.h / self.img_h).min(2.0);
            let (dw, dh) = ((self.img_w * s).round().max(1.0), (self.img_h * s).round().max(1.0));
            self.scale = dw / self.img_w;
            self.origin = ((cv.x + (cv.w - dw) / 2.0).round(), (cv.y + (cv.h - dh) / 2.0).round());
            let pv = self.preview_surface(dw as i32, dh as i32);
            unsafe {
                cb::cairo_save(cr);
                cb::cairo_set_source_surface(cr, pv, self.origin.0, self.origin.1);
                cb::cairo_paint(cr);
                cb::cairo_new_path(cr);
                cb::cairo_rectangle(cr, self.origin.0, self.origin.1, dw, dh);
                cb::cairo_clip(cr);
                cb::cairo_translate(cr, self.origin.0, self.origin.1);
                cb::cairo_scale(cr, self.scale, self.scale);
                let long = self.img_w.max(self.img_h);
                draw_shapes(cr, self.image, &self.doc.shapes, long);
                if let Some(d) = &self.drawing {
                    draw_shape(cr, self.image, d, long);
                }
                if let Some(t) = &self.typing {
                    let shown = if t.text.is_empty() { " " } else { t.text.as_str() };
                    draw_label(cr, t.at.0, t.at.1, shown, t.color, t.px);
                    // Caret after the last line.
                    let font = format!("Inter, Sans Bold {:.1}px", t.px);
                    let last = t.text.rsplit('\n').next().unwrap_or("");
                    let lines = t.text.matches('\n').count() as f64;
                    let (lw, lh) = cb::measure_pango_text(cr, if last.is_empty() { " " } else { last }, &font, 100_000, Some(1));
                    let cx = t.at.0 + if last.is_empty() { 0.0 } else { lw as f64 } + 2.0 / self.scale;
                    cb::fill_rounded_rect(cr, cx, t.at.1 + lines * lh as f64, 2.0 / self.scale, lh as f64, 0.0, (t.color.0, t.color.1, t.color.2, 1.0));
                }
                // Crop: dim what is cut away.
                let crop = match (self.crop_from, self.tool) {
                    (Some(a), Tool::Crop) => Some(norm(a, self.to_img(self.pointer.0, self.pointer.1))),
                    _ => self.doc.crop,
                };
                if let Some((x, y, w, h)) = crop {
                    cb::cairo_new_path(cr);
                    cb::cairo_rectangle(cr, 0.0, 0.0, self.img_w, self.img_h);
                    cb::cairo_rectangle(cr, x, y, w, h);
                    cb::cairo_set_fill_rule(cr, 1); // even-odd
                    cb::cairo_set_source_rgba(cr, 0.0, 0.0, 0.0, 0.55);
                    cb::cairo_fill(cr);
                    cb::cairo_set_fill_rule(cr, 0);
                    cb::cairo_new_path(cr);
                    cb::cairo_rectangle(cr, x, y, w, h);
                    cb::cairo_set_line_width(cr, 2.0 / self.scale);
                    cb::cairo_set_source_rgba(cr, 1.0, 1.0, 1.0, 0.9);
                    cb::cairo_stroke(cr);
                }
                cb::cairo_restore(cr);
            }
        } else {
            let msg = self.error.clone().unwrap_or_else(|| "Opening the screenshot\u{2026}".into());
            let f = format!("{} 13px", p.family);
            let (tw, th) = cb::measure_pango_text(cr, &msg, &f, (cv.w - 40.0) as i32, Some(2));
            cb::draw_pango_text(cr, cv.x + (cv.w - tw as f64) / 2.0, cv.y + (cv.h - th as f64) / 2.0, &msg, &f, if self.error.is_some() { p.error } else { (fg.0, fg.1, fg.2, 0.6) }, Some((cv.w - 40.0) as i32));
        }

        // Buttons and the hint.
        let save = Rect { x: x0 + w - 120.0, y: by, w: 120.0, h: BUTTONS_H };
        let copy = Rect { x: save.x - 12.0 - 100.0, y: by, w: 100.0, h: BUTTONS_H };
        let copy_text = Rect { x: copy.x - 12.0 - 120.0, y: by, w: 120.0, h: BUTTONS_H };
        let cancel = Rect { x: copy_text.x - 12.0 - 100.0, y: by, w: 100.0, h: BUTTONS_H };
        let ok = self.loaded() && !self.busy;
        let save_label = if self.save_menu.is_some() { "Save \u{25be}" } else { "Save\u{2026}" };
        for (c, r, label, kind) in [
            (Ctl::Cancel, cancel, "Cancel", ButtonKind::Outline),
            (Ctl::CopyText, copy_text, "Copy Text", ButtonKind::Outline),
            (Ctl::Copy, copy, "Copy", ButtonKind::Outline),
            (Ctl::Save, save, save_label, ButtonKind::Primary),
        ] {
            let enabled = c == Ctl::Cancel || ok;
            let lvl = self.fades.level(c, enabled && (hov(r, self.pointer) || (c == Ctl::Save && self.save_menu.is_some())), style);
            uikit::button(cr, r, label, kind, lvl, enabled, &p);
            if enabled {
                self.hits.push((c, r));
            }
        }
        let tip = TOOLS.iter().find(|(t, _, _)| *t == self.tool).map(|(_, _, tip)| *tip).unwrap_or("");
        let how = match self.tool {
            Tool::Text if self.typing.is_some() => "Type, Shift+Enter for a new line, Enter to finish",
            Tool::Text => "Click where the text goes",
            Tool::Number => "Click to place the next number",
            Tool::Crop => "Drag the part to keep; a click takes the crop away",
            Tool::Pixelate => "Drag over what to hide",
            _ => "Drag on the picture",
        };
        let hint = self.status.clone().unwrap_or_else(|| format!("{tip}  \u{b7}  {how}  \u{b7}  Ctrl+Z undo"));
        cb::draw_pango_text(cr, x0, by + 13.0, &hint, &format!("{} 12px", p.family), (fg.0, fg.1, fg.2, 0.6), Some((cancel.x - x0 - 12.0) as i32));

        // The save menu, above Save.
        let menu_t = self.tip_fades.level(Ctl::Menu, self.save_menu.is_some(), style);
        if let Some(sel) = self.save_menu {
            let replace_ok = self.can_replace();
            let name = self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let rows = [
                (Ctl::SaveCopy, "Save as Copy", "Keeps the original screenshot".to_string(), true),
                (Ctl::SaveReplace, "Save and Replace", if replace_ok { format!("Writes over {name}") } else { "The screenshot was only copied".to_string() }, replace_ok),
            ];
            let mh = 8.0 + rows.len() as f64 * MENU_ROW + 8.0;
            let lift = 6.0 * (1.0 - menu_t);
            let m = Rect { x: save.x + save.w - MENU_W, y: save.y - 8.0 - mh + lift, w: MENU_W, h: mh };
            unsafe {
                cb::cairo_save(cr);
                cb::cairo_push_group(cr);
            }
            cb::drop_shadow(cr, m.x, m.y, m.w, m.h, 12.0, 14.0, 4.0, 0.45);
            cb::fill_rounded_rect(cr, m.x, m.y, m.w, m.h, 12.0, cb::hex_to_rgba(&theme.surface, 1.0));
            cb::stroke_rounded_rect(cr, m.x + 0.5, m.y + 0.5, m.w - 1.0, m.h - 1.0, 12.0, cb::hex_to_rgba(&theme.outline_variant, 1.0), 1.0);
            let on_surface = cb::hex_to_rgba(&theme.on_surface, 1.0);
            for (i, (c, title, sub, enabled)) in rows.into_iter().enumerate() {
                let r = Rect { x: m.x + 6.0, y: m.y + 8.0 + i as f64 * MENU_ROW, w: m.w - 12.0, h: MENU_ROW - 4.0 };
                let lvl = self.fades.level(c, enabled && (sel == i || hov(r, self.pointer)), style);
                if lvl > 0.0 {
                    cb::fill_rounded_rect(cr, r.x, r.y, r.w, r.h, 8.0, (p.accent.0, p.accent.1, p.accent.2, 0.18 * lvl));
                }
                let a = if enabled { 1.0 } else { 0.4 };
                cb::draw_pango_text(cr, r.x + 12.0, r.y + 7.0, title, &format!("{} Semi-Bold 13px", p.family), (on_surface.0, on_surface.1, on_surface.2, a), Some((r.w - 24.0) as i32));
                cb::draw_pango_text(cr, r.x + 12.0, r.y + 26.0, &sub, &format!("{} 11px", p.family), (on_surface.0, on_surface.1, on_surface.2, 0.65 * a), Some((r.w - 24.0) as i32));
                if enabled {
                    self.hits.insert(0, (c, r));
                }
            }
            unsafe {
                cb::cairo_pop_group_to_source(cr);
                cb::cairo_paint_with_alpha(cr, menu_t);
                cb::cairo_restore(cr);
            }
        }

        // Tooltip of the toolbar button under the pointer, after a short hover.
        let tip_on = self.tip_since.filter(|(_, t)| t.elapsed() >= TIP_DELAY).map(|(c, _)| c);
        for (c, r) in self.hits.clone() {
            let Some(text) = c.tip() else { continue };
            let a = self.tip_fades.level(c, tip_on == Some(c), style);
            if a <= 0.0 {
                continue;
            }
            let tf = format!("{} 12px", p.family);
            let (tw, th) = cb::measure_pango_text(cr, &text, &tf, 1000, Some(1));
            let (bw, bh) = (tw as f64 + 16.0, th as f64 + 8.0);
            let tx = (r.x + r.w / 2.0 - bw / 2.0).clamp(card.x + 8.0, card.x + card.w - 8.0 - bw);
            let ty = r.y + r.h + 8.0 - 4.0 * (1.0 - a);
            unsafe {
                cb::cairo_save(cr);
                cb::cairo_push_group(cr);
            }
            cb::drop_shadow(cr, tx, ty, bw, bh, 4.0, 8.0, 2.0, 0.4);
            cb::fill_rounded_rect(cr, tx, ty, bw, bh, 4.0, cb::hex_to_rgba(&theme.surface, 1.0));
            cb::stroke_rounded_rect(cr, tx + 0.5, ty + 0.5, bw - 1.0, bh - 1.0, 4.0, cb::hex_to_rgba(&theme.outline_variant, 1.0), 1.0);
            cb::draw_pango_text(cr, tx + 8.0, ty + 4.0, &text, &tf, cb::hex_to_rgba(&theme.on_surface, 1.0), None);
            unsafe {
                cb::cairo_pop_group_to_source(cr);
                cb::cairo_paint_with_alpha(cr, a);
                cb::cairo_restore(cr);
            }
        }
    }

    fn motion(&mut self, x: f64, y: f64) -> bool {
        self.pointer = (x, y);
        let under = self.hits.iter().find(|(c, r)| c.tip().is_some() && r.contains(x, y)).map(|(c, _)| *c);
        if under != self.tip_since.map(|(c, _)| c) {
            self.tip_since = under.map(|c| (c, Instant::now()));
            self.tip_shown = false;
        }
        if self.drawing.is_some() {
            let pt = self.to_img(x, y);
            let scale = self.scale;
            match self.drawing.as_mut() {
                Some(Shape::Stroke { pts, .. }) => {
                    if pts.last().is_none_or(|l| (l.0 - pt.0).hypot(l.1 - pt.1) * scale >= 1.5) {
                        pts.push(pt);
                    }
                }
                Some(Shape::Arrow { b, .. } | Shape::Box { b, .. } | Shape::Pixelate { b, .. }) => *b = pt,
                _ => {}
            }
        }
        true
    }

    fn clickable(&self) -> bool {
        self.hits.iter().any(|(_, r)| r.contains(self.pointer.0, self.pointer.1))
    }

    fn click(&mut self, x: f64, y: f64, _shift: bool) -> Effect {
        self.tip_since = None;
        if let Some(c) = self.hits.iter().find(|(_, r)| r.contains(x, y)).map(|(c, _)| *c) {
            if self.save_menu.is_some() && !matches!(c, Ctl::Save | Ctl::SaveCopy | Ctl::SaveReplace) {
                self.save_menu = None;
                return Effect::Redraw;
            }
            return self.press(c);
        }
        if self.save_menu.take().is_some() {
            return Effect::Redraw;
        }
        if !self.loaded() || self.busy || !self.canvas.contains(x, y) {
            return Effect::None;
        }
        let pt = self.to_img(x, y);
        let (color, width) = (self.color(), self.width());
        match self.tool {
            Tool::Pen => self.drawing = Some(Shape::Stroke { pts: vec![pt], color, width, highlight: false }),
            Tool::Highlighter => self.drawing = Some(Shape::Stroke { pts: vec![pt], color, width, highlight: true }),
            Tool::Arrow => self.drawing = Some(Shape::Arrow { a: pt, b: pt, color, width }),
            Tool::Box => self.drawing = Some(Shape::Box { a: pt, b: pt, color, width }),
            Tool::Pixelate => self.drawing = Some(Shape::Pixelate { a: pt, b: pt }),
            Tool::Text => {
                self.commit_text();
                self.typing = Some(Typing { at: pt, text: String::new(), color, px: text_px(self.size) / self.scale });
            }
            Tool::Number => {
                let n = self.next_number();
                self.checkpoint();
                self.doc.shapes.push(Shape::Number { at: pt, n, color, r: (SIZES[self.size] * 1.6 + 9.0) / self.scale });
            }
            Tool::Crop => self.crop_from = Some(pt),
        }
        Effect::Redraw
    }

    fn release(&mut self) -> Effect {
        if let Some(a) = self.crop_from.take() {
            let r = norm(a, self.to_img(self.pointer.0, self.pointer.1));
            // A click (no drag) takes the crop away.
            let crop = (r.2 * self.scale >= 8.0 && r.3 * self.scale >= 8.0).then_some(r);
            if crop != self.doc.crop {
                self.checkpoint();
                self.doc.crop = crop;
            }
            return Effect::Redraw;
        }
        if let Some(d) = self.drawing.take() {
            let keep = match &d {
                Shape::Arrow { a, b, .. } => (a.0 - b.0).hypot(a.1 - b.1) * self.scale >= 4.0,
                Shape::Box { a, b, .. } | Shape::Pixelate { a, b } => (a.0 - b.0).abs() * self.scale >= 3.0 && (a.1 - b.1).abs() * self.scale >= 3.0,
                _ => true,
            };
            if keep {
                self.checkpoint();
                self.doc.shapes.push(d);
            }
            return Effect::Redraw;
        }
        Effect::None
    }

    fn key(&mut self, special: u32, typed: Option<char>, shift: bool, ctrl: bool) -> Effect {
        // Shortcuts that work while typing too.
        match typed {
            Some('z' | 'Z') if ctrl && shift => return self.press(Ctl::Redo),
            Some('z' | 'Z') if ctrl => return self.press(Ctl::Undo),
            Some('y' | 'Y') if ctrl => return self.press(Ctl::Redo),
            Some('s' | 'S') if ctrl && shift => return self.press(Ctl::SaveReplace),
            Some('s' | 'S') if ctrl => return self.press(Ctl::SaveCopy),
            Some('c' | 'C') if ctrl => return self.press(Ctl::Copy),
            Some('t' | 'T') if ctrl => return self.press(Ctl::CopyText),
            _ => {}
        }
        if let Some(sel) = self.save_menu {
            match special {
                ESC => self.save_menu = None,
                UP | DOWN => self.save_menu = Some(if self.can_replace() { 1 - sel } else { 0 }),
                ENTER => return self.press(if sel == 0 { Ctl::SaveCopy } else { Ctl::SaveReplace }),
                _ => return Effect::None,
            }
            return Effect::Redraw;
        }
        if let Some(t) = self.typing.as_mut() {
            match (special, typed) {
                (ESC, _) => self.typing = None,
                (ENTER, _) if shift => t.text.push('\n'),
                (ENTER, _) => self.commit_text(),
                (BACKSPACE, _) => {
                    t.text.pop();
                }
                (_, Some(c)) if !ctrl && !c.is_control() => t.text.push(c),
                _ => return Effect::None,
            }
            return Effect::Redraw;
        }
        if ctrl {
            return Effect::None;
        }
        match (special, typed.map(|c| c.to_ascii_lowercase())) {
            (ESC, _) => Effect::Close,
            (ENTER, _) => self.press(Ctl::Save),
            (_, Some(c)) => {
                let tool = match c {
                    'p' => Tool::Pen,
                    'h' => Tool::Highlighter,
                    'a' => Tool::Arrow,
                    'r' => Tool::Box,
                    't' => Tool::Text,
                    'n' => Tool::Number,
                    'b' => Tool::Pixelate,
                    'c' => Tool::Crop,
                    '1' | '2' | '3' => return self.press(Ctl::Size(c as usize - '1' as usize)),
                    _ => return Effect::None,
                };
                self.press(Ctl::Tool(tool))
            }
            _ => Effect::None,
        }
    }

    fn wake_in(&self) -> Option<Duration> {
        // Redraw when a hovered button's tooltip is due.
        self.tip_since.map(|(_, t)| TIP_DELAY.saturating_sub(t.elapsed())).filter(|d| !d.is_zero())
    }

    fn poll(&mut self) -> bool {
        if self.tip_since.is_some_and(|(_, t)| t.elapsed() >= TIP_DELAY) && !self.tip_shown {
            self.tip_shown = true;
            return true;
        }
        match self.rx.try_recv() {
            Ok(Ok(Decoded(s))) => {
                self.image = s;
                unsafe {
                    self.img_w = cb::cairo_image_surface_get_width(s) as f64;
                    self.img_h = cb::cairo_image_surface_get_height(s) as f64;
                }
                true
            }
            Ok(Err(e)) => {
                self.error = Some(e);
                true
            }
            Err(_) => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crop_pixelate_and_undo() {
        unsafe {
            // A 40x20 picture, left half red, right half blue.
            let img = cb::cairo_image_surface_create(cb::CAIRO_FORMAT_ARGB32, 40, 20);
            let cr = cb::cairo_create(img);
            cb::cairo_set_source_rgba(cr, 1.0, 0.0, 0.0, 1.0);
            cb::cairo_paint(cr);
            cb::cairo_rectangle(cr, 20.0, 0.0, 20.0, 20.0);
            cb::cairo_set_source_rgba(cr, 0.0, 0.0, 1.0, 1.0);
            cb::cairo_fill(cr);
            cb::cairo_destroy(cr);
            let (_tx, rx) = channel();
            let mut v = AnnotateView::blank(PathBuf::new(), rx);
            (v.image, v.img_w, v.img_h) = (img, 40.0, 20.0);
            v.checkpoint();
            v.doc.crop = Some((10.0, 0.0, 20.0, 10.0));
            v.doc.shapes.push(Shape::Pixelate { a: (0.0, 0.0), b: (40.0, 20.0) });
            v.doc.shapes.push(Shape::Text { at: (1.0, 1.0), text: "Hi".into(), color: COLORS[4], px: 8.0 });
            let out = v.render_result();
            assert_eq!(cb::cairo_image_surface_get_width(out), 20);
            assert_eq!(cb::cairo_image_surface_get_height(out), 10);
            cb::cairo_surface_destroy(out);
            v.do_undo();
            assert_eq!(v.doc, Doc::default());
            v.do_redo();
            assert_eq!(v.doc.crop, Some((10.0, 0.0, 20.0, 10.0)));
        }
    }

    #[test]
    fn numbers_count_on() {
        let (_tx, rx) = channel();
        let mut v = AnnotateView::blank(PathBuf::new(), rx);
        assert_eq!(v.next_number(), 1);
        v.doc.shapes.push(Shape::Number { at: (0.0, 0.0), n: 1, color: COLORS[0], r: 5.0 });
        v.doc.shapes.push(Shape::Number { at: (0.0, 0.0), n: 2, color: COLORS[0], r: 5.0 });
        assert_eq!(v.next_number(), 3);
    }

    /// Draws the card (save menu open, a tooltip showing) as PNG into PRISM_ANNOTATE_PNG.
    #[test]
    #[ignore]
    fn card_png() {
        let Ok(out) = std::env::var("PRISM_ANNOTATE_PNG") else { return };
        unsafe {
            let img = cb::cairo_image_surface_create(cb::CAIRO_FORMAT_ARGB32, 1600, 900);
            let cr = cb::cairo_create(img);
            let g = cb::cairo_pattern_create_linear(0.0, 0.0, 1600.0, 900.0);
            cb::cairo_pattern_add_color_stop_rgba(g, 0.0, 0.2, 0.3, 0.5, 1.0);
            cb::cairo_pattern_add_color_stop_rgba(g, 1.0, 0.8, 0.5, 0.3, 1.0);
            cb::cairo_set_source(cr, g);
            cb::cairo_paint(cr);
            cb::cairo_destroy(cr);
            let (_tx, rx) = channel();
            let mut v = AnnotateView::blank(PathBuf::from("/tmp/Screenshot_x.png"), rx);
            (v.image, v.img_w, v.img_h) = (img, 1600.0, 900.0);
            v.doc.shapes.push(Shape::Arrow { a: (200.0, 200.0), b: (600.0, 450.0), color: COLORS[0], width: 8.0 });
            v.doc.shapes.push(Shape::Number { at: (700.0, 500.0), n: 1, color: COLORS[3], r: 22.0 });
            v.doc.shapes.push(Shape::Pixelate { a: (900.0, 100.0), b: (1300.0, 300.0) });
            v.doc.shapes.push(Shape::Text { at: (300.0, 600.0), text: "Look here".into(), color: COLORS[1], px: 48.0 });
            let theme = prism_common::Theme::load();
            let style = Style::new(&prism_common::Config::load(), &theme);
            let card = Rect { x: 0.0, y: 0.0, w: CARD_W, h: CARD_H };
            let surf = cb::cairo_image_surface_create(cb::CAIRO_FORMAT_ARGB32, CARD_W as i32, CARD_H as i32);
            let cr = cb::cairo_create(surf);
            cb::cairo_set_source_rgba(cr, 0.1, 0.1, 0.12, 1.0);
            cb::cairo_paint(cr);
            v.draw(cr, card, &style, &theme);
            // Hover the pen and open the save menu, then draw again (springs settle by time).
            let pen = v.hits.iter().find(|(c, _)| *c == Ctl::Tool(Tool::Pen)).unwrap().1;
            v.motion(pen.x + 5.0, pen.y + 5.0);
            v.tip_since = Some((Ctl::Tool(Tool::Pen), Instant::now() - Duration::from_secs(2)));
            v.save_menu = Some(0);
            for _ in 0..30 {
                v.draw(cr, card, &style, &theme);
                std::thread::sleep(Duration::from_millis(20));
            }
            cb::cairo_set_source_rgba(cr, 0.1, 0.1, 0.12, 1.0);
            cb::cairo_paint(cr);
            v.draw(cr, card, &style, &theme);
            cb::cairo_destroy(cr);
            let c = std::ffi::CString::new(out).unwrap();
            cb::cairo_surface_write_to_png(surf, c.as_ptr());
            cb::cairo_surface_destroy(surf);
        }
    }
}
