//! The inline inspector (PLAN.md §9.2): a drawer attached to a strip or a bus. Never a popup
//! window (CLAUDE.md law 5). On a narrow window it takes the whole width.
//!
//! * Strip: name, channels, gate, the EQ curve (opens the equaliser view), compressor.
//! * Bus: name, channels, the EQ curve.
//!
//! Network streams are not set up here. When one feeds the strip or sends the bus, the drawer says
//! so and leads to the Network view.

use crate::controls::{BoxLook, BoxOpts, text_box_with};
use crate::network::{Status, bus_sends, strip_feed};
use crate::strips::truncate;
use crate::theme;
use crate::view::{Ctx, Target, bus_name};
use crate::widgets::ShowSnapped as _;
use crate::{eq_view, fx, widgets};
use app_core::types::{Command, LinkState};
use audio_types::{SinkEndpoint, SourceEndpoint};
use egui::{
    Align, Button, Color32, ComboBox, Layout, Rect, RichText, Sense, Ui, UiBuilder, WidgetType,
    vec2,
};

pub const DRAWER_W: f32 = 260.0;
/// Keeps the drawer's slider names apart from the same sliders in a knob popup.
const DRAWER_SCOPE: &str = "Inspector ";

/// Draws the drawer and returns the room it takes.
pub fn drawer(ui: &mut Ui, cx: &mut Ctx<'_>, t: Target, height: f32) -> Rect {
    drawer_shown(ui, cx, t, height, None)
}

/// The same drawer, only `shown` points wide while it slides open or shut: it is laid out at its
/// full width and cut off at `shown`, so it unrolls instead of squeezing its content.
pub fn drawer_shown(
    ui: &mut Ui,
    cx: &mut Ctx<'_>,
    t: Target,
    height: f32,
    shown: Option<f32>,
) -> Rect {
    let full = if cx.narrow {
        ui.available_width().max(DRAWER_W)
    } else {
        DRAWER_W
    };
    let width = shown.map_or(full, |w| w.min(full));
    let (rect, resp) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
    let laid = Rect::from_min_size(rect.min, vec2(full, height));
    let (kind, n) = match t {
        Target::Strip(i) => ("strip", usize::from(i) + 1),
        Target::Bus(i) => ("bus", usize::from(i) + 1),
    };
    widgets::name(&resp, WidgetType::Other, format!("Inspector {kind} {n}"));
    ui.painter()
        .rect_filled(rect, 4.0, ui.visuals().extreme_bg_color);
    let mut child = ui.new_child(
        UiBuilder::new()
            .max_rect(laid.shrink(6.0))
            .layout(Layout::top_down(Align::LEFT)),
    );
    child.set_clip_rect(rect.intersect(ui.clip_rect()));
    child.spacing_mut().item_spacing = vec2(6.0, 5.0);
    egui::ScrollArea::vertical()
        .id_salt(("inspector", kind, n))
        .auto_shrink([false, false])
        // ? The bar always takes its room, so content does not shift when it would appear.
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
        .show_snapped(&mut child, |ui| match t {
            Target::Strip(i) => strip_inspector(ui, cx, i),
            Target::Bus(i) => bus_inspector(ui, cx, i),
        });
    rect
}

fn title(ui: &mut Ui, cx: &mut Ctx<'_>, text: String) {
    ui.horizontal(|ui| {
        ui.heading(text);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let close = ui.add(Button::new(crate::theme::close_x()).small());
            widgets::name(&close, WidgetType::Button, "Close inspector");
            if close.clicked() {
                cx.view.drawer = None;
            }
        });
    });
}

fn channel_picker(ui: &mut Ui, id: &str, value: &mut u8) -> bool {
    let before = *value;
    let word = |n: u8| match n {
        1 => "Mono".to_owned(),
        2 => "Stereo".to_owned(),
        n => format!("{n} channels"),
    };
    ComboBox::from_id_salt(id)
        .selected_text(word(*value))
        .show_ui(ui, |ui| {
            for n in [1u8, 2, 4, 6, 8] {
                ui.selectable_value(value, n, word(n));
            }
        });
    *value != before
}

/// The name of a strip or bus. Returns it when it was changed and applied (Enter or leaving the
/// box); until then a snapshot refresh leaves the typing alone.
fn name_row(ui: &mut Ui, accessible: &str, current: &str) -> Option<String> {
    ui.horizontal(|ui| {
        ui.label("Name");
        // The drawer has the usual box colour itself, which would make the box invisible.
        ui.visuals_mut().extreme_bg_color = theme::STRIP_BG;
        text_box_with(
            ui,
            accessible,
            current,
            150.0,
            BoxOpts::default(),
            BoxLook {
                hint: "name",
                char_limit: 24,
            },
        )
        .value
        .filter(|v| v != current)
    })
    .inner
}

/// "This strip is fed by ...": the stream names with their state, and the way to the table.
fn network_block(ui: &mut Ui, cx: &mut Ctx<'_>, heading: &str, rows: &[(String, Status)]) {
    ui.separator();
    ui.label(RichText::new(heading).strong());
    for (name, status) in rows {
        ui.horizontal(|ui| {
            ui.label(truncate(name, 16));
            ui.label(RichText::new(&status.text).color(status.tone.color()))
                .on_hover_text(&status.detail);
        });
        if let Some(counters) = &status.counters {
            ui.horizontal(|ui| {
                for (i, c) in counters.iter().enumerate() {
                    if i > 0 {
                        ui.separator();
                    }
                    widgets::caption(ui, c);
                }
            });
        }
    }
    let open = ui.button("Network view >");
    widgets::name(
        &open,
        WidgetType::Button,
        "Open network view from the inspector",
    );
    if open.clicked() {
        cx.open_network();
    }
}

// SECTION: Strip
fn strip_inspector(ui: &mut Ui, cx: &mut Ctx<'_>, i: u8) {
    let idx = usize::from(i);
    let cfg = cx.snap.strips[idx].config;
    title(
        ui,
        cx,
        format!("Strip {} — {}", idx + 1, truncate(cfg.label.as_str(), 12)),
    );

    let accessible = format!("Strip name {}", idx + 1);
    if let Some(label) = name_row(ui, &accessible, cfg.label.as_str()) {
        cx.out.send(Command::StripLabel { strip: i, label });
    }
    // ? Right under the name, not at the end: the drawer scrolls, and a button at the bottom of
    // ? a long list would never be found.
    delete_button(ui, cx, Target::Strip(i));

    if cfg.source != SourceEndpoint::Unassigned {
        ui.horizontal(|ui| {
            ui.label("Channels");
            let mut ch = cfg.channels;
            if channel_picker(ui, "strip-ch", &mut ch) {
                cx.out.send(Command::StripSource {
                    strip: i,
                    source: cfg.source,
                    channels: ch,
                });
            }
        });
    }

    if let Some(row) = strip_feed(cx, idx) {
        network_block(ui, cx, "Fed by a network stream", &[row]);
    }

    ui.separator();
    let who = format!("strip {}", idx + 1);
    let mut dsp = cfg.dsp;
    let mut changed = false;
    let width = ui.available_width();

    changed |= ui.checkbox(&mut dsp.gate.enabled, "Gate").changed();
    ui.add_enabled_ui(dsp.gate.enabled, |ui| {
        changed |= fx::gate_sliders(ui, DRAWER_SCOPE, &who, &mut dsp.gate, width, true);
    });
    ui.separator();
    eq_view::summary(ui, cx, Target::Strip(i), &dsp.eq, &dsp.tone, dsp.eq_on);
    ui.separator();
    changed |= ui.checkbox(&mut dsp.comp.enabled, "Compressor").changed();
    ui.add_enabled_ui(dsp.comp.enabled, |ui| {
        changed |= fx::comp_sliders(ui, DRAWER_SCOPE, &who, &mut dsp.comp, width, true);
    });
    ui.separator();
    // * The limiter also lives on the meter (drag down from its top); this is the typed way.
    let mut limit_on = dsp.limit_db < audio_types::LIMIT_OFF_DB;
    let limit_box = ui.checkbox(&mut limit_on, "Limiter");
    widgets::name(
        &limit_box,
        WidgetType::Checkbox,
        format!("Limiter on strip {}", idx + 1),
    );
    if limit_box.changed() {
        dsp.limit_db = if limit_on {
            fx::LIMIT_CEILING.default
        } else {
            audio_types::LIMIT_OFF_DB
        };
        changed = true;
    }
    ui.add_enabled_ui(limit_on, |ui| {
        changed |= crate::controls::param(
            ui,
            "Ceiling",
            &format!("{DRAWER_SCOPE}Limiter ceiling {who}"),
            &mut dsp.limit_db,
            &fx::LIMIT_CEILING,
            width,
        );
    });
    if changed {
        cx.out.send(Command::StripDsp { strip: i, dsp });
    }
}

/// "Delete strip/bus": hides the column and resets it. Greyed out, with the reason as a tooltip,
/// while something is attached to it (and always for the first strip and bus).
fn delete_button(ui: &mut Ui, cx: &mut Ctx<'_>, t: Target) {
    let (kind, idx, blocker) = match t {
        Target::Strip(i) => (
            "strip",
            usize::from(i),
            cx.snap.strip_delete_blocker(usize::from(i)),
        ),
        Target::Bus(i) => (
            "bus",
            usize::from(i),
            cx.snap.bus_delete_blocker(usize::from(i)),
        ),
    };
    let b = ui.add_enabled(blocker.is_none(), Button::new(format!("Delete {kind}")));
    widgets::name(&b, WidgetType::Button, format!("Delete {kind} {}", idx + 1));
    // ? A disabled button still answers hover when asked with `on_disabled_hover_text`.
    let b = match blocker {
        Some(why) => b.on_disabled_hover_text(why),
        None => b.on_hover_text(format!(
            "Hide this {kind} and reset it. \"+\" brings back a fresh one."
        )),
    };
    if b.clicked() {
        // ? Slides the column shut first and deletes when it is gone.
        crate::console_motion::begin_delete(cx, t);
    }
}

// !SECTION: Strip

// SECTION: Bus
fn bus_inspector(ui: &mut Ui, cx: &mut Ctx<'_>, i: u8) {
    let idx = usize::from(i);
    let cfg = cx.snap.buses[idx].config;
    title(
        ui,
        cx,
        format!(
            "{} — {}",
            bus_name(cx.snap, idx),
            truncate(cfg.label.as_str(), 12)
        ),
    );

    let accessible = format!("Bus name {}", idx + 1);
    if let Some(label) = name_row(ui, &accessible, cfg.label.as_str()) {
        cx.out.send(Command::BusLabel { bus: i, label });
    }
    delete_button(ui, cx, Target::Bus(i));

    let sent = bus_sends(cx.snap, idx);

    // The channel count matters as soon as anything takes the bus's audio.
    if cfg.sink != SinkEndpoint::Unassigned || !sent.is_empty() {
        ui.horizontal(|ui| {
            ui.label("Channels");
            let mut ch = cfg.channels;
            if channel_picker(ui, "bus-ch", &mut ch) {
                cx.out.send(Command::BusSink {
                    bus: i,
                    sink: cfg.sink,
                    channels: ch,
                });
            }
        });
    }

    if let LinkState::Failed(why) = &cx.snap.buses[idx].link {
        ui.label(RichText::new(format!("Problem: {why}")).color(Color32::from_rgb(235, 110, 90)));
    }

    if !sent.is_empty() {
        network_block(ui, cx, "Sent over the network", &sent);
    }

    ui.separator();
    eq_view::summary(ui, cx, Target::Bus(i), &cfg.eq, &cfg.tone, cfg.eq_on);
}
// !SECTION: Bus
