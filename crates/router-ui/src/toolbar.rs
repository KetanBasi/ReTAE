//! The top toolbar (PLAN.md §9.6): mode, layout, graphics profile, peers, profiles, record,
//! and the engine status.

use crate::controls::{Spec, param};
use crate::governor::Rate;
use crate::simple::{free_bus, free_outgoing_row, outgoing_row};
use crate::strips::lan_targets;
use crate::theme;
use crate::view::{Ctx, bus_name};
use crate::widgets;
use app_core::types::{Command, OutgoingStream, StateSnapshot};
use app_core::ui_state::{GraphicsProfile, GraphicsSettings, LayoutMode, UiMode};
use audio_types::{FixedStr, LanTxConfig, SinkEndpoint};
use egui::containers::menu::{MenuButton, MenuConfig};
use egui::{Align, Button, Color32, Layout, PopupCloseBehavior, RichText, Stroke, Ui, WidgetType};

/// Below this width the toolbar wraps into lines instead of pushing the menus to the right edge.
const WIDE_TOOLBAR: f32 = 820.0;

/// Left: what you look at (mode, views). Middle: network and recording, and the engine's state.
/// Right edge: the menus (graphics, peers, profile), which are about the app, not the mix.
pub fn toolbar(ui: &mut Ui, cx: &mut Ctx<'_>) {
    if ui.available_width() < WIDE_TOOLBAR {
        ui.horizontal_wrapped(|ui| {
            left_part(ui, cx);
            middle_part(ui, cx);
            menus(ui, cx, false);
        });
        return;
    }
    ui.horizontal(|ui| {
        left_part(ui, cx);
        middle_part(ui, cx);
        // ? A right-to-left layout fills from the right edge, so the menus go in backwards.
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            menus(ui, cx, true);
        });
    });
}

fn left_part(ui: &mut Ui, cx: &mut Ctx<'_>) {
    mode_toggle(ui, cx);
    if cx.snap.ui.mode == UiMode::Expert {
        layout_toggle(ui, cx);
    }
}

/// Network and Record sit together: both are about audio leaving or arriving, unlike the views.
fn middle_part(ui: &mut Ui, cx: &mut Ctx<'_>) {
    ui.separator();
    if cx.snap.ui.mode == UiMode::Expert {
        network_toggle(ui, cx);
    }
    record_button(ui, cx);
    // ? "Fold all" exists on the Strips view only, so it goes last in the row: nothing sits
    // ? after it that its coming and going could push. (The menus are anchored to the right
    // ? edge, not to this row.)
    if cx.snap.ui.mode == UiMode::Expert
        && cx.snap.ui.layout == LayoutMode::ConsoleStrips
        && cx.view.eq_open.is_none()
    {
        fold_all_button(ui, cx);
    }
}

fn menus(ui: &mut Ui, cx: &mut Ctx<'_>, backwards: bool) {
    if backwards {
        profile_menu(ui, cx);
        peers_menu(ui, cx);
        graphics_menu(ui, cx);
    } else {
        graphics_menu(ui, cx);
        peers_menu(ui, cx);
        profile_menu(ui, cx);
    }
}

/// A pill holding one button per option; the current one is highlighted. Returns the option that
/// was clicked.
fn segmented<T: PartialEq + Copy>(ui: &mut Ui, options: &[(T, &str)], current: T) -> Option<T> {
    let mut picked = None;
    egui::Frame::new()
        .fill(theme::INSET)
        .stroke(Stroke::new(1.0_f32, theme::GRID))
        .corner_radius(7.0)
        .inner_margin(2.0)
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            ui.horizontal(|ui| {
                for &(value, text) in options {
                    let on = value == current;
                    let label =
                        RichText::new(text).color(if on { theme::TEXT } else { theme::TEXT_WEAK });
                    let b = Button::new(label)
                        .selected(on)
                        .fill(Color32::TRANSPARENT)
                        .stroke(Stroke::NONE)
                        .corner_radius(5.0);
                    if ui.add(b).clicked() {
                        picked = Some(value);
                    }
                }
            });
        });
    picked
}

// SECTION: Record
/// `m:ss` (or `h:mm:ss`) for a take length.
pub fn clock(seconds: f32) -> String {
    let s = seconds.max(0.0) as u64;
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s % 3600 / 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

/// One button for the whole mixer: starts a take on every bus that has an output, or stops all
/// the takes that are running. Per-bus control is the small `Rec` button on each bus.
fn record_button(ui: &mut Ui, cx: &mut Ctx<'_>) {
    let running: Vec<u8> = (0..cx.snap.buses.len())
        .filter(|&b| cx.snap.buses[b].config.record)
        .map(|b| b as u8)
        .collect();
    if !running.is_empty() {
        let secs = cx
            .snap
            .buses
            .iter()
            .filter_map(|b| b.recording.as_ref())
            .fold(0.0f32, |m, r| m.max(r.seconds));
        let text =
            RichText::new(format!("Stop recording {}", clock(secs))).color(Color32::LIGHT_RED);
        if ui
            .add(Button::new(text))
            .on_hover_text("Stop every running recording")
            .clicked()
        {
            for bus in running {
                cx.out.send(Command::BusRecord {
                    bus,
                    enabled: false,
                });
            }
        }
        return;
    }
    // An output is a device or an enabled outgoing stream.
    let targets: Vec<u8> = (0..cx.snap.buses.len())
        .filter(|&b| {
            cx.snap.buses[b].config.sink != SinkEndpoint::Unassigned
                || outgoing_row(cx.snap, b as u8)
                    .is_some_and(|(_, r)| r.stream.is_some_and(|s| s.enabled))
        })
        .map(|b| b as u8)
        .collect();
    let rec = ui.add_enabled(!targets.is_empty(), Button::new("Record"));
    let hover = if targets.is_empty() {
        "Give a bus an output first"
    } else {
        "Record every bus that has an output"
    };
    if rec
        .on_hover_text(hover)
        .on_disabled_hover_text(hover)
        .clicked()
    {
        for bus in targets {
            cx.out.send(Command::BusRecord { bus, enabled: true });
        }
    }
}
// !SECTION: Record

fn mode_toggle(ui: &mut Ui, cx: &mut Ctx<'_>) {
    let options = [(UiMode::Simple, "Simple"), (UiMode::Expert, "Expert")];
    if let Some(mode) = segmented(ui, &options, cx.snap.ui.mode) {
        if mode != cx.snap.ui.mode {
            cx.out.edit_layout(cx.snap, |l| l.mode = mode);
        }
    }
}

fn layout_toggle(ui: &mut Ui, cx: &mut Ctx<'_>) {
    let options = [
        (LayoutMode::ConsoleStrips, "Strips"),
        (LayoutMode::Matrix, "Matrix"),
        (LayoutMode::PatchbayCards, "Patchbay"),
    ];
    pick_layout(ui, cx, &options);
}

/// The Network view's own button: next to Record, not among the views of the mix.
fn network_toggle(ui: &mut Ui, cx: &mut Ctx<'_>) {
    pick_layout(ui, cx, &[(LayoutMode::Network, "Network")]);
}

fn pick_layout(ui: &mut Ui, cx: &mut Ctx<'_>, options: &[(LayoutMode, &str)]) {
    let Some(layout) = segmented(ui, options, cx.snap.ui.layout) else {
        return;
    };
    // The EQ view covers the layout, so picking one (even the current one) leaves it.
    cx.view.eq_open = None;
    if layout != cx.snap.ui.layout {
        cx.out.edit_layout(cx.snap, |l| l.layout = layout);
    }
}

/// One button that folds every strip and bus into a pillar, or unfolds them all when they
/// already are.
fn fold_all_button(ui: &mut Ui, cx: &mut Ctx<'_>) {
    let folded = cx.all_folded();
    let (text, hover, name) = if folded {
        (
            "Unfold all",
            "Open every strip and bus to its full column",
            "Unfold all strips and buses",
        )
    } else {
        (
            "Fold all",
            "Fold every strip and bus into a narrow pillar, to see all of them at once",
            "Fold all strips and buses",
        )
    };
    let b = ui.button(text).on_hover_text(hover);
    widgets::name(&b, WidgetType::Button, name);
    if b.clicked() {
        cx.set_all_folded(!folded);
    }
}

fn graphics_menu(ui: &mut Ui, cx: &mut Ctx<'_>) {
    // ? Stays open until a click outside: the default closes on the first click inside, which
    // ? would make the double-click and typing of the two number sliders impossible.
    let stay = MenuConfig::new().close_behavior(PopupCloseBehavior::CloseOnClickOutside);
    MenuButton::new(format!("Graphics {}", crate::theme::icon::CARET_DOWN))
        .config(stay)
        .ui(ui, |ui| {
            let cur = cx.gfx;
            for (name, preset) in [
                ("Rich", GraphicsSettings::RICH),
                ("Eco", GraphicsSettings::ECO),
            ] {
                if ui
                    .selectable_label(cur.profile == preset.profile, name)
                    .clicked()
                {
                    cx.out.edit_layout(cx.snap, |l| l.graphics = Some(preset));
                }
            }
            let custom = cur.profile == GraphicsProfile::Custom;
            if ui.selectable_label(custom, "Custom").clicked() && !custom {
                cx.out.edit_layout(cx.snap, |l| {
                    l.graphics = Some(GraphicsSettings {
                        profile: GraphicsProfile::Custom,
                        ..cur
                    });
                });
            }
            if custom {
                let mut g = cur;
                let mut changed = false;
                for (caption, value, default) in [
                    (
                        "Active fps",
                        &mut g.active_fps,
                        GraphicsSettings::RICH.active_fps,
                    ),
                    (
                        "Quiet fps",
                        &mut g.silent_fps,
                        GraphicsSettings::RICH.silent_fps,
                    ),
                ] {
                    let spec = Spec::new(1.0, 240.0, f32::from(default), "", 0);
                    let mut fps = f32::from(*value);
                    if param(ui, caption, caption, &mut fps, &spec, 200.0) {
                        *value = fps as u8;
                        changed = true;
                    }
                }
                changed |= ui
                    .checkbox(&mut g.meter_peak_hold, "Meter peak hold")
                    .changed();
                changed |= ui
                    .checkbox(&mut g.smooth_transitions, "Smooth transitions")
                    .changed();
                // ? The two below only matter for the Patchbay view (S9); stored so a profile keeps them.
                changed |= ui
                    .checkbox(&mut g.card_spring_physics, "Card spring physics")
                    .changed();
                changed |= ui
                    .checkbox(&mut g.wire_particles, "Wire particles")
                    .changed();
                if changed {
                    cx.out
                        .edit_layout(cx.snap, |l| l.graphics = Some(g.sanitized()));
                }
            }
        });
}

fn peers_menu(ui: &mut Ui, cx: &mut Ctx<'_>) {
    ui.menu_button(format!("Peers {}", crate::theme::icon::CARET_DOWN), |ui| {
        let mut beacon = cx.snap.beacon;
        if ui.checkbox(&mut beacon, "Search for devices").changed() {
            cx.out.send(Command::Beacon { on: beacon });
        }
        ui.separator();
        let targets = lan_targets(cx);
        if targets.is_empty() {
            ui.label(RichText::new("No machines found yet").weak());
        }
        for (name, addr) in targets {
            if ui
                .button(format!("{name}  ({})", addr.ip()))
                .on_hover_text("Send the next free output to this machine")
                .clicked()
            {
                quick_connect(cx, addr);
                ui.close();
            }
        }
    });
}

/// Send the first output that nothing listens to yet to `addr`, as a new outgoing stream row.
fn quick_connect(cx: &mut Ctx<'_>, addr: std::net::SocketAddrV4) {
    match (free_bus(cx.snap), free_outgoing_row(cx.snap)) {
        (None, _) => cx.out.say("every output is in use"),
        (_, None) => cx.out.say("every outgoing stream row is in use"),
        (Some(bus), Some(index)) => {
            cx.view.buses_shown = cx.view.buses_shown.max(usize::from(bus) + 1);
            let peer = addr.ip().octets();
            cx.out.send(Command::SetOutgoing {
                index,
                stream: Some(OutgoingStream {
                    enabled: true,
                    bus,
                    config: LanTxConfig {
                        peer_ipv4: peer,
                        port: addr.port(),
                        stream_name: unused_stream_name(cx.snap, peer, addr.port()),
                        ..LanTxConfig::default()
                    },
                }),
            });
            // Nothing is heard over there until something is routed to the bus.
            cx.out.say(format!(
                "outgoing stream {}: {name} goes to {}; route a strip to {name} to be heard",
                u16::from(index) + 1,
                addr.ip(),
                name = bus_name(cx.snap, usize::from(bus)),
            ));
        }
    }
}

/// "Stream1", or the next number that no row already sends to that machine: a receiver tells
/// streams apart by sender and name.
fn unused_stream_name(snap: &StateSnapshot, peer: [u8; 4], port: u16) -> FixedStr<16> {
    let taken = |name: &str| {
        snap.outgoing.iter().filter_map(|r| r.stream).any(|s| {
            s.config.peer_ipv4 == peer
                && s.config.port == port
                && s.config.stream_name.as_str() == name
        })
    };
    // ? One more candidate than there are rows, so one of them is always free.
    let name = (1..=snap.outgoing.len() + 1)
        .map(|k| format!("Stream{k}"))
        .find(|n| !taken(n))
        .unwrap_or_else(|| "Stream1".to_owned());
    FixedStr::from_str_trunc(&name)
}

fn profile_menu(ui: &mut Ui, cx: &mut Ctx<'_>) {
    let title = match &cx.snap.profile {
        Some(p) => format!("Profile: {p} {}", crate::theme::icon::CARET_DOWN),
        None => format!("Profile {}", crate::theme::icon::CARET_DOWN),
    };
    ui.menu_button(title, |ui| {
        for p in &cx.snap.profiles {
            ui.horizontal(|ui| {
                if ui.button(p).clicked() {
                    cx.out.send(Command::LoadProfile { name: p.clone() });
                    ui.close();
                }
                if ui
                    .small_button(crate::theme::icon::TRASH)
                    .on_hover_text("Delete")
                    .clicked()
                {
                    cx.out.send(Command::DeleteProfile { name: p.clone() });
                }
            });
        }
        if cx.snap.profiles.is_empty() {
            ui.label(RichText::new("No saved profiles").weak());
        }
        ui.separator();
        ui.horizontal(|ui| {
            let r = ui.add(
                egui::TextEdit::singleline(&mut cx.view.profile_name)
                    .hint_text("name")
                    .desired_width(110.0),
            );
            widgets::name(&r, WidgetType::TextEdit, "Profile name");
            let name = cx.view.profile_name.trim().to_owned();
            if ui
                .add_enabled(!name.is_empty(), Button::new("Save"))
                .clicked()
            {
                cx.out.send(Command::SaveProfile { name });
                ui.close();
            }
        });
    });
}

/// What the engine reports, one entry per fact, left to right: (text, level), where the level is
/// 0 = normal, 1 = worth a look, 2 = something was dropped. The status bar draws them with a
/// divider between, so no character has to do the separating.
pub fn engine_facts(
    backend: Option<&str>,
    meters: Option<&app_core::types::MeterSnapshot>,
) -> Vec<(String, u8)> {
    let Some(m) = meters else {
        return vec![("Engine: no data".to_owned(), 0)];
    };
    let e = m.engine;
    let overruns = e.rt_overruns + e.input_overruns + e.output_overruns;
    let mut facts = Vec::new();
    if let Some(b) = backend {
        facts.push((format!("Audio {b}"), 0));
    }
    facts.push((
        format!("RT load {:.1} %", f64::from(e.rt_load_permille) / 10.0),
        0,
    ));
    facts.push((format!("Overruns {overruns}"), u8::from(overruns > 0)));
    if e.rejected_commands > 0 {
        // ? Shown, not hidden (NOTES E4): the engine dropped commands because its queue was full.
        facts.push((format!("{} commands rejected", e.rejected_commands), 2));
    }
    facts
}

/// "60 fps", "15 fps (quiet)", "paused": what the governor is doing, for the status bar.
pub fn rate_text(rate: Rate, fps: Option<u32>) -> String {
    match (rate, fps) {
        (Rate::Paused, _) => "paused".to_owned(),
        (Rate::Silent, Some(f)) => format!("{f} fps (quiet)"),
        (Rate::Active, Some(f)) => format!("{f} fps"),
        (_, None) => "—".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rate_text_names_each_state() {
        assert_eq!(rate_text(Rate::Paused, None), "paused");
        assert_eq!(rate_text(Rate::Silent, Some(15)), "15 fps (quiet)");
        assert_eq!(rate_text(Rate::Active, Some(60)), "60 fps");
    }
}
