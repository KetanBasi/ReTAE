//! Custom-drawn controls: fader, level meter, knob, position pad. Each one reports itself to the
//! accessibility tree (`widget_info`) with a unique label such as "Fader strip 1", which is also
//! how the headless tests find them. How they answer the mouse is in `controls`.

use crate::controls::{self, Keys, Spec, adjust, control_area};
use crate::theme;
use egui::{
    Align2, Color32, CornerRadius, FontId, Pos2, Rect, Response, Sense, Shape, Stroke, StrokeKind,
    Ui, Vec2, WidgetInfo, WidgetType, epaint::TextShape, pos2, vec2,
};

pub const FADER_MIN_DB: f32 = -60.0;
pub const FADER_MAX_DB: f32 = 12.0;
/// The bottom of a meter. Meters and faders share one scale, `FADER_MIN_DB..=FADER_MAX_DB`.
pub const METER_FLOOR_DB: f32 = FADER_MIN_DB;

/// Gain of a fader or a send.
pub const GAIN: Spec = Spec::new(FADER_MIN_DB, FADER_MAX_DB, 0.0, "dB", 1);
pub const FADER_W: f32 = 40.0;

/// Fader position (0 = bottom, 1 = top) for a gain.
pub fn db_to_pos(db: f32) -> f32 {
    ((db - FADER_MIN_DB) / (FADER_MAX_DB - FADER_MIN_DB)).clamp(0.0, 1.0)
}

pub fn pos_to_db(pos: f32) -> f32 {
    FADER_MIN_DB + pos.clamp(0.0, 1.0) * (FADER_MAX_DB - FADER_MIN_DB)
}

/// Level-meter fill (0..1) for a level in dB.
pub fn meter_fill(db: f32) -> f32 {
    if db.is_nan() {
        return 0.0;
    }
    db_to_pos(db)
}

/// "-6.0 dB", or "-inf" at the bottom of the fader.
pub fn db_text(db: f32) -> String {
    if db <= FADER_MIN_DB {
        "-inf".to_owned()
    } else {
        format!("{db:+.1}")
    }
}

/// Give a response a unique accessible name and role without changing how it draws.
pub fn name(response: &Response, kind: WidgetType, label: impl Into<String>) {
    let label = label.into();
    response.widget_info(|| WidgetInfo::labeled(kind, true, label.clone()));
}

/// Where the level `db` is drawn in a meter or fader column `rect` with `pad` points of margin at
/// both ends. Meter and fader use this with the same numbers, so their scales line up.
fn scale_y(rect: Rect, pad: f32, db: f32) -> f32 {
    rect.bottom() - pad - meter_fill(db) * (rect.height() - 2.0 * pad)
}

// SECTION: Fader
/// What one notch of the mouse wheel does to a fader, in dB.
pub const WHEEL_DB: f32 = 3.0;
/// egui reports one wheel line as this many points on a desktop (`InputOptions::line_scroll_speed`).
const POINTS_PER_NOTCH: f32 = 40.0;

/// Whole wheel notches over `response` this frame (up is positive). The part of a notch not yet
/// scrolled is kept for the next frame, so a touch pad's tiny steps add up. The scroll is used up
/// here, or the scroll area around the fader would move as well.
// ? `raw_scroll_delta`, not the smoothed one: the smoothed delta is spread over several frames
// ? and would be counted again each time.
pub fn wheel_notches(ui: &Ui, response: &Response) -> i32 {
    if !response.hovered() {
        return 0;
    }
    let id = response.id.with("wheel-rest");
    let delta = ui.input(|i| i.raw_scroll_delta.y);
    if delta == 0.0 {
        return 0;
    }
    ui.input_mut(|i| {
        i.raw_scroll_delta = Vec2::ZERO;
        i.smooth_scroll_delta = Vec2::ZERO;
    });
    let total = ui.data(|d| d.get_temp::<f32>(id)).unwrap_or(0.0) + delta;
    let whole = (total / POINTS_PER_NOTCH).trunc();
    ui.data_mut(|d| d.insert_temp(id, total - whole * POINTS_PER_NOTCH));
    whole as i32
}

/// A vertical fader with its value written on the cap. Drag (from anywhere on it) to move,
/// double-click for 0 dB, right-click to type. `grab` is the handle height: 44 px on touch
/// screens. `changed()` is set when `db` was modified.
pub fn fader(
    ui: &mut Ui,
    label: &str,
    title: &str,
    db: &mut f32,
    height: f32,
    grab: f32,
    muted: bool,
) -> Response {
    let size = vec2(FADER_W, height.max(60.0));
    let (rect, mut response) = control_area(ui, label, size);
    let travel = (rect.height() - grab).max(1.0);

    adjust(ui, &mut response, db, &GAIN, vec2(0.0, travel), Keys::All);
    // * The wheel moves the gain WHEEL_DB per notch (up is louder), a touch pad in steps of the
    // * same size once it has scrolled a notch's worth.
    let notches = wheel_notches(ui, &response);
    if notches != 0 {
        *db = GAIN.clamp(*db + WHEEL_DB * notches as f32);
        response.mark_changed();
    }
    controls::type_on_right_click(ui, &mut response, label, title, db, &GAIN);
    response.widget_info(|| WidgetInfo::slider(true, f64::from(*db), label));

    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        let x = rect.center().x;
        let slot = Rect::from_min_max(
            pos2(x - 5.0, scale_y(rect, grab / 2.0, FADER_MAX_DB) - 5.0),
            pos2(x + 5.0, scale_y(rect, grab / 2.0, FADER_MIN_DB) + 5.0),
        );
        p.rect_filled(slot, CornerRadius::same(5), theme::INSET);
        let y = scale_y(rect, grab / 2.0, *db);
        let colour = if muted {
            theme::OUTLINE
        } else if *db > 0.0 {
            theme::FADER_HOT
        } else {
            theme::FADER_FILL
        };
        let fill = Rect::from_min_max(pos2(slot.left() + 2.0, y), slot.max - vec2(2.0, 2.0));
        if fill.height() > 0.0 {
            p.rect_filled(fill, CornerRadius::same(3), colour);
        }
        // The 0 dB line, left and right of the slot.
        let y0 = scale_y(rect, grab / 2.0, 0.0);
        for (a, b) in [
            (rect.left() + 2.0, slot.left() - 1.0),
            (slot.right() + 1.0, rect.right() - 2.0),
        ] {
            p.line_segment(
                [pos2(a, y0), pos2(b, y0)],
                Stroke::new(1.0_f32, theme::TEXT_WEAK),
            );
        }
        let cap = Rect::from_center_size(pos2(x, y), vec2(FADER_W - 2.0, grab.min(24.0)));
        let hot = response.hovered() || response.dragged() || response.has_focus();
        p.rect(
            cap,
            CornerRadius::same(5),
            if hot {
                Color32::from_rgb(226, 234, 242)
            } else {
                Color32::from_rgb(196, 207, 219)
            },
            Stroke::new(1.5_f32, colour),
            StrokeKind::Inside,
        );
        p.text(
            cap.center(),
            Align2::CENTER_CENTER,
            db_text(*db),
            FontId::proportional(11.5),
            Color32::from_rgb(20, 28, 38),
        );
    }
    response
}
// !SECTION: Fader

// SECTION: Meter
/// What a meter shows.
pub struct MeterLook<'a> {
    /// (peak, rms) per channel in dB; None while no meters have arrived.
    pub levels: Option<(&'a [f32; 8], &'a [f32; 8])>,
    /// The held-peak line of a channel.
    pub holds: &'a dyn Fn(usize) -> Option<f32>,
    /// The latched clip light.
    pub clip: bool,
    pub channels: usize,
    /// Where the fader of this column is, marked beside the bars.
    pub gain_db: Option<f32>,
    /// The limiter's ceiling, drawn as a line with a "Lim -8" tag; None = no limiter set.
    pub limit_db: Option<f32>,
}

/// "Lim -8": the limiter's tag. Whole numbers are written without a decimal.
pub fn limit_text(db: f32) -> String {
    if (db - db.round()).abs() < 0.05 {
        format!("Lim {:.0}", db.round())
    } else {
        format!("Lim {db:.1}")
    }
}

/// The tag of the limiter as two lines: "Lim" and the value ("-8", "-7.5").
pub fn limit_lines(db: f32) -> (&'static str, String) {
    let value = if (db - db.round()).abs() < 0.05 {
        format!("{:.0}", db.round())
    } else {
        format!("{db:.1}")
    };
    ("Lim", value)
}

/// The level in dB at height `y` of a meter drawn in `rect` with `pad` (the inverse of the
/// scale the bars and the fader share).
pub fn db_at(rect: Rect, pad: f32, y: f32) -> f32 {
    let span = (rect.height() - 2.0 * pad).max(1.0);
    pos_to_db((rect.bottom() - pad - y) / span)
}

/// The meter's limiter gesture: while dragging, the ceiling follows the pointer (whole dB; the
/// top of the scale = off); double-click switches it off. Returns the new ceiling when it changed
/// (`LIMIT_OFF_DB` for off).
pub fn limiter_gesture(response: &Response, rect: Rect, pad: f32, current: f32) -> Option<f32> {
    let off = audio_types::LIMIT_OFF_DB;
    let new = if response.double_clicked() {
        off
    } else if response.dragged() {
        let y = response.interact_pointer_pos()?.y;
        db_at(rect, pad, y)
            .round()
            .clamp(audio_types::LIMIT_MIN_DB, off)
    } else {
        return None;
    };
    (new != current).then_some(new)
}

/// Height of one meter cell, gap included. Taller than before (4 px) so the cells are few and
/// clearly separate.
const TILE: f32 = 6.0;

/// Segmented level bars, coloured by height zone: lit tiles up to the RMS level, half-lit up to
/// the peak, dim above. A held-peak line, a clip light on top and the fader's position beside.
pub fn meter(ui: &mut Ui, label: &str, m: &MeterLook<'_>, size: Vec2, pad: f32) -> Response {
    let channels = m.channels.clamp(1, 8);
    let (rect, response) = ui.allocate_exact_size(size, Sense::hover());
    let peak_db = m.levels.map_or(f32::NEG_INFINITY, |(p, _)| {
        p.iter()
            .take(channels)
            .copied()
            .fold(f32::NEG_INFINITY, f32::max)
    });
    response.widget_info(|| {
        let mut info = WidgetInfo::labeled(WidgetType::ProgressIndicator, true, label);
        info.value = Some(f64::from(peak_db.max(-120.0)));
        info
    });
    if !ui.is_rect_visible(rect) {
        return response;
    }
    let p = ui.painter();
    let left = if m.gain_db.is_some() { 6.0 } else { 0.0 };
    let top = scale_y(rect, pad, FADER_MAX_DB);
    let bottom = scale_y(rect, pad, FADER_MIN_DB);
    let well = Rect::from_min_max(
        pos2(rect.left() + left, top - 1.0),
        pos2(rect.right(), bottom + 1.0),
    );
    p.rect_filled(well, CornerRadius::same(2), theme::INSET);

    let tiles = ((bottom - top) / TILE).floor().max(1.0) as usize;
    let step = (bottom - top) / tiles as f32;
    // ? Every tile edge is put on a whole device pixel, and the gap between tiles is exactly one
    // ? device pixel. With fractional edges some gaps fell between two pixels and vanished, and
    // ? which ones did changed with every resize: the cells looked uneven and kept flickering.
    // ? The same goes for the bars across: the long vertical gap between two channels is one
    // ? device pixel wide and sits on a pixel edge, wherever the layout put the meter.
    let px = 1.0 / ui.pixels_per_point();
    let snap = |y: f32| (y / px).round() * px;
    let pitch = well.width() / channels as f32;
    let edge = |k: usize| snap(well.left() + k as f32 * pitch);
    for ch in 0..channels {
        let x = edge(ch) + px;
        let bar_w = (edge(ch + 1) - x).max(px);
        let (peak, rms) = m.levels.map_or((-120.0, -120.0), |(p, r)| (p[ch], r[ch]));
        for t in 0..tiles {
            let low = snap(bottom - (t as f32 + 1.0) * step);
            let high = snap(bottom - t as f32 * step);
            let db = pos_to_db((t as f32 + 0.5) / tiles as f32);
            let zone = theme::zone_color(db);
            let colour = if db <= rms {
                zone
            } else if db <= peak {
                zone.gamma_multiply(0.7)
            } else {
                zone.gamma_multiply(0.16)
            };
            let tile = Rect::from_min_max(pos2(x, low + px), pos2(x + bar_w, high));
            p.rect_filled(tile, CornerRadius::ZERO, colour);
        }
        if let Some(db) = (m.holds)(ch).filter(|&db| db > METER_FLOOR_DB) {
            let y = scale_y(rect, pad, db);
            p.line_segment(
                [pos2(x, y), pos2(x + bar_w, y)],
                Stroke::new(2.0_f32, theme::TEXT),
            );
        }
    }

    // The clip light, above the scale.
    let light = Rect::from_min_max(pos2(well.left(), top - 8.0), pos2(well.right(), top - 3.0));
    p.rect_filled(
        light,
        CornerRadius::same(2),
        if m.clip {
            theme::METER_RED
        } else {
            theme::RAISED
        },
    );

    if let Some(l) = m.limit_db {
        let y = scale_y(rect, pad, l);
        // ? Everything above the ceiling is shaded: that part of the scale is out of reach.
        let above = Rect::from_min_max(pos2(well.left(), well.top()), pos2(well.right(), y));
        p.rect_filled(
            above,
            CornerRadius::ZERO,
            theme::LIMIT_MARK.gamma_multiply(0.12),
        );
        p.line_segment(
            [pos2(well.left() - 1.0, y), pos2(well.right() + 1.0, y)],
            Stroke::new(2.0_f32, theme::LIMIT_MARK),
        );
        // The tag, "Lim" over the value, sits just above the line, or below it when the line is
        // so near the top that the tag would not fit.
        let font = FontId::proportional(9.0);
        let ink = Color32::from_rgb(20, 14, 20);
        let (name, value) = limit_lines(l);
        let name = p.layout_no_wrap(name.to_owned(), font.clone(), ink);
        let value = p.layout_no_wrap(value, font, ink);
        let size = vec2(
            name.size().x.max(value.size().x) + 4.0,
            name.size().y + value.size().y + 1.0,
        );
        let top = if y - 3.0 - size.y >= well.top() {
            y - 3.0 - size.y
        } else {
            y + 3.0
        };
        let tag = Rect::from_min_size(pos2(well.center().x - size.x / 2.0, top), size);
        p.rect_filled(tag, CornerRadius::same(2), theme::LIMIT_MARK);
        let mut at = tag.min + vec2(0.0, 0.5);
        for g in [name, value] {
            p.galley(
                pos2(tag.center().x - g.size().x / 2.0, at.y),
                g.clone(),
                Color32::BLACK,
            );
            at.y += g.size().y;
        }
    }

    if let Some(g) = m.gain_db {
        let y = scale_y(rect, pad, g);
        p.add(Shape::convex_polygon(
            vec![
                pos2(rect.left(), y - 4.0),
                pos2(well.left(), y),
                pos2(rect.left(), y + 4.0),
            ],
            theme::GAIN_MARK,
            Stroke::NONE,
        ));
        p.line_segment(
            [pos2(well.left(), y), pos2(well.right(), y)],
            Stroke::new(1.0_f32, theme::GAIN_MARK),
        );
    }
    response
}

/// The dB numbers beside a meter that uses the same `rect` height and `pad`. Labels that would
/// run into each other are left out.
pub fn scale_labels(ui: &Ui, rect: Rect, pad: f32) {
    let mut last_y = f32::NEG_INFINITY;
    // ? 0 and the ends come first in the list so they win the space on a short meter.
    let mut drawn: Vec<f32> = Vec::new();
    for db in [0.0_f32, 12.0, -60.0, -24.0, -12.0, -6.0, -36.0, -48.0, 6.0] {
        let y = scale_y(rect, pad, db);
        if drawn.iter().any(|&o| (o - y).abs() < 11.0) || (y - last_y).abs() < 11.0 {
            continue;
        }
        drawn.push(y);
        last_y = y;
        let text = if db > 0.0 {
            format!("+{db:.0}")
        } else {
            format!("{db:.0}")
        };
        ui.painter().text(
            pos2(rect.right(), y),
            Align2::RIGHT_CENTER,
            text,
            FontId::proportional(9.5),
            if db == 0.0 {
                theme::TEXT
            } else {
                theme::TEXT_WEAK
            },
        );
    }
}
// !SECTION: Meter

// SECTION: Knob
fn arc(centre: Pos2, radius: f32, from_t: f32, to_t: f32) -> Vec<Pos2> {
    // The sweep runs from 7 o'clock (t = 0) to 5 o'clock (t = 1), 270 degrees.
    let steps = ((to_t - from_t).abs() * 28.0).ceil().max(1.0) as usize;
    (0..=steps)
        .map(|k| {
            let t = from_t + (to_t - from_t) * k as f32 / steps as f32;
            let a = (-225.0_f32 + 270.0 * t).to_radians();
            centre + vec2(a.cos(), a.sin()) * radius
        })
        .collect()
}

/// A round knob. Drag up or down to change (Shift = fine), double-click for the default. The
/// caller decides what a right-click does. `active` dims the value arc when the effect is off.
pub fn knob(
    ui: &mut Ui,
    label: &str,
    value: &mut f32,
    spec: &Spec,
    diameter: f32,
    active: bool,
) -> Response {
    let (rect, mut response) = control_area(ui, label, Vec2::splat(diameter));
    adjust(ui, &mut response, value, spec, vec2(0.0, 150.0), Keys::All);
    response.widget_info(|| WidgetInfo::slider(true, f64::from(*value), label));

    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        let c = rect.center();
        let r = diameter / 2.0 - 2.0;
        let hot = response.hovered() || response.dragged() || response.has_focus();
        p.circle_filled(
            c,
            r - 4.0,
            if hot {
                theme::RAISED_HOVER
            } else {
                theme::RAISED
            },
        );
        p.add(Shape::line(
            arc(c, r, 0.0, 1.0),
            Stroke::new(3.0_f32, theme::INSET),
        ));
        let t = spec.to_pos(*value);
        // A range around zero grows from the middle, others from the start.
        let from = if spec.min < 0.0 && spec.max > 0.0 {
            spec.to_pos(0.0)
        } else {
            0.0
        };
        let colour = if active {
            theme::ACCENT
        } else {
            theme::OUTLINE
        };
        if (t - from).abs() > 1e-3 {
            p.add(Shape::line(
                arc(c, r, from, t),
                Stroke::new(3.0_f32, colour),
            ));
        }
        let a = (-225.0_f32 + 270.0 * t).to_radians();
        let dir = vec2(a.cos(), a.sin());
        p.line_segment(
            [c + dir * 3.0, c + dir * (r - 4.0)],
            Stroke::new(
                2.5_f32,
                if active {
                    theme::TEXT
                } else {
                    theme::TEXT_WEAK
                },
            ),
        );
    }
    response
}
// !SECTION: Knob

// SECTION: Position pad
/// Left/right.
pub const PAN: Spec = Spec::new(-1.0, 1.0, 0.0, "", 2);
/// 0 = near, 1 = far.
pub const DEPTH: Spec = Spec::new(0.0, 1.0, 0.0, "", 2);
const PAN_PERCENT: Spec = Spec::new(-100.0, 100.0, 0.0, "%", 0);
const DEPTH_PERCENT: Spec = Spec::new(0.0, 100.0, 0.0, "%", 0);

/// "Centre", "Left 40", "Right 25".
pub fn pan_text(pan: f32) -> String {
    let p = (pan * 100.0).round() as i32;
    match p {
        0 => "Centre".to_owned(),
        p if p < 0 => format!("Left {}", -p),
        p => format!("Right {p}"),
    }
}

/// "Near" or "Far 30%".
pub fn depth_text(depth: f32) -> String {
    let d = (depth * 100.0).round() as i32;
    if d <= 0 {
        "Near".to_owned()
    } else {
        format!("Far {d}%")
    }
}

/// The 2D position of a source around the listener, who sits at the bottom centre: left/right is
/// pan, up is farther away. Drag moves the dot, double-click brings it back, right-click types.
/// Returns (response, pan changed, depth changed).
pub fn position_pad(
    ui: &mut Ui,
    label: &str,
    title: &str,
    pan: &mut f32,
    depth: &mut f32,
    size: Vec2,
) -> (Response, bool, bool) {
    let (rect, mut response) = control_area(ui, label, size);
    // The dot's travel stays this far inside the frame.
    let margin = vec2(10.0, 11.0);
    let area = Rect::from_min_max(rect.min + margin + vec2(0.0, 11.0), rect.max - margin);
    let mut pan_changed = adjust(
        ui,
        &mut response,
        pan,
        &PAN,
        vec2(area.width(), 0.0),
        Keys::Horizontal,
    );
    let mut depth_changed = adjust(
        ui,
        &mut response,
        depth,
        &DEPTH,
        vec2(0.0, area.height()),
        Keys::Vertical,
    );
    if response.has_focus() {
        // ? Each `adjust` above locks only its own arrows; the pad wants all four.
        ui.memory_mut(|m| {
            m.set_focus_lock_filter(
                response.id,
                egui::EventFilter {
                    horizontal_arrows: true,
                    vertical_arrows: true,
                    ..Default::default()
                },
            );
        });
    }

    let (mut typed_pan, mut typed_depth) = (None, None);
    controls::popup(ui, &response, title, 150.0, |ui, p| {
        egui::Grid::new("pad-boxes").show(ui, |ui| {
            ui.label("Pan");
            let r = controls::number_box(
                ui,
                &format!("Value of {label}"),
                *pan * 100.0,
                &PAN_PERCENT,
                p.first_box(),
            );
            typed_pan = r.value;
            p.close |= r.entered;
            ui.label("%");
            ui.end_row();
            ui.label("Distance");
            let r = controls::number_box(
                ui,
                &format!("Distance of {label}"),
                *depth * 100.0,
                &DEPTH_PERCENT,
                p.more_box(),
            );
            typed_depth = r.value;
            p.close |= r.entered;
            ui.label("%");
            ui.end_row();
        });
        caption(ui, "Pan: -100 left, +100 right");
    });
    if let Some(v) = typed_pan {
        let v = v / 100.0;
        if v != *pan {
            *pan = v;
            pan_changed = true;
        }
    }
    if let Some(v) = typed_depth {
        let v = v / 100.0;
        if v != *depth {
            *depth = v;
            depth_changed = true;
        }
    }
    if pan_changed || depth_changed {
        response.mark_changed();
    }
    response.widget_info(|| WidgetInfo::slider(true, f64::from(*pan), label));

    if ui.is_rect_visible(rect) {
        let p = ui.painter_at(rect);
        p.rect_filled(rect, CornerRadius::same(5), theme::INSET);
        let listener = pos2(area.center().x, area.bottom());
        // Distance arcs around the listener.
        // ? Round, not oval: one radius for both directions, a third of the area's height per
        // ? ring. The outer rings are wider than the pad is, and the painter's clip rectangle
        // ? cuts them at the sides.
        for k in 1..=3 {
            let r = k as f32 / 3.0 * area.height();
            let points: Vec<Pos2> = (0..=48)
                .map(|s| {
                    let a = std::f32::consts::PI * (1.0 + s as f32 / 48.0);
                    listener + vec2(a.cos() * r, a.sin() * r)
                })
                .collect();
            p.add(Shape::line(points, Stroke::new(1.0_f32, theme::GRID)));
        }
        p.line_segment(
            [listener, pos2(listener.x, area.top())],
            Stroke::new(1.0_f32, theme::GRID),
        );
        // The listener: a head with two ears, large enough to show around the dot.
        let head = theme::TEXT_WEAK;
        p.circle_stroke(listener, 8.5, Stroke::new(1.5_f32, head));
        for side in [-1.0_f32, 1.0] {
            p.circle_filled(listener + vec2(side * 9.5, 0.0), 2.2, head);
        }

        let dot = pos2(
            area.left() + PAN.to_pos(*pan) * area.width(),
            area.bottom() - DEPTH.to_pos(*depth) * area.height(),
        );
        let hot = response.hovered() || response.dragged() || response.has_focus();
        p.circle_filled(dot, 10.0, theme::ACCENT.gamma_multiply(0.25));
        p.circle_filled(dot, 5.5, if hot { Color32::WHITE } else { theme::ACCENT });

        let font = FontId::proportional(10.5);
        p.text(
            rect.left_top() + vec2(6.0, 4.0),
            Align2::LEFT_TOP,
            pan_text(*pan),
            font.clone(),
            theme::TEXT,
        );
        p.text(
            rect.right_top() + vec2(-6.0, 4.0),
            Align2::RIGHT_TOP,
            depth_text(*depth),
            font.clone(),
            theme::TEXT,
        );
        // Which side is which, like VoiceMeeter's "L" and "R" in the bottom corners.
        corner_labels(&p, rect, ["L", "R"], font);
    }
    (response, pan_changed, depth_changed)
}

/// Small captions in the two bottom corners of a pad.
fn corner_labels(p: &egui::Painter, rect: Rect, text: [&str; 2], font: FontId) {
    p.text(
        rect.left_bottom() + vec2(6.0, -4.0),
        Align2::LEFT_BOTTOM,
        text[0],
        font.clone(),
        theme::TEXT_WEAK,
    );
    p.text(
        rect.right_bottom() + vec2(-6.0, -4.0),
        Align2::RIGHT_BOTTOM,
        text[1],
        font,
        theme::TEXT_WEAK,
    );
}
// !SECTION: Position pad

// SECTION: Fx pads
/// Brightness: -1 = Lo (darker), +1 = Hi (brighter).
pub const BRIGHT: Spec = Spec::new(-1.0, 1.0, 0.0, "", 2);
/// Echo amount.
pub const ECHO: Spec = Spec::new(0.0, 1.0, 0.0, "", 2);
/// Modulation speed (slow to fast) and amount; the dot rests at the bottom middle.
pub const MOD_RATE: Spec = Spec::new(0.0, 1.0, 0.5, "", 2);
pub const MOD_DEPTH: Spec = Spec::new(0.0, 1.0, 0.0, "", 2);
const BRIGHT_PERCENT: Spec = Spec::new(-100.0, 100.0, 0.0, "%", 0);
const ZERO_TO_100: Spec = Spec::new(0.0, 100.0, 0.0, "%", 0);
const MOD_RATE_PERCENT: Spec = Spec::new(0.0, 100.0, 50.0, "%", 0);

/// "Lo 40", "Hi 25" or "Flat".
pub fn bright_text(v: f32) -> String {
    let p = (v * 100.0).round() as i32;
    match p {
        0 => "Flat".to_owned(),
        p if p < 0 => format!("Lo {}", -p),
        p => format!("Hi {p}"),
    }
}

/// "Dry" or "Echo 30%".
pub fn echo_text(v: f32) -> String {
    let p = (v * 100.0).round() as i32;
    if p <= 0 {
        "Dry".to_owned()
    } else {
        format!("Echo {p}%")
    }
}

/// "Feedback 20", "Plain 75" or "Mid": the left half of the modulation pad feeds the delay
/// back, the right half does not.
pub fn across_text(v: f32) -> String {
    let p = (v * 100.0).round() as i32;
    match p.cmp(&50) {
        std::cmp::Ordering::Equal => "Mid".to_owned(),
        std::cmp::Ordering::Less => format!("Feedback {}", 100 - 2 * p),
        std::cmp::Ordering::Greater => format!("Plain {}", 2 * p - 100),
    }
}

/// "Off" or "30%" (short: the panel tab above is as wide as the word MODULATION).
pub fn mod_text(v: f32) -> String {
    let p = (v * 100.0).round() as i32;
    if p <= 0 {
        "Off".to_owned()
    } else {
        format!("{p}%")
    }
}

/// What distinguishes one two-axis pad from another (the first panel, "POSITION", has its own
/// drawing in `position_pad`).
pub struct FxPad<'a> {
    /// Accessible name, and the id of the control.
    pub label: &'a str,
    /// Heading of the popup that right-click opens.
    pub title: &'a str,
    pub size: Vec2,
    pub x: Spec,
    pub y: Spec,
    /// The same ranges in percent, for the popup's boxes.
    pub x_percent: Spec,
    pub y_percent: Spec,
    /// Row captions in the popup.
    pub names: [&'a str; 2],
    /// The two values written in the top corners.
    pub readout: [String; 2],
    /// The two captions in the bottom corners ("Lo" and "Hi").
    pub corners: [&'a str; 2],
    /// Two lines in the middle, like VoiceMeeter's "fx echo" over "brightness".
    pub centre: [&'a str; 2],
    /// The guide lines behind the dot.
    pub guides: Guides,
}

impl<'a> FxPad<'a> {
    /// The VOICE panel: brightness across, echo up.
    pub fn voice(label: &'a str, title: &'a str, size: Vec2, fx: &audio_types::Intellipan) -> Self {
        Self {
            label,
            title,
            size,
            x: BRIGHT,
            y: ECHO,
            x_percent: BRIGHT_PERCENT,
            y_percent: ZERO_TO_100,
            names: ["Brightness", "Echo"],
            readout: [bright_text(fx.bright), echo_text(fx.echo)],
            corners: ["Lo", "Hi"],
            centre: ["fx echo", "brightness"],
            guides: Guides::Voice,
        }
    }

    /// The MODULATION panel, laid out like VoiceMeeter's: the dot rests at the bottom middle;
    /// along the bottom edge is a fixed comb, higher up a chorus, feedback on the left half and
    /// a fast, small wobble on the right.
    pub fn modulation(
        label: &'a str,
        title: &'a str,
        size: Vec2,
        fx: &audio_types::Intellipan,
    ) -> Self {
        Self {
            label,
            title,
            size,
            x: MOD_RATE,
            y: MOD_DEPTH,
            x_percent: MOD_RATE_PERCENT,
            y_percent: ZERO_TO_100,
            names: ["Across", "Up"],
            readout: [across_text(fx.mod_rate), mod_text(fx.mod_depth)],
            corners: ["Feedback", "Plain"],
            centre: ["fx modulation", "chorus and vibrato"],
            guides: Guides::Modulation,
        }
    }
}

/// Which guide lines a pad draws behind its dot. Both sit on round values (25, 50 and 75 % of
/// the travel), so the dot is easy to put on one; neither has a frame around it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Guides {
    /// VOICE: an arrow up the middle (echo grows upwards, brightness is neutral on it), a full
    /// solid line at half echo and shorter dashed ones at a quarter and three quarters.
    Voice,
    /// MODULATION: a line at each quarter, across and up. The middle ones are a little stronger
    /// (the dot rests where they cross, at the bottom of the vertical one).
    Modulation,
}

/// Draw the guide lines inside `area` (the dot's travel). Returns the y of the half-way line,
/// where the pad's caption sits just above.
fn draw_guides(p: &egui::Painter, area: Rect, guides: Guides) -> f32 {
    let faint = Stroke::new(1.0_f32, theme::GRID.gamma_multiply(0.7));
    let strong = Stroke::new(1.0_f32, theme::GRID);
    let at = |t: f32| area.bottom() - t * area.height();
    let dashes = |p: &egui::Painter, a: Pos2, b: Pos2, stroke: Stroke| {
        p.extend(Shape::dashed_line(&[a, b], stroke, 5.0, 4.0));
    };
    match guides {
        Guides::Voice => {
            let x = area.center().x;
            let reach = area.width() / 2.0;
            // The axis, with an arrowhead at the top.
            let (top, bottom) = (area.top() - 4.0, area.bottom() + 4.0);
            p.line_segment([pos2(x, bottom), pos2(x, top)], strong);
            for side in [-1.0_f32, 1.0] {
                p.line_segment([pos2(x, top), pos2(x + side * 4.0, top + 7.0)], strong);
            }
            // Half echo: all the way across. A quarter and three quarters: shorter, dashed,
            // the upper one the longer of the two.
            p.line_segment([pos2(x - reach, at(0.5)), pos2(x + reach, at(0.5))], strong);
            for (t, share) in [(0.75_f32, 0.8_f32), (0.25, 0.4)] {
                let half = reach * share;
                dashes(p, pos2(x - half, at(t)), pos2(x + half, at(t)), faint);
            }
        }
        Guides::Modulation => {
            for (k, t) in [0.25_f32, 0.5, 0.75].into_iter().enumerate() {
                let stroke = if k == 1 { strong } else { faint };
                let x = area.left() + t * area.width();
                p.line_segment([pos2(x, area.top()), pos2(x, area.bottom())], stroke);
                p.line_segment(
                    [pos2(area.left(), at(t)), pos2(area.right(), at(t))],
                    stroke,
                );
            }
        }
    }
    at(0.5)
}

/// `ScrollArea::show`, with the scroll position kept on whole device pixels.
///
/// ? egui scrolls by fractions of a point (smooth wheel, drags, kinetic scrolling), so the
/// ? content sat between two device pixels while moving and every 1-pixel line (grid lines,
/// ? meter gaps, borders) was smeared or vanished in turns: the picture wobbled and looked
/// ? choppy. The area is drawn from the offset stored at the end of the previous frame, so
/// ? rounding that offset is enough. The exact (fractional) position is remembered on the
/// ? side, or a slow scroll, which moves less than half a pixel a frame, would never move.
pub trait ShowSnapped {
    fn show_snapped<R>(
        self,
        ui: &mut Ui,
        add: impl FnOnce(&mut Ui) -> R,
    ) -> egui::scroll_area::ScrollAreaOutput<R>;
}

impl ShowSnapped for egui::ScrollArea {
    fn show_snapped<R>(
        self,
        ui: &mut Ui,
        add: impl FnOnce(&mut Ui) -> R,
    ) -> egui::scroll_area::ScrollAreaOutput<R> {
        let ctx = ui.ctx().clone();
        // ? Read before `show`: the scroll area uses up the wheel delta while it runs.
        let wheel = ctx.input(|i| i.smooth_scroll_delta != Vec2::ZERO);
        let mut out = self.show(ui, add);
        let ppp = ctx.pixels_per_point();
        let key = out.id.with("exact-offset");
        // (exact offset, the snapped one we stored last frame)
        let (exact, stored) = ctx
            .data(|d| d.get_temp::<(Vec2, Vec2)>(key))
            .unwrap_or((out.state.offset, out.state.offset));
        // ? A wheel step is relative: egui moved the snapped offset we left it with, so the same
        // ? move is added to the exact one. Anything else (the scroll bar's handle, which egui
        // ? places from the pointer's position, or a drag or fling) is not relative: adding it to
        // ? the exact offset counted the rounding twice, and with the mouse held still the view
        // ? jumped a pixel back and forth every frame (the whole view "vibrated" sideways). There
        // ? egui's answer is taken as it is; a drag slower than half a pixel a frame waits.
        let most = (out.content_size - out.inner_rect.size()).max(Vec2::ZERO);
        let exact = if wheel {
            exact + (out.state.offset - stored)
        } else {
            out.state.offset
        };
        // ? Both are kept inside the scrollable range, or the exact one could run past an end
        // ? and need as many wheel clicks to come back as it went over.
        let exact = exact.max(Vec2::ZERO).min(most);
        // ? A whole device pixel is not enough at a scale like 125 %: a centred label sits
        // ? exactly on a pixel boundary (x.5), and a rounding error of one millionth of a pixel
        // ? decides which way egui rounds it, differently at every scroll position. That is what
        // ? made some text nudge while the text beside it stayed (measured: a thousand text
        // ? vertices a pixel off at 125 %). A quarter of a device pixel of bias puts every such
        // ? tie on the same side, whatever the offset; a hundredth was not enough. A quarter is
        // ? as far from a tie (0.5) as from a whole pixel, and shapes egui rounds do not show it.
        const TIE_BIAS_PX: f32 = 0.25;
        let whole = |v: f32| ((v * ppp).round() + TIE_BIAS_PX) / ppp;
        // ? The far end is clamped to the last grid position that fits, not to `most` itself:
        // ? `most` is a fraction of a pixel (content and window sizes are not whole), so the view
        // ? sat between two pixels whenever it was scrolled to the end, which is where it goes
        // ? when a new column or an opened drawer is scrolled into view. The last fraction of a
        // ? pixel of the content is then out of reach, which nothing can show.
        let last = |m: f32| (((m * ppp - TIE_BIAS_PX).floor()).max(0.0) + TIE_BIAS_PX) / ppp;
        let snapped = vec2(
            whole(exact.x).min(last(most.x)),
            whole(exact.y).min(last(most.y)),
        )
        .max(Vec2::ZERO)
        .min(most);
        ctx.data_mut(|d| d.insert_temp(key, (exact, snapped)));
        if snapped != out.state.offset {
            out.state.offset = snapped;
            out.state.store(&ctx, out.id);
        }
        out
    }
}

/// How close (pixels) a drag must come to a pad's rest point to land exactly on it.
const REST_ZONE_PX: f32 = 3.5;

/// The bass box of the Modulation pad's popup, in percent of the built-in boost.
const BASS_PERCENT: Spec = Spec::new(0.0, audio_types::MOD_BASS_MAX * 100.0, 100.0, "%", 0);

/// The bass boost of the Modulation pad's right half, as the pad's popup tunes it: how much (a
/// multiple of the built-in amount, 1 = as built) and where it ends (Hz).
pub struct BassTune<'a> {
    pub gain: &'a mut f32,
    pub hz: &'a mut f32,
}

/// The "Bass freq" box of that popup.
const BASS_HZ_SPEC: Spec = Spec::new(
    audio_types::MOD_BASS_HZ_MIN,
    audio_types::MOD_BASS_HZ_MAX,
    audio_types::MOD_BASS_HZ,
    "Hz",
    0,
);

/// A pad whose dot is the pair `(x, y)`: drag, double-click to bring it back, right-click to type.
/// Returns (response, x changed, y changed).
///
/// `bass` (the Modulation pad only) adds two boxes to the popup. Moving the dot, by drag, key,
/// double-click or typed numbers, puts both back to their built-in values, so they are a fine
/// tune of the place the dot is at and never a hidden second setting. A change of `bass` alone
/// marks the response changed but sets neither flag: compare it before and after.
pub fn fx_pad(
    ui: &mut Ui,
    pad: &FxPad<'_>,
    x: &mut f32,
    y: &mut f32,
    bass: Option<BassTune<'_>>,
) -> (Response, bool, bool) {
    let (rect, mut response) = control_area(ui, pad.label, pad.size);
    let margin = vec2(10.0, 11.0);
    let area = Rect::from_min_max(rect.min + margin + vec2(0.0, 11.0), rect.max - margin);
    let mut x_changed = adjust(
        ui,
        &mut response,
        x,
        &pad.x,
        vec2(area.width(), 0.0),
        Keys::Horizontal,
    );
    let mut y_changed = adjust(
        ui,
        &mut response,
        y,
        &pad.y,
        vec2(0.0, area.height()),
        Keys::Vertical,
    );
    // * The dot settles exactly on "off" when a drag passes within a few pixels of it, so a
    // * shaky hand cannot leave a trace of the effect. It is no magnet: outside the zone nothing
    // * is pulled, and the zone is the same few pixels whatever the pad's size.
    if response.dragged_by(egui::PointerButton::Primary) {
        let off = vec2(
            (pad.x.to_pos(*x) - pad.x.to_pos(pad.x.default)) * area.width(),
            (pad.y.to_pos(*y) - pad.y.to_pos(pad.y.default)) * area.height(),
        );
        if off.length() <= REST_ZONE_PX && (*x != pad.x.default || *y != pad.y.default) {
            *x = pad.x.default;
            *y = pad.y.default;
            x_changed = true;
            y_changed = true;
        }
    }
    if response.has_focus() {
        // ? Same as the position pad: each `adjust` locks only its own arrows.
        ui.memory_mut(|m| {
            m.set_focus_lock_filter(
                response.id,
                egui::EventFilter {
                    horizontal_arrows: true,
                    vertical_arrows: true,
                    ..Default::default()
                },
            );
        });
    }

    let (mut typed_x, mut typed_y, mut typed_bass, mut typed_hz) = (None, None, None, None);
    let bass_now = bass.as_ref().map(|b| (*b.gain, *b.hz));
    controls::popup(ui, &response, pad.title, 160.0, |ui, p| {
        egui::Grid::new("fx-pad-boxes").show(ui, |ui| {
            ui.label(pad.names[0]);
            let r = controls::number_box(
                ui,
                &format!("{} of {}", pad.names[0], pad.label),
                *x * pad.x_percent.max / pad.x.max,
                &pad.x_percent,
                p.first_box(),
            );
            typed_x = r.value;
            p.close |= r.entered;
            ui.label("%");
            ui.end_row();
            ui.label(pad.names[1]);
            let r = controls::number_box(
                ui,
                &format!("{} of {}", pad.names[1], pad.label),
                *y * pad.y_percent.max / pad.y.max,
                &pad.y_percent,
                p.more_box(),
            );
            typed_y = r.value;
            p.close |= r.entered;
            ui.label("%");
            ui.end_row();
            if let Some((gain, hz)) = bass_now {
                ui.label("Bass");
                let r = controls::number_box(
                    ui,
                    &format!("Bass of {}", pad.label),
                    gain * 100.0,
                    &BASS_PERCENT,
                    p.more_box(),
                );
                typed_bass = r.value;
                p.close |= r.entered;
                ui.label("%");
                ui.end_row();
                ui.label("Bass up to");
                let r = controls::number_box(
                    ui,
                    &format!("Bass up to of {}", pad.label),
                    hz,
                    &BASS_HZ_SPEC,
                    p.more_box(),
                );
                typed_hz = r.value;
                p.close |= r.entered;
                ui.label("Hz");
                ui.end_row();
            }
        });
    });
    // ? The boxes are in percent of the whole travel; the values are in their own units.
    if let Some(v) = typed_x {
        let v = pad.x.clamp(v * pad.x.max / pad.x_percent.max);
        if v != *x {
            *x = v;
            x_changed = true;
        }
    }
    if let Some(v) = typed_y {
        let v = pad.y.clamp(v * pad.y.max / pad.y_percent.max);
        if v != *y {
            *y = v;
            y_changed = true;
        }
    }
    // ? `bass` holds the caller's own `&mut f32`s (or nothing): changing them changes their values.
    if let Some(b) = bass {
        // * The fine tune belongs to the place the dot was at; a moved dot starts from the
        // * built-in values again.
        if (x_changed || y_changed) && (*b.gain != 1.0 || *b.hz != audio_types::MOD_BASS_HZ) {
            *b.gain = 1.0;
            *b.hz = audio_types::MOD_BASS_HZ;
            response.mark_changed();
        }
        if let Some(v) = typed_bass {
            let v = (v / 100.0).clamp(0.0, audio_types::MOD_BASS_MAX);
            if v != *b.gain {
                *b.gain = v;
                response.mark_changed();
            }
        }
        if let Some(v) = typed_hz {
            let v = BASS_HZ_SPEC.clamp(v);
            if v != *b.hz {
                *b.hz = v;
                response.mark_changed();
            }
        }
    }
    if x_changed || y_changed {
        response.mark_changed();
    }
    response.widget_info(|| WidgetInfo::slider(true, f64::from(*x), pad.label));

    if ui.is_rect_visible(rect) {
        let p = ui.painter_at(rect);
        p.rect_filled(rect, CornerRadius::same(5), theme::INSET);
        let font = FontId::proportional(10.5);
        let text_bottom = draw_guides(&p, area, pad.guides);
        // Behind the dot, quiet. The two lines sit just above the middle line, so the text and
        // the line do not run over each other.
        p.text(
            pos2(area.center().x, text_bottom - 14.0),
            Align2::CENTER_CENTER,
            pad.centre[0],
            FontId::proportional(11.5),
            theme::TEXT_WEAK,
        );
        p.text(
            pos2(area.center().x, text_bottom - 1.0),
            Align2::CENTER_CENTER,
            pad.centre[1],
            FontId::proportional(10.0),
            theme::TEXT_WEAK.gamma_multiply(0.8),
        );

        let dot = pos2(
            area.left() + pad.x.to_pos(*x) * area.width(),
            area.bottom() - pad.y.to_pos(*y) * area.height(),
        );
        let hot = response.hovered() || response.dragged() || response.has_focus();
        p.circle_filled(dot, 10.0, theme::ACCENT.gamma_multiply(0.25));
        p.circle_filled(dot, 5.5, if hot { Color32::WHITE } else { theme::ACCENT });

        p.text(
            rect.left_top() + vec2(6.0, 4.0),
            Align2::LEFT_TOP,
            &pad.readout[0],
            font.clone(),
            theme::TEXT,
        );
        p.text(
            rect.right_top() + vec2(-6.0, 4.0),
            Align2::RIGHT_TOP,
            &pad.readout[1],
            font.clone(),
            theme::TEXT,
        );
        corner_labels(&p, rect, pad.corners, font);
    }
    (response, x_changed, y_changed)
}

/// The small tab in the top middle of a pad that switches to the next panel. Call it right after
/// the pad, so it is on top of it. Returns true when it was clicked.
pub fn panel_tab(ui: &mut Ui, pad: &Response, name: &str, title: &str) -> bool {
    // ? As wide as its text, so "MODULATION" is not cut and "POSITION" does not cover more of the
    // ? readouts beside it than it has to.
    let font = FontId::proportional(8.5);
    let text_w = ui
        .painter()
        .layout_no_wrap(title.to_owned(), font.clone(), theme::TEXT)
        .size()
        .x;
    let rect = Rect::from_center_size(
        pos2(pad.rect.center().x, pad.rect.top() + 9.0),
        vec2(text_w + 8.0, 13.0),
    );
    let tab = ui.interact(rect, pad.id.with("panel-tab"), Sense::click());
    self::name(&tab, WidgetType::Button, name);
    if ui.is_rect_visible(rect) {
        let p = ui.painter_at(rect);
        let fill = if tab.hovered() {
            theme::GRID
        } else {
            theme::GRID.gamma_multiply(0.5)
        };
        p.rect_filled(rect, CornerRadius::same(3), fill);
        p.text(
            rect.center(),
            Align2::CENTER_CENTER,
            title,
            font,
            theme::TEXT,
        );
    }
    tab.on_hover_text("Next panel: position, voice, modulation")
        .clicked()
}
// !SECTION: Fx pads

/// Text drawn upright-rotated (reading bottom to top), for the narrow pillar.
pub fn vertical_label(ui: &mut Ui, text: &str, height: f32) {
    let font = FontId::proportional(12.0);
    let color = ui.visuals().text_color();
    let galley = ui.painter().layout_no_wrap(text.to_owned(), font, color);
    let size = vec2(galley.size().y, height);
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    // ? A rotated galley is drawn around its top-left corner, so start at the bottom of the box
    // ? and turn it a quarter turn anticlockwise to read upwards.
    let pos = Pos2::new(rect.left(), rect.bottom().min(rect.top() + galley.size().x));
    let shape = TextShape::new(pos, galley, color).with_angle(-std::f32::consts::FRAC_PI_2);
    ui.painter().add(shape);
}

/// A small caption in the quiet colour.
pub fn caption(ui: &mut Ui, text: &str) {
    ui.label(egui::RichText::new(text).small().weak());
}

/// Centered, clipped text on a rectangle (used by the matrix cells).
pub fn cell_text(ui: &Ui, rect: Rect, text: &str, color: Color32) {
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        text,
        FontId::proportional(12.0),
        color,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fader_mapping_round_trips_and_clamps() {
        for db in [-60.0, -30.0, 0.0, 6.0, 12.0] {
            assert!((pos_to_db(db_to_pos(db)) - db).abs() < 1e-4, "{db}");
        }
        assert_eq!(pos_to_db(-1.0), FADER_MIN_DB);
        assert_eq!(pos_to_db(2.0), FADER_MAX_DB);
        assert_eq!(db_to_pos(-200.0), 0.0);
    }

    #[test]
    fn the_limiter_tag_reads_like_voicemeeter() {
        assert_eq!(limit_text(-8.0), "Lim -8");
        assert_eq!(limit_text(-7.5), "Lim -7.5");
        assert_eq!(limit_text(0.0), "Lim 0");
    }

    #[test]
    fn a_height_on_the_meter_maps_back_to_its_db() {
        let rect = Rect::from_min_size(pos2(0.0, 10.0), vec2(24.0, 300.0));
        let pad = 11.0;
        for db in [-48.0, -24.0, -8.0, 0.0, 12.0] {
            let y = scale_y(rect, pad, db);
            assert!((db_at(rect, pad, y) - db).abs() < 1e-3, "{db}");
        }
        // Above the scale is "off" (the top), below it the bottom.
        assert_eq!(db_at(rect, pad, rect.top() - 50.0), FADER_MAX_DB);
        assert_eq!(db_at(rect, pad, rect.bottom() + 50.0), FADER_MIN_DB);
    }

    #[test]
    fn meter_and_fader_share_one_scale() {
        assert_eq!(meter_fill(-120.0), 0.0);
        assert_eq!(meter_fill(FADER_MAX_DB), 1.0);
        assert_eq!(meter_fill(20.0), 1.0);
        assert_eq!(meter_fill(f32::NAN), 0.0);
        for db in [-48.0, -24.0, -6.0, 0.0] {
            assert_eq!(meter_fill(db), db_to_pos(db));
        }
    }

    #[test]
    fn gain_text_reads_naturally() {
        assert_eq!(db_text(0.0), "+0.0");
        assert_eq!(db_text(-6.04), "-6.0");
        assert_eq!(db_text(-60.0), "-inf");
    }

    #[test]
    fn the_position_readout_uses_words() {
        assert_eq!(pan_text(0.0), "Centre");
        assert_eq!(pan_text(-0.4), "Left 40");
        assert_eq!(pan_text(0.253), "Right 25");
        assert_eq!(depth_text(0.0), "Near");
        assert_eq!(depth_text(0.3), "Far 30%");
    }
}
