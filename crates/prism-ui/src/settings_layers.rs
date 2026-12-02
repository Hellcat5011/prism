//! Pictures of what Settings drew, at screen resolution, painted again while nothing in them
//! changed: a frame then costs a few copies instead of every text and shape of the card.

use std::hash::{Hash, Hasher};
use std::time::Instant;

use crate::cairo_backend::*;
use crate::desktop::layout::Rect;
use crate::ui::{self, Style};

pub struct Layer {
    surface: *mut CairoSurface,
    /// Device pixels.
    w: i32,
    h: i32,
    /// Device offset of the picture's corner from the (rounded down) corner of its rectangle.
    frac: (f64, f64),
    /// Everything that decides what is in it.
    pub key: u64,
    /// Nothing in it was moving when it was drawn.
    pub settled: bool,
    pub drawn: Instant,
}

impl Drop for Layer {
    fn drop(&mut self) {
        unsafe { cairo_surface_destroy(self.surface) };
    }
}

impl Layer {
    pub fn fresh(&self, key: u64) -> bool {
        self.settled && self.key == key
    }

    /// Draw a picture of `r` with `draw`, which gets a context in the same coordinates as `cr`.
    /// What it still animates counts for the frame and marks the picture as unsettled. The
    /// surface of `old` is used again when it has the right size.
    pub fn render(old: Option<Layer>, cr: *mut Cairo, r: Rect, scale: f64, key: u64, draw: impl FnOnce(*mut Cairo)) -> Layer {
        let (mut tx, mut ty) = (0.0, 0.0);
        unsafe { cairo_user_to_device(cr, &mut tx, &mut ty) };
        let (dx, dy) = (tx + r.x * scale, ty + r.y * scale);
        let (w, h) = ((r.w * scale).ceil().max(1.0) as i32 + 1, (r.h * scale).ceil().max(1.0) as i32 + 1);
        let mut layer = match old {
            Some(l) if (l.w, l.h) == (w, h) => l,
            _ => Layer { surface: unsafe { cairo_image_surface_create(CAIRO_FORMAT_ARGB32, w, h) }, w, h, frac: (0.0, 0.0), key, settled: false, drawn: Instant::now() },
        };
        let before = ui::take_anim_pending();
        unsafe {
            let c = cairo_create(layer.surface);
            cairo_set_operator(c, CAIRO_OPERATOR_CLEAR);
            cairo_paint(c);
            cairo_set_operator(c, CAIRO_OPERATOR_OVER);
            cairo_translate(c, tx - dx.floor(), ty - dy.floor());
            cairo_scale(c, scale, scale);
            draw(c);
            cairo_destroy(c);
        }
        let moving = ui::take_anim_pending();
        if before || moving {
            ui::keep_animating();
        }
        layer.frac = (dx - dx.floor(), dy - dy.floor());
        layer.key = key;
        layer.settled = !moving;
        layer.drawn = Instant::now();
        layer
    }

    /// Paint it with its rectangle's corner at (x, y), on whole pixels so that text stays sharp.
    pub fn paint(&self, cr: *mut Cairo, x: f64, y: f64, alpha: f64) {
        if alpha <= 0.0 {
            return;
        }
        unsafe {
            let (mut dx, mut dy) = (x, y);
            cairo_user_to_device(cr, &mut dx, &mut dy);
            let (dx, dy) = ((dx - self.frac.0).round(), (dy - self.frac.1).round());
            cairo_save(cr);
            cairo_identity_matrix(cr);
            cairo_set_source_surface(cr, self.surface, dx, dy);
            cairo_pattern_set_filter(cairo_get_source(cr), CAIRO_FILTER_NEAREST);
            cairo_new_path(cr);
            cairo_rectangle(cr, dx, dy, self.w as f64, self.h as f64);
            if alpha >= 0.999 {
                cairo_fill(cr);
            } else {
                cairo_clip(cr);
                cairo_paint_with_alpha(cr, alpha);
            }
            cairo_restore(cr);
        }
    }
}

/// Hash of a tuple of things.
pub fn key(parts: impl Hash) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    parts.hash(&mut h);
    h.finish()
}

/// What every picture depends on: colours, font, size.
pub fn style_key(style: &Style, theme: &prism_common::Theme) -> u64 {
    let c = |c: ui::Rgba| [c.0.to_bits(), c.1.to_bits(), c.2.to_bits(), c.3.to_bits()];
    key((c(style.fg), c(style.accent), &style.font_family, style.radius.to_bits(), style.scale.to_bits(), (&theme.primary, &theme.on_primary, &theme.outline_variant, &theme.error, &theme.background, &theme.primary_container, &theme.inverse_primary)))
}
