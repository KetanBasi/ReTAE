//! Routing Matrix (PLAN.md §9.3): strips are rows, buses are columns. Click a cell to switch the
//! send on or off, drag it up or down to set its level, double-click for 0 dB, right-click to
//! type the level.

use crate::controls::{self, Keys, adjust, control_area};
use crate::network::{bus_sends, worst};
use crate::strips::{send_popup, sink_picker, source_picker, truncate};
use crate::theme;
use crate::view::{Ctx, bus_hint, bus_name, network_name};
use crate::widgets::ShowSnapped as _;
use crate::widgets::{self, GAIN, db_text};
use app_core::types::Command;
use audio_types::RouteSend;
use egui::{Color32, CornerRadius, Sense, Stroke, StrokeKind, Ui, WidgetType, vec2};

const CELL: egui::Vec2 = egui::vec2(58.0, 30.0);
/// The width of the device box beside a strip's row.
const MATRIX_PICKER_W: f32 = 150.0;
/// Pixels of drag from the bottom of the gain range to the top: 0.3 dB per pixel (Shift = fine).
const DRAG_TRAVEL: f32 = 240.0;

pub fn matrix(ui: &mut Ui, cx: &mut Ctx<'_>) {
    let buses = cx.visible_buses();
    egui::ScrollArea::both()
        .auto_shrink([false, false])
        // ? Bars always take their room, so content does not shift when one would appear.
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
        .show_snapped(ui, |ui| {
            ui.add_space(4.0);
            egui::Grid::new("routing-matrix")
                .spacing([4.0, 4.0])
                .show(ui, |ui| {
                    // * The devices sit where the routes start and end: an input's beside its
                    // * row, an output's above its column.
                    ui.label("");
                    ui.label("");
                    for &b in &buses {
                        sink_picker(ui, cx, b, CELL.x);
                    }
                    ui.end_row();
                    ui.label("");
                    ui.label("");
                    for &b in &buses {
                        let (rect, r) = ui.allocate_exact_size(vec2(CELL.x, 32.0), Sense::hover());
                        let p = ui.painter_at(rect);
                        let name = p.text(
                            rect.center_top(),
                            egui::Align2::CENTER_TOP,
                            bus_name(cx.snap, b),
                            egui::FontId::proportional(15.0),
                            theme::ACCENT,
                        );
                        // A small "Net" beside the name of a bus that goes over the network.
                        let streams = bus_sends(cx.snap, b);
                        if !streams.is_empty() {
                            p.text(
                                egui::pos2(rect.right() - 1.0, name.center().y),
                                egui::Align2::RIGHT_CENTER,
                                "Net",
                                egui::FontId::proportional(9.5),
                                worst(&streams).color(),
                            );
                            widgets::name(
                                &r,
                                WidgetType::Label,
                                format!("Bus {} is sent over the network", b + 1),
                            );
                        }
                        p.text(
                            rect.center_bottom(),
                            egui::Align2::CENTER_BOTTOM,
                            truncate(cx.snap.buses[b].config.label.as_str(), 9),
                            egui::FontId::proportional(10.5),
                            theme::TEXT_WEAK,
                        );
                        r.on_hover_text(bus_hint(cx.snap, cx.devices, b));
                    }
                    ui.end_row();
                    for i in cx.visible_strips() {
                        let label = cx.snap.strips[i].config.label;
                        ui.horizontal(|ui| {
                            ui.set_min_width(96.0);
                            ui.label(truncate(label.as_str(), 14));
                            if let Some(stream) = network_name(cx.snap, i) {
                                ui.label(egui::RichText::new("Net").small().color(theme::OK))
                                    .on_hover_text(format!("Fed by the network stream {stream}"));
                            }
                        });
                        source_picker(ui, cx, i, MATRIX_PICKER_W);
                        for &b in &buses {
                            cell(ui, cx, i, b);
                        }
                        ui.end_row();
                    }
                });
            ui.add_space(8.0);
            ui.label(
                egui::RichText::new(
                    "Click: on/off    Drag up/down: send level (Shift = fine)    \
                     Double-click: 0 dB    Right-click: type it",
                )
                .size(12.0)
                .color(theme::TEXT_WEAK),
            );
        });
}

// SECTION: Overview
/// The least height the overview is drawn in (a header and a few rows).
pub const OVERVIEW_MIN_H: f32 = 70.0;
const OVERVIEW_NAME_W: f32 = 96.0;
const OVERVIEW_CELL_W: f32 = 26.0;
const OVERVIEW_HEADER_H: f32 = 16.0;

/// A small routing matrix for the spare room under the Strips view: one row per strip, one column
/// per bus, a lit square where a send is on. Click a square to switch the send; the levels are
/// in the Matrix view. Takes up to `height`; draws nothing when even the smallest rows would not
/// fit, so it never makes the view scroll.
pub fn overview(ui: &mut Ui, cx: &mut Ctx<'_>, height: f32) {
    let strips = cx.visible_strips();
    let buses = cx.visible_buses();
    if strips.is_empty() || buses.is_empty() {
        return;
    }
    let row_h = ((height - OVERVIEW_HEADER_H) / strips.len() as f32).min(18.0);
    if row_h < 9.0 {
        return;
    }
    let width = OVERVIEW_NAME_W + buses.len() as f32 * OVERVIEW_CELL_W;
    let (area, _) = ui.allocate_exact_size(
        vec2(width, OVERVIEW_HEADER_H + strips.len() as f32 * row_h),
        Sense::hover(),
    );
    let p = ui.painter_at(area);
    for (c, &b) in buses.iter().enumerate() {
        p.text(
            egui::pos2(
                area.left() + OVERVIEW_NAME_W + (c as f32 + 0.5) * OVERVIEW_CELL_W,
                area.top() + OVERVIEW_HEADER_H / 2.0,
            ),
            egui::Align2::CENTER_CENTER,
            bus_name(cx.snap, b),
            egui::FontId::proportional(11.0),
            theme::ACCENT,
        );
    }
    for (r, &i) in strips.iter().enumerate() {
        let top = area.top() + OVERVIEW_HEADER_H + r as f32 * row_h;
        p.text(
            egui::pos2(area.left() + 2.0, top + row_h / 2.0),
            egui::Align2::LEFT_CENTER,
            truncate(cx.snap.strips[i].config.label.as_str(), 12),
            egui::FontId::proportional(11.0),
            theme::TEXT_WEAK,
        );
        for (c, &b) in buses.iter().enumerate() {
            let send = cx.snap.strips[i].config.sends[b];
            let rect = egui::Rect::from_min_size(
                egui::pos2(
                    area.left() + OVERVIEW_NAME_W + c as f32 * OVERVIEW_CELL_W,
                    top,
                ),
                vec2(OVERVIEW_CELL_W, row_h),
            )
            .shrink(1.5);
            let name = format!("Overview strip {} to bus {}", i + 1, b + 1);
            let resp = ui.interact(rect, egui::Id::new(("overview", i, b)), Sense::click());
            widgets::name(&resp, WidgetType::Button, name);
            p.rect(
                rect,
                CornerRadius::same(3),
                if send.enabled {
                    theme::ROUTE_ON
                } else {
                    theme::INSET
                },
                Stroke::new(
                    1.0_f32,
                    if resp.hovered() {
                        Color32::WHITE
                    } else {
                        theme::GRID
                    },
                ),
                StrokeKind::Inside,
            );
            if resp
                .on_hover_text(format!(
                    "{} to {}: {}. Click to switch it; the level is in the Matrix view.",
                    cx.snap.strips[i].config.label.as_str(),
                    bus_name(cx.snap, b),
                    if send.enabled { "on" } else { "off" }
                ))
                .clicked()
            {
                cx.out.send(Command::Route {
                    strip: i as u8,
                    bus: b as u8,
                    send: RouteSend {
                        enabled: !send.enabled,
                        ..send
                    },
                });
            }
        }
    }
}
// !SECTION: Overview

fn cell(ui: &mut Ui, cx: &mut Ctx<'_>, i: usize, b: usize) {
    let send = cx.snap.strips[i].config.sends[b];
    let name = format!("Route strip {} to bus {}", i + 1, b + 1);
    let (rect, mut resp) = control_area(ui, &name, CELL);
    let cmd = |send: RouteSend| Command::Route {
        strip: i as u8,
        bus: b as u8,
        send,
    };

    let mut gain = send.gain_db;
    let dragged = adjust(
        ui,
        &mut resp,
        &mut gain,
        &GAIN,
        vec2(0.0, DRAG_TRAVEL),
        Keys::All,
    ) && !controls::double_clicked(&resp);

    if controls::double_clicked(&resp) {
        // ? The first click of the pair already toggled the send; this one toggles it back, so a
        // ? double-click leaves it as it was and only resets the level.
        cx.out.send(cmd(RouteSend {
            enabled: !send.enabled,
            gain_db: GAIN.default,
            ..send
        }));
    } else if resp.clicked() {
        cx.out.send(cmd(RouteSend {
            enabled: !send.enabled,
            ..send
        }));
    } else if dragged {
        // ? Dragging a cell that is off switches it on: setting a level on a silent send would
        // ? otherwise change nothing the user can hear.
        cx.out.send(cmd(RouteSend {
            enabled: true,
            gain_db: gain,
            ..send
        }));
    }

    let mut edited = send;
    let mut changed = false;
    let title = format!(
        "{} to {}",
        truncate(cx.snap.strips[i].config.label.as_str(), 10),
        bus_name(cx.snap, b)
    );
    controls::popup(ui, &resp, &title, 170.0, |ui, p| {
        changed = send_popup(ui, p, i, b, &mut edited);
    });
    if changed {
        cx.out.send(cmd(edited));
    }
    widgets::name(&resp, WidgetType::Button, name);

    if ui.is_rect_visible(rect) {
        let fill = if send.enabled {
            theme::ROUTE_ON
        } else {
            theme::INSET
        };
        let hot = resp.hovered() || resp.has_focus();
        ui.painter().rect(
            rect,
            CornerRadius::same(4),
            fill,
            Stroke::new(1.0_f32, if hot { Color32::WHITE } else { theme::GRID }),
            StrokeKind::Inside,
        );
        let text = if send.enabled {
            db_text(send.gain_db)
        } else {
            "·".to_owned()
        };
        widgets::cell_text(
            ui,
            rect,
            &text,
            if send.enabled {
                Color32::WHITE
            } else {
                theme::TEXT_WEAK
            },
        );
    }
    resp.on_hover_text(format!(
        "{} > {}: {}",
        cx.snap.strips[i].config.label.as_str(),
        bus_hint(cx.snap, cx.devices, b),
        if send.enabled {
            format!("{} dB", db_text(send.gain_db))
        } else {
            "off".into()
        }
    ));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drag_steps_are_sane() {
        // 100 px of drag is 30 dB normally (and a tenth of that with Shift).
        let db = (GAIN.max - GAIN.min) * 100.0 / DRAG_TRAVEL;
        assert!((db - 30.0).abs() < 1e-4);
    }
}
