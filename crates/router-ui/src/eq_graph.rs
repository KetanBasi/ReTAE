//! The equaliser graph: a logarithmic frequency axis from 20 Hz to 20 kHz, the live spectrum
//! behind, every band's own curve, the summed response and one draggable node per band.
//!
//! * Drag a node: frequency and gain (Shift = fine). Mouse wheel over it: Q.
//! * Double-click empty space: switch on a free band there. Double-click a node: reset it.
//! * Right-click a node: type its numbers.
//!
//! The inspector's small preview of the same curve is here too ([`preview`]).

use crate::controls::{self, Keys, PopupState, Spec, adjust, number_box};
use crate::eq_view::EqUi;
use crate::fx::{EQ_GAIN, EQ_Q, EQ_RANGE, EQ_THRESHOLD, freq_spec, kind_name};
use crate::model::SpectrumView;
use crate::theme;
use crate::widgets;
use app_core::spectrum::bin_center_hz;
use app_core::types::SPECTRUM_BINS;
use app_core::ui_state::GraphicsSettings;
use audio_types::eq::Coeffs;
use audio_types::{EQ_BANDS, EqBand, EqKind};
use egui::{
    Align, Align2, Color32, CornerRadius, Event, FontId, Id, Mesh, MouseWheelUnit, Painter, Pos2,
    Rect, Response, Sense, Shape, Stroke, StrokeKind, Ui, Vec2, WidgetInfo, WidgetType, pos2, vec2,
};

// SECTION: Axes
/// The frequency axis (its default is only used by the specs built from it).
pub const FREQ_AXIS: Spec = Spec::new(20.0, 20_000.0, 1000.0, "Hz", 0).logarithmic();
/// The bottom of the spectrum's own scale; its top is 0 dBFS.
const LEVEL_FLOOR_DB: f32 = -96.0;
/// A little room above and below the gain scale, so a node at the limit is not cut in half.
const HEADROOM: f32 = 1.12;
/// Space around the plot for the axis labels.
const MARGIN_LEFT: f32 = 32.0;
const MARGIN_RIGHT: f32 = 34.0;
const MARGIN_TOP: f32 = 6.0;
const MARGIN_BOTTOM: f32 = 20.0;

/// How the plot maps to numbers.
#[derive(Clone, Copy, Debug)]
pub struct Axes {
    pub plot: Rect,
    /// The gain scale shows plus and minus this many dB.
    pub range_db: f32,
}

impl Axes {
    pub fn new(graph: Rect, range_db: f32) -> Self {
        Self {
            plot: Rect::from_min_max(
                graph.min + vec2(MARGIN_LEFT, MARGIN_TOP),
                graph.max - vec2(MARGIN_RIGHT, MARGIN_BOTTOM),
            ),
            range_db,
        }
    }

    pub fn x(&self, hz: f32) -> f32 {
        self.plot.left() + FREQ_AXIS.to_pos(hz) * self.plot.width()
    }

    pub fn hz(&self, x: f32) -> f32 {
        FREQ_AXIS.to_value((x - self.plot.left()) / self.plot.width())
    }

    pub fn px_per_db(&self) -> f32 {
        self.plot.height() / 2.0 / (self.range_db * HEADROOM)
    }

    pub fn y(&self, db: f32) -> f32 {
        self.plot.center().y - db * self.px_per_db()
    }

    pub fn db(&self, y: f32) -> f32 {
        (self.plot.center().y - y) / self.px_per_db()
    }

    /// Height of a spectrum level, on the spectrum's scale (right-hand labels).
    fn level_y(&self, dbfs: f32) -> f32 {
        let t = (dbfs - LEVEL_FLOOR_DB) / -LEVEL_FLOOR_DB;
        self.plot.bottom() - t.clamp(-0.1, 1.0) * self.plot.height()
    }

    /// Curves are kept near the plot: a notch goes towards minus infinity.
    fn point(&self, hz: f32, db: f32) -> Pos2 {
        let y = self
            .y(db)
            .clamp(self.plot.top() - 40.0, self.plot.bottom() + 40.0);
        pos2(self.x(hz), y)
    }
}

/// Plus and minus 12 dB, or 24 dB when a band needs more.
pub fn display_range(bands: &[EqBand; EQ_BANDS]) -> f32 {
    let wide = bands.iter().any(|b| {
        b.enabled
            && b.kind.has_gain()
            && (b.gain_db.abs() > 12.0 || (b.is_dynamic() && b.effective_gain_db(1.0).abs() > 12.0))
    });
    if wide { 24.0 } else { 12.0 }
}

/// "80 Hz", "1.25 kHz", "12.5 kHz".
pub fn freq_text(hz: f32) -> String {
    if hz < 999.5 {
        format!("{hz:.0} Hz")
    } else if hz < 9_995.0 {
        format!("{:.2} kHz", hz / 1000.0)
    } else {
        format!("{:.1} kHz", hz / 1000.0)
    }
}
// !SECTION: Axes

// SECTION: Editing
/// The slot a double-click at `hz` on empty graph switches on.
///
/// Slots nobody used (off, 0 dB, not dynamic) come first and, among them, bells before shelves,
/// so adding a band neither overwrites a band somebody switched off and set up nor takes one of
/// the two shelf slots at the ends. Among equals the slot nearest to `hz` wins: the bands are
/// kept in frequency order, so the new one lands about where it already was.
pub fn free_slot(bands: &[EqBand; EQ_BANDS], hz: f32) -> Option<usize> {
    let unused = |b: &EqBand| b.gain_db == 0.0 && b.range_db == 0.0;
    let tier = |b: &EqBand| match (unused(b), b.kind == EqKind::Bell) {
        (true, true) => 0,
        (true, false) => 1,
        _ => 2,
    };
    let away = |b: &EqBand| (b.freq_hz.max(1.0) / hz.max(1.0)).ln().abs();
    (0..EQ_BANDS)
        .filter(|&k| !bands[k].enabled)
        .min_by(|&a, &b| {
            tier(&bands[a])
                .cmp(&tier(&bands[b]))
                .then(away(&bands[a]).total_cmp(&away(&bands[b])))
        })
}

/// A bell at the double-clicked point.
fn add_band(bands: &mut [EqBand; EQ_BANDS], ax: &Axes, at: Pos2) -> Option<usize> {
    let hz = FREQ_AXIS.round(ax.hz(at.x));
    let k = free_slot(bands, hz)?;
    bands[k] = EqBand {
        enabled: true,
        kind: EqKind::Bell,
        freq_hz: hz,
        gain_db: EQ_GAIN.round(ax.db(at.y)),
        ..EqBand::default_for(k)
    };
    Some(k)
}

/// Notches of the mouse wheel in this frame (up = positive). A touchpad counts in points.
fn wheel_notches(ui: &Ui) -> f32 {
    ui.input(|i| {
        i.events
            .iter()
            .filter_map(|e| match e {
                Event::MouseWheel { unit, delta, .. } => {
                    // ? Some systems turn Shift + wheel into sideways scrolling.
                    let d = if delta.y == 0.0 { delta.x } else { delta.y };
                    Some(match unit {
                        MouseWheelUnit::Line => d,
                        MouseWheelUnit::Point => d / 50.0,
                        MouseWheelUnit::Page => d * 4.0,
                    })
                }
                _ => None,
            })
            .sum()
    })
}

/// Wheel up makes the band narrower.
fn turn_q(q: f32, notches: f32, fine: bool) -> f32 {
    let step: f32 = if fine { 1.04 } else { 1.18 };
    EQ_Q.round(EQ_Q.clamp(q) * step.powf(notches))
}

/// The numbers of one band, in the popup of its node.
fn numbers(ui: &mut Ui, p: &mut PopupState, k: usize, who: &str, b: &mut EqBand) {
    let n = k + 1;
    let has_gain = b.kind.has_gain();
    egui::Grid::new("eq-numbers")
        .spacing(vec2(8.0, 4.0))
        .show(ui, |ui| {
            let mut row = |ui: &mut Ui,
                           caption: &str,
                           name: String,
                           value: &mut f32,
                           spec: &Spec,
                           first: bool,
                           on: bool| {
                ui.label(caption);
                ui.add_enabled_ui(on, |ui| {
                    let opts = if first { p.first_box() } else { p.more_box() };
                    let r = number_box(ui, &name, *value, spec, opts);
                    if let Some(v) = r.value {
                        *value = v;
                    }
                    p.close |= r.entered;
                });
                ui.label(spec.unit);
                ui.end_row();
            };
            let name = |what: &str| format!("{what} of EQ node {n} {who}");
            let spec = freq_spec(k);
            row(
                ui,
                "Frequency",
                name("Value"),
                &mut b.freq_hz,
                &spec,
                true,
                true,
            );
            row(
                ui,
                "Gain",
                name("Gain"),
                &mut b.gain_db,
                &EQ_GAIN,
                false,
                has_gain,
            );
            row(ui, "Q", name("Q"), &mut b.q, &EQ_Q, false, true);
            row(
                ui,
                "Dyn threshold",
                name("Threshold"),
                &mut b.threshold_db,
                &EQ_THRESHOLD,
                false,
                has_gain,
            );
            row(
                ui,
                "Dyn range",
                name("Range"),
                &mut b.range_db,
                &EQ_RANGE,
                false,
                has_gain,
            );
        });
    ui.add_space(2.0);
    // ? Buttons, not a ComboBox: a drop-down is a popup too, and egui would treat a click in it as
    // ? a click outside this one.
    ui.horizontal_wrapped(|ui| {
        for kind in EqKind::ALL {
            let r = ui.selectable_label(b.kind == kind, kind_name(kind));
            widgets::name(
                &r,
                WidgetType::Button,
                format!("EQ node {n} shape {} {who}", kind_name(kind)),
            );
            if r.clicked() {
                b.kind = kind;
            }
        }
    });
    let off = ui.button("Switch band off");
    widgets::name(
        &off,
        WidgetType::Button,
        format!("Switch off EQ node {n} {who}"),
    );
    if off.clicked() {
        b.enabled = false;
        p.close = true;
    }
}

/// Handle the mouse on the node of band `k`.
fn node(
    ui: &mut Ui,
    st: &mut EqUi,
    ax: &Axes,
    who: &str,
    k: usize,
    b: &mut EqBand,
    hit: f32,
) -> Response {
    let name = format!("EQ node {} {who}", k + 1);
    let at = node_pos(ax, b);
    let mut r = ui.interact(
        Rect::from_center_size(at, Vec2::splat(hit)),
        Id::new(("eq-node", name.as_str())),
        Sense::click_and_drag(),
    );
    // ? The two axes are two calls of the shared control behaviour: each moves only its number.
    let spec = freq_spec(k);
    adjust(
        ui,
        &mut r,
        &mut b.freq_hz,
        &spec,
        vec2(ax.plot.width(), 0.0),
        Keys::Horizontal,
    );
    if b.kind.has_gain() {
        let travel = (EQ_GAIN.max - EQ_GAIN.min) * ax.px_per_db();
        adjust(
            ui,
            &mut r,
            &mut b.gain_db,
            &EQ_GAIN,
            vec2(0.0, travel),
            Keys::Vertical,
        );
    }
    if r.has_focus() {
        ui.memory_mut(|m| {
            m.set_focus_lock_filter(
                r.id,
                egui::EventFilter {
                    horizontal_arrows: true,
                    vertical_arrows: true,
                    ..Default::default()
                },
            );
        });
    }
    if r.clicked() || r.drag_started() || r.secondary_clicked() {
        st.select(k);
    }
    if r.hovered() || r.dragged() {
        let notches = wheel_notches(ui);
        if notches != 0.0 {
            let fine = ui.input(|i| i.modifiers.shift);
            b.q = turn_q(b.q, notches, fine);
            st.select(k);
        }
        // ? The wheel belongs to the node: the page behind must not scroll as well.
        ui.input_mut(|i| {
            i.smooth_scroll_delta = Vec2::ZERO;
            i.raw_scroll_delta = Vec2::ZERO;
        });
    }
    if controls::double_clicked(&r) {
        *b = EqBand::default_for(k);
        st.selected = None;
        controls::close_popup(ui.ctx());
    }
    controls::popup(ui, &r, &format!("Band {}", k + 1), 196.0, |ui, p| {
        numbers(ui, p, k, who, b);
    });
    r.widget_info(|| WidgetInfo::slider(true, f64::from(b.freq_hz), name.as_str()));
    r
}

/// Where the node of a band sits. Cuts and notches have no gain and sit on the 0 dB line.
fn node_pos(ax: &Axes, b: &EqBand) -> Pos2 {
    let db = if b.kind.has_gain() {
        b.gain_db.clamp(-ax.range_db, ax.range_db)
    } else {
        0.0
    };
    pos2(ax.x(b.freq_hz), ax.y(db))
}
// !SECTION: Editing

// SECTION: Shapes
/// A light that fades from `top` to nothing over the rectangle.
fn sheen(rect: Rect, top: Color32) -> Shape {
    let mut mesh = Mesh::default();
    mesh.colored_vertex(rect.left_top(), top);
    mesh.colored_vertex(rect.right_top(), top);
    mesh.colored_vertex(rect.left_bottom(), Color32::TRANSPARENT);
    mesh.colored_vertex(rect.right_bottom(), Color32::TRANSPARENT);
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(1, 3, 2);
    Shape::mesh(mesh)
}

/// A filled area between a curve and a horizontal line, fading from the curve to the line.
fn area(points: &[Pos2], base: f32, at_curve: Color32, at_base: Color32) -> Shape {
    let mut mesh = Mesh::default();
    for p in points {
        mesh.colored_vertex(*p, at_curve);
        mesh.colored_vertex(pos2(p.x, base), at_base);
    }
    for i in 0..points.len().saturating_sub(1) {
        let a = (2 * i) as u32;
        mesh.add_triangle(a, a + 1, a + 2);
        mesh.add_triangle(a + 1, a + 3, a + 2);
    }
    Shape::mesh(mesh)
}

/// How much the graph draws. Rich is the full picture; Eco keeps only what is needed to read it
/// (the spectrum, the summed curve, the nodes) and costs a fraction of the work per frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Look {
    pub rich: bool,
    /// The spectrum's peak trace.
    pub peaks: bool,
}

impl Look {
    pub fn of(gfx: &GraphicsSettings) -> Self {
        Self {
            rich: gfx.smooth_transitions,
            peaks: gfx.meter_peak_hold,
        }
    }
}

/// The frequencies a curve is sampled at: evenly across the width, plus every band's centre so
/// that peaks and notches reach their full height.
fn sample_hz(ax: &Axes, bands: &[EqBand; EQ_BANDS], rich: bool) -> Vec<f32> {
    // ? Eco takes a point every 6 px instead of every 2.5: the curves are smooth either way.
    let n = if rich {
        ((ax.plot.width() / 2.5) as usize).clamp(64, 480)
    } else {
        ((ax.plot.width() / 6.0) as usize).clamp(48, 160)
    };
    let mut hz: Vec<f32> = (0..=n)
        .map(|i| FREQ_AXIS.to_value(i as f32 / n as f32))
        .collect();
    hz.extend(
        bands
            .iter()
            .filter(|b| b.enabled)
            .map(|b| FREQ_AXIS.clamp(b.freq_hz)),
    );
    hz.sort_by(f32::total_cmp);
    hz
}

fn magnitudes(c: &Coeffs, hz: &[f32]) -> Vec<f32> {
    hz.iter().map(|&f| c.magnitude_db(f)).collect()
}

/// Sum of the enabled bands. `gain` may replace a band's static gain (live dynamic curve).
fn summed(
    bands: &[EqBand; EQ_BANDS],
    hz: &[f32],
    gain: impl Fn(usize, &EqBand) -> f32,
) -> Vec<f32> {
    let mut sum = vec![0.0_f32; hz.len()];
    for (k, b) in bands.iter().enumerate().filter(|(_, b)| b.enabled) {
        let shaped = EqBand {
            gain_db: gain(k, b),
            ..*b
        };
        let c = shaped.coeffs();
        for (s, &f) in sum.iter_mut().zip(hz) {
            *s += c.magnitude_db(f);
        }
    }
    sum
}

fn curve(ax: &Axes, hz: &[f32], db: &[f32]) -> Vec<Pos2> {
    hz.iter().zip(db).map(|(&f, &d)| ax.point(f, d)).collect()
}

/// The parts of a curve worth drawing: where `differs` says it leaves what is already there,
/// plus one point on each side. Without this every band's flat tail would paint over the 0 dB
/// line in its own colour.
fn runs(points: &[Pos2], differs: impl Fn(usize) -> bool) -> Vec<Vec<Pos2>> {
    let keep = |i: usize| {
        differs(i) || (i > 0 && differs(i - 1)) || (i + 1 < points.len() && differs(i + 1))
    };
    let mut out = Vec::new();
    let mut run = Vec::new();
    for (i, &p) in points.iter().enumerate() {
        if keep(i) {
            run.push(p);
        } else if !run.is_empty() {
            out.push(std::mem::take(&mut run));
        }
    }
    out.push(run);
    out.retain(|r| r.len() > 1);
    out
}

/// Changes smaller than this cannot be seen on the graph.
const VISIBLE_DB: f32 = 0.1;

/// The 96 spectrum levels as a smooth outline.
fn spectrum_outline(ax: &Axes, bins_db: &[f32]) -> Vec<Pos2> {
    let last = bins_db.len() - 1;
    let at = |i: isize| bins_db[i.clamp(0, last as isize) as usize];
    let mut out = vec![pos2(ax.plot.left(), ax.level_y(bins_db[0]))];
    for i in 0..last {
        let j = i as isize;
        let (a, b, c, d) = (at(j - 1), at(j), at(j + 1), at(j + 2));
        for step in 0..3 {
            let t = step as f32 / 3.0;
            // Catmull-Rom: passes through every bin, without the corners of straight lines.
            let v = 0.5
                * (2.0 * b
                    + (c - a) * t
                    + (2.0 * a - 5.0 * b + 4.0 * c - d) * t * t
                    + (3.0 * b - a - 3.0 * c + d) * t * t * t);
            let hz = bin_center_hz(i) * (bin_center_hz(i + 1) / bin_center_hz(i)).powf(t);
            out.push(pos2(ax.x(hz), ax.level_y(v)));
        }
    }
    out.push(pos2(ax.x(bin_center_hz(last)), ax.level_y(bins_db[last])));
    out.push(pos2(ax.plot.right(), ax.level_y(bins_db[last])));
    out
}

/// The same outline, one straight line per bin: a third of the points.
fn spectrum_outline_plain(ax: &Axes, bins_db: &[f32]) -> Vec<Pos2> {
    let last = bins_db.len() - 1;
    let mut out = vec![pos2(ax.plot.left(), ax.level_y(bins_db[0]))];
    for (i, &db) in bins_db.iter().enumerate() {
        out.push(pos2(ax.x(bin_center_hz(i)), ax.level_y(db)));
    }
    out.push(pos2(ax.plot.right(), ax.level_y(bins_db[last])));
    out
}

/// Only the points of the peak trace (no smoothing needed, it is a thin line).
fn peak_trace(ax: &Axes, peaks_db: &[f32]) -> Vec<Pos2> {
    peaks_db
        .iter()
        .enumerate()
        .map(|(i, &db)| pos2(ax.x(bin_center_hz(i)), ax.level_y(db)))
        .collect()
}
// !SECTION: Shapes

// SECTION: Drawing
fn grid(p: &Painter, graph: Rect, ax: &Axes) {
    p.rect_filled(graph, CornerRadius::same(8), theme::GRAPH_BG);
    let plot = ax.plot;
    let font = FontId::proportional(10.0);

    // Frequency lines: every step of each decade, the decades brighter.
    for decade in [10.0_f32, 100.0, 1_000.0, 10_000.0] {
        for step in 1..10 {
            let hz = decade * step as f32;
            if !(20.0..=20_000.0).contains(&hz) {
                continue;
            }
            let colour = if step == 1 {
                theme::GRAPH_GRID_MAJOR
            } else {
                theme::GRAPH_GRID
            };
            p.vline(ax.x(hz), plot.y_range(), Stroke::new(1.0_f32, colour));
        }
    }
    for (hz, text) in [
        (20.0, "20"),
        (50.0, "50"),
        (100.0, "100"),
        (200.0, "200"),
        (500.0, "500"),
        (1_000.0, "1k"),
        (2_000.0, "2k"),
        (5_000.0, "5k"),
        (10_000.0, "10k"),
        (20_000.0, "20k"),
    ] {
        p.text(
            pos2(ax.x(hz), plot.bottom() + 4.0),
            Align2::CENTER_TOP,
            text,
            font.clone(),
            theme::TEXT_WEAK,
        );
    }

    // Gain lines and their labels on the left.
    let step = ax.range_db / 4.0;
    for i in -4..=4 {
        let db = step * i as f32;
        let colour = if i == 0 {
            theme::GRAPH_ZERO
        } else {
            theme::GRAPH_GRID
        };
        p.hline(plot.x_range(), ax.y(db), Stroke::new(1.0_f32, colour));
        // Every other line when the graph is short.
        if i % 2 != 0 && step * ax.px_per_db() < 14.0 {
            continue;
        }
        let text = if i > 0 {
            format!("+{db:.0}")
        } else {
            format!("{db:.0}")
        };
        p.text(
            pos2(plot.left() - 6.0, ax.y(db)),
            Align2::RIGHT_CENTER,
            text,
            font.clone(),
            if i == 0 {
                theme::TEXT
            } else {
                theme::TEXT_WEAK
            },
        );
    }

    // The spectrum's own scale on the right.
    let dim = theme::SPECTRUM.gamma_multiply(0.9);
    for db in [0.0_f32, -24.0, -48.0, -72.0] {
        let y = ax.level_y(db).max(plot.top() + 5.0);
        p.text(
            pos2(plot.right() + 6.0, y),
            Align2::LEFT_CENTER,
            format!("{db:.0}"),
            font.clone(),
            dim,
        );
    }
    // The unit stands where -96 would be, clear of the frequency labels below.
    p.text(
        pos2(plot.right() + 6.0, plot.bottom()),
        Align2::LEFT_BOTTOM,
        "dBFS",
        font,
        dim,
    );
}

fn draw_node(p: &Painter, at: Pos2, k: usize, radius: f32, hot: bool, selected: bool, rich: bool) {
    let colour = theme::BAND[k];
    if rich {
        // Every node gets a faint halo, a lit one a wider one.
        p.circle_filled(at, radius + 4.5, colour.gamma_multiply(0.12));
        if hot || selected {
            p.circle_filled(at, radius + 9.0, colour.gamma_multiply(0.2));
        }
    } else if hot || selected {
        p.circle_filled(at, radius + 5.0, colour.gamma_multiply(0.22));
    }
    p.circle_filled(at, radius + 1.5, theme::GRAPH_BG);
    p.circle_filled(at, radius, colour);
    if selected {
        p.circle_stroke(at, radius + 1.0, Stroke::new(2.0_f32, Color32::WHITE));
    }
    p.text(
        at,
        Align2::CENTER_CENTER,
        (k + 1).to_string(),
        FontId::proportional(11.5),
        Color32::from_rgb(12, 18, 26),
    );
}

/// The numbers of the node under the pointer, beside it.
fn readout(p: &Painter, graph: Rect, at: Pos2, k: usize, b: &EqBand) {
    let mut first = format!("{}  {}", kind_name(b.kind), freq_text(b.freq_hz));
    if b.kind.has_gain() {
        first = format!("{first}  {:+.1} dB", b.gain_db);
    }
    let mut second = format!("Q {:.2}", b.q);
    if b.is_dynamic() {
        second = format!(
            "{second}   dynamic {:+.1} dB above {:.0} dB",
            b.range_db, b.threshold_db
        );
    }
    let font = FontId::proportional(11.5);
    let a = p.layout_no_wrap(first, font.clone(), theme::TEXT);
    let c = p.layout_no_wrap(second, font, theme::TEXT_WEAK);
    let size = vec2(
        a.size().x.max(c.size().x) + 16.0,
        a.size().y + c.size().y + 10.0,
    );
    // Above the node, or below it near the top of the graph.
    let top = if at.y - 20.0 - size.y >= graph.top() + 2.0 {
        at.y - 20.0 - size.y
    } else {
        at.y + 20.0
    };
    let left = (at.x - size.x / 2.0).clamp(
        graph.left() + 4.0,
        (graph.right() - size.x - 4.0).max(graph.left() + 4.0),
    );
    let bubble = Rect::from_min_size(pos2(left, top), size);
    p.rect(
        bubble,
        CornerRadius::same(5),
        Color32::from_rgba_unmultiplied(28, 37, 50, 240),
        Stroke::new(1.0_f32, theme::BAND[k].gamma_multiply(0.8)),
        StrokeKind::Inside,
    );
    let line = a.size().y;
    p.galley(bubble.min + vec2(8.0, 5.0), a, theme::TEXT);
    p.galley(bubble.min + vec2(8.0, 5.0 + line), c, theme::TEXT_WEAK);
}
// !SECTION: Drawing

// SECTION: The graph
/// How the graph is drawn and handled: its size, the graphics profile and whether fingers (bigger
/// nodes) or a mouse use it.
#[derive(Clone, Copy)]
pub struct GraphOpts {
    pub size: Vec2,
    pub gfx: GraphicsSettings,
    pub touch: bool,
    /// Show the curve only: no nodes, no double-click to add. Used while the tone knobs have
    /// taken over the 12 bands; the graph then shows what the knobs do.
    pub frozen: bool,
}

/// Draw the graph of `bands` and apply what the mouse does to them.
pub fn graph(
    ui: &mut Ui,
    st: &mut EqUi,
    who: &str,
    bands: &mut [EqBand; EQ_BANDS],
    live: Option<&SpectrumView>,
    opts: GraphOpts,
) {
    let GraphOpts {
        size,
        gfx,
        touch,
        frozen,
    } = opts;
    let look = Look::of(&gfx);
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let background = ui.interact(rect, Id::new(("eq-graph", who)), Sense::click());
    widgets::name(&background, WidgetType::Other, format!("EQ graph {who}"));

    // ? The scale is held while a node is dragged: if it changed under the pointer, the same
    // ? movement would suddenly mean twice as many dB.
    let range = st.held_range.unwrap_or_else(|| display_range(bands));
    let ax = Axes::new(rect, range);

    if background.clicked() && !frozen {
        st.selected = None;
        if let Some(at) = background.interact_pointer_pos() {
            if controls::double_clicked(&background) && ax.plot.expand(4.0).contains(at) {
                if let Some(k) = add_band(bands, &ax, at) {
                    st.select(k);
                }
            }
        }
    }

    // The selected node comes last, so it is on top when two nodes overlap.
    let (radius, hit) = if touch { (12.0, 36.0) } else { (10.0, 24.0) };
    let mut order: Vec<usize> = (0..EQ_BANDS)
        .filter(|&k| bands[k].enabled && !frozen)
        .collect();
    order.sort_by_key(|&k| st.selected == Some(k));
    let nodes: Vec<(usize, Response)> = order
        .iter()
        .map(|&k| (k, node(ui, st, &ax, who, k, &mut bands[k], hit)))
        .collect();
    let dragging = nodes.iter().any(|(_, r)| r.dragged());
    st.held_range = dragging.then_some(range);

    if !ui.is_rect_visible(rect) {
        return;
    }
    let p = ui.painter_at(rect);
    grid(&p, rect, &ax);
    let clip = p.with_clip_rect(ax.plot);
    if look.rich {
        // A soft light from the top of the plot, so the graph is not one flat slab.
        clip.add(sheen(ax.plot, theme::ACCENT.gamma_multiply(0.07)));
    }

    if let Some(s) = live.filter(|s| s.bins_db.len() == SPECTRUM_BINS) {
        if look.rich {
            // Smooth outline, a fill that fades downwards, a faint glow under the line.
            let outline = spectrum_outline(&ax, &s.bins_db);
            clip.add(area(
                &outline,
                ax.plot.bottom(),
                theme::SPECTRUM.gamma_multiply(0.5),
                theme::SPECTRUM.gamma_multiply(0.04),
            ));
            clip.add(Shape::line(
                outline.clone(),
                Stroke::new(4.0_f32, theme::SPECTRUM.gamma_multiply(0.14)),
            ));
            clip.add(Shape::line(
                outline,
                Stroke::new(1.2_f32, theme::SPECTRUM.gamma_multiply(0.95)),
            ));
            if look.peaks && s.peaks_db.len() == SPECTRUM_BINS {
                clip.add(Shape::line(
                    peak_trace(&ax, &s.peaks_db),
                    Stroke::new(1.0_f32, theme::CURVE_LIVE.gamma_multiply(0.45)),
                ));
            }
        } else {
            // One flat tint and one thin line from the 96 readings as they are.
            let outline = spectrum_outline_plain(&ax, &s.bins_db);
            clip.add(area(
                &outline,
                ax.plot.bottom(),
                theme::SPECTRUM.gamma_multiply(0.2),
                theme::SPECTRUM.gamma_multiply(0.2),
            ));
            clip.add(Shape::line(
                outline,
                Stroke::new(1.0_f32, theme::SPECTRUM.gamma_multiply(0.8)),
            ));
        }
    }

    // Each band on its own. Eco draws only the selected one, and only as a line.
    let hz = sample_hz(&ax, bands, look.rich);
    let zero = ax.y(0.0);
    for (k, b) in bands.iter().enumerate().filter(|(_, b)| b.enabled) {
        let colour = theme::BAND[k];
        let chosen = st.selected == Some(k);
        if !look.rich && !chosen {
            continue;
        }
        let own = magnitudes(&b.coeffs(), &hz);
        let points = curve(&ax, &hz, &own);
        if look.rich {
            clip.add(area(
                &points,
                zero,
                colour.gamma_multiply(if chosen { 0.34 } else { 0.2 }),
                colour.gamma_multiply(0.04),
            ));
        }
        let stroke = Stroke::new(
            if chosen { 1.5_f32 } else { 1.0 },
            colour.gamma_multiply(if chosen { 0.95 } else { 0.55 }),
        );
        for part in runs(&points, |i| own[i].abs() > VISIBLE_DB) {
            clip.add(Shape::line(part, stroke));
        }
        if b.is_dynamic() && look.rich {
            // How far the band can move.
            let full = EqBand {
                gain_db: b.effective_gain_db(1.0),
                ..*b
            };
            let far = magnitudes(&full.coeffs(), &hz);
            for part in runs(&curve(&ax, &hz, &far), |i| far[i].abs() > VISIBLE_DB) {
                clip.extend(Shape::dashed_line(
                    &part,
                    Stroke::new(1.0_f32, colour.gamma_multiply(0.7)),
                    5.0,
                    4.0,
                ));
            }
        }
    }

    let total = summed(bands, &hz, |_, b| b.gain_db);

    // What the dynamic bands are doing right now, under the static sum.
    let moving = bands.iter().any(|b| b.enabled && b.is_dynamic());
    if let Some(s) = live.filter(|_| moving) {
        let now = summed(bands, &hz, |k, b| {
            if b.is_dynamic() {
                s.band_gain_db[k]
            } else {
                b.gain_db
            }
        });
        let stroke = Stroke::new(1.5_f32, theme::CURVE_LIVE.gamma_multiply(0.75));
        let points = curve(&ax, &hz, &now);
        for part in runs(&points, |i| (now[i] - total[i]).abs() > VISIBLE_DB) {
            clip.add(Shape::line(part, stroke));
        }
    }

    let any = bands.iter().any(|b| b.enabled);
    let sum = curve(&ax, &hz, &total);
    if any && look.rich {
        // The whole change as one tinted area between the curve and the 0 dB line, then a glow.
        clip.add(area(
            &sum,
            zero,
            theme::CURVE.gamma_multiply(0.16),
            theme::CURVE.gamma_multiply(0.02),
        ));
        clip.add(Shape::line(
            sum.clone(),
            Stroke::new(11.0_f32, theme::CURVE.gamma_multiply(0.05)),
        ));
        clip.add(Shape::line(
            sum.clone(),
            Stroke::new(6.0_f32, theme::CURVE.gamma_multiply(0.1)),
        ));
    }
    clip.add(Shape::line(
        sum,
        Stroke::new(
            2.0_f32,
            theme::CURVE.gamma_multiply(if any { 1.0 } else { 0.5 }),
        ),
    ));
    if look.rich && any {
        // The largest boost or cut, named where it happens.
        let peak = total
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.abs().total_cmp(&b.1.abs()))
            .filter(|(_, db)| db.abs() >= 1.0);
        if let Some((i, &db)) = peak {
            let at = ax.point(hz[i], db);
            clip.circle_filled(at, 3.5, theme::CURVE);
            let tag = format!("{db:+.1} dB  {}", freq_text(hz[i]));
            let up = db >= 0.0;
            // ? A peak at either end of the axis (a shelf) would have half its tag cut off, so
            // ? the tag grows inward from there.
            let (x_align, nudge) = if at.x < ax.plot.left() + 70.0 {
                (Align::Min, 4.0)
            } else if at.x > ax.plot.right() - 70.0 {
                (Align::Max, -4.0)
            } else {
                (Align::Center, 0.0)
            };
            clip.text(
                at + vec2(nudge, if up { -8.0 } else { 8.0 }),
                Align2([x_align, if up { Align::BOTTOM } else { Align::TOP }]),
                tag,
                FontId::proportional(10.5),
                theme::CURVE.gamma_multiply(0.85),
            );
        }
    }

    // Ghost nodes: where each dynamic band is now.
    if let Some(s) = live {
        for (k, b) in bands.iter().enumerate() {
            if !(b.enabled && b.is_dynamic()) {
                continue;
            }
            let gain = s.band_gain_db[k];
            let at = pos2(ax.x(b.freq_hz), ax.y(gain.clamp(-range, range)));
            let from = node_pos(&ax, b);
            let colour = theme::BAND[k];
            p.line_segment([from, at], Stroke::new(1.5_f32, colour.gamma_multiply(0.6)));
            p.circle_filled(at, 6.5, theme::GRAPH_BG.gamma_multiply(0.85));
            p.circle_filled(at, 6.5, colour.gamma_multiply(0.35));
            p.circle_stroke(at, 6.5, Stroke::new(1.5_f32, colour));
            let name = format!("EQ live gain {} {who}", k + 1);
            let r = ui.interact(
                Rect::from_center_size(at, Vec2::splat(13.0)),
                Id::new(("eq-ghost", name.as_str())),
                Sense::hover(),
            );
            r.widget_info(|| {
                let mut info = WidgetInfo::labeled(WidgetType::Other, true, name.as_str());
                info.value = Some(f64::from(gain));
                info
            });
        }
    }

    for (k, r) in &nodes {
        let b = &bands[*k];
        if !b.enabled {
            continue;
        }
        let hot = r.hovered() || r.dragged() || r.has_focus();
        draw_node(
            &p,
            node_pos(&ax, b),
            *k,
            radius,
            hot,
            st.selected == Some(*k),
            look.rich,
        );
    }
    if let Some((k, _)) = nodes.iter().rev().find(|(_, r)| r.dragged() || r.hovered()) {
        let b = &bands[*k];
        if b.enabled {
            readout(&p, rect, node_pos(&ax, b), *k, b);
        }
    }

    if frozen {
        // ? Said on the graph itself: the curve is the knobs' work, and nothing here can be moved.
        p.text(
            ax.plot.left_top() + vec2(10.0, 8.0),
            Align2::LEFT_TOP,
            "Bass / Mid / Treble curve. The 12 bands are paused.",
            FontId::proportional(11.5),
            theme::TEXT_WEAK,
        );
    } else if !any {
        let at = pos2(ax.plot.center().x, ax.plot.top() + ax.plot.height() * 0.28);
        // A backing panel, so a loud spectrum cannot run through the words.
        let panel = Rect::from_center_size(at + vec2(0.0, 9.0), vec2(290.0, 52.0));
        p.rect_filled(panel, 8.0, theme::GRAPH_BG.gamma_multiply(0.9));
        p.text(
            at,
            Align2::CENTER_CENTER,
            "Double-click the graph to add a band",
            FontId::proportional(15.0),
            theme::TEXT,
        );
        p.text(
            at + vec2(0.0, 19.0),
            Align2::CENTER_CENTER,
            "or switch one on below",
            FontId::proportional(11.5),
            theme::TEXT_WEAK,
        );
    }
}
// !SECTION: The graph

// SECTION: Preview
/// A small picture of the summed response that opens the equaliser when clicked.
pub fn preview(ui: &mut Ui, name: &str, bands: &[EqBand; EQ_BANDS], width: f32) -> Response {
    let (rect, _) = ui.allocate_exact_size(vec2(width, 62.0), Sense::hover());
    let r = ui.interact(rect, Id::new(("eq-preview", name)), Sense::click());
    widgets::name(&r, WidgetType::Button, name);
    if ui.is_rect_visible(rect) {
        let hot = r.hovered() || r.has_focus();
        let p = ui.painter_at(rect);
        p.rect_filled(rect, CornerRadius::same(5), theme::GRAPH_BG);
        let ax = Axes {
            plot: rect.shrink2(vec2(6.0, 5.0)),
            range_db: display_range(bands),
        };
        for hz in [100.0, 1_000.0, 10_000.0] {
            p.vline(
                ax.x(hz),
                rect.y_range(),
                Stroke::new(1.0_f32, theme::GRAPH_GRID),
            );
        }
        p.hline(
            rect.x_range(),
            ax.y(0.0),
            Stroke::new(1.0_f32, theme::GRAPH_GRID_MAJOR),
        );
        let hz = sample_hz(&ax, bands, true);
        let points = curve(&ax, &hz, &summed(bands, &hz, |_, b| b.gain_db));
        p.add(area(
            &points,
            ax.y(0.0),
            theme::ACCENT.gamma_multiply(0.3),
            theme::ACCENT.gamma_multiply(0.05),
        ));
        p.add(Shape::line(points, Stroke::new(1.5_f32, theme::CURVE)));
        for (k, b) in bands.iter().enumerate().filter(|(_, b)| b.enabled) {
            p.circle_filled(node_pos(&ax, b), 3.0, theme::BAND[k]);
        }
        p.rect_stroke(
            rect,
            CornerRadius::same(5),
            Stroke::new(1.0_f32, if hot { theme::ACCENT } else { theme::OUTLINE }),
            StrokeKind::Inside,
        );
    }
    r.on_hover_text("Open the equaliser")
}
// !SECTION: Preview

#[cfg(test)]
mod tests {
    use super::*;
    use audio_types::default_eq;

    fn axes() -> Axes {
        Axes {
            plot: Rect::from_min_size(pos2(100.0, 50.0), vec2(600.0, 224.0)),
            range_db: 10.0,
        }
    }

    #[test]
    fn the_axes_round_trip() {
        let a = axes();
        assert_eq!(a.x(20.0), 100.0);
        assert_eq!(a.x(20_000.0), 700.0);
        for hz in [20.0, 87.0, 1000.0, 15_000.0] {
            assert!((a.hz(a.x(hz)) - hz).abs() < hz * 1e-3, "{hz}");
        }
        for db in [-10.0, -3.0, 0.0, 6.5] {
            assert!((a.db(a.y(db)) - db).abs() < 1e-4, "{db}");
        }
        assert_eq!(a.y(0.0), a.plot.center().y);
    }

    #[test]
    fn the_scale_widens_only_when_a_band_needs_it() {
        let mut eq = default_eq();
        assert_eq!(display_range(&eq), 12.0);
        eq[3].gain_db = 18.0;
        assert_eq!(
            display_range(&eq),
            12.0,
            "a band that is off does not count"
        );
        eq[3].enabled = true;
        assert_eq!(display_range(&eq), 24.0);
        eq[3].gain_db = 8.0;
        eq[3].range_db = 8.0;
        assert_eq!(display_range(&eq), 24.0, "the dynamic reach counts");
        eq[3].kind = EqKind::LowCut;
        assert_eq!(display_range(&eq), 12.0);
    }

    #[test]
    fn adding_a_band_takes_the_nearest_unused_bell_then_a_shelf_then_a_customised_band() {
        let mut eq = default_eq();
        // Slot 6 is the 1 kHz bell; the click is near it.
        assert_eq!(free_slot(&eq, 1_100.0), Some(6));
        assert_eq!(free_slot(&eq, 30.0), Some(1), "a bell, not the 63 Hz shelf");
        assert_eq!(free_slot(&eq, 18_000.0), Some(10), "nor the 10 kHz shelf");
        eq[6].enabled = true;
        assert_eq!(
            free_slot(&eq, 1_100.0),
            Some(7),
            "1.6 kHz is nearer than 630 Hz"
        );
        // Somebody set slot 4 up and switched it off: it is used only when nothing else is left.
        eq[4].gain_db = 3.0;
        for k in [1, 2, 3, 5, 7, 8, 9, 10] {
            eq[k].enabled = true;
        }
        assert_eq!(
            free_slot(&eq, 400.0),
            Some(0),
            "an unused shelf before a customised bell"
        );
        eq[0].enabled = true;
        eq[11].enabled = true;
        assert_eq!(free_slot(&eq, 400.0), Some(4), "then the customised one");
        eq[4].enabled = true;
        assert_eq!(free_slot(&eq, 400.0), None);
    }

    #[test]
    fn the_wheel_changes_q_within_its_limits() {
        assert!(turn_q(1.0, 1.0, false) > 1.1);
        assert!(turn_q(1.0, -1.0, false) < 0.9);
        assert!((turn_q(1.0, 1.0, true) - 1.04).abs() < 1e-3);
        assert_eq!(turn_q(17.0, 10.0, false), 18.0);
        assert_eq!(turn_q(0.11, -10.0, false), 0.1);
    }

    #[test]
    fn only_the_visible_parts_of_a_curve_are_drawn() {
        let points: Vec<Pos2> = (0..10).map(|i| pos2(i as f32, 0.0)).collect();
        let parts = runs(&points, |i| i == 2 || i == 7 || i == 8);
        let xs: Vec<Vec<f32>> = parts
            .iter()
            .map(|r| r.iter().map(|p| p.x).collect())
            .collect();
        assert_eq!(xs, vec![vec![1.0, 2.0, 3.0], vec![6.0, 7.0, 8.0, 9.0]]);
        assert!(runs(&points, |_| false).is_empty());
    }

    #[test]
    fn frequencies_are_written_short() {
        assert_eq!(freq_text(80.0), "80 Hz");
        assert_eq!(freq_text(999.0), "999 Hz");
        assert_eq!(freq_text(1_250.0), "1.25 kHz");
        assert_eq!(freq_text(12_500.0), "12.5 kHz");
    }
}
