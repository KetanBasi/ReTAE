//! Console Strips (PLAN.md §9.2): strips on the left, buses on the right.
//!
//! Every column is made of the same fixed-height slots, so knobs and faders of strips and buses
//! line up: header, device picker, status line, position pad (strip) or summary (bus), two rows
//! of FX knobs, then the meter and fader with the routing and Mute/Solo column beside them.

use crate::console_motion::ColumnShape;
use crate::controls::{self, toggle_button};
use crate::network::{bus_sends, strip_feed, worst};
use crate::theme;
use crate::view::{
    Ctx, PILLAR_W, STRIP_W, Target, bus_hint, bus_name, bus_title, describe_sink, describe_source,
    network_name, outgoing_names,
};
use crate::widgets::ShowSnapped as _;
use crate::widgets::{self, FxPad, MeterLook};
use crate::{fx, toolbar};
use app_core::types::{Command, LinkState};
use app_core::ui_state::PadPanel;
use audio_types::{
    ChannelMode, EqBand, FixedStr, ProcessLoopbackMode, RouteSend, SinkEndpoint, SourceEndpoint,
    StripConfig, TONE_BANDS, tone_in_use,
};
use egui::{
    Align, Align2, Button, ComboBox, CornerRadius, FontId, Layout, Pos2, Rect, Response, RichText,
    Sense, Stroke, StrokeKind, Ui, UiBuilder, Vec2, WidgetType, pos2, vec2,
};

/// Everything above the meter row (header, device, status, pad, knobs) takes about this much.
const TOP_H: f32 = 316.0;
/// The meter row (meter, fader, routing, Mute / Solo / Mono) is never shorter than the pad and
/// the two knob rows together, so it always has room for its three buttons and a usable scale.
const MIN_LEVELS_H: f32 = PAD_H + 2.0 * KNOB_CELL.y + 12.0;
/// ... and never taller than this: a very tall meter is hard to read and drags the eye away.
const MAX_LEVELS_H: f32 = 360.0;
/// A column never grows past this: on a tall window the meter row stops at `MAX_LEVELS_H`.
pub const MAX_COLUMN_H: f32 = TOP_H + MAX_LEVELS_H;
/// A column never gets shorter than this; a shorter window scrolls instead.
pub const MIN_COLUMN_H: f32 = TOP_H + MIN_LEVELS_H + 11.0;
/// A column in the split layout (strips above, buses below) may be this short: the meter and
/// fader give up height first.
// ? Everything above the meter row plus the meter row's own minimum (`MIN_LEVELS_H`: the pad and
// ? the two knob rows). Below that the Mono button hangs out of the strip (test
// ? `nothing_hangs_out_of_a_column_around_the_split_height`). The 11 px is the difference
// ? between `TOP_H` and what the split layout's slimmer padding really takes; the test decides.
pub const SPLIT_MIN_H: f32 = TOP_H + MIN_LEVELS_H;
/// Space between the strip row and the bus row.
const ROW_GAP: f32 = 6.0;
/// Room inside a column.
const INNER_W: f32 = STRIP_W - 8.0;
/// Height of the strip's pad. The dot's travel area is the pad minus a 10 px margin each side
/// across and 11 px each side up plus an 11 px title band, so this makes that area 4:3:
/// (INNER_W - 20) wide and three quarters as high.
// ? A square (122 px high) was too tall in use; 4:3 keeps the MODULATION panel's two directions
// ? readable and costs 35 px over the old flat pad instead of 65.
const PAD_H: f32 = (INNER_W - 20.0) * 0.75 + 33.0;
const STATUS_H: f32 = 17.0;
const KNOB_D: f32 = 32.0;
const KNOB_CELL: Vec2 = Vec2::new(46.0, 55.0);
/// The narrowest a meter is drawn (the two-column routing layout leaves 28 px).
const METER_W: f32 = 26.0;
const SCALE_W: f32 = 17.0;
/// Routing, Mute and Solo buttons.
const SIDE_W: f32 = 48.0;
/// Routing buttons when there are so many buses that they need two columns.
const NARROW_ROUTE_W: f32 = 34.0;
const ROUTE_H: f32 = 20.0;
/// The three buttons at the bottom of the side column (22 px each, 4 px apart).
const FOOT_H: f32 = 74.0;

// SECTION: The console
/// Draw all strips, the "+" columns and the buses. The open inspector (if any) sits right
/// after its strip or bus, so it reads as attached to it.
pub fn console(ui: &mut Ui, cx: &mut Ctx<'_>) {
    crate::console_motion::step(ui, cx);
    // ? Leave room for the horizontal scroll bar, or it would force a vertical one too.
    let bar = ui.spacing().scroll.allocated_width();
    let avail = ui.available_height();
    // * Tall window: strips on top, buses below, each row scrolling sideways on its own, so
    // * sixteen of each fit without hunting. A shorter one keeps the single row.
    let split = !cx.narrow && avail >= 2.0 * (SPLIT_MIN_H + bar) + ROW_GAP;
    if split {
        let row_h = ((avail - ROW_GAP) / 2.0).floor();
        let width = ui.available_width();
        ui.allocate_ui(vec2(width, row_h), |ui| {
            egui::ScrollArea::horizontal()
                .id_salt("console-strips")
                .auto_shrink([false, false])
                .show_snapped(ui, |ui| {
                    ui.horizontal_top(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        strips_part(ui, cx, (row_h - bar).min(MAX_COLUMN_H));
                    });
                });
        });
        ui.add_space(ROW_GAP);
        ui.allocate_ui(vec2(width, row_h), |ui| {
            egui::ScrollArea::horizontal()
                .id_salt("console-buses")
                .auto_shrink([false, false])
                .show_snapped(ui, |ui| {
                    ui.horizontal_top(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        buses_part(ui, cx, (row_h - bar).min(MAX_COLUMN_H));
                    });
                });
        });
        return;
    }
    let height = (avail - bar).clamp(MIN_COLUMN_H, MAX_COLUMN_H);
    // * Columns stop growing at `MAX_COLUMN_H`. A window taller than that holds a small routing
    // * overview in the spare height, so there is no blank band under the console.
    let spare = (avail - bar - height).max(0.0).floor();
    egui::ScrollArea::both()
        .id_salt("console")
        .auto_shrink([false, false])
        .show_snapped(ui, |ui| {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                strips_part(ui, cx, height);
                ui.add_space(4.0);
                // ? Not `ui.separator()`: in a row it stretches over the whole window height, which
                // ? would push the overview below it to the bottom edge.
                let (line, _) = ui.allocate_exact_size(vec2(1.0, height), Sense::hover());
                ui.painter().line_segment(
                    [line.center_top(), line.center_bottom()],
                    ui.visuals().widgets.noninteractive.bg_stroke,
                );
                ui.add_space(4.0);
                buses_part(ui, cx, height);
            });
            if spare >= crate::matrix::OVERVIEW_MIN_H + 8.0 {
                ui.add_space(8.0);
                crate::matrix::overview(ui, cx, spare - 8.0);
            }
        });
}

/// A column that was just added scrolls into view. When "+" would be left behind or cut off,
/// the view moves so "+" ends at the right edge, as if the column had been put in front of it.
fn reveal_added(ui: &Ui, cx: &mut Ctx<'_>, t: Target, column: Rect, plus: Option<Rect>) {
    if cx.view.scroll_to != Some(t) {
        return;
    }
    // ? Kept until the column has grown to its size: it starts with no width, and the room it
    // ? will take only exists once it is there, so the view follows it while it opens.
    let grow = (STRIP_W - column.width()).max(0.0);
    if grow < 0.5 {
        cx.view.scroll_to = None;
    }
    let view = ui.clip_rect();
    // ? The y range is the view's own, so a two-axis scroll area never scrolls up or down.
    let band = |r: Rect| Rect::from_x_y_ranges(r.x_range(), view.y_range());
    let mut wanted = plus.map_or(column, |p| column.union(p));
    // ? "+" is pushed along by what the column has still to grow.
    wanted.max.x += grow;
    if view.contains_rect(band(wanted)) {
        return;
    }
    // * The right edge of what is wanted goes to the right edge of the view: "+" when it follows
    // * the column, else the column at its full width.
    let mut end = plus.unwrap_or(column);
    if plus.is_some() {
        end = end.translate(vec2(grow, 0.0));
    } else {
        end.max.x += grow;
    }
    ui.scroll_to_rect(band(end).expand2(vec2(4.0, 0.0)), Some(Align::RIGHT));
}

/// The inspector after its column, while it is open, opening or closing.
fn drawer_part(ui: &mut Ui, cx: &mut Ctx<'_>, t: Target, column: Rect, height: f32) {
    if cx.narrow {
        return;
    }
    let Some(width) = cx.view.motion.drawer_width(t) else {
        return;
    };
    let drawer = crate::inspector::drawer_shown(ui, cx, t, height, Some(width));
    // ? Ask for the room of the whole drawer, not of the part that is open so far.
    let full = Rect::from_min_size(drawer.min, vec2(crate::inspector::DRAWER_W, height));
    reveal_drawer(ui, cx, t, column.union(full));
}

/// A drawer that was just opened scrolls into view with its column, the same way an added column
/// does: the view moves only as far as it must, and not at all when everything is in sight.
fn reveal_drawer(ui: &Ui, cx: &mut Ctx<'_>, t: Target, wanted: Rect) {
    if cx.view.reveal_drawer != Some(t) {
        return;
    }
    // ? Kept until the drawer is all the way out: the room it will need only exists then, so the
    // ? view follows it while it unrolls.
    if cx.view.motion.drawer_open(t) || cx.view.drawer != Some(t) {
        cx.view.reveal_drawer = None;
    }
    let view = ui.clip_rect();
    let band = Rect::from_x_y_ranges(wanted.x_range(), view.y_range());
    if !view.contains_rect(band) {
        ui.scroll_to_rect(band.expand2(vec2(4.0, 0.0)), None);
    }
}

fn strips_part(ui: &mut Ui, cx: &mut Ctx<'_>, height: f32) {
    let mut visible = cx.visible_strips();
    // ? A column that was just deleted is already hidden but still slides shut.
    if let Some(Target::Strip(i)) = cx.view.motion.removing {
        visible.push(usize::from(i));
        visible.sort_unstable();
        visible.dedup();
    }
    let mut last_column = None;
    let mut added = None;
    for i in visible {
        let t = Target::Strip(i as u8);
        let rect = strip_column(ui, cx, i, height);
        last_column = Some(rect);
        if cx.view.scroll_to == Some(t) {
            added = Some((i, rect));
        }
        drawer_part(ui, cx, t, rect, height);
    }
    let mut plus = None;
    if cx.can_add_strip() {
        let b = ui.add_sized([22.0, 22.0], Button::new("+"));
        widgets::name(&b, WidgetType::Button, "Show another strip");
        plus = Some(b.rect);
        if b.on_hover_text("Show another strip").clicked() {
            cx.add_strip();
        }
    }
    if let Some((i, rect)) = added {
        // ? "+" only follows the new column when it is the last one; a strip that fills a gap
        // ? in the middle just needs to be seen.
        let appended = last_column == Some(rect);
        reveal_added(
            ui,
            cx,
            Target::Strip(i as u8),
            rect,
            plus.filter(|_| appended),
        );
    }
}

fn buses_part(ui: &mut Ui, cx: &mut Ctx<'_>, height: f32) {
    let mut visible = cx.visible_buses();
    if let Some(Target::Bus(i)) = cx.view.motion.removing {
        visible.push(usize::from(i));
        visible.sort_unstable();
        visible.dedup();
    }
    let mut last_column = None;
    let mut added = None;
    for i in visible {
        let t = Target::Bus(i as u8);
        let rect = bus_column(ui, cx, i, height);
        last_column = Some(rect);
        if cx.view.scroll_to == Some(t) {
            added = Some((i, rect));
        }
        drawer_part(ui, cx, t, rect, height);
    }
    let mut plus = None;
    if cx.can_add_bus() {
        let b = ui.add_sized([22.0, 22.0], Button::new("+"));
        widgets::name(&b, WidgetType::Button, "Show another bus");
        plus = Some(b.rect);
        if b.on_hover_text("Show another bus").clicked() {
            cx.add_bus();
        }
    }
    if let Some((i, rect)) = added {
        let appended = last_column == Some(rect);
        reveal_added(
            ui,
            cx,
            Target::Bus(i as u8),
            rect,
            plus.filter(|_| appended),
        );
    }
}
// !SECTION: The console

/// Allocate a column of exactly `w` x `height`, give it an accessible name (the tests measure it),
/// paint its background and return the child `Ui` to fill it.
fn column(
    ui: &mut Ui,
    shape: ColumnShape,
    height: f32,
    name: &str,
    fill: egui::Color32,
) -> (Ui, Rect) {
    let w = shape.laid;
    let (rect, resp) = ui.allocate_exact_size(vec2(shape.shown, height), Sense::hover());
    widgets::name(&resp, WidgetType::Other, name);
    ui.painter().rect(
        rect,
        CornerRadius::same(6),
        fill,
        Stroke::new(1.0_f32, theme::GRID),
        StrokeKind::Inside,
    );
    // ? While a column slides, its content is laid out at the full width and cut off at the
    // ? part that is shown, so it unrolls instead of squeezing.
    let laid = Rect::from_min_size(rect.min, vec2(w, height));
    let mut child = ui.new_child(
        UiBuilder::new()
            .id_salt(name)
            .max_rect(laid.shrink2(vec2(if w > PILLAR_W + 1.0 { 4.0 } else { 2.0 }, 4.0)))
            .layout(Layout::top_down(Align::Center)),
    );
    child.set_clip_rect(rect.intersect(ui.clip_rect()));
    child.spacing_mut().item_spacing = vec2(2.0, 3.0);
    child.spacing_mut().button_padding = vec2(3.0, 1.0);
    (child, rect)
}

/// A child `Ui` that fills exactly `rect`.
fn slot(ui: &mut Ui, rect: Rect, salt: &str, layout: Layout) -> Ui {
    let mut child = ui.new_child(UiBuilder::new().id_salt(salt).max_rect(rect).layout(layout));
    child.spacing_mut().item_spacing = vec2(2.0, 3.0);
    child
}

// SECTION: Header
fn header(ui: &mut Ui, cx: &mut Ctx<'_>, t: Target, title: &str) {
    let (kind, i, n) = match t {
        Target::Strip(i) => ("strip", usize::from(i), usize::from(i) + 1),
        Target::Bus(i) => ("bus", usize::from(i), usize::from(i) + 1),
    };
    let (row, _) = ui.allocate_exact_size(vec2(INNER_W, 20.0), Sense::hover());
    let left = Rect::from_min_size(row.min, vec2(18.0, 20.0));
    let right = Rect::from_min_size(pos2(row.max.x - 20.0, row.min.y), vec2(20.0, 20.0));
    let middle = Rect::from_min_max(
        pos2(left.max.x + 2.0, row.min.y),
        pos2(right.min.x - 2.0, row.max.y),
    );

    let c = ui.put(
        left,
        Button::new(theme::icon::CARET_DOUBLE_LEFT).frame(false),
    );
    widgets::name(&c, WidgetType::Button, format!("Collapse {kind} {n}"));
    if c.on_hover_text("Fold into a narrow pillar").clicked() {
        match t {
            Target::Strip(_) => cx.toggle_strip_collapsed(i),
            Target::Bus(_) => cx.toggle_bus_collapsed(i),
        }
    }
    let label = egui::Label::new(RichText::new(title).strong().size(13.5))
        .truncate()
        .selectable(false)
        .sense(Sense::click());
    let name = ui.put(middle, label);
    widgets::name(&name, WidgetType::Button, format!("Name of {kind} {n}"));
    if name.secondary_clicked() || name.double_clicked() {
        cx.toggle_drawer(t);
    }
    let more = ui.put(
        right,
        Button::new(theme::icon::GEAR)
            .frame(false)
            .selected(cx.view.drawer == Some(t)),
    );
    widgets::name(
        &more,
        WidgetType::Button,
        format!("Open inspector {kind} {n}"),
    );
    if more
        .on_hover_text("Name, channels and every effect setting")
        .clicked()
    {
        cx.toggle_drawer(t);
    }
}

/// A one-line, quiet button used in the status slot.
fn network_button(ui: &mut Ui, text: &str, color: egui::Color32, width: f32) -> Response {
    ui.add(
        Button::new(RichText::new(text).size(11.0).color(color))
            .min_size(vec2(width, STATUS_H))
            .fill(theme::INSET)
            .truncate(),
    )
}

fn status_slot(ui: &mut Ui, add: impl FnOnce(&mut Ui)) {
    let (rect, _) = ui.allocate_exact_size(vec2(INNER_W, STATUS_H), Sense::hover());
    let mut child = slot(ui, rect, "status", Layout::top_down(Align::Center));
    child.spacing_mut().interact_size.y = STATUS_H;
    child.spacing_mut().button_padding = vec2(3.0, 0.0);
    add(&mut child);
}

fn strip_status(ui: &mut Ui, cx: &mut Ctx<'_>, i: usize) {
    let n = i + 1;
    status_slot(ui, |ui| {
        if let Some((stream, status)) = strip_feed(cx, i) {
            let text = format!("Net: {stream} >");
            let r = network_button(ui, &text, status.tone.color(), INNER_W);
            widgets::name(
                &r,
                WidgetType::Button,
                format!("Open network view for strip {n}"),
            );
            let tip = format!(
                "A network stream feeds this strip instead of the source above.\n{}\nClick to \
                 open the Network view.",
                status.text
            );
            if r.on_hover_text(tip).clicked() {
                cx.open_network();
            }
        } else {
            link_line(ui, &cx.snap.strips[i].link);
        }
    });
}

fn bus_status(ui: &mut Ui, cx: &mut Ctx<'_>, i: usize) {
    let n = i + 1;
    status_slot(ui, |ui| {
        let bus = &cx.snap.buses[i];
        let sends = bus_sends(cx.snap, i);
        if let Some(e) = &bus.record_error {
            ui.add(egui::Label::new(RichText::new(e).small().color(theme::BAD)).truncate())
                .on_hover_text(format!("Recording failed: {e}"));
        } else if let Some((first, _)) = sends.first() {
            let more = if sends.len() > 1 {
                format!(" +{}", sends.len() - 1)
            } else {
                String::new()
            };
            let text = format!("Net: {first}{more} >");
            let color = worst(&sends).color();
            // ? The bus's own device is a second thing that can be wrong: a stream that sends
            // ? happily must not hide it, so a failed device keeps its mark beside the button.
            let r = ui
                .horizontal(|ui| {
                    let mut width = INNER_W;
                    if matches!(bus.link, LinkState::Failed(_)) {
                        link_line(ui, &bus.link);
                        width = ui.available_width();
                    }
                    network_button(ui, &text, color, width)
                })
                .inner;
            widgets::name(
                &r,
                WidgetType::Button,
                format!("Open network view for bus {n}"),
            );
            let states: Vec<String> = sends
                .iter()
                .map(|(name, s)| format!("{name}: {}", s.text))
                .collect();
            let tip = format!(
                "This bus is sent over the network.\n{}\nClick to open the Network view.",
                states.join("\n")
            );
            if r.on_hover_text(tip).clicked() {
                cx.open_network();
            }
        } else {
            link_line(ui, &bus.link);
        }
    });
}
// !SECTION: Header

// SECTION: FX knobs
/// A knob with its caption above and its value below. `text` is asked for the value *after* the
/// gesture of this frame, so the number never lags behind the pointer.
#[allow(clippy::too_many_arguments)]
fn knob_cell(
    ui: &mut Ui,
    caption: &str,
    name: &str,
    value: &mut f32,
    spec: &controls::Spec,
    active: bool,
    text: impl FnOnce(f32, bool) -> String,
) -> Response {
    let (cell, _) = ui.allocate_exact_size(KNOB_CELL, Sense::hover());
    ui.painter().text(
        pos2(cell.center().x, cell.top()),
        Align2::CENTER_TOP,
        caption,
        FontId::proportional(10.5),
        theme::TEXT_WEAK,
    );
    let knob_rect = Rect::from_min_size(
        pos2(cell.center().x - KNOB_D / 2.0, cell.top() + 12.0),
        Vec2::splat(KNOB_D),
    );
    let mut child = slot(ui, knob_rect, name, Layout::top_down(Align::Center));
    let r = widgets::knob(&mut child, name, value, spec, KNOB_D, active);
    ui.painter().text(
        pos2(cell.center().x, cell.bottom()),
        Align2::CENTER_BOTTOM,
        text(*value, r.changed()),
        FontId::proportional(10.5),
        if active || r.changed() {
            theme::TEXT
        } else {
            theme::TEXT_WEAK
        },
    );
    r
}

/// The EQ button in the third knob position: a left click is the master switch of the whole
/// equaliser (nothing is reset, off only bypasses it), a right click opens the full EQ view.
/// Returns true when the switch was flipped (`eq_on` is already changed).
fn eq_cell(
    ui: &mut Ui,
    cx: &mut Ctx<'_>,
    t: Target,
    eq: &[EqBand],
    tone: &[EqBand; TONE_BANDS],
    eq_on: &mut bool,
) -> bool {
    let (kind, n) = match t {
        Target::Strip(i) => ("strip", usize::from(i) + 1),
        Target::Bus(i) => ("bus", usize::from(i) + 1),
    };
    // ? While the three knobs are turned they replace the 12 bands, so the button counts them.
    let tone_on = tone_in_use(tone);
    let on = if tone_on {
        tone.iter().filter(|b| b.is_audible()).count()
    } else {
        eq.iter().filter(|b| b.enabled).count()
    };
    let (cell, _) = ui.allocate_exact_size(KNOB_CELL, Sense::hover());
    let rect = Rect::from_min_size(
        pos2(cell.center().x - 20.0, cell.top() + 12.0),
        vec2(40.0, KNOB_D),
    );
    // ? The switch alone decides the look: blue and filled while the equaliser is on (even
    // ? flat: it is running), plain white-ish while it is off, whatever bands are stored.
    let lit = *eq_on;
    let text = RichText::new("EQ")
        .strong()
        .color(if lit { theme::ACCENT } else { theme::TEXT });
    let mut button = Button::new(text).stroke(Stroke::new(
        if lit { 1.5_f32 } else { 1.0_f32 },
        if lit { theme::ACCENT } else { theme::OUTLINE },
    ));
    if lit {
        button = button.fill(theme::ACCENT.gamma_multiply(0.18));
    }
    let r = ui.put(rect, button);
    widgets::name(&r, WidgetType::Button, format!("EQ {kind} {n}"));
    ui.painter().text(
        pos2(cell.center().x, cell.bottom()),
        Align2::CENTER_BOTTOM,
        if !*eq_on {
            "off".to_owned()
        } else if tone_on {
            "knobs".to_owned()
        } else if on > 0 {
            format!("{on} on")
        } else {
            "flat".to_owned()
        },
        FontId::proportional(10.5),
        theme::TEXT_WEAK,
    );
    let r = r.on_hover_text("Click: equaliser on / off (settings are kept). Right-click: open it");
    if r.secondary_clicked() {
        cx.open_eq(t);
    }
    if r.clicked() {
        *eq_on = !*eq_on;
        return true;
    }
    false
}

/// Bass, Mid and Treble. They are their own three bands (`tone`, not the 12 of `eq`): while any
/// is turned, the three replace the 12-band equaliser, which waits untouched. Returns true when
/// one changed.
fn tone_knobs(ui: &mut Ui, who: &str, tone: &mut [EqBand; TONE_BANDS]) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        for (slot_index, (name, band)) in fx::TONE_NAMES.iter().zip(tone.iter_mut()).enumerate() {
            let label = format!("{name} {who}");
            let mut v = fx::tone_knob_value(band);
            let before = *band;
            let adjustable = band.kind.has_gain();
            let r = knob_cell(
                ui,
                name,
                &label,
                &mut v,
                &fx::TONE_KNOB,
                band.enabled,
                |v, moved| {
                    if moved && adjustable {
                        let mut b = before;
                        fx::set_band_gain(&mut b, v);
                        fx::tone_text(&b)
                    } else {
                        fx::tone_text(&before)
                    }
                },
            );
            if r.changed() && adjustable {
                fx::set_band_gain(band, v);
                changed = true;
            }
            controls::popup(ui, &r, &label, 250.0, |ui, p| {
                changed |= fx::band_popup(ui, p, name, who, band, slot_index);
            });
            r.on_hover_text(format!(
                "{name}: drag up or down, double-click to reset, right-click for every setting.\n\
                 While a knob is turned, the three knobs replace the 12-band equaliser \
                 (which is kept, not deleted)."
            ));
        }
    });
    changed
}

fn strip_knobs(ui: &mut Ui, cx: &mut Ctx<'_>, i: usize) {
    let n = i + 1;
    let who = format!("strip {n}");
    let mut dsp = cx.snap.strips[i].config.dsp;
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;

        let label = format!("Gate {who}");
        let mut v = fx::gate_knob_value(&dsp.gate);
        let before = dsp.gate;
        let r = knob_cell(
            ui,
            "Gate",
            &label,
            &mut v,
            &fx::GATE_KNOB,
            dsp.gate.enabled,
            |v, moved| {
                let mut g = before;
                if moved {
                    fx::set_gate_knob(&mut g, v);
                }
                fx::gate_text(&g)
            },
        );
        if r.changed() {
            fx::set_gate_knob(&mut dsp.gate, v);
            changed = true;
        }
        controls::popup(ui, &r, &label, 250.0, |ui, p| {
            changed |= fx::gate_popup(ui, p, &who, &mut dsp.gate);
        });
        r.on_hover_text(
            "Noise gate: silences the strip below the threshold. Right-click for more.",
        );

        let label = format!("Comp {who}");
        let mut v = fx::comp_knob_value(&dsp.comp);
        let before = dsp.comp;
        let r = knob_cell(
            ui,
            "Comp",
            &label,
            &mut v,
            &fx::COMP_KNOB,
            dsp.comp.enabled,
            |v, moved| {
                let mut c = before;
                if moved {
                    fx::set_comp_knob(&mut c, v);
                }
                fx::comp_text(&c)
            },
        );
        if r.changed() {
            fx::set_comp_knob(&mut dsp.comp, v);
            changed = true;
        }
        controls::popup(ui, &r, &label, 250.0, |ui, p| {
            changed |= fx::comp_popup(ui, p, &who, &mut dsp.comp);
        });
        r.on_hover_text("Compressor: turn up to even out loud and quiet. Right-click for more.");

        changed |= eq_cell(
            ui,
            cx,
            Target::Strip(i as u8),
            &dsp.eq,
            &dsp.tone,
            &mut dsp.eq_on,
        );
    });
    if tone_knobs(ui, &who, &mut dsp.tone) {
        // ? Turning Bass, Mid or Treble while the equaliser is off would be silent, so it
        // ? switches the equaliser on.
        dsp.eq_on = true;
        changed = true;
    }
    if changed {
        cx.out.send(Command::StripDsp {
            strip: i as u8,
            dsp,
        });
    }
}

fn bus_knobs(ui: &mut Ui, cx: &mut Ctx<'_>, i: usize) {
    let n = i + 1;
    let eq = cx.snap.buses[i].config.eq;
    let mut tone = cx.snap.buses[i].config.tone;
    let mut eq_on = cx.snap.buses[i].config.eq_on;
    let mut flipped = false;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        // Buses have no gate or compressor; the EQ button stays where it is on a strip.
        ui.allocate_exact_size(KNOB_CELL, Sense::hover());
        ui.allocate_exact_size(KNOB_CELL, Sense::hover());
        flipped = eq_cell(ui, cx, Target::Bus(i as u8), &eq, &tone, &mut eq_on);
    });
    if flipped {
        cx.out.send(Command::BusEqOn {
            bus: i as u8,
            on: eq_on,
        });
    }
    if tone_knobs(ui, &format!("bus {n}"), &mut tone) {
        cx.out.send(Command::BusEq {
            bus: i as u8,
            eq,
            tone,
        });
        // ? As on a strip: a knob turned while the equaliser is off switches it on.
        if !eq_on && !flipped {
            cx.out.send(Command::BusEqOn {
                bus: i as u8,
                on: true,
            });
        }
    }
}
// !SECTION: FX knobs

// SECTION: Meter, fader and the side column
/// Which column's meter and fader to draw.
struct Level {
    t: Target,
    gain_db: f32,
    channels: u8,
    mute: bool,
}

fn meter_look<'a>(
    cx: &'a Ctx<'_>,
    t: Target,
    channels: u8,
    gain_db: Option<f32>,
    holds: &'a dyn Fn(usize) -> Option<f32>,
) -> MeterLook<'a> {
    let (levels, clip) = match t {
        Target::Strip(i) => (
            cx.strip_levels(usize::from(i)),
            cx.strip_hold.clipped(usize::from(i)),
        ),
        Target::Bus(i) => (
            cx.bus_levels(usize::from(i)),
            cx.bus_hold.clipped(usize::from(i)),
        ),
    };
    MeterLook {
        levels: levels.map(|l| (&l.peak_db, &l.rms_db)),
        holds,
        clip,
        channels: usize::from(channels),
        gain_db,
        limit_db: match t {
            Target::Strip(i) => strip_limit(cx, usize::from(i)),
            Target::Bus(_) => None,
        },
    }
}

/// The ceiling of strip `i`'s limiter, or None while it is off.
fn strip_limit(cx: &Ctx<'_>, i: usize) -> Option<f32> {
    let l = cx.snap.strips[i].config.dsp.limit_db;
    (l < audio_types::LIMIT_OFF_DB).then_some(l)
}

fn held(cx: &Ctx<'_>, t: Target, channel: usize) -> Option<f32> {
    if !cx.peak_hold_on() {
        return None;
    }
    match t {
        Target::Strip(i) => cx.strip_hold.db(usize::from(i), channel),
        Target::Bus(i) => cx.bus_hold.db(usize::from(i), channel),
    }
}

/// The scale, the meter and the fader, side by side with one dB scale, in `size`.
fn meter_and_fader(ui: &mut Ui, cx: &mut Ctx<'_>, l: &Level, height: f32, scale: bool) {
    let (kind, i, n) = match l.t {
        Target::Strip(i) => ("strip", i, usize::from(i) + 1),
        Target::Bus(i) => ("bus", i, usize::from(i) + 1),
    };
    let grab = cx.grab();
    let pad = grab / 2.0;
    let mut gain = l.gain_db;
    // ? The meter takes what the fader and the scale leave of the row (2 px between neighbours),
    // ? so it is as wide as it can be: wide enough for the limiter's "Lim" over its value.
    let meter_w =
        (ui.available_width() - widgets::FADER_W - if scale { SCALE_W + 4.0 } else { 2.0 })
            .clamp(METER_W, 34.0);
    let (scale_rect, _) = ui.allocate_exact_size(
        vec2(if scale { SCALE_W } else { 0.0 }, height),
        Sense::hover(),
    );
    if scale {
        widgets::scale_labels(ui, scale_rect, pad);
    }
    let meter_rect;
    {
        // ? The closure borrows `cx` immutably; this block ends that borrow before the fader
        // ? below needs `cx` mutably to send.
        let holds = |ch: usize| held(cx, l.t, ch);
        let look = meter_look(cx, l.t, l.channels, Some(gain), &holds);
        let meter = widgets::meter(
            ui,
            &format!("Level {kind} {n}"),
            &look,
            vec2(meter_w, height),
            pad,
        );
        meter_rect = meter.rect;
    }
    // * Drag down on a strip's meter to set its limiter (VoiceMeeter's "Lim -8"). The gesture
    // * sits on top of the meter's own (hover-only) response.
    if let Target::Strip(s) = l.t {
        limiter_control(ui, cx, s, meter_rect, pad);
    }
    let title = format!("Gain of {kind} {n}");
    let f = widgets::fader(
        ui,
        &format!("Fader {kind} {n}"),
        &title,
        &mut gain,
        height,
        grab,
        l.mute,
    );
    if f.changed() {
        cx.out.send(match l.t {
            Target::Strip(_) => Command::StripGain {
                strip: i,
                gain_db: gain,
            },
            Target::Bus(_) => Command::BusGain {
                bus: i,
                gain_db: gain,
            },
        });
    }
}

/// The limiter of strip `s`: a drag area over its meter. Drag to set the ceiling, double-click to
/// switch it off, right-click to type it. A ceiling at or above `LIMIT_OFF_DB` means off.
fn limiter_control(ui: &mut Ui, cx: &mut Ctx<'_>, s: u8, rect: Rect, pad: f32) {
    let n = usize::from(s) + 1;
    let label = format!("Limiter strip {n}");
    let mut current = cx.snap.strips[usize::from(s)].config.dsp.limit_db;
    let mut r = ui.interact(rect, egui::Id::new(("limiter", n)), Sense::click_and_drag());
    r.widget_info(|| egui::WidgetInfo::slider(true, f64::from(current), &label));
    let mut new = widgets::limiter_gesture(&r, rect, pad, current);
    // ? The right-click box edits a copy; typing 12 (or more) means off.
    const SPEC: controls::Spec = controls::Spec::new(
        audio_types::LIMIT_MIN_DB,
        audio_types::LIMIT_OFF_DB,
        audio_types::LIMIT_OFF_DB,
        "dB",
        1,
    );
    let mut typed = current;
    if controls::type_on_right_click(
        ui,
        &mut r,
        &label,
        &format!("Limiter of strip {n} (12 = off)"),
        &mut typed,
        &SPEC,
    ) {
        new = Some(typed);
    }
    let tip = if current < audio_types::LIMIT_OFF_DB {
        format!(
            "Limiter at {current:.1} dB: nothing gets louder than that. Drag to move it, \
             double-click to switch it off, right-click to type it."
        )
    } else {
        "Limiter off. Drag down from the top of the meter to set a ceiling, right-click to \
         type it."
            .to_owned()
    };
    r.on_hover_text(tip);
    if let Some(db) = new {
        current = db;
        let mut dsp = cx.snap.strips[usize::from(s)].config.dsp;
        dsp.limit_db = current;
        cx.out.send(Command::StripDsp { strip: s, dsp });
    }
}

/// How many columns the routing buttons need in `height`.
fn route_columns(buses: usize, height: f32) -> usize {
    if buses as f32 * (ROUTE_H + 3.0) <= height {
        1
    } else {
        2
    }
}

/// The popup of a send: the level as a number first, then the knob and pre-fader. Used by the
/// routing buttons and the matrix cells. Returns true when `send` changed.
pub(crate) fn send_popup(
    ui: &mut Ui,
    p: &mut controls::PopupState,
    strip: usize,
    bus: usize,
    send: &mut RouteSend,
) -> bool {
    let (n, b) = (strip + 1, bus + 1);
    let level_before = send.gain_db;
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.label("Level");
        let r = controls::number_box(
            ui,
            &format!("Value of send strip {n} to bus {b}"),
            send.gain_db,
            &widgets::GAIN,
            p.first_box(),
        );
        ui.label("dB");
        if let Some(v) = r.value {
            changed |= v != send.gain_db;
            send.gain_db = v;
        }
        p.close |= r.entered;
    });
    ui.horizontal(|ui| {
        let mut gain = send.gain_db;
        let k = widgets::knob(
            ui,
            &format!("Send gain strip {n} to bus {b}"),
            &mut gain,
            &widgets::GAIN,
            40.0,
            send.enabled,
        );
        if k.changed() {
            send.gain_db = gain;
            changed = true;
        }
        ui.vertical(|ui| {
            ui.label(format!("{} dB", widgets::db_text(send.gain_db)));
            let t = ui.checkbox(&mut send.pre_fader, "Pre-fader");
            widgets::name(
                &t,
                WidgetType::Checkbox,
                format!("Pre-fader strip {n} to bus {b}"),
            );
            changed |= t.changed();
        });
    });
    // Setting a level means wanting to hear it: the send is switched on.
    if send.gain_db != level_before {
        send.enabled = true;
    }
    changed
}

fn routing_button(ui: &mut Ui, cx: &mut Ctx<'_>, i: usize, b: usize, width: f32) {
    let n = i + 1;
    let send = cx.snap.strips[i].config.sends[b];
    let text = bus_name(cx.snap, b);
    let r = ui.add(toggle_button(
        &text,
        send.enabled,
        theme::ROUTE_ON,
        vec2(width, ROUTE_H),
    ));
    widgets::name(
        &r,
        WidgetType::Button,
        format!("Route strip {n} to bus {}", b + 1),
    );
    // A dot: this send is not at the plain 0 dB after-fader setting.
    if send.gain_db != 0.0 || send.pre_fader {
        ui.painter()
            .circle_filled(r.rect.right_top() + vec2(-4.0, 4.0), 2.5, theme::GAIN_MARK);
    }
    if r.clicked() {
        cx.out.send(Command::Route {
            strip: i as u8,
            bus: b as u8,
            send: RouteSend {
                enabled: !send.enabled,
                ..send
            },
        });
    }
    let mut edited = send;
    let mut changed = false;
    controls::popup(ui, &r, &format!("Send to {text}"), 170.0, |ui, p| {
        changed = send_popup(ui, p, i, b, &mut edited);
    });
    if changed {
        cx.out.send(Command::Route {
            strip: i as u8,
            bus: b as u8,
            send: edited,
        });
    }
    r.on_hover_text(format!(
        "{}\nSend level {} dB{}. Right-click to change.",
        bus_hint(cx.snap, cx.devices, b),
        widgets::db_text(send.gain_db),
        if send.pre_fader { ", pre-fader" } else { "" },
    ));
}

/// The Mono button: one click gives mono, the next swaps left and right, the third is back to
/// stereo. Returns the new mode when it was clicked.
pub(crate) fn mono_button(
    ui: &mut Ui,
    name: &str,
    mode: ChannelMode,
    size: Vec2,
) -> Option<ChannelMode> {
    let text = match mode {
        ChannelMode::Swap => "R / L",
        _ => "Mono",
    };
    let r = ui.add(toggle_button(
        text,
        mode != ChannelMode::Stereo,
        theme::MONO,
        size,
    ));
    widgets::name(&r, WidgetType::Button, name);
    let tip = match mode {
        ChannelMode::Stereo => "Stereo. Click: mix left and right into one (mono)",
        ChannelMode::Mono => "Mono: left and right are the same. Click: swap left and right",
        ChannelMode::Swap => "Left and right swapped. Click: back to stereo",
    };
    r.on_hover_text(tip).clicked().then(|| mode.next())
}

/// The three buttons at the foot of the side column.
fn foot(ui: &mut Ui, rect: Rect, add: impl FnOnce(&mut Ui)) {
    let foot = Rect::from_min_max(pos2(rect.min.x, rect.max.y - FOOT_H), rect.max);
    let mut child = slot(ui, foot, "foot", Layout::top_down(Align::Center));
    child.spacing_mut().item_spacing.y = 4.0;
    add(&mut child);
}

fn strip_levels_row(ui: &mut Ui, cx: &mut Ctx<'_>, i: usize) {
    let n = i + 1;
    let cfg = cx.snap.strips[i].config;
    let height = ui.available_height().max(MIN_LEVELS_H);
    let (row, _) = ui.allocate_exact_size(vec2(INNER_W, height), Sense::hover());
    // ? A deleted bus has no button: only the buses that are on screen can be routed to.
    let buses = cx.visible_buses();
    let columns = route_columns(buses.len(), height - FOOT_H - 12.0);
    let (side_w, button_w) = if columns == 1 {
        (SIDE_W, SIDE_W)
    } else {
        (2.0 * NARROW_ROUTE_W + 2.0, NARROW_ROUTE_W)
    };

    let side = Rect::from_min_max(pos2(row.max.x - side_w, row.min.y), row.max);
    let main = Rect::from_min_max(row.min, pos2(side.min.x - 2.0, row.max.y));
    let level = Level {
        t: Target::Strip(i as u8),
        gain_db: cfg.gain_db,
        channels: cfg.channels,
        mute: cfg.mute,
    };
    // Two columns of routing buttons leave no room for the dB numbers.
    let scale = columns == 1;
    let mut left = slot(ui, main, "levels", Layout::left_to_right(Align::Min));
    left.spacing_mut().item_spacing.x = 2.0;
    meter_and_fader(&mut left, cx, &level, height, scale);

    // The routing buttons, top-aligned, scrolling if even two columns are too short.
    let routes = Rect::from_min_max(
        side.min + vec2(0.0, 2.0),
        pos2(side.max.x, side.max.y - FOOT_H - 8.0),
    );
    let mut area = slot(ui, routes, "routes", Layout::top_down(Align::Min));
    egui::ScrollArea::vertical()
        .id_salt(("routes", i))
        .max_height(routes.height())
        .show_snapped(&mut area, |ui| {
            ui.spacing_mut().item_spacing = vec2(2.0, 3.0);
            let rows = buses.len().div_ceil(columns);
            for r in 0..rows {
                ui.horizontal(|ui| {
                    for c in 0..columns {
                        if let Some(&b) = buses.get(r + c * rows) {
                            routing_button(ui, cx, i, b, button_w);
                        }
                    }
                });
            }
        });

    foot(ui, side, |ui| {
        let size = vec2(side_w, 22.0);
        // Top to bottom: Mono, Solo, Mute (the same order as on a Patchbay card, left to right).
        if let Some(mode) = mono_button(ui, &format!("Mono strip {n}"), cfg.mode, size) {
            cx.out.send(Command::StripMode {
                strip: i as u8,
                mode,
            });
        }
        let s = ui.add(toggle_button("Solo", cfg.solo, theme::SOLO, size));
        widgets::name(&s, WidgetType::Button, format!("Solo strip {n}"));
        if s.on_hover_text("Hear only the soloed strips").clicked() {
            cx.out.send(Command::StripSolo {
                strip: i as u8,
                solo: !cfg.solo,
            });
        }
        let m = ui.add(toggle_button("Mute", cfg.mute, theme::MUTE, size));
        widgets::name(&m, WidgetType::Button, format!("Mute strip {n}"));
        if m.clicked() {
            cx.out.send(Command::StripMute {
                strip: i as u8,
                mute: !cfg.mute,
            });
        }
    });
}

fn bus_levels_row(ui: &mut Ui, cx: &mut Ctx<'_>, i: usize) {
    let n = i + 1;
    let cfg = cx.snap.buses[i].config;
    let height = ui.available_height().max(MIN_LEVELS_H);
    let (row, _) = ui.allocate_exact_size(vec2(INNER_W, height), Sense::hover());
    let side = Rect::from_min_max(pos2(row.max.x - SIDE_W, row.min.y), row.max);
    let main = Rect::from_min_max(row.min, pos2(side.min.x - 2.0, row.max.y));
    let level = Level {
        t: Target::Bus(i as u8),
        gain_db: cfg.gain_db,
        channels: cfg.channels,
        mute: cfg.mute,
    };
    let mut left = slot(ui, main, "levels", Layout::left_to_right(Align::Min));
    left.spacing_mut().item_spacing.x = 2.0;
    meter_and_fader(&mut left, cx, &level, height, true);

    if let Some(rec) = &cx.snap.buses[i].recording {
        let at = pos2(side.center().x, side.max.y - FOOT_H - 8.0);
        ui.painter().text(
            at,
            Align2::CENTER_BOTTOM,
            format!("REC {}", toolbar::clock(rec.seconds)),
            FontId::proportional(11.0),
            theme::BAD,
        );
    }

    foot(ui, side, |ui| {
        let size = vec2(SIDE_W, 22.0);
        // Mono, Record, Mute: Mono on top and Mute at the bottom, as on a strip.
        if let Some(mode) = mono_button(ui, &format!("Mono bus {n}"), cfg.mode, size) {
            cx.out.send(Command::BusMode { bus: i as u8, mode });
        }
        let state = &cx.snap.buses[i];
        let r = ui.add(toggle_button("Record", cfg.record, theme::RECORD, size));
        widgets::name(&r, WidgetType::Button, format!("Record bus {n}"));
        let hover = match (&state.recording, &state.record_error) {
            (_, Some(e)) => format!("Recording failed: {e}"),
            (Some(rec), None) => format!("Recording to {}", rec.path),
            (None, None) => "Record this bus to a file".to_owned(),
        };
        if r.on_hover_text(hover).clicked() {
            cx.out.send(Command::BusRecord {
                bus: i as u8,
                enabled: !cfg.record,
            });
        }
        let m = ui.add(toggle_button("Mute", cfg.mute, theme::MUTE, size));
        widgets::name(&m, WidgetType::Button, format!("Mute bus {n}"));
        if m.clicked() {
            cx.out.send(Command::BusMute {
                bus: i as u8,
                mute: !cfg.mute,
            });
        }
    });
}
// !SECTION: Meter, fader and the side column

// SECTION: Strip
fn strip_column(ui: &mut Ui, cx: &mut Ctx<'_>, i: usize, height: f32) -> Rect {
    let shape = cx
        .view
        .motion
        .shape(Target::Strip(i as u8), cx.strip_collapsed(i));
    let (mut ui, rect) = column(
        ui,
        shape,
        height,
        &format!("Strip {} column", i + 1),
        theme::STRIP_BG,
    );
    let ui = &mut ui;
    let cfg = cx.snap.strips[i].config;

    if shape.pillar {
        pillar(
            ui,
            cx,
            &Pillar {
                t: Target::Strip(i as u8),
                label: cfg.label.as_str(),
                mute: cfg.mute,
                solo: Some(cfg.solo),
                channels: cfg.channels,
                mode: cfg.mode,
            },
        );
        return rect;
    }

    header(ui, cx, Target::Strip(i as u8), cfg.label.as_str());
    source_picker(ui, cx, i, PICKER_W);
    strip_status(ui, cx, i);

    strip_pad(ui, cx, i, &cfg);

    strip_knobs(ui, cx, i);
    strip_levels_row(ui, cx, i);
    rect
}

/// IntelliPan: the pad of whichever panel the strip shows. All three always act; the tab at the
/// top of the pad only chooses which one is on view.
fn strip_pad(ui: &mut Ui, cx: &mut Ctx<'_>, i: usize, cfg: &StripConfig) {
    let n = i + 1;
    let panel = cx.snap.ui.strips[i].panel;
    let size = vec2(INNER_W, PAD_H);
    let strip = i as u8;
    let pad = match panel {
        PadPanel::Position => {
            let (mut pan, mut depth) = (cfg.pan, cfg.depth);
            let (pad, pan_changed, depth_changed) = widgets::position_pad(
                ui,
                &format!("Pan strip {n}"),
                &format!("Position of strip {n}"),
                &mut pan,
                &mut depth,
                size,
            );
            if pan_changed {
                cx.out.send(Command::StripPan { strip, pan });
            }
            if depth_changed {
                cx.out.send(Command::StripDepth { strip, depth });
            }
            pad.on_hover_text(
                "Left and right, near and far. Double-click to centre, right-click to type.",
            )
        }
        PadPanel::Voice => {
            let mut fx = cfg.fx;
            let (label, title) = (format!("Voice strip {n}"), format!("Voice of strip {n}"));
            let spec = FxPad::voice(&label, &title, size, &fx);
            let (pad, bright, echo) =
                widgets::fx_pad(ui, &spec, &mut fx.bright, &mut fx.echo, None);
            if bright || echo {
                cx.out.send(Command::StripFx { strip, fx });
            }
            pad.on_hover_text(
                "Left darker, right brighter; up adds echo. Double-click to reset, right-click to type.",
            )
        }
        PadPanel::Modulation => {
            let mut fx = cfg.fx;
            let (label, title) = (
                format!("Modulation strip {n}"),
                format!("Modulation of strip {n}"),
            );
            let spec = FxPad::modulation(&label, &title, size, &fx);
            let (pad, rate, depth) = widgets::fx_pad(
                ui,
                &spec,
                &mut fx.mod_rate,
                &mut fx.mod_depth,
                Some(widgets::BassTune {
                    gain: &mut fx.mod_bass,
                    hz: &mut fx.mod_bass_hz,
                }),
            );
            // ? A change of the bass box alone sets neither flag, but marks the response changed.
            if rate || depth || pad.changed() {
                cx.out.send(Command::StripFx { strip, fx });
            }
            pad.on_hover_text(
                "Bottom edge: a fixed comb. Up: chorus. Left: feedback. Right: a fast, small wobble; near the top right the dry voice fades. Double-click to reset, right-click to type or to tune the bass of the right half (moving the dot resets it).",
            )
        }
    };
    if widgets::panel_tab(ui, &pad, &format!("Panel of strip {n}"), panel.title()) {
        cx.out
            .edit_layout(cx.snap, |l| l.strips[i].panel = panel.next());
    }
}
// !SECTION: Strip

// SECTION: Pillar
struct Pillar<'a> {
    t: Target,
    label: &'a str,
    mute: bool,
    /// Buses have no solo.
    solo: Option<bool>,
    channels: u8,
    mode: ChannelMode,
}

/// The place of the network tag in a pillar: reserved whether or not the tag is there.
const PILLAR_NET_H: f32 = 15.0;

/// The collapsed column: expand, device, network tag, Mono, Solo, Mute, a vertical meter and the
/// name written upwards.
fn pillar(ui: &mut Ui, cx: &mut Ctx<'_>, p: &Pillar<'_>) {
    let (kind, idx, n) = match p.t {
        Target::Strip(i) => ("strip", usize::from(i), usize::from(i) + 1),
        Target::Bus(i) => ("bus", usize::from(i), usize::from(i) + 1),
    };
    let size = vec2(PILLAR_W - 4.0, 20.0);
    ui.spacing_mut().button_padding = vec2(1.0, 1.0);
    let e = ui.add(
        Button::new(theme::icon::CARET_DOUBLE_RIGHT)
            .min_size(size)
            .frame(false),
    );
    widgets::name(&e, WidgetType::Button, format!("Expand {kind} {n}"));
    if e.on_hover_text(p.label).clicked() {
        match p.t {
            Target::Strip(_) => cx.toggle_strip_collapsed(idx),
            Target::Bus(_) => cx.toggle_bus_collapsed(idx),
        }
    }
    // * Top to bottom the same things in the same order as the open column: the device, the
    // * network tag, then Mono, Solo, Mute (a bus has no Solo, a strip's tag may be absent but its
    // * place stays, so every pillar's meter starts at the same height).
    match p.t {
        Target::Strip(_) => source_picker(ui, cx, idx, size.x),
        Target::Bus(_) => sink_picker(ui, cx, idx, size.x),
    }
    let streams = match p.t {
        Target::Strip(_) => strip_feed(cx, idx).into_iter().collect(),
        Target::Bus(_) => bus_sends(cx.snap, idx),
    };
    let (slot_rect, _) = ui.allocate_exact_size(vec2(size.x, PILLAR_NET_H), Sense::hover());
    if !streams.is_empty() {
        // ? Not `ui.put`: that would take the room a second time and push everything down.
        let mut place = slot(ui, slot_rect, "net-tag", Layout::top_down(Align::Center));
        let tag = place.add(
            Button::new(
                RichText::new("Net")
                    .size(10.0)
                    .color(worst(&streams).color()),
            )
            .min_size(slot_rect.size())
            .fill(theme::INSET),
        );
        widgets::name(
            &tag,
            WidgetType::Button,
            format!("Open network view for {kind} {n}"),
        );
        let names: Vec<&str> = streams.iter().map(|(name, _)| name.as_str()).collect();
        if tag
            .on_hover_text(format!("Network stream: {}", names.join(", ")))
            .clicked()
        {
            cx.open_network();
        }
    }
    if let Some(mode) = mono_button(ui, &format!("Mono {kind} {n}"), p.mode, size) {
        cx.out.send(match p.t {
            Target::Strip(i) => Command::StripMode { strip: i, mode },
            Target::Bus(i) => Command::BusMode { bus: i, mode },
        });
    }
    if let (Some(solo), Target::Strip(i)) = (p.solo, p.t) {
        let s = ui.add(toggle_button("Solo", solo, theme::SOLO, size));
        widgets::name(&s, WidgetType::Button, format!("Solo {kind} {n}"));
        if s.clicked() {
            cx.out.send(Command::StripSolo {
                strip: i,
                solo: !solo,
            });
        }
    }
    let m = ui.add(toggle_button("Mute", p.mute, theme::MUTE, size));
    widgets::name(&m, WidgetType::Button, format!("Mute {kind} {n}"));
    if m.clicked() {
        cx.out.send(match p.t {
            Target::Strip(i) => Command::StripMute {
                strip: i,
                mute: !p.mute,
            },
            Target::Bus(i) => Command::BusMute {
                bus: i,
                mute: !p.mute,
            },
        });
    }
    if m.secondary_clicked() {
        cx.toggle_drawer(p.t);
    }
    ui.add_space(2.0);
    let meter_h = (ui.available_height() * 0.6).max(60.0);
    {
        let holds = |ch: usize| held(cx, p.t, ch);
        let look = meter_look(cx, p.t, p.channels.min(2), None, &holds);
        widgets::meter(
            ui,
            &format!("Level {kind} {n}"),
            &look,
            vec2(20.0, meter_h),
            9.0,
        );
    }
    let rest = ui.available_height().max(20.0);
    widgets::vertical_label(ui, p.label, rest);
}
// !SECTION: Pillar

// SECTION: Bus
/// What a bus is and what goes into it, in the place where a strip has its position pad.
fn bus_summary(ui: &mut Ui, cx: &Ctx<'_>, i: usize) {
    let (rect, resp) = ui.allocate_exact_size(vec2(INNER_W, PAD_H), Sense::hover());
    let cfg = cx.snap.buses[i].config;
    let feeding = cx
        .snap
        .strips
        .iter()
        .filter(|s| s.config.sends.get(i).is_some_and(|x| x.enabled))
        .count();
    let kind = match cfg.sink {
        SinkEndpoint::HardwareOutput { .. } => "Hardware output",
        SinkEndpoint::VirtualMic { .. } => "Virtual microphone",
        SinkEndpoint::LanOut(_) => "Network output",
        // A bus with no device but a stream row is not unused: it goes over the network.
        SinkEndpoint::Unassigned if !outgoing_names(cx.snap, i).is_empty() => "Network output",
        SinkEndpoint::Unassigned => "No output device",
    };
    let channels = match cfg.channels {
        1 => "Mono".to_owned(),
        2 => "Stereo".to_owned(),
        c => format!("{c} channels"),
    };
    let p = ui.painter_at(rect);
    p.rect_filled(rect, CornerRadius::same(5), theme::INSET);
    let c = rect.center();
    let line = |y: f32, text: String, size: f32, color| {
        p.text(
            Pos2::new(c.x, rect.top() + y),
            Align2::CENTER_CENTER,
            text,
            FontId::proportional(size),
            color,
        );
    };
    line(23.0, bus_name(cx.snap, i), 30.0, theme::ACCENT);
    line(47.0, kind.to_owned(), 11.0, theme::TEXT);
    line(62.0, channels, 11.0, theme::TEXT_WEAK);
    line(
        77.0,
        match feeding {
            0 => "nothing routed here".to_owned(),
            1 => "from 1 strip".to_owned(),
            k => format!("from {k} strips"),
        },
        11.0,
        theme::TEXT_WEAK,
    );
    resp.on_hover_text(bus_hint(cx.snap, cx.devices, i));
}

fn bus_column(ui: &mut Ui, cx: &mut Ctx<'_>, i: usize, height: f32) -> Rect {
    let shape = cx
        .view
        .motion
        .shape(Target::Bus(i as u8), cx.bus_collapsed(i));
    let (mut ui, rect) = column(
        ui,
        shape,
        height,
        &format!("Bus {} column", i + 1),
        theme::BUS_BG,
    );
    let ui = &mut ui;
    let cfg = cx.snap.buses[i].config;

    // The expanded header and the pillar both say which bus this is, e.g. "A1 Speakers".
    let title = bus_title(cx.snap, i);

    if shape.pillar {
        pillar(
            ui,
            cx,
            &Pillar {
                t: Target::Bus(i as u8),
                label: &title,
                mute: cfg.mute,
                solo: None,
                channels: cfg.channels,
                mode: cfg.mode,
            },
        );
        return rect;
    }

    header(ui, cx, Target::Bus(i as u8), &title);
    sink_picker(ui, cx, i, PICKER_W);
    bus_status(ui, cx, i);
    bus_summary(ui, cx, i);
    bus_knobs(ui, cx, i);
    bus_levels_row(ui, cx, i);
    rect
}
// !SECTION: Bus

// SECTION: Pickers
/// The width of a picker that has a whole strip column to itself.
pub(crate) const PICKER_W: f32 = STRIP_W - 14.0;
/// A picker narrower than this shows an icon instead of the device's name.
const COMPACT_PICKER_W: f32 = 50.0;

pub(crate) fn source_picker(ui: &mut Ui, cx: &mut Ctx<'_>, i: usize, width: f32) {
    let cfg = cx.snap.strips[i].config;
    let current = cfg.source;
    // A network row replaces the device source, so "no source" would be wrong there.
    let taken = network_name(cx.snap, i).is_some();
    let text = if current == SourceEndpoint::Unassigned && taken {
        "Network stream".to_owned()
    } else {
        describe_source(&current, cx.devices)
    };
    let mut chosen: Option<(SourceEndpoint, u8)> = None;
    let caps = cx.snap.capabilities;
    // ? A pillar has room for an icon only; the full name is the hover text.
    let shown = if width < COMPACT_PICKER_W {
        theme::icon::MICROPHONE.to_owned()
    } else {
        text.clone()
    };
    let r = ComboBox::from_id_salt(("source", i))
        .selected_text(shown)
        .width(width)
        .truncate()
        .show_ui(ui, |ui| {
            let mut pick = |ui: &mut Ui, label: String, src: SourceEndpoint, ch: u8| {
                if ui.selectable_label(src == current, label).clicked() {
                    chosen = Some((src, ch));
                }
            };
            pick(
                ui,
                "— no source —".into(),
                SourceEndpoint::Unassigned,
                cfg.channels,
            );
            if caps.hardware_input {
                heading(ui, "Inputs");
                for d in cx
                    .devices
                    .iter()
                    .filter(|d| d.kind == platform_io::DeviceKind::Input)
                {
                    let src = SourceEndpoint::HardwareInput {
                        device_id: FixedStr::from_str_trunc(&d.id),
                    };
                    pick(ui, d.name.clone(), src, d.channels.clamp(1, 2));
                }
            }
            if caps.device_loopback {
                heading(ui, "What a device plays");
                for d in cx
                    .devices
                    .iter()
                    .filter(|d| d.kind == platform_io::DeviceKind::Output)
                {
                    let src = SourceEndpoint::DeviceLoopback {
                        device_id: FixedStr::from_str_trunc(&d.id),
                    };
                    pick(ui, format!("Loopback: {}", d.name), src, 2);
                }
            }
            if caps.virtual_inputs > 0 {
                heading(ui, "Virtual inputs");
                for v in 0..caps.virtual_inputs {
                    pick(
                        ui,
                        format!("Virtual input {}", v + 1),
                        SourceEndpoint::VirtualInput { index: v },
                        2,
                    );
                }
            }
            if caps.process_loopback && !cx.apps.is_empty() {
                heading(ui, "One program");
                for a in cx.apps {
                    let src = SourceEndpoint::ProcessLoopback {
                        pid: a.pid,
                        exe_name: FixedStr::from_str_trunc(&a.name),
                        mode: ProcessLoopbackMode::IncludeTree,
                    };
                    let mark = if a.playing { "> " } else { "" };
                    pick(ui, format!("{mark}{}", a.name), src, 2);
                }
                heading(ui, "Everything except");
                for a in cx.apps {
                    let src = SourceEndpoint::ProcessLoopback {
                        pid: a.pid,
                        exe_name: FixedStr::from_str_trunc(&a.name),
                        mode: ProcessLoopbackMode::ExcludeTree,
                    };
                    pick(ui, format!("all but {}", a.name), src, 2);
                }
            }
            // * Network audio is not a source: the incoming stream table feeds strips.
        });
    if r.response.clicked() {
        cx.out.refresh_lists = true;
    }
    r.response
        .on_hover_text(if taken && current != SourceEndpoint::Unassigned {
            format!(
                "{text}\nNot heard while a network stream feeds this strip. It comes back when \
                 the stream is switched off."
            )
        } else {
            text
        });
    if let Some((source, channels)) = chosen {
        if source != current {
            cx.out.send(Command::StripSource {
                strip: i as u8,
                source,
                channels,
            });
        }
    }
}

pub(crate) fn sink_picker(ui: &mut Ui, cx: &mut Ctx<'_>, b: usize, width: f32) {
    let cfg = cx.snap.buses[b].config;
    let current = cfg.sink;
    let text = describe_sink(&current, cx.devices);
    let mut chosen: Option<(SinkEndpoint, u8)> = None;
    let caps = cx.snap.capabilities;
    let shown = if width < COMPACT_PICKER_W {
        theme::icon::SPEAKER_HIGH.to_owned()
    } else {
        text.clone()
    };
    let r = ComboBox::from_id_salt(("sink", b))
        .selected_text(shown)
        .width(width)
        .truncate()
        .show_ui(ui, |ui| {
            let mut pick = |ui: &mut Ui, label: String, sink: SinkEndpoint, ch: u8| {
                if ui.selectable_label(sink == current, label).clicked() {
                    chosen = Some((sink, ch));
                }
            };
            pick(
                ui,
                "— no output —".into(),
                SinkEndpoint::Unassigned,
                cfg.channels,
            );
            if caps.hardware_output {
                heading(ui, "Outputs");
                for d in cx
                    .devices
                    .iter()
                    .filter(|d| d.kind == platform_io::DeviceKind::Output)
                {
                    let sink = SinkEndpoint::HardwareOutput {
                        device_id: FixedStr::from_str_trunc(&d.id),
                    };
                    pick(ui, d.name.clone(), sink, d.channels.clamp(1, 2));
                }
            }
            if caps.virtual_mics > 0 {
                heading(ui, "Virtual microphones");
                for v in 0..caps.virtual_mics {
                    pick(
                        ui,
                        format!("Virtual mic {}", v + 1),
                        SinkEndpoint::VirtualMic { index: v },
                        2,
                    );
                }
            }
            // * Sending over the network is not a sink: outgoing stream rows tap buses.
        });
    if r.response.clicked() {
        cx.out.refresh_lists = true;
    }
    r.response.on_hover_text(text);
    if let Some((sink, channels)) = chosen {
        if sink != current {
            cx.out.send(Command::BusSink {
                bus: b as u8,
                sink,
                channels,
            });
        }
    }
}

/// Machines we could send to: VBAN peers that answered a ping, and mDNS finds.
pub fn lan_targets(cx: &Ctx<'_>) -> Vec<(String, std::net::SocketAddrV4)> {
    let mut v: Vec<(String, std::net::SocketAddrV4)> = Vec::new();
    for p in &cx.snap.peers {
        let name = if p.host_name.is_empty() {
            p.device_name.clone()
        } else {
            p.host_name.clone()
        };
        v.push((name, p.addr));
    }
    for d in &cx.snap.discovered {
        if let Some(a) = d.vban_addr {
            if !v.iter().any(|(_, x)| x.ip() == a.ip()) {
                v.push((d.name.clone(), a));
            }
        }
    }
    v
}

fn heading(ui: &mut Ui, text: &str) {
    ui.add_space(2.0);
    ui.label(RichText::new(text).small().weak());
}

pub(crate) fn link_line(ui: &mut Ui, link: &LinkState) {
    match link {
        LinkState::Idle => {
            ui.add_space(0.0);
        }
        LinkState::Running => {
            ui.label(RichText::new("running").small().color(theme::OK));
        }
        LinkState::Failed(why) => {
            ui.label(RichText::new("failed").small().color(theme::BAD))
                .on_hover_text(why);
        }
    }
}

pub fn truncate(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_owned()
    } else {
        let head: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{head}…")
    }
}
// !SECTION: Pickers

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncation_counts_characters_not_bytes() {
        assert_eq!(truncate("short", 9), "short");
        assert_eq!(truncate("Küchenlautsprecher", 6), "Küche…");
        assert_eq!(truncate("", 3), "");
    }

    #[test]
    fn many_buses_take_two_columns_of_routing_buttons() {
        assert_eq!(route_columns(3, 100.0), 1);
        assert_eq!(route_columns(8, 100.0), 2);
    }
}
