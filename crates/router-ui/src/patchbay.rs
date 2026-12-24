//! Patchbay Cards (PLAN.md §9.4): sources on the left, buses on the right, wires between them.
//!
//! * A card is 52 px high: handle, kind badge, label, fader, Mute/Solo, expand arrow, and a
//!   socket on its inner edge. The meter is the card's background.
//! * Drag from a source socket to a bus socket (or from a bus socket to a source socket, the same
//!   thing the other way round) to make the send; drag onto a bus it already
//!   feeds to remove it. Right-click a wire for its level; Shift+click or Ctrl+click removes it.
//! * The down arrow opens the card's drawer in place (sources, send faders, pan); it unrolls and
//!   the cards below move with it. "Inspector" opens the same inspector the strips view uses, in
//!   a column on the right.
//! * Drag a source card by its handle to reorder. RichMotion springs the other cards aside and
//!   tilts the held card with the pointer; EcoReducedMotion moves them instantly.
//!
//! Wires and cards are drawn from the newest snapshot. A gesture only collects `Command`s in
//! `cx.out` (CLAUDE.md law 5): nothing here touches the engine.

use crate::controls::{hslider, toggle_button};
use crate::motion::{self, Spring};
use crate::network::{Tone, bus_sends, worst};
use crate::strips::{PICKER_W, link_line, sink_picker, source_picker, truncate};
use crate::theme;
use crate::view::{Ctx, Target, bus_hint, bus_name, network_name};
use crate::widgets::ShowSnapped as _;
use crate::widgets::{
    self, BRIGHT, DEPTH, ECHO, GAIN, MOD_DEPTH, MOD_RATE, PAN, db_to_pos, pos_to_db,
};
use app_core::types::Command;
use audio_types::{MAX_BUSES, MAX_STRIPS, RouteSend, SourceEndpoint};
use egui::{
    Align, Button, Color32, CornerRadius, Layout, Pos2, Rect, RichText, Sense, Shape, Stroke,
    TextEdit, Ui, UiBuilder, WidgetType, pos2, vec2,
};

/// Height of a collapsed card.
pub const CARD_H: f32 = 52.0;
const GAP: f32 = 6.0;
const ROW_H: f32 = 26.0;
const SOCKET_R: f32 = 6.5;
/// Room beside a card's socket, so the socket and its grab area are never cut off or covered by
/// the scroll bar.
const SOCKET_GUTTER: f32 = SOCKET_R + 6.0;
/// How close a wire end has to be to a socket to connect, and a click to a wire to pick it.
const SOCKET_HIT: f32 = 16.0;
const WIRE_HIT: f32 = 8.0;
const MIN_COL: f32 = 340.0;
const MAX_COL: f32 = 440.0;
const MIN_WIRE_SPACE: f32 = 40.0;
/// The line above the columns: a hint, or the controls of the selected wire.
const BAR_H: f32 = 26.0;
const WIRE_COLOR: Color32 = Color32::from_rgb(80, 150, 220);
const SELECTED_COLOR: Color32 = Color32::from_rgb(245, 245, 250);
/// A strip quieter than this has nothing flowing down its wires.
const ACTIVE_DB: f32 = -50.0;

/// The narrowest window the two columns and the wires between them fit in.
pub const MIN_WIDTH: f32 = 2.0 * MIN_COL + MIN_WIRE_SPACE;

// SECTION: State
/// What the Patchbay remembers between frames. UI only: none of it goes to the daemon.
#[derive(Clone, Debug, Default)]
pub struct PatchState {
    /// The motion of the source cards and of the bus cards.
    strips: Cards<MAX_STRIPS>,
    buses: Cards<MAX_BUSES>,
    /// The card being dragged by its handle, and where its top edge is.
    held: Option<usize>,
    held_top: f32,
    /// The strip whose socket a new wire is being dragged from.
    wiring: Option<u8>,
    /// The bus whose socket a new wire is being dragged from (the same gesture the other way round).
    wiring_bus: Option<u8>,
    /// The wire whose gain is open: (strip, bus).
    pub selected: Option<(u8, u8)>,
    /// Where each bus socket was last frame: the targets of a wire being dropped.
    bus_sockets: Vec<(u8, Pos2)>,
    /// The same for the source sockets, the targets of a wire pulled from a bus.
    source_sockets: Vec<(u8, Pos2)>,
    /// A label being typed into.
    editing: Option<(Target, String)>,
    /// The visible part of the (sources, buses) columns last frame, scroll bars excluded.
    pub views: Option<(Rect, Rect)>,
}

/// The motion of one column of cards: where each card's top edge is, and how far each card's
/// drawer is open. Strips and buses move the same way, so the two share this.
#[derive(Clone, Debug)]
struct Cards<const N: usize> {
    /// Each card's top edge, springing toward its slot.
    tops: [Spring; N],
    placed: [bool; N],
    /// How tall each card's drawer is right now, springing toward its full size or toward 0.
    open: [Spring; N],
    /// The slot each card was aiming at last frame, and the order that gave.
    last_top: [f32; N],
    last_order: Vec<usize>,
}

impl<const N: usize> Default for Cards<N> {
    fn default() -> Self {
        Self {
            tops: [Spring::default(); N],
            placed: [false; N],
            open: [Spring::default(); N],
            last_top: [0.0; N],
            last_order: Vec::new(),
        }
    }
}

impl<const N: usize> Cards<N> {
    /// Move every drawer toward open (`size` tall) or shut. `cards` is (card, wants it open).
    /// True while one is still moving.
    fn step_drawers(&mut self, cards: &[(usize, bool)], size: f32, springy: bool, dt: f32) -> bool {
        let mut moving = false;
        for &(i, want) in cards {
            let target = if want { size } else { 0.0 };
            if !self.placed[i] || !springy {
                self.open[i].snap(target);
            } else {
                self.open[i].step(target, dt);
                moving |= !self.open[i].settled(target);
            }
        }
        moving
    }

    /// The card's height with its drawer as far open as it is now.
    // ? Clamped: the spring overshoots by a few percent, and a drawer taller than its contents
    // ? would show an empty strip under them.
    fn height(&self, i: usize, size: f32) -> f32 {
        CARD_H + self.open[i].pos.clamp(0.0, size)
    }

    /// Move every top edge toward its slot (`slots`, in `order`). The card in `held` is under the
    /// pointer instead. True while one is still moving.
    fn follow(
        &mut self,
        slots: &[(usize, f32)],
        order: &[usize],
        held: Option<(usize, f32)>,
        springy: bool,
        dt: f32,
    ) -> bool {
        // ? When only a drawer opened or shut, the order did not change and every slot moved by
        // ? exactly what the drawer grew: the card is carried along by that amount so it keeps
        // ? pace with the drawer above it. Without this the spring would lag behind and the
        // ? card would sit on top of the opening drawer. A change of order (a card dropped, one
        // ? shown or hidden) is NOT carried: that is what the spring is for.
        let carry = self.last_order == order;
        let mut moving = false;
        for &(i, target) in slots {
            if let Some((h, top)) = held.filter(|&(h, _)| h == i) {
                debug_assert_eq!(h, i);
                self.tops[i].snap(top);
            } else if !self.placed[i] || !springy {
                self.tops[i].snap(target);
                self.placed[i] = true;
            } else {
                if carry {
                    self.tops[i].pos += target - self.last_top[i];
                }
                self.tops[i].step(target, dt);
                moving |= !self.tops[i].settled(target);
            }
            self.last_top[i] = target;
        }
        self.last_order = order.to_vec();
        moving
    }
}

impl PatchState {
    /// Is a card being dragged or a wire being pulled? (The tests ask.)
    pub fn busy(&self) -> bool {
        self.held.is_some() || self.wiring.is_some() || self.wiring_bus.is_some()
    }
}
// !SECTION: State

// SECTION: Sizes
fn drawer_h_strip(buses: usize) -> f32 {
    // Picker and status line, one row per send, pan, distance, the four IntelliPan sliders, the
    // inspector button.
    12.0 + 36.0 + buses as f32 * ROW_H + 6.0 * ROW_H + 22.0
}

const DRAWER_H_BUS: f32 = 12.0 + 44.0 + 34.0;

// !SECTION: Sizes

/// Is there room for the Patchbay at this width? (Inspector column included.)
pub fn fits(available_width: f32, inspector_open: bool) -> bool {
    let reserved = if inspector_open {
        crate::inspector::DRAWER_W + 8.0
    } else {
        0.0
    };
    available_width - reserved >= MIN_WIDTH
}

// SECTION: The view
pub fn patchbay(ui: &mut Ui, cx: &mut Ctx<'_>) {
    let inspector_open = cx.view.drawer.is_some();
    if cx.narrow || !fits(ui.available_width(), inspector_open) {
        ui.label(
            RichText::new(format!(
                "The Patchbay needs a window about {} px wide; showing the matrix.",
                MIN_WIDTH as u32
            ))
            .weak(),
        );
        crate::matrix::matrix(ui, cx);
        return;
    }
    drop_stale_selection(cx);

    // The background takes clicks on wires. It is created first, so every card and socket is
    // above it and takes its own clicks.
    let area = ui.available_rect_before_wrap();
    let bg = ui.interact(area, ui.id().with("patchbay-bg"), Sense::click());
    wire_bar(
        ui,
        cx,
        Rect::from_min_size(area.min, vec2(area.width(), BAR_H)),
    );
    let area = Rect::from_min_max(pos2(area.min.x, area.min.y + BAR_H + 4.0), area.max);

    let inspector_w = if inspector_open {
        crate::inspector::DRAWER_W + 8.0
    } else {
        0.0
    };
    let usable = area.width() - inspector_w;
    let col_w = ((usable - 2.0 * MIN_WIRE_SPACE) / 2.0).clamp(MIN_COL, MAX_COL);
    let left = Rect::from_min_size(area.min, vec2(col_w, area.height()));
    let right = Rect::from_min_size(
        pos2(area.min.x + usable - col_w, area.min.y),
        vec2(col_w, area.height()),
    );
    // Cards leave the scroll bar and the socket their own room.
    let card_w = col_w - ui.spacing().scroll.allocated_width() - SOCKET_GUTTER;

    let mut sources: Vec<(u8, Pos2)> = Vec::new();
    let mut left_ui = ui.new_child(UiBuilder::new().id_salt("patch-left").max_rect(left));
    let seen_left = egui::ScrollArea::vertical()
        .id_salt("patchbay-sources")
        .auto_shrink([false, false])
        .show_snapped(&mut left_ui, |ui| {
            source_column(ui, cx, card_w, &mut sources)
        })
        .inner_rect;
    let mut buses: Vec<(u8, Pos2)> = Vec::new();
    let mut right_ui = ui.new_child(UiBuilder::new().id_salt("patch-right").max_rect(right));
    let seen_right = egui::ScrollArea::vertical()
        .id_salt("patchbay-buses")
        .auto_shrink([false, false])
        .show_snapped(&mut right_ui, |ui| bus_column(ui, cx, card_w, &mut buses))
        .inner_rect;
    cx.view.patch.views = Some((seen_left, seen_right));

    if let Some(t) = cx.view.drawer {
        let rect = Rect::from_min_size(
            pos2(area.max.x - crate::inspector::DRAWER_W, area.min.y),
            vec2(crate::inspector::DRAWER_W, area.height()),
        );
        ui.scope_builder(UiBuilder::new().max_rect(rect), |ui| {
            crate::inspector::drawer(ui, cx, t, area.height());
        });
    }

    let wires = Rect::from_min_max(
        pos2(area.min.x, area.min.y),
        pos2(area.min.x + usable, area.max.y),
    );
    // The wire under the pointer, in the gap where a click picks it.
    let pointer = ui.input(|i| i.pointer.interact_pos());
    let hovered = pointer
        .filter(|_| {
            bg.hovered() && cx.view.patch.wiring.is_none() && cx.view.patch.wiring_bus.is_none()
        })
        .and_then(|p| wire_at(cx, &sources, &buses, p));
    draw_wires(ui, cx, wires, &sources, &buses, hovered);
    cx.view.patch.bus_sockets = buses.clone();
    cx.view.patch.source_sockets = sources.clone();

    // Clicking a wire picks or removes it; clicking empty space drops the selection.
    // ? `command` is Cmd on a Mac and the same as `ctrl` elsewhere.
    let remove = ui.input(|i| i.modifiers.shift || i.modifiers.ctrl || i.modifiers.command);
    if bg.clicked() && remove {
        if let Some((s, b)) = pointer.and_then(|p| wire_at(cx, &sources, &buses, p)) {
            disconnect(cx, s, b);
        }
    } else if bg.secondary_clicked() {
        cx.view.patch.selected = pointer.and_then(|p| wire_at(cx, &sources, &buses, p));
    } else if bg.clicked() {
        cx.view.patch.selected = None;
    }
    if hovered.is_some() {
        bg.on_hover_text_at_pointer("Right-click: level. Shift+click or Ctrl+click: remove.");
    }

    // ? A gesture whose widget vanished (a card scrolled away, the window lost the mouse) would
    // ? otherwise leave a wire or a card stuck to the pointer.
    if !ui.input(|i| i.pointer.any_down()) {
        cx.view.patch.wiring = None;
        cx.view.patch.wiring_bus = None;
        cx.view.patch.held = None;
    }
}

fn disconnect(cx: &mut Ctx<'_>, s: u8, b: u8) {
    let send = cx.snap.strips[usize::from(s)].config.sends[usize::from(b)];
    cx.out.send(Command::Route {
        strip: s,
        bus: b,
        send: RouteSend {
            enabled: false,
            ..send
        },
    });
    if cx.view.patch.selected == Some((s, b)) {
        cx.view.patch.selected = None;
    }
}

/// The selected wire may have been switched off (by someone else, or by the bar): forget it.
fn drop_stale_selection(cx: &mut Ctx<'_>) {
    if let Some((s, b)) = cx.view.patch.selected {
        let on = cx
            .snap
            .strips
            .get(usize::from(s))
            .and_then(|st| st.config.sends.get(usize::from(b)))
            .is_some_and(|send| send.enabled);
        if !on {
            cx.view.patch.selected = None;
        }
    }
}

/// The line above the columns: how to use the wires, or the selected wire's controls. It always
/// takes the same room, so picking a wire does not move the cards.
fn wire_bar(ui: &mut Ui, cx: &mut Ctx<'_>, rect: Rect) {
    let mut bar = ui.new_child(
        UiBuilder::new()
            .id_salt("patch-wire-bar")
            .max_rect(rect)
            .layout(Layout::left_to_right(Align::Center)),
    );
    let ui = &mut bar;
    let Some((s, b)) = cx.view.patch.selected else {
        ui.label(
            RichText::new(
                "Drag a socket to a bus to connect, again to disconnect. \
                 Right-click a wire for its level, Shift or Ctrl+click removes it.",
            )
            .size(12.0)
            .color(theme::TEXT_WEAK),
        );
        return;
    };
    let send = cx.snap.strips[usize::from(s)].config.sends[usize::from(b)];
    let label = cx.snap.strips[usize::from(s)].config.label;
    ui.label(
        RichText::new(format!(
            "{} > {}",
            truncate(label.as_str(), 14),
            bus_name(cx.snap, usize::from(b))
        ))
        .strong(),
    );
    let mut gain = send.gain_db;
    let name = format!("Wire gain strip {} bus {}", s + 1, b + 1);
    if hslider(ui, &name, &mut gain, &GAIN, 290.0, true).changed() {
        cx.out.send(Command::Route {
            strip: s,
            bus: b,
            send: RouteSend {
                gain_db: gain,
                ..send
            },
        });
    }
    let cut = ui.button("Disconnect");
    widgets::name(
        &cut,
        WidgetType::Button,
        format!("Disconnect strip {} from bus {}", s + 1, b + 1),
    );
    if cut.clicked() {
        disconnect(cx, s, b);
    }
    if ui
        .add(egui::Button::new(theme::close_x()).small())
        .on_hover_text("Close")
        .clicked()
    {
        cx.view.patch.selected = None;
    }
}
// !SECTION: The view

// SECTION: Wires
/// All wires as (strip, bus, curve), for the sockets drawn this frame.
fn all_wires(
    cx: &Ctx<'_>,
    sources: &[(u8, Pos2)],
    buses: &[(u8, Pos2)],
) -> Vec<(u8, u8, [Pos2; 4])> {
    let mut out = Vec::new();
    for &(s, from) in sources {
        for &(b, to) in buses {
            if cx.snap.strips[usize::from(s)].config.sends[usize::from(b)].enabled {
                out.push((s, b, motion::wire(from, to)));
            }
        }
    }
    out
}

/// The wire closest to `p`, if one is within reach.
fn wire_at(
    cx: &Ctx<'_>,
    sources: &[(u8, Pos2)],
    buses: &[(u8, Pos2)],
    p: Pos2,
) -> Option<(u8, u8)> {
    all_wires(cx, sources, buses)
        .into_iter()
        .map(|(s, b, w)| (motion::distance_to_wire(&w, p), (s, b)))
        .filter(|(d, _)| *d <= WIRE_HIT)
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, sb)| sb)
}

fn curve_shape(curve: [Pos2; 4], width: f32, color: Color32) -> Shape {
    // ? egui anti-aliases path strokes, so the Eco profile's static wire is smooth too.
    Shape::CubicBezier(egui::epaint::CubicBezierShape::from_points_stroke(
        curve,
        false,
        Color32::TRANSPARENT,
        Stroke::new(width, color),
    ))
}

fn draw_wires(
    ui: &mut Ui,
    cx: &Ctx<'_>,
    clip: Rect,
    sources: &[(u8, Pos2)],
    buses: &[(u8, Pos2)],
    hovered: Option<(u8, u8)>,
) {
    let painter = ui.painter_at(clip);
    let time = ui.input(|i| i.time);
    for (s, b, curve) in all_wires(cx, sources, buses) {
        let selected = cx.view.patch.selected == Some((s, b));
        let live = strip_peak(cx, usize::from(s)) > ACTIVE_DB;
        let (color, width) = if selected {
            (SELECTED_COLOR, 3.5_f32)
        } else if hovered == Some((s, b)) {
            (theme::ACCENT, 4.0_f32)
        } else if live {
            (WIRE_COLOR, 2.5_f32)
        } else {
            (WIRE_COLOR.gamma_multiply(0.55), 2.0_f32)
        };
        painter.add(curve_shape(curve, width, color));
        if cx.gfx.wire_particles && live {
            for t in motion::particle_positions(time, 3, 0.6) {
                painter.circle_filled(motion::bezier_at(&curve, t), 2.6, Color32::WHITE);
            }
        }
    }
    // The wire being pulled: red when letting go would remove a connection.
    if let Some(s) = cx.view.patch.wiring {
        if let (Some(&(_, from)), Some(p)) = (
            sources.iter().find(|(i, _)| *i == s),
            ui.input(|i| i.pointer.latest_pos()),
        ) {
            let snap_to = nearest_bus(&cx.view.patch.bus_sockets, p);
            let end = snap_to.map_or(p, |(_, at)| at);
            let removes = snap_to.is_some_and(|(b, _)| {
                cx.snap.strips[usize::from(s)].config.sends[usize::from(b)].enabled
            });
            let color = if removes {
                theme::BAD
            } else {
                SELECTED_COLOR.gamma_multiply(0.8)
            };
            painter.add(curve_shape(motion::wire(from, end), 3.0, color));
        }
    }
    // ? The same wire pulled from a bus socket toward a source. It is still drawn source to bus
    // ? (the curve leaves a source on its right and enters a bus on its left), so the end that
    // ? follows the pointer is the source end.
    if let Some(b) = cx.view.patch.wiring_bus {
        if let (Some(&(_, to)), Some(p)) = (
            buses.iter().find(|(i, _)| *i == b),
            ui.input(|i| i.pointer.latest_pos()),
        ) {
            let snap_to = nearest_bus(&cx.view.patch.source_sockets, p);
            let start = snap_to.map_or(p, |(_, at)| at);
            let removes = snap_to.is_some_and(|(s, _)| {
                cx.snap.strips[usize::from(s)].config.sends[usize::from(b)].enabled
            });
            let color = if removes {
                theme::BAD
            } else {
                SELECTED_COLOR.gamma_multiply(0.8)
            };
            painter.add(curve_shape(motion::wire(start, to), 3.0, color));
        }
    }
}

fn nearest_bus(buses: &[(u8, Pos2)], p: Pos2) -> Option<(u8, Pos2)> {
    buses
        .iter()
        .map(|&(b, at)| (at.distance(p), (b, at)))
        .filter(|(d, _)| *d <= SOCKET_HIT * 1.5)
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, v)| v)
}

// !SECTION: Wires

// SECTION: Source cards
fn source_column(ui: &mut Ui, cx: &mut Ctx<'_>, card_w: f32, sockets: &mut Vec<(u8, Pos2)>) {
    let shown = cx.view.strips_shown;
    let orders: Vec<u8> = cx.snap.ui.strips.iter().map(|c| c.card_order).collect();
    let dt = ui.input(|i| i.stable_dt);
    let springy = cx.gfx.card_spring_physics;
    // * A drawer opens and shuts by growing or shrinking its card, so the cards below are carried
    // * along instead of being overlapped.
    let size = drawer_h_strip(cx.visible_buses().len());
    let wants: Vec<(usize, bool)> = (0..shown)
        .filter(|&i| !cx.strip_hidden(i))
        .map(|i| (i, cx.snap.ui.strips[i].expanded_in_cards))
        .collect();
    let mut moving = cx.view.patch.strips.step_drawers(&wants, size, springy, dt);
    let heights: Vec<f32> = (0..MAX_STRIPS)
        .map(|i| {
            if i < shown && !cx.strip_hidden(i) {
                cx.view.patch.strips.height(i, size)
            } else {
                0.0
            }
        })
        .collect();
    let height = |i: usize| heights[i];
    // ? A deleted strip has no card; its slot is left out of the order.
    let mut order = motion::card_order(shown, &orders);
    order.retain(|&i| !cx.strip_hidden(i));
    let held = cx
        .view
        .patch
        .held
        .filter(|&h| h < shown && !cx.strip_hidden(h));
    let display = match held {
        Some(h) => motion::order_while_dragging(
            &order,
            h,
            cx.view.patch.held_top + heights[h] / 2.0,
            &height,
            GAP,
        ),
        None => order.clone(),
    };
    let tops = motion::slot_tops(&display, &height, GAP);
    let content_h = tops.last().map_or(0.0, |&(i, t)| t + heights[i] + GAP) + 32.0;
    let (area, _) = ui.allocate_exact_size(vec2(card_w + SOCKET_GUTTER, content_h), Sense::hover());

    // Move every card toward its slot.
    let st = &mut cx.view.patch;
    let held_at = held.map(|h| (h, st.held_top));
    moving |= st.strips.follow(&tops, &display, held_at, springy, dt);
    if moving {
        // ? A spring that has not come to rest needs its next frame now; the governor's timer
        // ? may be 200 ms away. This ends by itself when every card is settled, and it only
        // ? starts after a gesture, so it is not the unconditional repaint law 5 forbids.
        ui.ctx().request_repaint();
    }

    // Draw in slot order, the held card last so it floats above the others.
    let mut draw_order: Vec<usize> = display.clone();
    if let Some(h) = held {
        draw_order.retain(|&i| i != h);
        draw_order.push(h);
    }
    let mut dropped: Option<Vec<usize>> = None;
    for i in draw_order {
        let top = cx.view.patch.strips.tops[i].pos;
        let rect = Rect::from_min_size(area.min + vec2(0.0, top), vec2(card_w, heights[i]));
        let outcome = strip_card(ui, cx, i, rect, held == Some(i), sockets, size);
        if outcome.dropped {
            dropped = Some(display.clone());
        }
    }
    if let Some(new_order) = dropped {
        let ranks = motion::ranks(&new_order, MAX_STRIPS);
        cx.out.edit_layout(cx.snap, |l| {
            for &i in &new_order {
                l.strips[i].card_order = ranks[i];
            }
        });
    }

    // "+" for another strip.
    if cx.can_add_strip() {
        let rect = Rect::from_min_size(pos2(area.min.x, area.max.y - 28.0), vec2(28.0, 24.0));
        let b = ui.put(rect, Button::new("+"));
        widgets::name(&b, WidgetType::Button, "Show another strip");
        if b.clicked() {
            cx.add_strip();
        }
    }
}

#[derive(Default)]
struct CardOutcome {
    dropped: bool,
}

fn strip_peak(cx: &Ctx<'_>, i: usize) -> f32 {
    let ch = usize::from(cx.snap.strips[i].config.channels).clamp(1, 8);
    cx.strip_levels(i).map_or(-120.0, |l| {
        l.peak_db[..ch].iter().copied().fold(-120.0, f32::max)
    })
}

fn bus_peak(cx: &Ctx<'_>, b: usize) -> f32 {
    let ch = usize::from(cx.snap.buses[b].config.channels).clamp(1, 8);
    cx.bus_levels(b).map_or(-120.0, |l| {
        l.peak_db[..ch].iter().copied().fold(-120.0, f32::max)
    })
}

/// Card background: the level as tiles from the left edge, coloured by zone like the meters.
fn card_background(ui: &Ui, header: Rect, peak_db: f32, base: Color32, tilt: Option<f32>) {
    let painter = ui.painter();
    if let Some(angle) = tilt {
        let corners = [
            header.left_top(),
            header.right_top(),
            header.right_bottom(),
            header.left_bottom(),
        ];
        let turned = motion::rotate_around(header.center(), angle, corners);
        painter.add(Shape::convex_polygon(
            turned.to_vec(),
            theme::RAISED,
            Stroke::new(1.0_f32, theme::TEXT_WEAK),
        ));
        return;
    }
    painter.rect_filled(header, CornerRadius::same(6), base);
    let inner = header.shrink2(vec2(5.0, 3.0));
    let tiles = (inner.width() / 7.0).floor().max(1.0) as usize;
    let step = inner.width() / tiles as f32;
    let level = db_to_pos(peak_db);
    for t in 0..tiles {
        let at = (t as f32 + 0.5) / tiles as f32;
        if at > level {
            break;
        }
        let x = inner.left() + t as f32 * step;
        let tile = Rect::from_min_max(pos2(x, inner.top()), pos2(x + step - 1.5, inner.bottom()));
        painter.rect_filled(
            tile,
            CornerRadius::ZERO,
            theme::zone_color(pos_to_db(at)).gamma_multiply(0.22),
        );
    }
}

fn kind_badge(src: &SourceEndpoint) -> (&'static str, Color32) {
    match src {
        SourceEndpoint::Unassigned => ("None", Color32::from_gray(80)),
        SourceEndpoint::HardwareInput { .. } => ("Mic", Color32::from_rgb(52, 112, 170)),
        SourceEndpoint::DeviceLoopback { .. } => ("Loop", Color32::from_rgb(104, 94, 178)),
        SourceEndpoint::ProcessLoopback { .. } => ("App", Color32::from_rgb(164, 100, 48)),
        SourceEndpoint::VirtualInput { .. } => ("Virt", Color32::from_rgb(70, 134, 96)),
        SourceEndpoint::AndroidMic { .. } | SourceEndpoint::AndroidPlaybackCapture { .. } => {
            ("Phone", Color32::from_rgb(52, 112, 170))
        }
        SourceEndpoint::LanIn(_) => NET_BADGE,
    }
}

const NET_BADGE: (&str, Color32) = ("Net", Color32::from_rgb(36, 132, 132));

fn badge(ui: &mut Ui, text: &str, color: Color32) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(vec2(36.0, 18.0), Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::same(9), color);
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        text,
        egui::FontId::proportional(10.5),
        Color32::WHITE,
    );
    resp
}

fn socket(
    ui: &mut Ui,
    at: Pos2,
    id: impl std::hash::Hash,
    name: String,
    lit: bool,
) -> egui::Response {
    let rect = Rect::from_center_size(at, vec2(SOCKET_HIT * 1.4, SOCKET_HIT * 1.4));
    let resp = ui.interact(rect, ui.id().with(id), Sense::click_and_drag());
    widgets::name(&resp, WidgetType::Button, name);
    let fill = if lit || resp.hovered() || resp.dragged() {
        SELECTED_COLOR
    } else {
        Color32::from_gray(160)
    };
    ui.painter().circle_filled(at, SOCKET_R, theme::INSET);
    ui.painter()
        .circle_stroke(at, SOCKET_R, Stroke::new(2.0_f32, fill));
    resp
}

/// A label that turns into a text box on double-click. Enter keeps the edit, Escape drops it.
/// Returns the new text when one was committed.
fn label_edit(
    ui: &mut Ui,
    cx: &mut Ctx<'_>,
    t: Target,
    shown: &str,
    n: usize,
    kind: &str,
) -> Option<String> {
    let editing_here = cx.view.patch.editing.as_ref().is_some_and(|(e, _)| *e == t);
    if editing_here {
        let mut done = None;
        if let Some((_, buf)) = cx.view.patch.editing.as_mut() {
            let r = ui.add(
                TextEdit::singleline(buf)
                    .desired_width(ui.available_width().max(40.0))
                    .char_limit(24),
            );
            widgets::name(&r, WidgetType::TextEdit, format!("Label of {kind} {n}"));
            if !r.has_focus() && !r.lost_focus() {
                r.request_focus();
            }
            let escape = ui.input(|i| i.key_pressed(egui::Key::Escape));
            if escape {
                done = Some(None);
            } else if r.lost_focus() {
                done = Some(Some(buf.trim().to_owned()));
            }
        }
        if let Some(result) = done {
            cx.view.patch.editing = None;
            return result.filter(|s| !s.is_empty());
        }
        None
    } else {
        let l = ui.add(
            egui::Label::new(RichText::new(shown).strong())
                .truncate()
                .selectable(false)
                .sense(Sense::click()),
        );
        widgets::name(&l, WidgetType::Button, format!("Name of {kind} {n}"));
        if l.double_clicked() {
            cx.view.patch.editing = Some((t, shown.to_owned()));
        }
        None
    }
}

/// The width of a card's fader: what is left after the fixed parts, within reason.
fn card_fader_w(card_w: f32) -> f32 {
    (card_w - 284.0).clamp(54.0, 120.0)
}

fn word_toggle(ui: &mut Ui, text: &str, on: bool, color: Color32) -> egui::Response {
    ui.add(toggle_button(text, on, color, vec2(38.0, 22.0)))
}

fn arrow_button(ui: &mut Ui, expanded: bool) -> egui::Response {
    let arrow = if expanded {
        theme::icon::CARET_UP
    } else {
        theme::icon::CARET_DOWN
    };
    ui.add(Button::new(RichText::new(arrow).size(12.0)).min_size(vec2(22.0, 22.0)))
}

fn strip_card(
    ui: &mut Ui,
    cx: &mut Ctx<'_>,
    i: usize,
    rect: Rect,
    held: bool,
    sockets: &mut Vec<(u8, Pos2)>,
    drawer_size: f32,
) -> CardOutcome {
    let n = i + 1;
    let cfg = cx.snap.strips[i].config;
    let expanded = cx.snap.ui.strips[i].expanded_in_cards;
    let header = Rect::from_min_size(rect.min, vec2(rect.width(), CARD_H));
    let mut outcome = CardOutcome::default();

    let tilt = (held && cx.gfx.card_spring_physics)
        .then(|| motion::tilt(ui.input(|i| i.pointer.velocity().x)));
    card_background(ui, header, strip_peak(cx, i), theme::STRIP_BG, tilt);

    // The header row.
    let inner = header.shrink2(vec2(8.0, 0.0));
    // ? `id_salt` matters: without it every card's row gets the same widget ids, so the drag
    // ? handles of different cards would be one widget to egui and a drag could not tell them apart.
    let mut row = ui.new_child(
        UiBuilder::new()
            .id_salt(("patch-strip-row", i))
            .max_rect(inner)
            .layout(Layout::left_to_right(Align::Center)),
    );
    row.spacing_mut().item_spacing = vec2(6.0, 0.0);
    row.spacing_mut().button_padding = vec2(3.0, 1.0);
    let ui2 = &mut row;

    // Handle: drag to reorder.
    // ? The id is spelled out on purpose. egui derives a child ui's automatic widget ids from the
    // ? ORDER the children were made in, and the held card is drawn last, so its automatic id would
    // ? change the moment the drag starts and egui would drop the drag. An explicit id does not move.
    let (hrect, _) = ui2.allocate_exact_size(vec2(14.0, 28.0), Sense::hover());
    let handle = ui2.interact(hrect, egui::Id::new(("patch-handle", i)), Sense::drag());
    widgets::name(&handle, WidgetType::Button, format!("Move card strip {n}"));
    for dy in [-8.0_f32, 0.0, 8.0] {
        for dx in [-3.0_f32, 3.0] {
            ui2.painter()
                .circle_filled(hrect.center() + vec2(dx, dy), 1.4, theme::TEXT_WEAK);
        }
    }
    if handle.drag_started() {
        let st = &mut cx.view.patch;
        st.held = Some(i);
        st.held_top = st.strips.tops[i].pos;
    }
    if handle.dragged() && cx.view.patch.held == Some(i) {
        cx.view.patch.held_top += handle.drag_delta().y;
    }
    if handle.drag_stopped() && cx.view.patch.held == Some(i) {
        cx.view.patch.held = None;
        outcome.dropped = true;
    }

    match network_name(cx.snap, i) {
        Some(stream) => {
            badge(ui2, NET_BADGE.0, NET_BADGE.1)
                .on_hover_text(format!("Fed by the network stream {stream}"));
        }
        None => {
            let (word, color) = kind_badge(&cfg.source);
            badge(ui2, word, color);
        }
    }

    // Right-hand controls first, so the label gets whatever is left.
    ui2.with_layout(Layout::right_to_left(Align::Center), |ui| {
        ui.spacing_mut().item_spacing = vec2(5.0, 0.0);
        let e = arrow_button(ui, expanded);
        widgets::name(&e, WidgetType::Button, format!("Expand card strip {n}"));
        if e.clicked() {
            cx.out
                .edit_layout(cx.snap, |l| l.strips[i].expanded_in_cards = !expanded);
        }
        // ? This layout adds from the right edge inwards, so the order on screen (left to right)
        // ? Mono, Solo, Mute is the order of adding Mute, Solo, Mono; it matches the Strips view.
        let m = word_toggle(ui, "Mute", cfg.mute, theme::MUTE);
        widgets::name(&m, WidgetType::Button, format!("Mute strip {n}"));
        if m.clicked() {
            cx.out.send(Command::StripMute {
                strip: i as u8,
                mute: !cfg.mute,
            });
        }
        let s = word_toggle(ui, "Solo", cfg.solo, theme::SOLO);
        widgets::name(&s, WidgetType::Button, format!("Solo strip {n}"));
        if s.clicked() {
            cx.out.send(Command::StripSolo {
                strip: i as u8,
                solo: !cfg.solo,
            });
        }
        if let Some(mode) =
            crate::strips::mono_button(ui, &format!("Mono strip {n}"), cfg.mode, vec2(38.0, 22.0))
        {
            cx.out.send(Command::StripMode {
                strip: i as u8,
                mode,
            });
        }
        let mut gain = cfg.gain_db;
        let name = format!("Fader strip {n}");
        let width = card_fader_w(rect.width());
        if hslider(ui, &name, &mut gain, &GAIN, width, false).changed() {
            cx.out.send(Command::StripGain {
                strip: i as u8,
                gain_db: gain,
            });
        }
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            if let Some(text) = label_edit(
                ui,
                cx,
                Target::Strip(i as u8),
                cfg.label.as_str(),
                n,
                "strip",
            ) {
                cx.out.send(Command::StripLabel {
                    strip: i as u8,
                    label: text,
                });
            }
        });
    });

    // The socket on the card's inner edge.
    let at = pos2(header.right(), header.center().y);
    let lit = cx.view.patch.wiring == Some(i as u8);
    let sock = socket(
        ui,
        at,
        ("pb-src", i),
        format!("Output socket strip {n}"),
        lit,
    );
    if sock.drag_started() {
        cx.view.patch.wiring = Some(i as u8);
    }
    if sock.drag_stopped() && cx.view.patch.wiring == Some(i as u8) {
        cx.view.patch.wiring = None;
        if let Some(p) = ui.input(|inp| inp.pointer.interact_pos()) {
            if let Some((b, _)) = nearest_bus(&cx.view.patch.bus_sockets, p) {
                // Dropping on a bus it already feeds removes that connection.
                let current = cfg.sends[usize::from(b)];
                cx.out.send(Command::Route {
                    strip: i as u8,
                    bus: b,
                    send: RouteSend {
                        enabled: !current.enabled,
                        ..current
                    },
                });
            }
        }
    }
    sockets.push((i as u8, at));

    // ? Shown for as long as any of it is open, not only while `expanded` is set: the drawer
    // ? slides shut after the arrow was clicked.
    if rect.height() > CARD_H + 0.5 {
        let body = Rect::from_min_max(pos2(rect.min.x, header.max.y), rect.max);
        strip_drawer(ui, cx, i, body, drawer_size);
    }
    outcome
}

fn strip_drawer(ui: &mut Ui, cx: &mut Ctx<'_>, i: usize, body: Rect, full_h: f32) {
    let n = i + 1;
    ui.painter().rect_filled(
        body.shrink2(vec2(0.0, 2.0)),
        CornerRadius::same(6),
        theme::INSET,
    );
    // ? The contents are laid out at their full size and only the part inside `body` is drawn
    // ? (and answers the pointer): the drawer unrolls downwards instead of squashing or spilling
    // ? over the next card.
    let full = Rect::from_min_size(body.min, vec2(body.width(), full_h));
    let mut d = ui.new_child(
        UiBuilder::new()
            .id_salt(("patch-strip-drawer", i))
            .max_rect(full.shrink2(vec2(12.0, 8.0)))
            .layout(Layout::top_down(Align::LEFT)),
    );
    d.set_clip_rect(body.intersect(ui.clip_rect()));
    d.spacing_mut().item_spacing = vec2(6.0, 4.0);
    d.spacing_mut().button_padding = vec2(4.0, 1.0);
    let ui = &mut d;

    source_picker(ui, cx, i, PICKER_W);
    link_line(ui, &cx.snap.strips[i].link);

    let slider_w = (ui.available_width() - 76.0).clamp(140.0, 260.0);
    for b in cx.visible_buses() {
        let send = cx.snap.strips[i].config.sends[b];
        ui.horizontal(|ui| {
            let mut on = send.enabled;
            let c = ui
                .allocate_ui_with_layout(
                    vec2(64.0, 20.0),
                    Layout::left_to_right(Align::Center),
                    |ui| {
                        ui.set_min_width(64.0);
                        ui.checkbox(&mut on, bus_name(cx.snap, b))
                    },
                )
                .inner;
            widgets::name(
                &c,
                WidgetType::Checkbox,
                format!("Send strip {n} to bus {}", b + 1),
            );
            c.clone().on_hover_text(bus_hint(cx.snap, cx.devices, b));
            if c.changed() {
                cx.out.send(Command::Route {
                    strip: i as u8,
                    bus: b as u8,
                    send: RouteSend {
                        enabled: on,
                        ..send
                    },
                });
            }
            let mut gain = send.gain_db;
            let name = format!("Send gain strip {n} bus {}", b + 1);
            ui.add_enabled_ui(send.enabled, |ui| {
                if hslider(ui, &name, &mut gain, &GAIN, slider_w, true).changed() {
                    cx.out.send(Command::Route {
                        strip: i as u8,
                        bus: b as u8,
                        send: RouteSend {
                            gain_db: gain,
                            ..send
                        },
                    });
                }
            });
        });
    }
    let cfg = cx.snap.strips[i].config;
    let row = |ui: &mut Ui, caption: &str, name: &str, value: &mut f32, spec| {
        ui.horizontal(|ui| {
            let (rect, _) = ui.allocate_exact_size(vec2(64.0, 20.0), Sense::hover());
            ui.painter().text(
                rect.left_center(),
                egui::Align2::LEFT_CENTER,
                caption,
                egui::FontId::proportional(12.0),
                theme::TEXT_WEAK,
            );
            hslider(ui, name, value, spec, slider_w, true).changed()
        })
        .inner
    };
    let mut pan = cfg.pan;
    if row(ui, "Pan", &format!("Pan strip {n}"), &mut pan, &PAN) {
        cx.out.send(Command::StripPan {
            strip: i as u8,
            pan,
        });
    }
    let mut depth = cfg.depth;
    if row(
        ui,
        "Distance",
        &format!("Distance strip {n}"),
        &mut depth,
        &DEPTH,
    ) {
        cx.out.send(Command::StripDepth {
            strip: i as u8,
            depth,
        });
    }
    // ? The Voice and Modulation panels as plain sliders: a card has no room for a pad.
    let mut fx = cfg.fx;
    let mut changed = false;
    changed |= row(
        ui,
        "Brightness",
        &format!("Brightness strip {n}"),
        &mut fx.bright,
        &BRIGHT,
    );
    changed |= row(ui, "Echo", &format!("Echo strip {n}"), &mut fx.echo, &ECHO);
    changed |= row(
        ui,
        "Mod across",
        &format!("Mod across strip {n}"),
        &mut fx.mod_rate,
        &MOD_RATE,
    );
    changed |= row(
        ui,
        "Mod up",
        &format!("Mod up strip {n}"),
        &mut fx.mod_depth,
        &MOD_DEPTH,
    );
    if changed {
        cx.out.send(Command::StripFx { strip: i as u8, fx });
    }
    inspector_button(
        ui,
        cx,
        Target::Strip(i as u8),
        format!("Open inspector strip {n}"),
    );
}

fn inspector_button(ui: &mut Ui, cx: &mut Ctx<'_>, t: Target, name: String) {
    let open = cx.view.drawer == Some(t);
    let b = ui.add(Button::new("Inspector ⏵").selected(open));
    widgets::name(&b, WidgetType::Button, name);
    if b.clicked() {
        cx.toggle_drawer(t);
    }
}
// !SECTION: Source cards

// SECTION: Bus cards
fn bus_column(ui: &mut Ui, cx: &mut Ctx<'_>, card_w: f32, sockets: &mut Vec<(u8, Pos2)>) {
    // ? A deleted bus has no card.
    let visible = cx.visible_buses();
    // * The same motion as the source cards: a drawer grows its card and the cards below glide
    // * down with it, and a card that appears or goes away moves the others by spring.
    let dt = ui.input(|i| i.stable_dt);
    let springy = cx.gfx.card_spring_physics;
    let wants: Vec<(usize, bool)> = visible
        .iter()
        .map(|&b| (b, cx.snap.ui.buses[b].expanded_in_cards))
        .collect();
    let mut moving = cx
        .view
        .patch
        .buses
        .step_drawers(&wants, DRAWER_H_BUS, springy, dt);
    let heights: Vec<f32> = (0..MAX_BUSES)
        .map(|b| {
            if visible.contains(&b) {
                cx.view.patch.buses.height(b, DRAWER_H_BUS)
            } else {
                0.0
            }
        })
        .collect();
    let tops = motion::slot_tops(&visible, &|b| heights[b], GAP);
    let content_h = tops.last().map_or(0.0, |&(b, t)| t + heights[b] + GAP) + 32.0;
    let (area, _) = ui.allocate_exact_size(vec2(card_w + SOCKET_GUTTER, content_h), Sense::hover());
    moving |= cx
        .view
        .patch
        .buses
        .follow(&tops, &visible, None, springy, dt);
    if moving {
        // ? See `source_column`: it ends by itself when every card is at rest.
        ui.ctx().request_repaint();
    }
    // The cards start one gutter in: their sockets are on the left edge.
    let left = area.min.x + SOCKET_GUTTER;
    for &b in &visible {
        let top = cx.view.patch.buses.tops[b].pos;
        let rect = Rect::from_min_size(pos2(left, area.min.y + top), vec2(card_w, heights[b]));
        bus_card(ui, cx, b, rect, sockets);
    }
    if cx.can_add_bus() {
        let rect = Rect::from_min_size(pos2(left, area.max.y - 28.0), vec2(28.0, 24.0));
        let b = ui.put(rect, Button::new("+"));
        widgets::name(&b, WidgetType::Button, "Show another bus");
        if b.clicked() {
            cx.add_bus();
        }
    }
}

fn bus_card(ui: &mut Ui, cx: &mut Ctx<'_>, b: usize, rect: Rect, sockets: &mut Vec<(u8, Pos2)>) {
    let n = b + 1;
    let cfg = cx.snap.buses[b].config;
    let expanded = cx.snap.ui.buses[b].expanded_in_cards;
    let header = Rect::from_min_size(rect.min, vec2(rect.width(), CARD_H));
    card_background(ui, header, bus_peak(cx, b), theme::BUS_BG, None);

    let inner = header.shrink2(vec2(8.0, 0.0));
    // ? `id_salt` per card: see `strip_card`.
    let mut row = ui.new_child(
        UiBuilder::new()
            .id_salt(("patch-bus-row", b))
            .max_rect(inner)
            .layout(Layout::left_to_right(Align::Center)),
    );
    row.spacing_mut().item_spacing = vec2(6.0, 0.0);
    row.spacing_mut().button_padding = vec2(3.0, 1.0);
    let ui2 = &mut row;
    ui2.add_space(8.0);
    badge(ui2, &bus_name(cx.snap, b), Color32::from_rgb(88, 88, 150))
        .on_hover_text(bus_hint(cx.snap, cx.devices, b));
    let streams = bus_sends(cx.snap, b);
    if !streams.is_empty() {
        let color = if worst(&streams) == Tone::Bad {
            theme::RECORD
        } else {
            NET_BADGE.1
        };
        let net = badge(ui2, NET_BADGE.0, color);
        widgets::name(
            &net,
            WidgetType::Label,
            format!("Bus {n} is sent over the network"),
        );
        let states: Vec<String> = streams
            .iter()
            .map(|(name, s)| format!("{name}: {}", s.text))
            .collect();
        net.on_hover_text(format!("Sent over the network\n{}", states.join("\n")));
    }
    ui2.with_layout(Layout::right_to_left(Align::Center), |ui| {
        ui.spacing_mut().item_spacing = vec2(5.0, 0.0);
        let e = arrow_button(ui, expanded);
        widgets::name(&e, WidgetType::Button, format!("Expand card bus {n}"));
        if e.clicked() {
            cx.out
                .edit_layout(cx.snap, |l| l.buses[b].expanded_in_cards = !expanded);
        }
        let m = word_toggle(ui, "Mute", cfg.mute, theme::MUTE);
        widgets::name(&m, WidgetType::Button, format!("Mute bus {n}"));
        if m.clicked() {
            cx.out.send(Command::BusMute {
                bus: b as u8,
                mute: !cfg.mute,
            });
        }
        if let Some(mode) =
            crate::strips::mono_button(ui, &format!("Mono bus {n}"), cfg.mode, vec2(38.0, 22.0))
        {
            cx.out.send(Command::BusMode { bus: b as u8, mode });
        }
        let mut gain = cfg.gain_db;
        let name = format!("Fader bus {n}");
        let width = card_fader_w(rect.width());
        if hslider(ui, &name, &mut gain, &GAIN, width, false).changed() {
            cx.out.send(Command::BusGain {
                bus: b as u8,
                gain_db: gain,
            });
        }
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            if let Some(text) =
                label_edit(ui, cx, Target::Bus(b as u8), cfg.label.as_str(), n, "bus")
            {
                cx.out.send(Command::BusLabel {
                    bus: b as u8,
                    label: text,
                });
            }
        });
    });

    let at = pos2(header.left(), header.center().y);
    let lit = cx.view.patch.wiring_bus == Some(b as u8);
    let sock = socket(ui, at, ("pb-bus", b), format!("Input socket bus {n}"), lit);
    if sock.drag_started() {
        cx.view.patch.wiring_bus = Some(b as u8);
    }
    if sock.drag_stopped() && cx.view.patch.wiring_bus == Some(b as u8) {
        cx.view.patch.wiring_bus = None;
        // ? Same result as dragging from the source to this bus: dropping on a source that
        // ? already feeds it removes that connection.
        if let Some(p) = ui.input(|inp| inp.pointer.interact_pos()) {
            if let Some((s, _)) = nearest_bus(&cx.view.patch.source_sockets, p) {
                let current = cx.snap.strips[usize::from(s)].config.sends[b];
                cx.out.send(Command::Route {
                    strip: s,
                    bus: b as u8,
                    send: RouteSend {
                        enabled: !current.enabled,
                        ..current
                    },
                });
            }
        }
    }
    sockets.push((b as u8, at));

    // ? As on a source card: drawn while any of it is open, laid out at full size, clipped to
    // ? the part that is open.
    if rect.height() > CARD_H + 0.5 {
        let body = Rect::from_min_max(pos2(rect.min.x, header.max.y), rect.max);
        ui.painter().rect_filled(
            body.shrink2(vec2(0.0, 2.0)),
            CornerRadius::same(6),
            theme::INSET,
        );
        let full = Rect::from_min_size(body.min, vec2(body.width(), DRAWER_H_BUS));
        let mut d = ui.new_child(
            UiBuilder::new()
                .id_salt(("patch-bus-drawer", b))
                .max_rect(full.shrink2(vec2(12.0, 8.0)))
                .layout(Layout::top_down(Align::LEFT)),
        );
        d.set_clip_rect(body.intersect(ui.clip_rect()));
        d.spacing_mut().item_spacing = vec2(6.0, 4.0);
        d.spacing_mut().button_padding = vec2(4.0, 1.0);
        sink_picker(&mut d, cx, b, PICKER_W);
        link_line(&mut d, &cx.snap.buses[b].link);
        inspector_button(
            &mut d,
            cx,
            Target::Bus(b as u8),
            format!("Open inspector bus {n}"),
        );
    }
}
// !SECTION: Bus cards
