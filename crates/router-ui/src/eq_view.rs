//! The full equaliser of one strip or bus. It fills the central area instead of the layout
//! while `ViewState::eq_open` is set: a header, the graph (`eq_graph`) and one card per band.
//!
//! * Every change applies at once: the view edits a copy of the 12 bands and sends it when it
//!   differs from what was drawn.
//! * Editing a value in the card of a band that is off switches the band on.

use crate::controls::{self, Keys, Spec, adjust, control_area};
use crate::eq_graph::{self, freq_text};
use crate::fx::{
    EQ_GAIN, EQ_Q, EQ_RANGE, EQ_THRESHOLD, TONE_KNOB, TONE_NAMES, freq_spec, kind_name,
    set_band_gain, tone_freq_spec, tone_knob_value, tone_text,
};
use crate::model::SpectrumView;
use crate::theme;
use crate::view::{Ctx, Target, ViewState, bus_name};
use crate::widgets;
use crate::widgets::ShowSnapped as _;
use app_core::eq_presets::{self, BUILTIN_FREQ, BUILTIN_GAIN, EqPresets, freq_list_text};
use app_core::types::{Command, StateSnapshot};
use app_core::ui_state::UiMode;
use audio_types::{
    AnalyzerSource, BusId, EQ_BANDS, EqBand, EqKind, StripId, TONE_BANDS, default_tone,
    effective_eq, sort_by_freq, tone_in_use,
};
use egui::text::{LayoutJob, TextFormat};
use egui::{
    Align, Align2, Button, ComboBox, CornerRadius, FontId, Id, Key, Layout, Pos2, Rect, RichText,
    Sense, Shape, Stroke, StrokeKind, TextEdit, Ui, UiBuilder, WidgetInfo, WidgetType, pos2, vec2,
};

/// A card is never narrower than this; the row scrolls sideways instead.
const CARD_MIN_W: f32 = 100.0;
const CARD_H: f32 = 178.0;
const CARD_GAP: f32 = 4.0;
/// Below this the page scrolls instead of squashing the graph further.
const GRAPH_MIN_H: f32 = 170.0;
const ROW_H: f32 = 19.0;

// SECTION: State
/// What the equaliser view remembers between frames.
#[derive(Clone, Debug, Default)]
pub struct EqUi {
    /// The band whose node and card are highlighted.
    pub selected: Option<usize>,
    /// Scroll the card row to the selected band once.
    pub reveal: bool,
    /// The graph's gain scale while a node is being dragged.
    pub held_range: Option<f32>,
    /// Keep the tone overlay up while a knob is being dragged, even if it passes through zero
    /// (zero is "off"), so the knob does not vanish under the pointer.
    tone_pinned: bool,
    /// The preset last picked in each of the two drop-downs (see `PresetKind`), by name.
    pick: [Option<String>; 2],
    /// What is typed in each of the two "name" boxes.
    name: [String; 2],
    /// The channel the fields above are about.
    target: Option<Target>,
    /// Cards that just changed places (Rich graphics only), see `Swap`.
    swap: Option<Swap>,
}

/// Cards sliding to their new places after the bands were put back in frequency order.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Swap {
    /// `from[j]` is the place the band now in place `j` came from.
    from: [u8; EQ_BANDS],
    /// 0 = every card still at its old place, 1 = arrived.
    t: f32,
}

/// How long the cards take to change places, in seconds.
const SWAP_SECONDS: f32 = 0.38;

/// Smooth start and stop.
fn ease(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

impl EqUi {
    pub fn select(&mut self, band: usize) {
        if self.selected != Some(band) {
            self.selected = Some(band);
            self.reveal = true;
        }
    }
}

pub fn analyzer_source(t: Target) -> AnalyzerSource {
    match t {
        Target::Strip(i) => AnalyzerSource::Strip(StripId(i)),
        Target::Bus(i) => AnalyzerSource::Bus(BusId(i)),
    }
}

/// The channel whose spectrum is on the screen, if the equaliser view is what is being shown.
/// (A narrow window shows an open inspector instead of it.)
pub fn on_screen(view: &ViewState, mode: UiMode, narrow: bool) -> Option<AnalyzerSource> {
    let hidden = mode != UiMode::Expert || (narrow && view.drawer.is_some());
    view.eq_open.filter(|_| !hidden).map(analyzer_source)
}

/// The 12 bands and the three tone knobs of the channel.
fn bands_of(
    snap: &StateSnapshot,
    t: Target,
) -> Option<([EqBand; EQ_BANDS], [EqBand; TONE_BANDS], bool)> {
    match t {
        Target::Strip(i) => snap
            .strips
            .get(usize::from(i))
            .map(|s| (s.config.dsp.eq, s.config.dsp.tone, s.config.dsp.eq_on)),
        Target::Bus(i) => snap
            .buses
            .get(usize::from(i))
            .map(|b| (b.config.eq, b.config.tone, b.config.eq_on)),
    }
}

/// "strip 2" / "bus 1", the end of every accessible name in this view.
fn who(t: Target) -> String {
    match t {
        Target::Strip(i) => format!("strip {}", u32::from(i) + 1),
        Target::Bus(i) => format!("bus {}", u32::from(i) + 1),
    }
}

/// "Strip 2: Desk PC", "A1: Speakers"; without the name while it is the default one.
fn title(snap: &StateSnapshot, t: Target) -> String {
    let (short, plain, label) = match t {
        Target::Strip(i) => {
            let plain = format!("Strip {}", u32::from(i) + 1);
            let label = snap
                .strips
                .get(usize::from(i))
                .map_or("", |s| s.config.label.as_str());
            (plain.clone(), plain, label)
        }
        Target::Bus(i) => {
            let label = snap
                .buses
                .get(usize::from(i))
                .map_or("", |b| b.config.label.as_str());
            (
                bus_name(snap, usize::from(i)),
                format!("Bus {}", u32::from(i) + 1),
                label,
            )
        }
    };
    if label.is_empty() || label == plain || label == short {
        short
    } else {
        format!("{short}: {label}")
    }
}
// !SECTION: State

// SECTION: Header
fn header(
    ui: &mut Ui,
    cx: &mut Ctx<'_>,
    t: Target,
    bands: &[EqBand; EQ_BANDS],
    tone_on: bool,
    eq_on: &mut bool,
) {
    ui.horizontal(|ui| {
        ui.label(
            RichText::new("EQUALISER")
                .size(15.0)
                .strong()
                .color(theme::ACCENT),
        );
        ui.add_space(4.0);
        let mut picked = t;
        let combo = ComboBox::from_id_salt("eq-channel")
            .selected_text(RichText::new(title(cx.snap, t)).strong())
            .width(170.0)
            .height(320.0)
            .show_ui(ui, |ui| {
                let strips = cx
                    .visible_strips()
                    .into_iter()
                    .map(|i| Target::Strip(i as u8));
                let buses = cx.visible_buses().into_iter().map(|i| Target::Bus(i as u8));
                for other in strips.chain(buses) {
                    ui.selectable_value(&mut picked, other, title(cx.snap, other));
                }
            });
        widgets::name(&combo.response, WidgetType::ComboBox, "EQ channel");
        if picked != t {
            cx.view.eq_open = Some(picked);
        }
        let on = bands.iter().filter(|b| b.enabled).count();
        ui.label(
            RichText::new(if tone_on {
                format!("tone knobs on, {on} of {EQ_BANDS} bands paused")
            } else {
                format!("{on} of {EQ_BANDS} bands on")
            })
            .small()
            .weak(),
        );

        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let close = ui.button("Close");
            widgets::name(&close, WidgetType::Button, "Close EQ view");
            if close.clicked() {
                cx.view.eq_open = None;
            }
            // ? The master switch: off bypasses the whole equaliser (bands and knobs) without
            // ? touching any setting, so one click undoes it.
            let (label, hint) = if *eq_on {
                (
                    RichText::new("EQ on").color(theme::ACCENT).strong(),
                    "The equaliser is processing. Click to bypass it; nothing is reset.",
                )
            } else {
                (
                    RichText::new("EQ off").color(theme::TEXT_WEAK).strong(),
                    "The equaliser is bypassed. Click to use it again; every band is kept.",
                )
            };
            let sw = ui.add(Button::new(label).min_size(vec2(74.0, 0.0)));
            widgets::name(&sw, WidgetType::Button, "EQ master switch");
            if sw.on_hover_text(hint).clicked() {
                *eq_on = !*eq_on;
            }
            // The longest help that fits is shown.
            let room = ui.available_width();
            let help = if room > 620.0 {
                "Double-click: add or reset a band     Wheel: Q     Right-click: type numbers     \
                 Shift: fine"
            } else if room > 330.0 {
                "Double-click: add / reset   Wheel: Q   Right-click: numbers"
            } else {
                ""
            };
            if !help.is_empty() {
                ui.add_space(8.0);
                ui.label(RichText::new(help).small().weak());
            }
        });
    });
}
// !SECTION: Header

// SECTION: Presets
/// The two kinds of preset. They share one block of controls; the number indexes `EqUi::pick`
/// and `EqUi::name`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PresetKind {
    /// How much each band boosts or cuts (a curve, so it suits any frequency layout).
    Gains = 0,
    /// Where the bands sit.
    Frequencies = 1,
}

/// One line of a preset drop-down.
struct Item {
    name: String,
    /// What is shown after the name: the frequency list. Empty for a gain preset.
    list: String,
    /// Saved by somebody (can be deleted), not built in.
    user: bool,
    payload: Payload,
}

enum Payload {
    Gains(Vec<(f32, f32)>),
    Freqs(Vec<f32>),
}

fn items(kind: PresetKind, saved: &EqPresets) -> Vec<Item> {
    match kind {
        PresetKind::Gains => BUILTIN_GAIN
            .iter()
            .map(|&(name, pts)| (name.to_owned(), pts.to_vec(), false))
            .chain(
                saved
                    .gain
                    .iter()
                    .map(|p| (p.name.clone(), p.points.clone(), true)),
            )
            .map(|(name, pts, user)| Item {
                name,
                list: String::new(),
                user,
                payload: Payload::Gains(pts),
            })
            .collect(),
        PresetKind::Frequencies => BUILTIN_FREQ
            .iter()
            .map(|&(name, f)| (name.to_owned(), f.to_vec(), false))
            .chain(
                saved
                    .freq
                    .iter()
                    .map(|p| (p.name.clone(), p.freqs.clone(), true)),
            )
            .map(|(name, freqs, user)| Item {
                name,
                list: freq_list_text(&freqs),
                user,
                payload: Payload::Freqs(freqs),
            })
            .collect(),
    }
}

/// A drop-down line: the name, then (weaker, smaller) what it contains. True when clicked.
fn entry(ui: &mut Ui, what: &str, item: &Item, selected: bool) -> bool {
    let mut job = LayoutJob::default();
    job.append(
        &item.name,
        0.0,
        TextFormat {
            font_id: FontId::proportional(13.0),
            color: theme::TEXT,
            ..TextFormat::default()
        },
    );
    if !item.list.is_empty() {
        job.append(
            &item.list,
            12.0,
            TextFormat {
                font_id: FontId::proportional(11.0),
                color: theme::TEXT_WEAK,
                ..TextFormat::default()
            },
        );
    }
    let r = ui.selectable_label(selected, job);
    widgets::name(&r, WidgetType::Button, format!("{what} {}", item.name));
    r.clicked()
}

/// The row under the header: gain presets and frequency presets. Choosing one applies it to
/// `bands` at once (the caller sends the result like any other edit); "Save" keeps what the bands
/// are now under the typed name.
// ? Saved presets are part of the layout (`UiLayout::eq_presets`), so they go through
// ? `edit_layout` like every other UI setting and are shared by every UI on the daemon.
fn presets_row(ui: &mut Ui, cx: &mut Ctx<'_>, bands: &mut [EqBand; EQ_BANDS], enabled: bool) {
    ui.add_enabled_ui(enabled, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            preset_block(ui, cx, bands, PresetKind::Gains);
            ui.add_space(14.0);
            preset_block(ui, cx, bands, PresetKind::Frequencies);
        });
    });
}

fn preset_block(ui: &mut Ui, cx: &mut Ctx<'_>, bands: &mut [EqBand; EQ_BANDS], kind: PresetKind) {
    let i = kind as usize;
    let (title, what, width) = match kind {
        PresetKind::Gains => ("Gain preset", "Gain preset", 150.0),
        PresetKind::Frequencies => ("Frequency preset", "Frequency preset", 200.0),
    };
    let snap = cx.snap;
    let list = items(kind, &snap.ui.eq_presets);
    let picked = cx.view.eq.pick[i].clone();

    ui.label(RichText::new(title).small().weak());
    let mut chosen: Option<usize> = None;
    let combo = ComboBox::from_id_salt(("eq-preset", i))
        .selected_text(picked.clone().unwrap_or_else(|| "Choose".to_owned()))
        .width(width)
        .height(320.0)
        .show_ui(ui, |ui| {
            for (n, item) in list.iter().enumerate() {
                // A rule between the built-in presets and the saved ones.
                if item.user && n > 0 && !list[n - 1].user {
                    ui.separator();
                }
                if entry(
                    ui,
                    what,
                    item,
                    picked.as_deref() == Some(item.name.as_str()),
                ) {
                    chosen = Some(n);
                }
            }
        });
    // ? "list", so the name differs from the small caption that stands before it.
    widgets::name(
        &combo.response,
        WidgetType::ComboBox,
        format!("{what} list"),
    );
    if let Some(item) = chosen.and_then(|n| list.get(n)) {
        match &item.payload {
            Payload::Gains(points) => eq_presets::apply_gains(bands, points),
            Payload::Freqs(freqs) => eq_presets::apply_freqs(bands, freqs),
        }
        cx.view.eq.pick[i] = Some(item.name.clone());
    }

    // Save what the bands are now.
    let edit = ui.add(
        TextEdit::singleline(&mut cx.view.eq.name[i])
            .hint_text("Name")
            .desired_width(96.0),
    );
    widgets::name(&edit, WidgetType::TextEdit, format!("{what} name"));
    let typed = !cx.view.eq.name[i].trim().is_empty();
    let enter = edit.lost_focus() && ui.input(|k| k.key_pressed(Key::Enter));
    let save = ui.add_enabled(typed, Button::new("Save"));
    widgets::name(&save, WidgetType::Button, format!("Save {what}"));
    save.clone()
        .on_hover_text("Keep the current bands under this name. The same name replaces it.");
    if (save.clicked() || enter) && typed {
        let name = cx.view.eq.name[i].clone();
        let mut kept = false;
        cx.out.edit_layout(snap, |l| {
            kept = match kind {
                PresetKind::Gains => l.eq_presets.save_gain(&name, eq_presets::gains_of(bands)),
                PresetKind::Frequencies => {
                    // Bands parked at the top (switched off by a shorter list) are not part of it.
                    let freqs = eq_presets::freqs_of(bands)
                        .into_iter()
                        .filter(|&f| f < eq_presets::MAX_HZ)
                        .collect();
                    l.eq_presets.save_freq(&name, freqs)
                }
            };
        });
        if kept {
            cx.view.eq.pick[i] = eq_presets::clean_name(&name);
            cx.out
                .say(format!("Saved {} \"{name}\"", what.to_lowercase()));
        } else {
            cx.out.say(format!(
                "Not saved: give it a name, and keep at most {} saved presets",
                eq_presets::MAX_USER_PRESETS
            ));
        }
    }

    // A saved preset can go.
    let own = picked
        .as_deref()
        .filter(|n| list.iter().any(|it| it.user && it.name == *n));
    if let Some(name) = own {
        let del = ui.button("Delete");
        widgets::name(&del, WidgetType::Button, format!("Delete {what} {name}"));
        del.clone()
            .on_hover_text(format!("Delete the saved preset \"{name}\""));
        if del.clicked() {
            cx.out.edit_layout(snap, |l| match kind {
                PresetKind::Gains => l.eq_presets.gain.retain(|p| p.name != name),
                PresetKind::Frequencies => l.eq_presets.freq.retain(|p| p.name != name),
            });
            cx.view.eq.pick[i] = None;
        }
    }
}
// !SECTION: Presets

// SECTION: Cards
/// A small drawing of what a band shape does.
fn shape_icon(kind: EqKind, rect: Rect) -> Vec<Pos2> {
    // (x, y) in a 0..1 box, y upwards.
    let points: &[(f32, f32)] = match kind {
        EqKind::Bell => &[
            (0.0, 0.3),
            (0.25, 0.36),
            (0.4, 0.8),
            (0.5, 0.95),
            (0.6, 0.8),
            (0.75, 0.36),
            (1.0, 0.3),
        ],
        EqKind::LowShelf => &[(0.0, 0.85), (0.3, 0.85), (0.65, 0.3), (1.0, 0.3)],
        EqKind::HighShelf => &[(0.0, 0.3), (0.35, 0.3), (0.7, 0.85), (1.0, 0.85)],
        EqKind::LowCut => &[(0.1, 0.0), (0.3, 0.55), (0.5, 0.75), (1.0, 0.75)],
        EqKind::HighCut => &[(0.0, 0.75), (0.5, 0.75), (0.7, 0.55), (0.9, 0.0)],
        EqKind::Notch => &[
            (0.0, 0.75),
            (0.36, 0.72),
            (0.5, 0.05),
            (0.64, 0.72),
            (1.0, 0.75),
        ],
    };
    points
        .iter()
        .map(|&(x, y)| {
            pos2(
                rect.left() + x * rect.width(),
                rect.bottom() - y * rect.height(),
            )
        })
        .collect()
}

/// One "caption  value" line of a card: drag it, double-click for the default, right-click to
/// type. `text` is what stands on the right. Returns true when the value changed.
fn field(
    ui: &mut Ui,
    name: &str,
    caption: &str,
    value: &mut f32,
    spec: &Spec,
    text: impl Fn(f32) -> String,
    colour: egui::Color32,
) -> bool {
    let enabled = ui.is_enabled();
    let (rect, mut r) = control_area(ui, name, vec2(ui.available_width(), ROW_H));
    let before = *value;
    // Up or to the right is more.
    adjust(ui, &mut r, value, spec, vec2(200.0, 200.0), Keys::All);
    controls::type_on_right_click(ui, &mut r, name, caption, value, spec);
    r.widget_info(|| WidgetInfo::slider(enabled, f64::from(*value), name));
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        let hot = enabled && (r.hovered() || r.dragged() || r.has_focus());
        let inner = rect.shrink2(vec2(0.0, 1.0));
        if hot {
            p.rect_filled(inner, CornerRadius::same(3), theme::RAISED);
        }
        p.text(
            pos2(rect.left() + 3.0, rect.center().y),
            Align2::LEFT_CENTER,
            caption,
            FontId::proportional(10.5),
            theme::TEXT_WEAK.gamma_multiply(if enabled { 1.0 } else { 0.45 }),
        );
        p.text(
            pos2(rect.right() - 3.0, rect.center().y),
            Align2::RIGHT_CENTER,
            if enabled {
                text(*value)
            } else {
                "—".to_owned()
            },
            FontId::proportional(11.5),
            if enabled {
                colour
            } else {
                theme::TEXT_WEAK.gamma_multiply(0.5)
            },
        );
    }
    *value != before
}

/// The on/off switch of a card.
fn switch(ui: &mut Ui, rect: Rect, name: &str, on: &mut bool, colour: egui::Color32) {
    let r = ui.interact(rect, Id::new(("eq-switch", name)), Sense::click());
    if r.clicked() {
        *on = !*on;
    }
    let state = *on;
    r.widget_info(|| WidgetInfo::selected(WidgetType::Checkbox, true, state, name));
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        let track = Rect::from_center_size(rect.center(), vec2(24.0, 12.0));
        let fill = if state {
            colour.gamma_multiply(0.75)
        } else {
            theme::INSET
        };
        p.rect(
            track,
            CornerRadius::same(6),
            fill,
            Stroke::new(
                1.0_f32,
                if r.hovered() || r.has_focus() {
                    theme::TEXT
                } else {
                    theme::OUTLINE
                },
            ),
            StrokeKind::Outside,
        );
        let x = if state {
            track.right() - 6.0
        } else {
            track.left() + 6.0
        };
        p.circle_filled(
            pos2(x, track.center().y),
            4.5,
            if state {
                egui::Color32::WHITE
            } else {
                theme::TEXT_WEAK
            },
        );
    }
}

/// How wide a card is and, while cards change places, where this one comes from.
#[derive(Clone, Copy)]
struct Place {
    width: f32,
    /// `(old place, eased progress 0..1)`.
    slide: Option<(usize, f32)>,
}

/// Everything about band `k`.
fn card(
    ui: &mut Ui,
    st: &mut EqUi,
    who: &str,
    k: usize,
    b: &mut EqBand,
    live_gain: Option<f32>,
    place: Place,
) {
    let Place { width, slide } = place;
    let n = k + 1;
    let name = |what: &str| format!("EQ band {n} {what} {who}");
    let (mut rect, _) = ui.allocate_exact_size(vec2(width, CARD_H), Sense::hover());
    // ? A card on its way from place `from` to place `k`: drawn shifted back toward the old
    // ? place, its colour part way between the two bands' colours, and its number switching
    // ? half way. Its widgets move with it (everything below is laid out in `rect`).
    let (colour, shown) = match slide {
        Some((from, e)) if from != k => {
            rect = rect.translate(vec2(
                (from as f32 - k as f32) * (width + CARD_GAP) * (1.0 - e),
                0.0,
            ));
            let lerp = |a: u8, z: u8| (f32::from(a) + (f32::from(z) - f32::from(a)) * e) as u8;
            let (a, z) = (theme::BAND[from], theme::BAND[k]);
            (
                egui::Color32::from_rgb(lerp(a.r(), z.r()), lerp(a.g(), z.g()), lerp(a.b(), z.b())),
                if e < 0.5 { from + 1 } else { n },
            )
        }
        _ => (theme::BAND[k], n),
    };
    let back = ui.interact(rect, Id::new(("eq-card", who, k)), Sense::click());
    widgets::name(&back, WidgetType::Other, format!("EQ band card {n} {who}"));
    if back.clicked() {
        st.selected = Some(k);
    }
    let chosen = st.selected == Some(k);
    if chosen && st.reveal {
        ui.scroll_to_rect(rect, None);
        st.reveal = false;
    }
    {
        let p = ui.painter();
        p.rect_filled(
            rect,
            CornerRadius::same(6),
            if b.enabled {
                theme::STRIP_BG
            } else {
                theme::STRIP_BG.gamma_multiply(0.55)
            },
        );
        // A coloured top edge for a band that is on.
        if b.enabled {
            p.rect_filled(
                Rect::from_min_size(rect.min + vec2(6.0, 0.0), vec2(rect.width() - 12.0, 2.5)),
                CornerRadius::same(1),
                colour,
            );
        }
        if chosen {
            p.rect_stroke(
                rect,
                CornerRadius::same(6),
                Stroke::new(1.5_f32, colour),
                StrokeKind::Inside,
            );
        }
    }

    let inner = rect.shrink2(vec2(5.0, 5.0));
    let mut ui = ui.new_child(
        UiBuilder::new()
            .id_salt(("eq-card-body", k))
            .max_rect(inner)
            .layout(Layout::top_down(Align::Min)),
    );
    let ui = &mut ui;
    ui.spacing_mut().item_spacing = vec2(4.0, 0.0);
    let before = *b;

    // Number, name or shape, switch.
    let (head, _) = ui.allocate_exact_size(vec2(inner.width(), 21.0), Sense::hover());
    let badge = pos2(head.left() + 10.0, head.center().y);
    {
        let p = ui.painter();
        if b.enabled {
            p.circle_filled(badge, 9.0, colour);
        } else {
            p.circle_stroke(badge, 8.5, Stroke::new(1.5_f32, theme::OUTLINE));
        }
        p.text(
            badge,
            Align2::CENTER_CENTER,
            shown.to_string(),
            FontId::proportional(11.0),
            if b.enabled {
                egui::Color32::from_rgb(12, 18, 26)
            } else {
                theme::TEXT_WEAK
            },
        );
        let icon = Rect::from_center_size(pos2(badge.x + 27.0, head.center().y), vec2(22.0, 13.0));
        p.add(Shape::line(
            shape_icon(b.kind, icon),
            Stroke::new(1.5_f32, if b.enabled { colour } else { theme::TEXT_WEAK }),
        ));
    }
    let toggle = Rect::from_min_max(pos2(head.right() - 28.0, head.top()), head.max);
    switch(ui, toggle, &name("on"), &mut b.enabled, colour);
    let switched = b.enabled != before.enabled;

    // Shape.
    ui.add_space(2.0);
    ui.scope(|ui| {
        ui.spacing_mut().button_padding = vec2(6.0, 1.0);
        ui.spacing_mut().interact_size.y = 19.0;
        let combo = ComboBox::from_id_salt(("eq-type", who, k))
            .selected_text(RichText::new(kind_name(b.kind)).size(11.5))
            .width(inner.width())
            .show_ui(ui, |ui| {
                for kind in EqKind::ALL {
                    ui.selectable_value(&mut b.kind, kind, kind_name(kind));
                }
            });
        widgets::name(&combo.response, WidgetType::ComboBox, name("type"));
    });
    ui.add_space(3.0);

    let value_colour = if b.enabled {
        theme::TEXT
    } else {
        theme::TEXT_WEAK
    };
    let has_gain = b.kind.has_gain();
    field(
        ui,
        &name("frequency"),
        "Freq",
        &mut b.freq_hz,
        &freq_spec(k),
        freq_text,
        value_colour,
    );
    ui.add_enabled_ui(has_gain, |ui| {
        field(
            ui,
            &name("gain"),
            "Gain",
            &mut b.gain_db,
            &EQ_GAIN,
            |v| format!("{v:+.1} dB"),
            value_colour,
        );
    });
    field(
        ui,
        &name("Q"),
        "Q",
        &mut b.q,
        &EQ_Q,
        |v| format!("{v:.2}"),
        value_colour,
    );

    // The dynamic part.
    let (rule, _) = ui.allocate_exact_size(vec2(inner.width(), 15.0), Sense::hover());
    {
        let p = ui.painter();
        let y = rule.center().y + 1.0;
        let word = match live_gain.filter(|_| b.enabled && b.is_dynamic()) {
            Some(db) => format!("now {db:+.1} dB"),
            None => "Dynamic".to_owned(),
        };
        let colour = if b.enabled && b.is_dynamic() {
            colour
        } else {
            theme::TEXT_WEAK
        };
        let text = p.layout_no_wrap(word, FontId::proportional(9.5), colour);
        let half = text.size().x / 2.0 + 4.0;
        for (a, z) in [
            (rule.left(), rule.center().x - half),
            (rule.center().x + half, rule.right()),
        ] {
            p.line_segment(
                [pos2(a, y), pos2(z.max(a), y)],
                Stroke::new(1.0_f32, theme::OUTLINE),
            );
        }
        p.galley(
            pos2(
                rule.center().x - text.size().x / 2.0,
                y - text.size().y / 2.0,
            ),
            text,
            colour,
        );
    }
    let dynamic = b.is_dynamic();
    ui.add_enabled_ui(has_gain, |ui| {
        field(
            ui,
            &name("dynamic threshold"),
            "Thresh",
            &mut b.threshold_db,
            &EQ_THRESHOLD,
            |v| format!("{v:.0} dB"),
            if dynamic {
                value_colour
            } else {
                theme::TEXT_WEAK
            },
        );
        field(
            ui,
            &name("dynamic range"),
            "Range",
            &mut b.range_db,
            &EQ_RANGE,
            |v| {
                if v.abs() < EqBand::MIN_GAIN_DB {
                    "Off".to_owned()
                } else {
                    format!("{v:+.1} dB")
                }
            },
            if dynamic { colour } else { theme::TEXT_WEAK },
        );
    });

    // ? Working on a band means wanting to hear it: any edit switches it on. The switch itself is
    // ? the exception, it says what it says.
    if !switched && *b != before {
        b.enabled = true;
        st.selected = Some(k);
    }
}

/// The row of 12 cards. Returns the part of the screen the row occupies (not the whole of the
/// row when it scrolls sideways), which is where the tone overlay goes.
fn cards(
    ui: &mut Ui,
    st: &mut EqUi,
    who: &str,
    bands: &mut [EqBand; EQ_BANDS],
    live: Option<&SpectrumView>,
) -> Rect {
    let gaps = CARD_GAP * (EQ_BANDS - 1) as f32;
    let width = ((ui.available_width() - gaps) / EQ_BANDS as f32)
        .floor()
        .max(CARD_MIN_W);
    // ? Advance the slide by the real frame time; keep repainting only while it runs.
    if let Some(s) = st.swap.as_mut() {
        s.t += ui.input(|i| i.stable_dt).min(0.1) / SWAP_SECONDS;
        if s.t >= 1.0 {
            st.swap = None;
        } else {
            ui.ctx().request_repaint();
        }
    }
    let swap = st.swap;
    egui::ScrollArea::horizontal()
        .id_salt("eq-cards")
        .auto_shrink([false, true])
        .show_snapped(ui, |ui| {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = CARD_GAP;
                for (k, band) in bands.iter_mut().enumerate() {
                    let gain = live.map(|s| s.band_gain_db[k]);
                    let slide = swap.map(|s| (usize::from(s.from[k]), ease(s.t)));
                    card(ui, st, who, k, band, gain, Place { width, slide });
                }
            });
        })
        .inner_rect
}
// !SECTION: Cards

pub fn eq_view(ui: &mut Ui, cx: &mut Ctx<'_>, t: Target) {
    if cx.view.eq.target != Some(t) {
        cx.view.eq = EqUi {
            target: Some(t),
            ..EqUi::default()
        };
    }
    let Some((original, original_tone, original_on)) = bands_of(cx.snap, t) else {
        cx.view.eq_open = None;
        return;
    };
    let (mut bands, mut tone, mut eq_on) = (original, original_tone, original_on);
    let overlay = tone_in_use(&tone) || cx.view.eq.tone_pinned;
    header(ui, cx, t, &bands, tone_in_use(&tone), &mut eq_on);
    ui.add_space(2.0);
    // ? The presets are for the 12 bands, which are paused while the tone knobs are in use.
    presets_row(ui, cx, &mut bands, !overlay);
    ui.add_space(2.0);

    let who = who(t);
    let live = cx.spectrum.filter(|s| s.source == analyzer_source(t));
    let bar = ui.spacing().scroll.bar_width + ui.spacing().scroll.bar_inner_margin;
    let spare = ui.available_height();
    let touch = cx.narrow;
    let page = egui::ScrollArea::vertical()
        .id_salt("eq-page")
        .auto_shrink([false, false])
        // ? The bar always takes its room, so content does not shift when it would appear.
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
        .show_snapped(ui, |ui| {
            let width = ui.available_width();
            // Cards that do not fit side by side get a scroll bar under them.
            let all = EQ_BANDS as f32 * (CARD_MIN_W + CARD_GAP) - CARD_GAP;
            let below = CARD_H + 6.0 + if width < all { bar } else { 0.0 };
            let height = (spare - below).max(GRAPH_MIN_H).floor();
            ui.spacing_mut().item_spacing.y = 6.0;
            // ? While the knobs are in use the graph shows what plays (the knobs' three bands),
            // ? frozen: it is a picture, nothing drawn on it can be moved. That copy is thrown
            // ? away. The 12 bands stay as they were, in the cards below, paused.
            // ? Drawn as set, even while the master switch is off: the curve is what plays once
            // ? it is switched on, and the bands stay editable while bypassed.
            let mut playing = effective_eq(&tone, &bands, true);
            let graph_bands = if overlay { &mut playing } else { &mut bands };
            eq_graph::graph(
                ui,
                &mut cx.view.eq,
                &who,
                graph_bands,
                live,
                eq_graph::GraphOpts {
                    size: vec2(width, height),
                    gfx: cx.gfx,
                    touch,
                    frozen: overlay,
                },
            );
            ui.add_enabled_ui(!overlay, |ui| {
                cards(ui, &mut cx.view.eq, &who, &mut bands, live)
            })
            .inner
        });
    if overlay {
        tone_overlay(
            ui,
            &mut cx.view.eq,
            &who,
            page.inner,
            page.inner_rect,
            &mut tone,
        );
    }

    // ? Keep the bands in frequency order, but never while a hand is on one: a card that jumps to
    // ? another place under the pointer (or a node that changes number while it is dragged) would
    // ? be impossible to use. It happens the moment the mouse is released.
    let busy = ui.input(|i| i.pointer.any_down()) || ui.ctx().wants_keyboard_input();
    if !busy {
        let from = sort_by_freq(&mut bands);
        let st = &mut cx.view.eq;
        // ? Rich graphics: the cards slide to their new places (the graph just snaps, as
        // ? before). Eco: they jump, as before.
        if cx.gfx.smooth_transitions && from.iter().enumerate().any(|(j, &f)| j != f) {
            let mut map = [0_u8; EQ_BANDS];
            for (j, &f) in from.iter().enumerate() {
                map[j] = f as u8;
            }
            st.swap = Some(Swap { from: map, t: 0.0 });
        }
        st.selected = st
            .selected
            .and_then(|old| from.iter().position(|&f| f == old));
    }

    if bands != original || tone != original_tone || eq_on != original_on {
        match t {
            Target::Strip(strip) => {
                if let Some(s) = cx.strip(strip) {
                    let mut dsp = s.config.dsp;
                    dsp.eq = bands;
                    dsp.tone = tone;
                    dsp.eq_on = eq_on;
                    cx.out.send(Command::StripDsp { strip, dsp });
                }
            }
            Target::Bus(bus) => {
                if bands != original || tone != original_tone {
                    cx.out.send(Command::BusEq {
                        bus,
                        eq: bands,
                        tone,
                    });
                }
                if eq_on != original_on {
                    cx.out.send(Command::BusEqOn { bus, on: eq_on });
                }
            }
        }
    }
}

// SECTION: Tone overlay
/// Gap between the blocks of the overlay.
const TONE_GAP: f32 = 8.0;

/// Laid over the row of 12 cards (only) while the Bass/Mid/Treble knobs are in use: the three
/// knobs as cards in front of the paused bands, and the way back to the 12 bands.
// ? The way back is a button, not a hidden gesture: "Use the 12 bands" turns the three knobs to
// ? zero. Nothing of the 12 bands was ever changed, so they are exactly as they were left.
// ? `area` is where the cards are on the screen and `clip` the visible part of the page, so the
// ? overlay does not draw over the header when the page is scrolled.
fn tone_overlay(
    ui: &mut Ui,
    st: &mut EqUi,
    who: &str,
    area: Rect,
    clip: Rect,
    tone: &mut [EqBand; TONE_BANDS],
) {
    let clip = clip.intersect(area.expand(2.0));
    let scrim = ui.painter().with_clip_rect(clip);
    scrim.rect(
        area,
        CornerRadius::same(6),
        theme::BG.gamma_multiply(0.7),
        Stroke::new(1.0_f32, theme::ACCENT.gamma_multiply(0.7)),
        StrokeKind::Inside,
    );

    let inner = area.shrink(5.0);
    // The words and the way back get a block of their own when there is room; in a narrow window
    // they get a thin strip above the knobs.
    let roomy = inner.width() >= 640.0;
    let strip_h = if roomy { 0.0 } else { 24.0 };
    let info_w = if roomy { 210.0 } else { 0.0 };
    let blocks = if roomy { 3.0 } else { 2.0 };
    let card_w = ((inner.width() - info_w - TONE_GAP * blocks) / 3.0).clamp(96.0, 190.0);
    let total = info_w + card_w * 3.0 + TONE_GAP * blocks;
    let left = inner.center().x - total / 2.0;
    let cards_top = inner.top() + strip_h;
    let card_h = (inner.bottom() - cards_top).max(100.0);

    // ? A child `Ui` of its own, clipped to the cards, so nothing can paint outside them.
    let mut child = |salt: (&str, usize), rect: Rect, layout: Layout| {
        let mut c = ui.new_child(
            UiBuilder::new()
                .id_salt((salt.0, who, salt.1))
                .max_rect(rect)
                .layout(layout),
        );
        c.set_clip_rect(clip.intersect(rect.expand(1.0)));
        c.spacing_mut().item_spacing = vec2(4.0, 2.0);
        c
    };

    // The words and the button back to the 12 bands.
    let reset = if roomy {
        let block = Rect::from_min_size(pos2(left, inner.top()), vec2(info_w, inner.height()));
        // ? Solid, like the knob cards: the dimmed band cards under the overlay must not show
        // ? through the words.
        scrim.rect_filled(block, CornerRadius::same(6), theme::STRIP_BG);
        let mut c = child(
            ("eq-tone-info", 0),
            block.shrink(6.0),
            Layout::top_down(Align::Min),
        );
        c.label(
            RichText::new("Simple tone controls are on")
                .size(14.0)
                .strong()
                .color(theme::ACCENT),
        );
        c.label(
            RichText::new(
                "Bass, Mid and Treble replace the 12 bands below. The bands are paused, \
                 not deleted: they come back as you left them.",
            )
            .small()
            .color(theme::TEXT_WEAK),
        );
        c.add_space(6.0);
        reset_button(&mut c, who)
    } else {
        let strip = Rect::from_min_size(inner.min, vec2(inner.width(), strip_h - 4.0));
        scrim.rect_filled(strip, CornerRadius::same(6), theme::STRIP_BG);
        let mut c = child(
            ("eq-tone-info", 0),
            strip.shrink2(vec2(6.0, 0.0)),
            Layout::left_to_right(Align::Center),
        );
        c.label(
            RichText::new("Tone knobs are on")
                .strong()
                .color(theme::ACCENT),
        );
        reset_button(&mut c, who)
    };

    let mut dragging = false;
    {
        let first = left + info_w + if roomy { TONE_GAP } else { 0.0 };
        for (k, (name, band)) in TONE_NAMES.iter().zip(tone.iter_mut()).enumerate() {
            let x = first + k as f32 * (card_w + TONE_GAP);
            let rect = Rect::from_min_size(pos2(x, cards_top), vec2(card_w, card_h));
            let colour = theme::BAND[k];
            scrim.rect_filled(rect, CornerRadius::same(6), theme::STRIP_BG);
            scrim.rect_filled(
                Rect::from_min_size(rect.min + vec2(6.0, 0.0), vec2(rect.width() - 12.0, 2.5)),
                CornerRadius::same(1),
                colour,
            );
            let mut card = child(
                ("eq-tone-card", k),
                rect.shrink2(vec2(6.0, 6.0)),
                Layout::top_down(Align::Center),
            );
            let card = &mut card;
            card.label(RichText::new(*name).strong());
            let label = format!("{name} knob of the equaliser {who}");
            let mut v = tone_knob_value(band);
            let mut r = widgets::knob(card, &label, &mut v, &TONE_KNOB, 50.0, band.is_audible());
            controls::type_on_right_click(card, &mut r, &label, name, &mut v, &TONE_KNOB);
            if r.changed() {
                set_band_gain(band, v);
            }
            dragging |= r.dragged();
            r.on_hover_text(format!(
                "{name}: drag up or down, double-click for 0 dB, right-click to type"
            ));
            card.label(
                RichText::new(tone_text(band))
                    .size(12.0)
                    .color(if band.is_audible() {
                        theme::TEXT
                    } else {
                        theme::TEXT_WEAK
                    }),
            );
            let value_colour = theme::TEXT_WEAK;
            field(
                card,
                &format!("{name} frequency {who}"),
                "Freq",
                &mut band.freq_hz,
                &tone_freq_spec(k),
                freq_text,
                value_colour,
            );
            field(
                card,
                &format!("{name} Q {who}"),
                "Q",
                &mut band.q,
                &EQ_Q,
                |v| format!("{v:.2}"),
                value_colour,
            );
        }
    }
    if reset {
        *tone = default_tone();
        dragging = false;
    }
    st.tone_pinned = dragging;
}

/// The button that gives the 12 bands back. True when it was clicked.
fn reset_button(ui: &mut Ui, who: &str) -> bool {
    let back = ui.add(Button::new(
        RichText::new("Reset the knobs, use the 12 bands").strong(),
    ));
    widgets::name(&back, WidgetType::Button, format!("Use the 12 bands {who}"));
    back.clone().on_hover_text(
        "Turns Bass, Mid and Treble back to 0 dB. The 12 bands start working again.",
    );
    back.clicked()
}
// !SECTION: Tone overlay

/// The inspector's block for the equaliser: how many bands are on, and the curve, which opens
/// this view.
pub fn summary(
    ui: &mut Ui,
    cx: &mut Ctx<'_>,
    t: Target,
    eq: &[EqBand; EQ_BANDS],
    tone: &[EqBand; TONE_BANDS],
    eq_on: bool,
) {
    // ? What is drawn is what the mixer runs: the knobs' three bands while they are in use, and
    // ? a flat line while the master switch is off.
    let bands = &effective_eq(tone, eq, eq_on);
    let on = bands.iter().filter(|b| b.enabled).count();
    ui.horizontal(|ui| {
        ui.label(RichText::new("Equaliser").strong());
        widgets::caption(
            ui,
            &if !eq_on {
                "bypassed".to_owned()
            } else if tone_in_use(tone) {
                format!("tone knobs on, {on} of {TONE_BANDS}")
            } else {
                format!("{on} of {EQ_BANDS} bands on")
            },
        );
    });
    let width = ui.available_width();
    let who = who(t);
    let picture = eq_graph::preview(ui, &format!("EQ curve of {who}"), bands, width);
    let open = ui.add(Button::new("Open equaliser >").min_size(vec2(width, 22.0)));
    widgets::name(&open, WidgetType::Button, format!("All EQ bands of {who}"));
    if picture.clicked() || open.clicked() {
        cx.open_eq(t);
        if cx.narrow {
            cx.view.drawer = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_card_slide_starts_at_the_old_place_and_ends_at_the_new_one() {
        assert_eq!(ease(0.0), 0.0);
        assert_eq!(ease(1.0), 1.0);
        assert_eq!(ease(7.0), 1.0, "held at the end");
        assert_eq!(ease(-1.0), 0.0, "held at the start");
        assert!((ease(0.5) - 0.5).abs() < 1e-6);
        // Always moving the right way.
        assert!((0..100).all(|i| ease(i as f32 / 100.0) <= ease((i + 1) as f32 / 100.0)));
    }
}
