//! The Network view: the table of incoming streams (network audio into strips) and the table of
//! outgoing streams (a bus out to another machine). It is the only place streams are set up.
//!
//! * There is no Apply button. A toggle or a list applies when it is picked; a text box applies on
//!   Enter or when it is left, never per keystroke (`controls::text_box`).
//! * Each row is edited on a copy and sent as one `SetIncoming` / `SetOutgoing` when anything in it
//!   changed, so two changes in one frame cannot overwrite each other.
//! * An empty row is only a suggestion drawn in quiet text. The first change to it creates the
//!   row, still switched off.

use crate::controls::{self, BoxLook, BoxOpts, Spec, text_box_with, toggle_button};
use crate::simple::{free_incoming_row, free_strip, is_received};
use crate::strips::lan_targets;
use crate::theme;
use crate::view::{
    Ctx, PRESETS, bus_title, ip_text, parse_ipv4, preset_name, preset_word, strip_title,
};
use crate::widgets;
use crate::widgets::ShowSnapped as _;
use app_core::types::{
    Command, IncomingState, IncomingStream, LanRxLevels, LinkState, OutgoingState, OutgoingStream,
    SeenSenderState, StateSnapshot, format_name,
};
use audio_types::{
    FixedStr, LanRxConfig, LanTxConfig, MAX_BUSES, MAX_STRIPS, NetworkBufferPreset, OpusFrame,
    VbanDataType, WireCodec,
};
use egui::{
    Align, Align2, Button, Color32, ComboBox, CornerRadius, FontId, Frame, Id, Layout, Rect,
    Response, RichText, Sense, Stroke, Ui, UiBuilder, WidgetType, pos2, text::LayoutJob, vec2,
};

/// Rows of a table shown without asking.
pub const FIRST_ROWS: usize = 8;
const ROW_H: f32 = 28.0;
const FIELD_H: f32 = 22.0;
/// Space between two columns.
const GAP: f32 = 5.0;
/// Inner margin of a table's card.
const MARGIN: i8 = 8;
/// How many unassigned senders are listed before the rest are only counted.
const HEARD_SHOWN: usize = 6;
/// A running stream with no packet for this long is "waiting" again.
const SILENT_AFTER_MS: u32 = 1000;
const CHANNEL_CHOICES: [u8; 5] = [1, 2, 4, 6, 8];
/// 0 = automatic.
const PACKET_CHOICES: [u16; 5] = [0, 32, 64, 128, 256];
const BUFFER_MS: Spec = Spec::new(2.0, 500.0, 12.0, "ms", 0);
const DSCP: Spec = Spec::new(0.0, 63.0, 46.0, "", 0);
const BITRATE: Spec = Spec::new(16.0, 510.0, 96.0, "kbit/s", 0);

// SECTION: Columns
/// One column: its heading, its narrowest width, and how it shares spare room.
struct Column {
    title: &'static str,
    min: f32,
    grow: f32,
    /// `f32::INFINITY` for the one column that takes whatever is left.
    max: f32,
}

const fn col(title: &'static str, min: f32, grow: f32, max: f32) -> Column {
    Column {
        title,
        min,
        grow,
        max,
    }
}

const fn fixed(title: &'static str, width: f32) -> Column {
    col(title, width, 0.0, width)
}

const INCOMING: [Column; 12] = [
    fixed("", 16.0),
    fixed("On", 34.0),
    col("Stream name", 92.0, 1.0, 150.0),
    col("From address", 100.0, 0.6, 130.0),
    col("Rate", 46.0, 0.2, 58.0),
    fixed("Ch", 40.0),
    col("Format", 46.0, 0.2, 58.0),
    col("Buffer", 88.0, 0.3, 112.0),
    fixed("Adaptive", 50.0),
    col("To strip", 82.0, 0.8, 150.0),
    col("Status", 150.0, 2.0, f32::INFINITY),
    fixed("", 20.0),
];

const OUTGOING: [Column; 13] = [
    fixed("", 16.0),
    fixed("On", 34.0),
    col("From bus", 80.0, 0.7, 140.0),
    col("Stream name", 92.0, 1.0, 150.0),
    col("To address", 118.0, 0.6, 150.0),
    col("Port", 45.0, 0.1, 54.0),
    fixed("Ch", 40.0),
    col("Format", 70.0, 0.3, 92.0),
    col("Packet", 54.0, 0.2, 66.0),
    fixed("Send twice", 60.0),
    col("Status", 128.0, 2.0, f32::INFINITY),
    fixed("", 20.0),
    fixed("", 20.0),
];

/// The widths of the columns in a table `available` points wide. Never narrower than the minimum:
/// a window too small for that scrolls sideways.
fn widths<const N: usize>(columns: &[Column; N], available: f32) -> [f32; N] {
    let min: f32 = columns.iter().map(|c| c.min).sum();
    let spare = (available - GAP * (N - 1) as f32 - min).max(0.0);
    let shares: f32 = columns.iter().map(|c| c.grow).sum();
    let mut w = [0.0; N];
    let mut left = spare;
    for (w, c) in w.iter_mut().zip(columns) {
        *w = c.min;
        if c.max.is_finite() {
            let add = (spare * c.grow / shares).min(c.max - c.min);
            *w += add;
            left -= add;
        }
    }
    if let Some(i) = columns.iter().position(|c| c.max.is_infinite()) {
        w[i] += left.max(0.0);
    }
    w
}

/// Reserve one table row and return the rectangle of each of its columns.
fn row_rects<const N: usize>(ui: &mut Ui, w: &[f32; N], height: f32) -> (Rect, [Rect; N]) {
    let total = w.iter().sum::<f32>() + GAP * (N - 1) as f32;
    let (row, _) = ui.allocate_exact_size(vec2(total, height), Sense::hover());
    let mut x = row.left();
    let cells = w.map(|width| {
        let r = Rect::from_min_size(pos2(x, row.top()), vec2(width, height));
        x += width + GAP;
        r
    });
    (row, cells)
}

/// A child `Ui` that fills one cell. `quiet` draws the text of an empty row faintly.
fn cell(ui: &mut Ui, rect: Rect, salt: (&str, usize, usize), quiet: bool) -> Ui {
    let mut c = ui.new_child(
        UiBuilder::new()
            .id_salt(salt)
            .max_rect(rect)
            .layout(Layout::left_to_right(Align::Center)),
    );
    let s = c.spacing_mut();
    s.item_spacing = vec2(2.0, 0.0);
    s.button_padding = vec2(4.0, 1.0);
    s.interact_size = vec2(16.0, FIELD_H);
    s.icon_width = 10.0;
    s.icon_width_inner = 7.0;
    s.icon_spacing = 2.0;
    if quiet {
        c.visuals_mut().override_text_color = Some(theme::TEXT_WEAK.gamma_multiply(0.75));
    }
    c
}

fn header_row<const N: usize>(ui: &mut Ui, columns: &[Column; N], w: &[f32; N]) {
    let (_, cells) = row_rects(ui, w, 15.0);
    for (c, r) in columns.iter().zip(cells) {
        // ? Headings of the tick-box columns are centred over their boxes.
        let (at, align) = if matches!(c.title, "On" | "Adaptive" | "Send twice") {
            (r.center(), Align2::CENTER_CENTER)
        } else {
            (pos2(r.left() + 2.0, r.center().y), Align2::LEFT_CENTER)
        };
        ui.painter().text(
            at,
            align,
            c.title,
            FontId::proportional(10.5),
            theme::TEXT_WEAK,
        );
    }
}

/// Faint bands behind every other row, so the eye can follow one across.
fn band(ui: &Ui, row: Rect, index: usize) {
    if index % 2 == 0 {
        ui.painter().rect_filled(
            row.expand2(vec2(3.0, 0.0)),
            CornerRadius::same(4),
            Color32::from_white_alpha(7),
        );
    }
}

fn row_number(ui: &Ui, rect: Rect, n: usize) {
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        n.to_string(),
        FontId::proportional(10.5),
        theme::TEXT_WEAK,
    );
}

/// A value the wire reports, not a setting.
fn fact(ui: &mut Ui, rect: Rect, name: String, text: &str) -> Response {
    let r = ui.interact(rect, Id::new(("net-fact", name.as_str())), Sense::hover());
    widgets::name(&r, WidgetType::Label, format!("{name}: {text}"));
    ui.painter_at(rect).text(
        pos2(rect.left() + 2.0, rect.center().y),
        Align2::LEFT_CENTER,
        text,
        FontId::proportional(11.5),
        theme::TEXT_WEAK,
    );
    r
}

/// A drop-down that fills its cell, with an accessible name of its own.
fn combo(
    ui: &mut Ui,
    name: &str,
    text: RichText,
    width: f32,
    items: impl FnOnce(&mut Ui),
) -> Response {
    let r = ComboBox::from_id_salt(name)
        .selected_text(text.size(12.0))
        .width(width)
        .truncate()
        .show_ui(ui, items)
        .response;
    widgets::name(&r, WidgetType::ComboBox, name);
    r
}

fn on_button(ui: &mut Ui, name: String, on: &mut bool, width: f32) {
    let b = ui.add(toggle_button(
        "On",
        *on,
        theme::ROUTE_ON,
        vec2(width, FIELD_H),
    ));
    widgets::name(&b, WidgetType::Button, name);
    if b.clicked() {
        *on = !*on;
    }
}

fn tick(ui: &mut Ui, name: String, value: &mut bool, width: f32) -> Response {
    // ? A tick box takes its size from the same setting as a drop-down's arrow, which the cells
    // ? shrink; and with the theme's round corners and no outline it would read as a grey dot.
    const BOX: f32 = 16.0;
    let s = ui.spacing_mut();
    s.icon_width = BOX;
    s.icon_width_inner = 10.0;
    let w = &mut ui.visuals_mut().widgets;
    for state in [&mut w.inactive, &mut w.hovered, &mut w.active] {
        state.corner_radius = CornerRadius::same(3);
        state.bg_fill = theme::INSET;
        state.bg_stroke = Stroke::new(1.0_f32, theme::TEXT_WEAK.gamma_multiply(0.6));
        state.expansion = 0.0;
    }
    ui.add_space((width - BOX) / 2.0 - 2.0);
    let r = ui.checkbox(value, "");
    widgets::name(&r, WidgetType::Checkbox, name);
    r
}

fn clear_button(ui: &mut Ui, name: String) -> bool {
    let b = ui.add(
        Button::new(theme::close_x().size(12.0).color(theme::TEXT_WEAK))
            .min_size(vec2(18.0, FIELD_H))
            .frame(false),
    );
    widgets::name(&b, WidgetType::Button, name);
    b.on_hover_text("Clear this row").clicked()
}
// !SECTION: Columns

// SECTION: Status
/// How a stream is doing, for its colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Off,
    Waiting,
    Good,
    Bad,
}

impl Tone {
    pub fn color(self) -> Color32 {
        match self {
            Self::Off => theme::TEXT_WEAK,
            Self::Waiting => theme::GAIN_MARK,
            Self::Good => theme::OK,
            Self::Bad => theme::BAD,
        }
    }
}

/// What the Status column says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status {
    pub tone: Tone,
    pub text: String,
    /// The second line, one entry per counter; the cell draws a divider between them.
    pub counters: Option<Vec<String>>,
    /// Everything, for the tooltip.
    pub detail: String,
}

impl Status {
    fn new(tone: Tone, text: impl Into<String>) -> Self {
        let text = text.into();
        Self {
            tone,
            detail: text.clone(),
            text,
            counters: None,
        }
    }
}

/// The state of one incoming row. `levels` are the live counters of the strip it feeds.
pub fn incoming_status(state: &IncomingState, levels: Option<&LanRxLevels>) -> Status {
    let Some(stream) = state.stream else {
        return Status::new(Tone::Off, "");
    };
    if !stream.enabled {
        return Status::new(Tone::Off, "Off");
    }
    match &state.link {
        LinkState::Failed(why) => return Status::new(Tone::Bad, why.as_str()),
        LinkState::Idle => return Status::new(Tone::Waiting, "Starting…"),
        LinkState::Running => {}
    }
    let f = &state.facts;
    // Nothing has been decoded: say what is wrong with what does arrive.
    if f.channels == 0 {
        if f.wrong_rate > 0 {
            return Status::new(
                Tone::Bad,
                format!("Sender uses {} Hz, only 48000 Hz plays", f.sample_rate),
            );
        }
        if f.unsupported > 0 {
            return Status::new(Tone::Bad, "Sender's format is not supported");
        }
        if f.bad_payload > 0 {
            return Status::new(Tone::Bad, "Packets arrive but cannot be read");
        }
    }
    let age = levels.map_or(u32::MAX, |l| l.last_packet_ms_ago);
    let mut status = match age {
        u32::MAX => Status::new(Tone::Waiting, "Waiting for packets"),
        a if a > SILENT_AFTER_MS => {
            Status::new(Tone::Waiting, format!("Waiting, silent {} s", a / 1000))
        }
        _ => Status::new(Tone::Good, "Receiving"),
    };
    let underruns = levels.map_or(0, |l| l.underruns);
    status.counters = Some(vec![
        format!("lost {}", count(f.lost.into())),
        format!("late {}", count(f.late.into())),
        format!("underruns {underruns}"),
    ]);
    if let Some(l) = levels.filter(|l| l.last_packet_ms_ago != u32::MAX) {
        status.detail = format!(
            "{}\nbuffer {:.1} ms, target {:.1} ms\nclock drift {:+.0} ppm\nlast packet {} ms ago",
            status.text, l.buffer_ms, l.target_ms, l.drift_ppm, l.last_packet_ms_ago
        );
    }
    if f.wrong_rate + f.unsupported + f.bad_payload > 0 {
        status.detail = format!(
            "{}\nrefused packets: {} wrong rate, {} unsupported, {} unreadable",
            status.detail, f.wrong_rate, f.unsupported, f.bad_payload
        );
    }
    status
}

/// The state of one outgoing row.
pub fn outgoing_status(state: &OutgoingState) -> Status {
    let Some(stream) = state.stream else {
        return Status::new(Tone::Off, "");
    };
    if !stream.enabled {
        return Status::new(Tone::Off, "Off");
    }
    match &state.link {
        LinkState::Failed(why) => return Status::new(Tone::Bad, why.as_str()),
        LinkState::Idle => return Status::new(Tone::Waiting, "Starting…"),
        LinkState::Running => {}
    }
    let Some(tx) = state.tx else {
        return Status::new(Tone::Waiting, "Starting…");
    };
    let mut status = if tx.packets == 0 && tx.send_errors > 0 {
        Status::new(Tone::Bad, "Cannot send")
    } else if tx.packets == 0 {
        Status::new(Tone::Waiting, "Waiting for audio")
    } else {
        Status::new(Tone::Good, "Sending")
    };
    status.counters = Some(vec![
        format!("packets {}", count(tx.packets)),
        format!("errors {}", count(tx.send_errors.into())),
    ]);
    status.detail = format!(
        "{}\n{} packets, {} bytes\n{} send errors, {} frames dropped\nlongest pause of the \
         sender {} us",
        status.text, tx.packets, tx.bytes, tx.send_errors, tx.dropped_frames, tx.max_tick_gap_us
    );
    status
}

/// The stream that feeds a strip instead of its own source, and how it is doing. Strips, the
/// inspector and the other layouts all say it with these words.
pub fn strip_feed(cx: &Ctx<'_>, strip: usize) -> Option<(String, Status)> {
    let row = cx.snap.strips.get(strip)?.network_in?;
    let row = cx.snap.incoming.get(usize::from(row))?;
    let name = row.stream?.config.stream_name.as_str().to_owned();
    Some((name, incoming_status(row, cx.lan_rx(strip))))
}

/// The switched-on streams that send a bus, and how each is doing.
pub fn bus_sends(snap: &StateSnapshot, bus: usize) -> Vec<(String, Status)> {
    snap.outgoing
        .iter()
        .filter_map(|r| {
            let s = r
                .stream
                .filter(|s| s.enabled && usize::from(s.bus) == bus)?;
            Some((s.config.stream_name.as_str().to_owned(), outgoing_status(r)))
        })
        .collect()
}

/// One tone for several streams: trouble wins over waiting, waiting over good.
pub fn worst(rows: &[(String, Status)]) -> Tone {
    let has = |t: Tone| rows.iter().any(|(_, s)| s.tone == t);
    if has(Tone::Bad) {
        Tone::Bad
    } else if has(Tone::Waiting) {
        Tone::Waiting
    } else {
        Tone::Good
    }
}

/// A counter short enough to sit in a table: 9999, 12.3k, 4.5M.
fn count(n: u64) -> String {
    match n {
        0..10_000 => n.to_string(),
        10_000..1_000_000 => format!("{:.1}k", n as f64 / 1e3),
        _ => format!("{:.1}M", n as f64 / 1e6),
    }
}

fn status_cell(ui: &mut Ui, rect: Rect, name: String, status: &Status) {
    if status.text.is_empty() {
        return;
    }
    let spoken = match &status.counters {
        Some(c) => format!("{name}: {}, {}", status.text, c.join(", ")),
        None => format!("{name}: {}", status.text),
    };
    let r = ui.interact(rect, Id::new(("net-status", name.as_str())), Sense::hover());
    widgets::name(&r, WidgetType::Label, spoken);
    let p = ui.painter_at(rect);
    let two = status.counters.is_some();
    let first_y = if two {
        rect.top() + 8.0
    } else {
        rect.center().y
    };
    let color = status.tone.color();
    p.circle_filled(pos2(rect.left() + 4.0, first_y), 3.0, color);
    // A long reason wraps to a second line; with counters below there is room for one only.
    let mut job = LayoutJob::simple(
        status.text.clone(),
        FontId::proportional(11.0),
        color,
        rect.width() - 12.0,
    );
    job.wrap.max_rows = if two { 1 } else { 2 };
    let galley = p.layout_job(job);
    let top = if two {
        first_y - galley.size().y / 2.0
    } else {
        rect.center().y - galley.size().y / 2.0
    };
    p.galley(pos2(rect.left() + 11.0, top), galley, color);
    if let Some(counters) = &status.counters {
        // ? One text per counter with a thin vertical line between, so no character has to do
        // ? the separating.
        let y = rect.bottom() - 7.0;
        let mut x = rect.left() + 11.0;
        for (i, c) in counters.iter().enumerate() {
            if i > 0 {
                p.vline(
                    x + 5.0,
                    (y - 5.0)..=(y + 5.0),
                    Stroke::new(1.0_f32, theme::GRID),
                );
                x += 11.0;
            }
            let used = p.text(
                pos2(x, y),
                Align2::LEFT_CENTER,
                c,
                FontId::proportional(10.0),
                theme::TEXT_WEAK,
            );
            x = used.right();
        }
    }
    r.on_hover_text(&status.detail);
}
// !SECTION: Status

// SECTION: The view
pub fn network(ui: &mut Ui, cx: &mut Ctx<'_>) {
    egui::ScrollArea::both()
        .id_salt("network")
        .auto_shrink([false, false])
        // ? Bars always take their room: a bar that appeared only when the content overflowed
        // ? narrowed everything by its width and moved every right-aligned or centred widget.
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
        .show_snapped(ui, |ui| {
            // ? Measured before anything is drawn: inside a sideways scroll area the width a row
            // ? takes would otherwise widen what the next table thinks it has.
            let inner = ui.available_width() - 2.0 * f32::from(MARGIN) - 2.0;
            ui.spacing_mut().item_spacing.y = 6.0;
            title_bar(ui, cx);
            card(ui, theme::STRIP_BG, |ui| incoming_table(ui, cx, inner));
            card(ui, theme::BUS_BG, |ui| outgoing_table(ui, cx, inner));
        });
}

fn title_bar(ui: &mut Ui, cx: &Ctx<'_>) {
    ui.horizontal(|ui| {
        ui.label(RichText::new("Network streams").size(17.0).strong());
        ui.add_space(10.0);
        chip(ui, "UDP port", &cx.snap.rx_port.to_string());
        chip(ui, "This computer", &cx.snap.name);
        if ui.available_width() > 360.0 {
            ui.label(
                RichText::new("Other machines send to this computer's address and port.")
                    .size(11.5)
                    .color(theme::TEXT_WEAK),
            );
        }
    });
}

fn chip(ui: &mut Ui, caption: &str, value: &str) {
    Frame::new()
        .fill(theme::INSET)
        .corner_radius(4.0)
        .inner_margin(egui::Margin::symmetric(8, 2))
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.label(RichText::new(caption).size(11.0).color(theme::TEXT_WEAK));
            ui.label(
                RichText::new(value)
                    .size(12.5)
                    .strong()
                    .color(theme::ACCENT),
            );
        });
}

fn card(ui: &mut Ui, fill: Color32, add: impl FnOnce(&mut Ui)) {
    Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0_f32, theme::GRID))
        .corner_radius(6.0)
        .inner_margin(MARGIN)
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 1.0;
            add(ui);
        });
}

/// How many rows a table shows: the first eight, every row that is in use, or all of them.
pub fn visible_rows(used: impl Iterator<Item = bool>, all: bool) -> usize {
    let mut total = 0;
    let mut last = 0;
    for (i, u) in used.enumerate() {
        total = i + 1;
        if u {
            last = i + 1;
        }
    }
    if all {
        total
    } else {
        last.max(FIRST_ROWS).min(total)
    }
}

/// The heading line of a table, with the button that shows the other rows.
fn table_title(
    ui: &mut Ui,
    title: &str,
    about: &str,
    width: f32,
    kind: &str,
    (shown, total): (usize, usize),
    all: &mut bool,
) {
    ui.allocate_ui_with_layout(
        vec2(width, 20.0),
        Layout::left_to_right(Align::Center),
        |ui| {
            ui.set_min_width(width);
            ui.spacing_mut().item_spacing.x = 8.0;
            ui.label(RichText::new(title).size(14.0).strong());
            ui.label(RichText::new(about).size(11.5).color(theme::TEXT_WEAK));
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if shown < total || *all {
                    let (text, name) = if *all {
                        ("Show fewer rows", format!("Show fewer {kind} rows"))
                    } else {
                        ("Show all 16 rows", format!("Show all {kind} rows"))
                    };
                    let b = ui.add(Button::new(RichText::new(text).size(11.0)).small());
                    widgets::name(&b, WidgetType::Button, name);
                    if b.clicked() {
                        *all = !*all;
                    }
                }
            });
        },
    );
}
// !SECTION: The view

// SECTION: Incoming
/// What an empty incoming row offers. The strip is one nothing else uses, so switching a new row
/// on never silences a microphone by surprise.
pub fn blank_incoming(snap: &StateSnapshot, row: usize) -> IncomingStream {
    IncomingStream {
        enabled: false,
        config: LanRxConfig {
            source_ipv4: [0; 4],
            stream_name: FixedStr::from_str_trunc(&format!("Stream{}", row + 1)),
            buffer: NetworkBufferPreset::default(),
            adaptive: false,
        },
        strip: free_strip(snap).unwrap_or(0),
        channels: 2,
    }
}

fn incoming_table(ui: &mut Ui, cx: &mut Ctx<'_>, available: f32) {
    let snap = cx.snap;
    let w = widths(&INCOMING, available);
    let total = w.iter().sum::<f32>() + GAP * (w.len() - 1) as f32;
    let used = snap.incoming.iter().map(|r| r.stream.is_some());
    let shown = visible_rows(used, cx.view.net_all_in);
    table_title(
        ui,
        "Incoming streams",
        "network audio into strips",
        total,
        "incoming",
        (shown, snap.incoming.len()),
        &mut cx.view.net_all_in,
    );
    header_row(ui, &INCOMING, &w);
    for r in 0..shown {
        incoming_row(ui, cx, r, &w);
    }
    heard(ui, cx, &w);
}

fn incoming_row(ui: &mut Ui, cx: &mut Ctx<'_>, r: usize, w: &[f32; 12]) {
    let snap = cx.snap;
    let Some(state) = snap.incoming.get(r) else {
        return;
    };
    let n = r + 1;
    let quiet = state.stream.is_none();
    let before = state.stream.unwrap_or_else(|| blank_incoming(snap, r));
    let mut row = before;
    let mut clear = false;
    let (full, at) = row_rects(ui, w, ROW_H);
    band(ui, full, r);
    row_number(ui, at[0], n);
    let c = |ui: &mut Ui, k: usize| cell(ui, at[k], ("net-in", r, k), quiet);

    on_button(
        &mut c(ui, 1),
        format!("Incoming {n} on"),
        &mut row.enabled,
        w[1],
    );

    let typed = text_box_with(
        &mut c(ui, 2),
        &format!("Stream name of incoming {n}"),
        row.config.stream_name.as_str(),
        w[2],
        BoxOpts::default(),
        BoxLook {
            hint: "stream name",
            char_limit: 16,
        },
    );
    if let Some(text) = typed.value {
        match stream_name(&text) {
            Some(name) => row.config.stream_name = name,
            None => cx.out.say("the stream name is empty"),
        }
    }

    let typed = text_box_with(
        &mut c(ui, 3),
        &format!("Sender address of incoming {n}"),
        &ip_text(row.config.source_ipv4),
        w[3],
        BoxOpts::default(),
        BoxLook {
            hint: "sender's IP",
            char_limit: 15,
        },
    );
    if let Some(text) = typed.value {
        match address(&text) {
            Some(ip) => row.config.source_ipv4 = ip,
            None => cx
                .out
                .say(format!("\"{}\" is not an IPv4 address", text.trim())),
        }
    }

    let f = &state.facts;
    let rate = if f.sample_rate > 0 {
        rate_text(f.sample_rate)
    } else {
        "—".to_owned()
    };
    let format = if f.channels > 0 {
        format_name(f.format)
    } else {
        "—"
    };
    let on_the_wire = (f.channels > 0).then(|| {
        format!(
            "The sender sends {} channels, {} frames per packet",
            f.channels, f.frames_per_packet
        )
    });
    for (k, what, text) in [(4, "Rate", rate.as_str()), (6, "Format", format)] {
        let resp = fact(ui, at[k], format!("{what} of incoming {n}"), text);
        if let Some(tip) = &on_the_wire {
            resp.on_hover_text(tip);
        }
    }

    // The channel count of the strip while this row feeds it.
    let differs = f.channels > 0 && f.channels != u16::from(row.channels);
    let mut text = RichText::new(row.channels.to_string());
    if differs {
        text = text.color(theme::GAIN_MARK);
    }
    let resp = combo(
        &mut c(ui, 5),
        &format!("Channels of incoming {n}"),
        text,
        w[5],
        |ui| {
            for ch in CHANNEL_CHOICES {
                ui.selectable_value(&mut row.channels, ch, channels_word(ch));
            }
        },
    );
    match &on_the_wire {
        Some(tip) if differs => resp.on_hover_text(format!("{tip}; the strip takes fewer or more")),
        _ => resp.on_hover_text("Channels the strip takes"),
    };

    buffer_cell(&mut c(ui, 7), n, &mut row.config.buffer, w[7]);

    tick(
        &mut c(ui, 8),
        format!("Adaptive incoming {n}"),
        &mut row.config.adaptive,
        w[8],
    )
    .on_hover_text(
        "Raise the delay when the stream keeps underrunning, lower it again after a clean \
         minute. The buffer setting is the floor.",
    );

    combo(
        &mut c(ui, 9),
        &format!("Strip of incoming {n}"),
        RichText::new(strip_title(snap, usize::from(row.strip))),
        w[9],
        |ui| {
            for i in 0..MAX_STRIPS {
                let mut label = strip_title(snap, i);
                if let Some(other) = snap.strips.get(i).and_then(|s| s.network_in) {
                    if usize::from(other) != r {
                        label = format!("{label} (fed by row {})", u16::from(other) + 1);
                    }
                }
                ui.selectable_value(&mut row.strip, i as u8, label);
            }
        },
    )
    .on_hover_text("While the row is on, the stream replaces this strip's own source");

    let status = incoming_status(state, cx.lan_rx(usize::from(before.strip)));
    status_cell(ui, at[10], format!("Incoming {n} status"), &status);

    if state.stream.is_some() {
        clear = clear_button(&mut c(ui, 11), format!("Clear incoming {n}"));
    }

    if clear {
        cx.out.send(Command::SetIncoming {
            index: r as u8,
            stream: None,
        });
    } else if row != before {
        cx.out.send(Command::SetIncoming {
            index: r as u8,
            stream: Some(row),
        });
    }
}

fn buffer_cell(ui: &mut Ui, n: usize, buffer: &mut NetworkBufferPreset, width: f32) {
    let mut combo_w = width;
    // A custom delay is a number box followed by a narrow list.
    if let NetworkBufferPreset::Custom { target_ms } = *buffer {
        let typed = text_box_with(
            ui,
            &format!("Buffer milliseconds of incoming {n}"),
            &target_ms.to_string(),
            30.0,
            BoxOpts::default(),
            BoxLook {
                hint: "",
                char_limit: 4,
            },
        );
        if let Some(v) = typed.value.and_then(|t| BUFFER_MS.parse(&t)) {
            *buffer = NetworkBufferPreset::Custom {
                target_ms: v as u16,
            };
        }
        combo_w -= 40.0;
    }
    let custom = matches!(buffer, NetworkBufferPreset::Custom { .. });
    let slow = buffer.target_ms() >= 70;
    let mut text = RichText::new(if custom { "ms" } else { preset_word(*buffer) });
    if slow {
        text = text.color(theme::GAIN_MARK);
    }
    let r = combo(
        ui,
        &format!("Buffer of incoming {n}"),
        text,
        combo_w,
        |ui| {
            for p in PRESETS {
                ui.selectable_value(buffer, p, preset_name(p));
            }
            if ui.selectable_label(custom, "Custom").clicked() && !custom {
                *buffer = NetworkBufferPreset::Custom {
                    target_ms: buffer.target_ms(),
                };
            }
        },
    );
    r.on_hover_text(if slow {
        format!("{}: over the 70 ms budget on its own", preset_name(*buffer))
    } else {
        format!("Jitter buffer: {}", preset_name(*buffer))
    });
}

/// The unassigned senders the daemon hears, under the table and in its columns.
fn heard(ui: &mut Ui, cx: &mut Ctx<'_>, w: &[f32; 12]) {
    let snap = cx.snap;
    // The row that has this sender, if one does.
    let row_of = |s: &SeenSenderState| {
        snap.incoming.iter().position(|r| {
            r.stream.is_some_and(|x| {
                x.config.source_ipv4 == s.ip && x.config.stream_name.as_str() == s.stream_name
            })
        })
    };
    let senders: Vec<&SeenSenderState> = snap
        .seen_senders
        .iter()
        .filter(|s| s.ip != [0; 4] && !is_received(snap, s))
        .collect();
    ui.add_space(5.0);
    ui.horizontal(|ui| {
        ui.label(RichText::new("Heard on the network").size(12.0).strong());
        if senders.is_empty() {
            ui.label(
                RichText::new("no unassigned sender right now")
                    .size(11.5)
                    .color(theme::TEXT_WEAK),
            );
        }
    });
    for (k, s) in senders.iter().take(HEARD_SHOWN).enumerate() {
        let ip = ip_text(s.ip);
        let (_, at) = row_rects(ui, w, 22.0);
        let name = format!("Add {} from {ip}", s.stream_name);
        let left = Rect::from_min_max(at[0].min, at[1].max);
        let mut c = cell(ui, left, ("net-heard", k, 0), false);
        // Already in a row that is switched off or refused: point at it instead of adding twice.
        match row_of(s) {
            Some(r) => {
                c.label(
                    RichText::new(format!("row {}", r + 1))
                        .size(11.0)
                        .color(theme::TEXT_WEAK),
                )
                .on_hover_text("This sender is already in the table");
            }
            None => {
                let b = c.add(
                    Button::new(RichText::new("Add").size(12.0)).min_size(vec2(left.width(), 20.0)),
                );
                widgets::name(&b, WidgetType::Button, name);
                if b.on_hover_text("Fill a free row with this sender and switch it on")
                    .clicked()
                {
                    add_sender(cx, s);
                }
            }
        }
        let rate = rate_text(s.sample_rate);
        let channels = s.channels.to_string();
        for (col, text, color) in [
            (2, s.stream_name.as_str(), theme::TEXT),
            (3, ip.as_str(), theme::TEXT),
            (4, rate.as_str(), theme::TEXT_WEAK),
            (5, channels.as_str(), theme::TEXT_WEAK),
            (6, format_name(s.format), theme::TEXT_WEAK),
        ] {
            ui.painter_at(at[col]).text(
                pos2(at[col].left() + 4.0, at[col].center().y),
                Align2::LEFT_CENTER,
                text,
                FontId::proportional(11.5),
                color,
            );
        }
    }
    if senders.len() > HEARD_SHOWN {
        widgets::caption(ui, &format!("and {} more", senders.len() - HEARD_SHOWN));
    }
}

/// Put a heard sender into the first empty row. With a free strip the row starts at once.
fn add_sender(cx: &mut Ctx<'_>, s: &SeenSenderState) {
    let snap = cx.snap;
    let Some(index) = free_incoming_row(snap) else {
        cx.out.say("every incoming stream row is in use");
        return;
    };
    let strip = free_strip(snap);
    if strip.is_none() {
        cx.out
            .say("every strip is in use: pick one in the new row, then switch it on");
    }
    cx.out.send(Command::SetIncoming {
        index,
        stream: Some(IncomingStream {
            enabled: strip.is_some(),
            config: LanRxConfig {
                source_ipv4: s.ip,
                stream_name: FixedStr::from_str_trunc(&s.stream_name),
                ..blank_incoming(snap, usize::from(index)).config
            },
            strip: strip.unwrap_or(0),
            channels: u8::try_from(s.channels).unwrap_or(8).clamp(1, 8),
        }),
    });
}
// !SECTION: Incoming

// SECTION: Outgoing
/// What an empty outgoing row offers.
pub fn blank_outgoing(row: usize) -> OutgoingStream {
    OutgoingStream {
        enabled: false,
        bus: 0,
        config: LanTxConfig {
            // ? The contract's default is this machine itself; an empty row must show no address.
            peer_ipv4: [0; 4],
            stream_name: FixedStr::from_str_trunc(&format!("Stream{}", row + 1)),
            ..LanTxConfig::default()
        },
    }
}

fn outgoing_table(ui: &mut Ui, cx: &mut Ctx<'_>, available: f32) {
    let snap = cx.snap;
    let w = widths(&OUTGOING, available);
    let total = w.iter().sum::<f32>() + GAP * (w.len() - 1) as f32;
    let used = snap.outgoing.iter().map(|r| r.stream.is_some());
    let shown = visible_rows(used, cx.view.net_all_out);
    table_title(
        ui,
        "Outgoing streams",
        "a bus sent to another machine",
        total,
        "outgoing",
        (shown, snap.outgoing.len()),
        &mut cx.view.net_all_out,
    );
    header_row(ui, &OUTGOING, &w);
    for r in 0..shown {
        outgoing_row(ui, cx, r, &w);
    }
}

fn outgoing_row(ui: &mut Ui, cx: &mut Ctx<'_>, r: usize, w: &[f32; 13]) {
    let snap = cx.snap;
    let Some(state) = snap.outgoing.get(r) else {
        return;
    };
    let n = r + 1;
    let quiet = state.stream.is_none();
    let before = state.stream.unwrap_or_else(|| blank_outgoing(r));
    let mut row = before;
    let mut clear = false;
    let (full, at) = row_rects(ui, w, ROW_H);
    band(ui, full, r);
    row_number(ui, at[0], n);
    let c = |ui: &mut Ui, k: usize| cell(ui, at[k], ("net-out", r, k), quiet);

    on_button(
        &mut c(ui, 1),
        format!("Outgoing {n} on"),
        &mut row.enabled,
        w[1],
    );

    combo(
        &mut c(ui, 2),
        &format!("Bus of outgoing {n}"),
        RichText::new(bus_title(snap, usize::from(row.bus))),
        w[2],
        |ui| {
            for b in 0..MAX_BUSES {
                ui.selectable_value(&mut row.bus, b as u8, bus_title(snap, b));
            }
        },
    );

    let typed = text_box_with(
        &mut c(ui, 3),
        &format!("Stream name of outgoing {n}"),
        row.config.stream_name.as_str(),
        w[3],
        BoxOpts::default(),
        BoxLook {
            hint: "stream name",
            char_limit: 16,
        },
    );
    if let Some(text) = typed.value {
        match stream_name(&text) {
            Some(name) => row.config.stream_name = name,
            None => cx.out.say("the stream name is empty"),
        }
    }

    address_cell(&mut c(ui, 4), cx, n, &mut row.config, w[4]);

    let typed = text_box_with(
        &mut c(ui, 5),
        &format!("Port of outgoing {n}"),
        &row.config.port.to_string(),
        w[5],
        BoxOpts::default(),
        BoxLook {
            hint: "port",
            char_limit: 5,
        },
    );
    if let Some(text) = typed.value {
        match text.trim().parse::<u16>() {
            Ok(port) if port != 0 => row.config.port = port,
            _ => cx.out.say("the port must be a number from 1 to 65535"),
        }
    }

    combo(
        &mut c(ui, 6),
        &format!("Channels of outgoing {n}"),
        RichText::new(row.config.channels.to_string()),
        w[6],
        |ui| {
            for ch in CHANNEL_CHOICES {
                ui.selectable_value(&mut row.config.channels, ch, channels_word(ch));
            }
        },
    )
    .on_hover_text("Channels on the wire");

    format_cell(&mut c(ui, 7), n, &mut row.config.codec, w[7]);
    packet_cell(&mut c(ui, 8), n, &mut row.config, w[8]);

    tick(
        &mut c(ui, 9),
        format!("Send twice outgoing {n}"),
        &mut row.config.duplicate,
        w[9],
    )
    .on_hover_text(
        "Send every packet a second time, one packet later: twice the bandwidth, and one lost \
         packet is repaired",
    );

    status_cell(
        ui,
        at[10],
        format!("Outgoing {n} status"),
        &outgoing_status(state),
    );

    advanced_cell(&mut c(ui, 11), n, &mut row.config);

    if state.stream.is_some() {
        clear = clear_button(&mut c(ui, 12), format!("Clear outgoing {n}"));
    }

    if clear {
        cx.out.send(Command::SetOutgoing {
            index: r as u8,
            stream: None,
        });
    } else if row != before {
        cx.out.send(Command::SetOutgoing {
            index: r as u8,
            stream: Some(row),
        });
    }
}

/// The destination box and, beside it, the machines found on the network.
fn address_cell(ui: &mut Ui, cx: &mut Ctx<'_>, n: usize, config: &mut LanTxConfig, width: f32) {
    const PICK_W: f32 = 22.0;
    let typed = text_box_with(
        ui,
        &format!("Destination of outgoing {n}"),
        &ip_text(config.peer_ipv4),
        width - PICK_W - 10.0,
        BoxOpts::default(),
        BoxLook {
            hint: "receiver's IP",
            char_limit: 15,
        },
    );
    if let Some(text) = typed.value {
        match address(&text) {
            Some(ip) => config.peer_ipv4 = ip,
            None => cx
                .out
                .say(format!("\"{}\" is not an IPv4 address", text.trim())),
        }
    }
    let menu = ui.menu_button(RichText::new(theme::icon::CARET_DOWN).size(11.0), |ui| {
        let targets = lan_targets(cx);
        if targets.is_empty() {
            ui.label(RichText::new("No machines found yet").weak());
        }
        for (name, addr) in targets {
            if ui.button(format!("{name}  ({})", addr.ip())).clicked() {
                config.peer_ipv4 = addr.ip().octets();
                config.port = addr.port();
                ui.close();
            }
        }
        ui.separator();
        let mut beacon = cx.snap.beacon;
        if ui.checkbox(&mut beacon, "Search for devices").changed() {
            cx.out.send(Command::Beacon { on: beacon });
        }
    });
    widgets::name(
        &menu.response,
        WidgetType::Button,
        format!("Found machines for outgoing {n}"),
    );
    menu.response.on_hover_text("Machines found on the network");
}

fn format_cell(ui: &mut Ui, n: usize, codec: &mut WireCodec, width: f32) {
    let opus = matches!(codec, WireCodec::Opus { .. });
    combo(
        ui,
        &format!("Format of outgoing {n}"),
        RichText::new(codec_name(*codec)),
        width,
        |ui| {
            for data_type in [
                VbanDataType::Int16,
                VbanDataType::Int24,
                VbanDataType::Float32,
            ] {
                let c = WireCodec::Pcm { data_type };
                ui.selectable_value(codec, c, codec_name(c));
            }
            if ui.selectable_label(opus, "Opus (ReTAE only)").clicked() && !opus {
                *codec = WireCodec::Opus {
                    bitrate_kbps: BITRATE.default as u16,
                    frame: OpusFrame::Ms5,
                };
            }
        },
    )
    .on_hover_text(if opus {
        "Only this program decodes it, and both ends need a build with Opus"
    } else {
        "Sample format on the wire"
    });
}

fn packet_cell(ui: &mut Ui, n: usize, config: &mut LanTxConfig, width: f32) {
    let opus = matches!(config.codec, WireCodec::Opus { .. });
    let word = |f: u16| {
        if f == 0 {
            "Auto".to_owned()
        } else {
            f.to_string()
        }
    };
    ui.add_enabled_ui(!opus, |ui| {
        combo(
            ui,
            &format!("Packet frames of outgoing {n}"),
            RichText::new(if opus {
                "—".to_owned()
            } else {
                word(config.frames_per_packet)
            }),
            width,
            |ui| {
                for f in PACKET_CHOICES {
                    ui.selectable_value(&mut config.frames_per_packet, f, word(f));
                }
            },
        )
        .on_hover_text("Audio frames in each packet. Smaller is less delay and more packets.")
        .on_disabled_hover_text("Opus sets its own packet length");
    });
}

/// The rarely needed settings, in a small panel inside the window.
fn advanced_cell(ui: &mut Ui, n: usize, config: &mut LanTxConfig) {
    let b = ui.add(
        Button::new(RichText::new(theme::icon::SLIDERS_HORIZONTAL).size(13.0))
            .min_size(vec2(20.0, FIELD_H))
            .frame(false),
    );
    widgets::name(
        &b,
        WidgetType::Button,
        format!("More settings of outgoing {n}"),
    );
    if b.clicked() {
        controls::open_popup(ui.ctx(), b.id);
    }
    let b = b.on_hover_text("Network priority and codec details");
    controls::popup(ui, &b, &format!("Outgoing stream {n}"), 210.0, |ui, p| {
        ui.horizontal(|ui| {
            ui.label("DSCP");
            let typed = controls::number_box(
                ui,
                &format!("DSCP of outgoing {n}"),
                f32::from(config.dscp),
                &DSCP,
                p.first_box(),
            );
            if let Some(v) = typed.value {
                config.dscp = v as u8;
            }
        });
        ui.horizontal(|ui| {
            for (code, word) in [(46u8, "EF 46"), (48, "CS6 48"), (0, "off")] {
                if ui.selectable_label(config.dscp == code, word).clicked() {
                    config.dscp = code;
                }
            }
        });
        widgets::caption(ui, "Network priority (QoS) of the packets");
        if let WireCodec::Opus {
            bitrate_kbps,
            frame,
        } = &mut config.codec
        {
            ui.separator();
            ui.horizontal(|ui| {
                ui.label("Opus");
                let typed = controls::number_box(
                    ui,
                    &format!("Opus bitrate of outgoing {n}"),
                    f32::from(*bitrate_kbps),
                    &BITRATE,
                    p.more_box(),
                );
                if let Some(v) = typed.value {
                    *bitrate_kbps = v as u16;
                }
                ui.label("kbit/s");
            });
            ui.horizontal(|ui| {
                ui.selectable_value(frame, OpusFrame::Ms2_5, "2.5 ms");
                ui.selectable_value(frame, OpusFrame::Ms5, "5 ms");
                ui.selectable_value(frame, OpusFrame::Ms10, "10 ms");
            });
        }
    });
}
// !SECTION: Outgoing

// SECTION: Words and parsing
/// A stream name as typed. `None` when there is nothing in it.
fn stream_name(text: &str) -> Option<FixedStr<16>> {
    let text = text.trim();
    (!text.is_empty()).then(|| FixedStr::from_str_trunc(text))
}

/// An address as typed. An emptied box means "no address".
fn address(text: &str) -> Option<[u8; 4]> {
    if text.trim().is_empty() {
        Some([0; 4])
    } else {
        parse_ipv4(text)
    }
}

fn rate_text(hz: u32) -> String {
    if hz % 1000 == 0 {
        format!("{} kHz", hz / 1000)
    } else {
        format!("{:.1} kHz", f64::from(hz) / 1000.0)
    }
}

fn channels_word(ch: u8) -> String {
    match ch {
        1 => "1 (mono)".to_owned(),
        2 => "2 (stereo)".to_owned(),
        n => format!("{n} channels"),
    }
}

fn codec_name(c: WireCodec) -> String {
    match c {
        WireCodec::Pcm { data_type } => format_name(data_type as u8).to_owned(),
        WireCodec::Opus { .. } => "Opus".to_owned(),
    }
}
// !SECTION: Words and parsing

#[cfg(test)]
mod tests {
    use super::*;
    use app_core::types::{StreamFacts, TxState};

    #[test]
    fn eight_rows_show_unless_more_are_used_or_asked_for() {
        let used = |at: &'static [usize]| (0..16).map(move |i| at.contains(&i));
        assert_eq!(visible_rows(used(&[]), false), 8);
        assert_eq!(visible_rows(used(&[0, 7]), false), 8);
        assert_eq!(visible_rows(used(&[11]), false), 12);
        assert_eq!(visible_rows(used(&[]), true), 16);
    }

    #[test]
    fn both_tables_fit_a_900_point_window_and_use_a_wide_one() {
        // ? 900 minus the panel margins, the card margins and a scroll bar.
        for available in [850.0_f32, 1240.0] {
            let sum = |w: &[f32]| w.iter().sum::<f32>() + GAP * (w.len() - 1) as f32;
            let i = widths(&INCOMING, available);
            let o = widths(&OUTGOING, available);
            assert!(
                (sum(&i) - available).abs() < 0.5,
                "in {available}: {}",
                sum(&i)
            );
            assert!(
                (sum(&o) - available).abs() < 0.5,
                "out {available}: {}",
                sum(&o)
            );
        }
    }

    #[test]
    fn incoming_status_says_what_is_happening() {
        let mut state = IncomingState {
            stream: None,
            link: LinkState::Idle,
            facts: StreamFacts::default(),
        };
        assert_eq!(incoming_status(&state, None).text, "");
        let mut row = blank_incoming(&crate::testing::sample_snapshot(), 0);
        state.stream = Some(row);
        assert_eq!(incoming_status(&state, None).text, "Off");
        row.enabled = true;
        state.stream = Some(row);
        state.link = LinkState::Failed("enter the sender's address".into());
        let s = incoming_status(&state, None);
        assert_eq!(
            (s.tone, s.text.as_str()),
            (Tone::Bad, "enter the sender's address")
        );

        state.link = LinkState::Running;
        assert_eq!(incoming_status(&state, None).text, "Waiting for packets");
        let mut levels = crate::testing::sample_meters().lan_rx[0];
        levels.last_packet_ms_ago = 3;
        levels.underruns = 2;
        state.facts.channels = 2;
        state.facts.lost = 12_345;
        let s = incoming_status(&state, Some(&levels));
        assert_eq!((s.tone, s.text.as_str()), (Tone::Good, "Receiving"));
        assert_eq!(
            s.counters.as_deref(),
            Some(
                &[
                    "lost 12.3k".to_owned(),
                    "late 0".to_owned(),
                    "underruns 2".to_owned()
                ][..]
            )
        );
        levels.last_packet_ms_ago = 5200;
        let s = incoming_status(&state, Some(&levels));
        assert_eq!(s.text, "Waiting, silent 5 s");

        state.facts = StreamFacts {
            sample_rate: 44_100,
            wrong_rate: 9,
            ..StreamFacts::default()
        };
        let s = incoming_status(&state, Some(&levels));
        assert!(s.tone == Tone::Bad && s.text.contains("44100"), "{s:?}");
    }

    #[test]
    fn outgoing_status_counts_packets_and_errors() {
        let mut row = blank_outgoing(0);
        row.enabled = true;
        let mut state = OutgoingState {
            stream: Some(row),
            link: LinkState::Running,
            tx: Some(TxState {
                packets: 2_500_000,
                send_errors: 1,
                ..TxState::default()
            }),
        };
        let s = outgoing_status(&state);
        assert_eq!(s.text, "Sending");
        assert_eq!(
            s.counters.as_deref(),
            Some(&["packets 2.5M".to_owned(), "errors 1".to_owned()][..])
        );
        state.tx = Some(TxState {
            send_errors: 4,
            ..TxState::default()
        });
        assert_eq!(outgoing_status(&state).tone, Tone::Bad);
    }

    #[test]
    fn typed_names_and_addresses_are_checked() {
        assert_eq!(stream_name("  "), None);
        assert_eq!(stream_name(" Desk ").unwrap().as_str(), "Desk");
        assert_eq!(address(""), Some([0; 4]));
        assert_eq!(address("10.0.0.7"), Some([10, 0, 0, 7]));
        assert_eq!(address("10.0.0"), None);
    }

    #[test]
    fn format_names_are_distinct() {
        let names: Vec<String> = [
            VbanDataType::Int16,
            VbanDataType::Int24,
            VbanDataType::Float32,
        ]
        .into_iter()
        .map(|d| codec_name(WireCodec::Pcm { data_type: d }))
        .collect();
        assert_eq!(names, ["Int16", "Int24", "Float32"]);
        assert_eq!(rate_text(48_000), "48 kHz");
        assert_eq!(rate_text(44_100), "44.1 kHz");
    }
}
