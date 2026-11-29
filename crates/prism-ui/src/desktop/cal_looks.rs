// ─────────────────────────────────────────────────────────────────────────
// desktop/cal_looks.rs — the Calendar widget's other styles
//
// Agenda: today's date over the coming events, grouped by day, each with
// its calendar's colour; a click edits an event, + adds one today, the
// date opens the Calendar card. Tear-off: a desk calendar page (binding
// strip with the month, a large day number, the weekday and the next
// event) with a torn lower edge; a click opens the Calendar card.
// ─────────────────────────────────────────────────────────────────────────

use prism_common::calendar::Occurrence;
use prism_common::config::WidgetPosition;

use super::layout::Rect;
use super::text::{draw_in_box, fit_px, Align, TextStyle};
use super::widgets::{draw_background, weekday_of, Hit, Hits, LocalTime, Look, Rgba};
use crate::cairo_backend::*;

const WEEKDAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
const MONTHS: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];

/// How far ahead the Agenda looks, and the most events it reads.
const AGENDA_DAYS: i64 = 14;
const AGENDA_MAX: usize = 40;

fn alpha(c: Rgba, a: f64) -> Rgba {
    (c.0, c.1, c.2, a)
}

fn now_secs() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// The events the Agenda lists, in its order; a click's index points into this.
pub fn agenda() -> Vec<Occurrence> {
    crate::cal_events::upcoming(now_secs(), AGENDA_DAYS, AGENDA_MAX)
}

fn event_colour(o: &Occurrence, look: &Look) -> Rgba {
    if o.color.len() == 7 && o.color.starts_with('#') {
        hex_to_rgba(&o.color, 1.0)
    } else {
        look.primary
    }
}

/// "Today", "Tomorrow" or "Tue 1 Dec" for a local day.
fn day_label(y: i32, m0: u32, d: u32, today: &LocalTime) -> String {
    let t0 = crate::cal_events::day_start(today.year, today.month0, today.mday);
    let t = crate::cal_events::day_start(y, m0, d);
    match ((t - t0) as f64 / 86_400.0).round() as i64 {
        0 => "Today".into(),
        1 => "Tomorrow".into(),
        _ => format!("{} {} {}", &WEEKDAYS[weekday_of(y, m0 + 1, d) as usize % 7][..3], d, &MONTHS[m0 as usize % 12][..3]),
    }
}

pub fn draw_agenda(cr: *mut Cairo, w: f64, h: f64, p: &WidgetPosition, look: &Look, today: &LocalTime) -> Hits {
    const PAD: f64 = 16.0;
    draw_background(cr, w, h, look, p.transparent_bg);
    let family = look.family_for(&p.font_family);
    let mut hits = Hits::new();
    let muted = alpha(look.fg, 0.6);

    // Header: weekday over the date, + at the right.
    let head_h = 50.0;
    let add = 30.0;
    let ar = Rect { x: w - PAD - add, y: PAD + (head_h - add) / 2.0, w: add, h: add };
    fill_circle(cr, ar.x + add / 2.0, ar.y + add / 2.0, add / 2.0, alpha(look.primary, 0.22));
    draw_in_box(cr, "+", &TextStyle { family: &family, px: 20.0, bold: true, color: look.fg }, ar.x, ar.y - 1.0, ar.w, ar.h, Align::Center);
    hits.push((Hit::CalAgendaAdd, ar));
    let wd = WEEKDAYS[weekday_of(today.year, today.month0 + 1, today.mday) as usize % 7];
    let tw = w - 2.0 * PAD - add - 8.0;
    draw_in_box(cr, wd, &TextStyle { family: &family, px: 22.0, bold: true, color: look.fg }, PAD, PAD, tw, 28.0, Align::Start);
    let date = format!("{} {} {}", today.mday, MONTHS[today.month0 as usize % 12], today.year);
    draw_in_box(cr, &date, &TextStyle { family: &family, px: 13.0, bold: false, color: muted }, PAD, PAD + 28.0, tw, 20.0, Align::Start);
    hits.push((Hit::CalOpenCard, Rect { x: 0.0, y: 0.0, w: w - PAD - add - 4.0, h: PAD + head_h }));

    let mut y = PAD + head_h + 10.0;
    fill_rounded_rect(cr, PAD, y - 5.0, w - 2.0 * PAD, 1.0, 0.0, alpha(look.fg, 0.12));
    let events = agenda();
    if events.is_empty() {
        draw_in_box(cr, "Nothing coming up", &TextStyle { family: &family, px: 14.0, bold: true, color: muted }, PAD, y, w - 2.0 * PAD, h - y - PAD, Align::Center);
        return hits;
    }
    const DAY_H: f64 = 24.0;
    const ROW_H: f64 = 30.0;
    let bottom = h - PAD + 4.0;
    let mut last_day = None;
    let time_w = 50.0;
    let now = now_secs();
    for (k, o) in events.iter().enumerate() {
        // An event that began before today is listed under today.
        let (y0, m0, d0, ..) = crate::cal_events::local(o.start.max(now));
        let day = (y0, m0, d0);
        let need = ROW_H + if last_day != Some(day) { DAY_H } else { 0.0 };
        if y + need > bottom {
            break;
        }
        if last_day != Some(day) {
            last_day = Some(day);
            let st = TextStyle { family: &format!("{} Semi-Bold", family), px: 11.0, bold: false, color: alpha(look.primary, 0.95) };
            draw_in_box(cr, &day_label(y0, m0, d0, today).to_uppercase(), &st, PAD, y, w - 2.0 * PAD, DAY_H, Align::Start);
            y += DAY_H;
        }
        let c = event_colour(o, look);
        fill_rounded_rect(cr, PAD, y + 6.0, 3.0, ROW_H - 12.0, 1.5, c);
        let time = if o.all_day {
            "All day".to_string()
        } else if o.start < now {
            "Now".to_string()
        } else {
            crate::cal_events::clock(o.start)
        };
        draw_in_box(cr, &time, &TextStyle { family: &family, px: 12.0, bold: false, color: muted }, PAD + 12.0, y, time_w, ROW_H, Align::Start);
        let sx = PAD + 12.0 + time_w + 6.0;
        draw_in_box(cr, &o.summary, &TextStyle { family: &family, px: 13.5, bold: true, color: look.fg }, sx, y, w - sx - PAD, ROW_H, Align::Start);
        hits.push((Hit::CalAgendaEvent(k), Rect { x: PAD, y, w: w - 2.0 * PAD, h: ROW_H }));
        y += ROW_H;
    }
    hits
}

/// The page's lower edge: uneven teeth, the same every time.
fn torn_edge(cr: *mut Cairo, w: f64, base: f64, depth: f64) {
    let teeth = ((w / 9.0).round() as usize).max(6);
    let step = w / teeth as f64;
    unsafe {
        for i in (0..=teeth).rev() {
            let x = i as f64 * step;
            // A small hash for the jitter, so the edge does not crawl between redraws.
            let j = (((i * 2654435761usize) >> 7) % 100) as f64 / 100.0;
            let y = if i % 2 == 0 { base + depth * (0.55 + 0.45 * j) } else { base + depth * 0.15 * j };
            cairo_line_to(cr, x, y);
        }
    }
}

pub fn draw_tearoff(cr: *mut Cairo, w: f64, h: f64, p: &WidgetPosition, look: &Look, today: &LocalTime) -> Hits {
    let family = look.family_for(&p.font_family);
    let r = 12.0;
    let tear = (h * 0.05).clamp(5.0, 10.0);
    let band = (h * 0.2).clamp(28.0, 56.0);
    let page_bottom = h - tear;
    let page = |cr: *mut Cairo| unsafe {
        cairo_new_path(cr);
        cairo_move_to(cr, 0.0, r);
        cairo_arc(cr, r, r, r, std::f64::consts::PI, 1.5 * std::f64::consts::PI);
        cairo_arc(cr, w - r, r, r, 1.5 * std::f64::consts::PI, 2.0 * std::f64::consts::PI);
        cairo_line_to(cr, w, page_bottom);
        torn_edge(cr, w, page_bottom, tear);
        cairo_close_path(cr);
    };
    if !p.transparent_bg {
        page(cr);
        unsafe {
            let c = look.card;
            cairo_set_source_rgba(cr, c.0, c.1, c.2, c.3);
            cairo_fill(cr);
        }
    }
    // The binding strip with the month.
    unsafe {
        cairo_save(cr);
        page(cr);
        cairo_clip(cr);
        cairo_rectangle(cr, 0.0, 0.0, w, band);
        let c = look.primary;
        cairo_set_source_rgba(cr, c.0, c.1, c.2, 1.0);
        cairo_fill(cr);
        cairo_restore(cr);
    }
    // Two rings holding the page.
    for x in [w * 0.28, w * 0.72] {
        fill_circle(cr, x, band * 0.28, (band * 0.09).max(3.0), alpha(look.background, 0.55));
    }
    let month = format!("{} {}", MONTHS[today.month0 as usize % 12], today.year).to_uppercase();
    let mst = TextStyle { family: &format!("{} Semi-Bold", family), px: (band * 0.32).clamp(10.0, 17.0), bold: false, color: look.background };
    draw_in_box(cr, &month, &mst, 8.0, band * 0.38, w - 16.0, band * 0.62, Align::Center);

    // The day, large, with the weekday and the next event under it.
    let body = Rect { x: 10.0, y: band + 4.0, w: w - 20.0, h: page_bottom - band - 8.0 };
    let wd = WEEKDAYS[weekday_of(today.year, today.month0 + 1, today.mday) as usize % 7];
    let next = crate::cal_events::upcoming(now_secs(), 1, 4).into_iter().find(|o| {
        let (y, m, d, ..) = crate::cal_events::local(o.start);
        (y, m, d) == (today.year, today.month0, today.mday) && !o.all_day
    });
    let foot = if body.h > 120.0 { body.h * 0.14 } else { 0.0 };
    let wd_h = body.h * 0.16;
    let num_h = body.h - wd_h - foot;
    let num = today.mday.to_string();
    let st = TextStyle { family: &family, px: num_h, bold: true, color: look.fg };
    let px = fit_px(cr, &num, &st, body.w * 0.8, num_h * 0.95, 16.0);
    draw_in_box(cr, &num, &TextStyle { px, ..st }, body.x, body.y, body.w, num_h, Align::Center);
    draw_in_box(cr, wd, &TextStyle { family: &family, px: (wd_h * 0.7).clamp(10.0, 20.0), bold: false, color: alpha(look.fg, 0.75) }, body.x, body.y + num_h, body.w, wd_h, Align::Center);
    if foot > 0.0 {
        let text = match &next {
            Some(o) => format!("{}  {}", crate::cal_events::clock(o.start), o.summary),
            None => "No more events today".into(),
        };
        let c = next.as_ref().map(|o| event_colour(o, look)).unwrap_or(alpha(look.fg, 0.5));
        draw_in_box(cr, &text, &TextStyle { family: &family, px: (foot * 0.5).clamp(10.0, 13.0), bold: next.is_some(), color: c }, body.x + 6.0, body.y + num_h + wd_h, body.w - 12.0, foot, Align::Center);
    }
    vec![(Hit::CalOpenCard, Rect { x: 0.0, y: 0.0, w, h })]
}
