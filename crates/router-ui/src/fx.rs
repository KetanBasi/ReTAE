//! The strip and bus effects: what each console knob means, and the parameter panels shared by
//! the knob popups and the inspector drawer.
//!
//! Every function edits a copy of the settings and says whether anything changed; the caller
//! sends the command. Names are `"{scope}{what} {who}"`, e.g. "Gate attack strip 1" in a popup
//! and "Inspector Gate attack strip 1" in the drawer, so both can be open at once.

use crate::controls::{self, PopupState, Spec, param};
use crate::widgets;
use audio_types::{Compressor, EqBand, EqKind, Gate};
use egui::{Ui, WidgetType};

// SECTION: Knob mappings
/// Gate knob: the bottom is "off", everything above is the threshold in dB.
pub const GATE_KNOB: Spec = Spec::new(-80.0, 0.0, -80.0, "dB", 0);
/// Compressor knob: the bottom is "off", turning up lowers the threshold from 0 to -40 dB.
pub const COMP_KNOB: Spec = Spec::new(0.0, 40.0, 0.0, "", 0);
/// Bass, Mid and Treble: the gain of EQ slots 0, 1 and 2.
pub const TONE_KNOB: Spec = Spec::new(-12.0, 12.0, 0.0, "dB", 1);
pub const TONE_NAMES: [&str; 3] = ["Bass", "Mid", "Treble"];

// ? These only compute what the knob shows. A setting outside the knob's range (a threshold of
// ? -90 dB made in the drawer) is shown at the end of the knob and left alone until touched.
pub fn gate_knob_value(g: &Gate) -> f32 {
    if g.enabled {
        GATE_KNOB.clamp(g.threshold_db)
    } else {
        GATE_KNOB.min
    }
}

pub fn set_gate_knob(g: &mut Gate, v: f32) {
    if v <= GATE_KNOB.min {
        g.enabled = false;
    } else {
        g.enabled = true;
        g.threshold_db = v;
    }
}

pub fn gate_text(g: &Gate) -> String {
    if g.enabled {
        format!("{:.0} dB", g.threshold_db)
    } else {
        "Off".to_owned()
    }
}

pub fn comp_knob_value(c: &Compressor) -> f32 {
    if c.enabled {
        COMP_KNOB.clamp(-c.threshold_db)
    } else {
        0.0
    }
}

pub fn set_comp_knob(c: &mut Compressor, v: f32) {
    if v <= 0.0 {
        c.enabled = false;
    } else {
        c.enabled = true;
        c.threshold_db = -v;
    }
}

pub fn comp_text(c: &Compressor) -> String {
    if c.enabled {
        format!("{:.0} dB", c.threshold_db)
    } else {
        "Off".to_owned()
    }
}

pub fn tone_knob_value(b: &EqBand) -> f32 {
    if b.enabled && b.kind.has_gain() {
        TONE_KNOB.clamp(b.gain_db)
    } else {
        0.0
    }
}

/// Set a band's gain; the band is on exactly when it then does something.
pub fn set_band_gain(b: &mut EqBand, gain_db: f32) {
    b.gain_db = gain_db;
    b.enabled = gain_db.abs() >= EqBand::MIN_GAIN_DB || b.is_dynamic();
}

/// After an edit other than the On switch: the band is on if it then does something.
fn settle(b: &mut EqBand) {
    // A cut or a notch always does something; the others need a gain or a dynamic range.
    b.enabled = !b.kind.has_gain() || b.gain_db.abs() >= EqBand::MIN_GAIN_DB || b.is_dynamic();
}

pub fn tone_text(b: &EqBand) -> String {
    match (b.kind, b.enabled) {
        (EqKind::LowCut | EqKind::HighCut, true) => "Cut".to_owned(),
        (EqKind::Notch, true) => "Notch".to_owned(),
        (k, false) if !k.has_gain() => "Off".to_owned(),
        (_, false) => "0 dB".to_owned(),
        (_, true) => format!("{:+.1} dB", b.gain_db),
    }
}
// !SECTION: Knob mappings

// SECTION: Parameter ranges
// * Inside the engine's limits (`audio-engine/src/params.rs`).
const GATE_THRESHOLD: Spec = Spec::new(-80.0, 0.0, -50.0, "dB", 0);
const GATE_ATTACK: Spec = Spec::new(0.1, 100.0, 2.0, "ms", 1).logarithmic();
const GATE_RELEASE: Spec = Spec::new(5.0, 1000.0, 80.0, "ms", 0).logarithmic();
const COMP_THRESHOLD: Spec = Spec::new(-60.0, 0.0, -18.0, "dB", 0);
const COMP_RATIO: Spec = Spec::new(1.0, 20.0, 4.0, ":1", 1).logarithmic();
const COMP_ATTACK: Spec = Spec::new(0.1, 100.0, 5.0, "ms", 1).logarithmic();
const COMP_RELEASE: Spec = Spec::new(5.0, 1000.0, 100.0, "ms", 0).logarithmic();
const COMP_MAKEUP: Spec = Spec::new(0.0, 24.0, 0.0, "dB", 1);
/// The limiter's ceiling. Its top is "off" (`LIMIT_OFF_DB`), so the slider and the checkbox beside
/// it never disagree.
pub const LIMIT_CEILING: Spec = Spec::new(
    audio_types::LIMIT_MIN_DB,
    audio_types::LIMIT_OFF_DB - 0.1,
    -6.0,
    "dB",
    1,
);
// * The EQ view uses these too, so a band has one set of limits everywhere.
pub const EQ_GAIN: Spec = Spec::new(-24.0, 24.0, 0.0, "dB", 1);
pub const EQ_Q: Spec = Spec::new(0.1, 18.0, EqBand::DEFAULT_Q, "", 2).logarithmic();
pub const EQ_THRESHOLD: Spec = Spec::new(-80.0, 0.0, EqBand::DEFAULT_THRESHOLD_DB, "dB", 0);
pub const EQ_RANGE: Spec = Spec::new(-24.0, 24.0, 0.0, "dB", 1);

pub fn freq_spec(slot: usize) -> Spec {
    let default = EqBand::default_for(slot).freq_hz;
    Spec::new(20.0, 20_000.0, default, "Hz", 0).logarithmic()
}

/// The frequency of a tone knob (0 Bass, 1 Mid, 2 Treble). Its default is not that of the
/// 12-band slot with the same number.
pub fn tone_freq_spec(knob: usize) -> Spec {
    let default = EqBand::default_tone_for(knob).freq_hz;
    Spec::new(20.0, 20_000.0, default, "Hz", 0).logarithmic()
}
// !SECTION: Parameter ranges

// SECTION: Panels
fn check(ui: &mut Ui, on: &mut bool, text: &str, name: String) -> bool {
    let r = ui.checkbox(on, text);
    widgets::name(&r, WidgetType::Checkbox, name);
    r.changed()
}

/// The sliders of the gate, without its on/off switch.
pub fn gate_sliders(
    ui: &mut Ui,
    scope: &str,
    who: &str,
    g: &mut Gate,
    width: f32,
    with_threshold: bool,
) -> bool {
    let n = |what: &str| format!("{scope}Gate {what} {who}");
    let mut c = false;
    if with_threshold {
        c |= param(
            ui,
            "Threshold",
            &n("threshold"),
            &mut g.threshold_db,
            &GATE_THRESHOLD,
            width,
        );
    }
    c |= param(
        ui,
        "Attack",
        &n("attack"),
        &mut g.attack_ms,
        &GATE_ATTACK,
        width,
    );
    c |= param(
        ui,
        "Release",
        &n("release"),
        &mut g.release_ms,
        &GATE_RELEASE,
        width,
    );
    c
}

/// The sliders of the compressor, without its on/off switch.
pub fn comp_sliders(
    ui: &mut Ui,
    scope: &str,
    who: &str,
    k: &mut Compressor,
    width: f32,
    with_threshold: bool,
) -> bool {
    let n = |what: &str| format!("{scope}Comp {what} {who}");
    let mut c = false;
    if with_threshold {
        c |= param(
            ui,
            "Threshold",
            &n("threshold"),
            &mut k.threshold_db,
            &COMP_THRESHOLD,
            width,
        );
    }
    c |= param(ui, "Ratio", &n("ratio"), &mut k.ratio, &COMP_RATIO, width);
    c |= param(
        ui,
        "Attack",
        &n("attack"),
        &mut k.attack_ms,
        &COMP_ATTACK,
        width,
    );
    c |= param(
        ui,
        "Release",
        &n("release"),
        &mut k.release_ms,
        &COMP_RELEASE,
        width,
    );
    c |= param(
        ui,
        "Makeup",
        &n("makeup"),
        &mut k.makeup_db,
        &COMP_MAKEUP,
        width,
    );
    c
}

/// The sliders of one tone band. `slot` is the knob (0 to 2) and picks the default frequency;
/// `name` is e.g. "Bass".
pub fn band_sliders(
    ui: &mut Ui,
    scope: &str,
    name: &str,
    who: &str,
    b: &mut EqBand,
    slot: usize,
    width: f32,
) -> bool {
    let n = |what: &str| format!("{scope}{name} {what} {who}");
    let mut c = param(
        ui,
        "Frequency",
        &n("frequency"),
        &mut b.freq_hz,
        &tone_freq_spec(slot),
        width,
    );
    let has_gain = b.kind.has_gain();
    ui.add_enabled_ui(has_gain, |ui| {
        let mut gain = b.gain_db;
        if param(ui, "Gain", &n("gain"), &mut gain, &EQ_GAIN, width) {
            set_band_gain(b, gain);
            c = true;
        }
    });
    c |= param(ui, "Q", &n("Q"), &mut b.q, &EQ_Q, width);
    if c {
        settle(b);
    }
    c
}

/// The box at the top of the gate and compressor popups: a threshold in dB, or "off".
/// Returns true when the setting changed.
fn threshold_row(
    ui: &mut Ui,
    p: &mut PopupState,
    effect: &str,
    who: &str,
    enabled: &mut bool,
    threshold: &mut f32,
    spec: &Spec,
) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.label("Threshold");
        let current = if *enabled {
            spec.number(*threshold)
        } else {
            "off".to_owned()
        };
        let r = controls::text_box(
            ui,
            &format!("Value of {effect} {who}"),
            &current,
            48.0,
            p.first_box(),
        );
        if let Some(text) = r.value {
            if text.trim().eq_ignore_ascii_case("off") {
                changed |= *enabled;
                *enabled = false;
            } else if let Some(v) = spec.parse(&text) {
                changed |= !*enabled || v != *threshold;
                *enabled = true;
                *threshold = v;
            }
        }
        ui.label("dB");
        changed |= check(ui, enabled, "On", format!("{effect} on {who}"));
    });
    changed
}

pub fn gate_popup(ui: &mut Ui, p: &mut PopupState, who: &str, g: &mut Gate) -> bool {
    let width = ui.available_width();
    let mut c = threshold_row(
        ui,
        p,
        "Gate",
        who,
        &mut g.enabled,
        &mut g.threshold_db,
        &GATE_THRESHOLD,
    );
    c |= gate_sliders(ui, "", who, g, width, false);
    c
}

pub fn comp_popup(ui: &mut Ui, p: &mut PopupState, who: &str, k: &mut Compressor) -> bool {
    let width = ui.available_width();
    let mut c = threshold_row(
        ui,
        p,
        "Comp",
        who,
        &mut k.enabled,
        &mut k.threshold_db,
        &COMP_THRESHOLD,
    );
    c |= comp_sliders(ui, "", who, k, width, false);
    c
}

pub fn kind_name(k: EqKind) -> &'static str {
    match k {
        EqKind::Bell => "Bell",
        EqKind::LowShelf => "Low shelf",
        EqKind::HighShelf => "High shelf",
        EqKind::LowCut => "Low cut",
        EqKind::HighCut => "High cut",
        EqKind::Notch => "Notch",
    }
}

/// The popup of a Bass, Mid or Treble knob: the gain box, then everything else about the band.
pub fn band_popup(
    ui: &mut Ui,
    p: &mut PopupState,
    name: &str,
    who: &str,
    b: &mut EqBand,
    slot: usize,
) -> bool {
    let width = ui.available_width();
    let mut c = false;
    ui.horizontal(|ui| {
        ui.label("Gain");
        ui.add_enabled_ui(b.kind.has_gain(), |ui| {
            let r = controls::number_box(
                ui,
                &format!("Value of {name} {who}"),
                b.gain_db,
                &EQ_GAIN,
                p.first_box(),
            );
            if let Some(v) = r.value {
                if v != b.gain_db || !b.enabled {
                    set_band_gain(b, v);
                    c = true;
                }
            }
        });
        ui.label("dB");
        c |= check(ui, &mut b.enabled, "On", format!("{name} on {who}"));
    });
    // ? Buttons, not a ComboBox: a drop-down is a popup too, and egui would treat a click in it as
    // ? a click outside this one.
    ui.horizontal_wrapped(|ui| {
        for kind in EqKind::ALL {
            let r = ui.selectable_label(b.kind == kind, kind_name(kind));
            widgets::name(
                &r,
                WidgetType::Button,
                format!("{name} shape {} {who}", kind_name(kind)),
            );
            if r.clicked() && b.kind != kind {
                b.kind = kind;
                settle(b);
                c = true;
            }
        }
    });
    c |= band_sliders(ui, "", name, who, b, slot, width);
    widgets::caption(ui, "Dynamic: more gain when the band gets loud");
    ui.add_enabled_ui(b.kind.has_gain(), |ui| {
        let n = |what: &str| format!("{name} {what} {who}");
        let mut dynamic = param(
            ui,
            "Threshold",
            &n("dynamic threshold"),
            &mut b.threshold_db,
            &EQ_THRESHOLD,
            width,
        );
        dynamic |= param(
            ui,
            "Range",
            &n("dynamic range"),
            &mut b.range_db,
            &EQ_RANGE,
            width,
        );
        if dynamic {
            settle(b);
            c = true;
        }
    });
    c
}
// !SECTION: Panels

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_gate_knob_is_off_at_the_bottom_and_the_threshold_above() {
        let mut g = Gate::default();
        assert_eq!(gate_knob_value(&g), -80.0);
        assert_eq!(gate_text(&g), "Off");
        set_gate_knob(&mut g, -42.0);
        assert!(g.enabled);
        assert_eq!(g.threshold_db, -42.0);
        assert_eq!(gate_text(&g), "-42 dB");
        // Off keeps the threshold for next time.
        set_gate_knob(&mut g, -80.0);
        assert!(!g.enabled);
        assert_eq!(g.threshold_db, -42.0);
    }

    #[test]
    fn turning_up_the_comp_knob_lowers_its_threshold() {
        let mut c = Compressor::default();
        assert_eq!(comp_knob_value(&c), 0.0);
        set_comp_knob(&mut c, 10.0);
        assert!(c.enabled);
        assert_eq!(c.threshold_db, -10.0);
        set_comp_knob(&mut c, 40.0);
        assert_eq!(c.threshold_db, -40.0);
        set_comp_knob(&mut c, 0.0);
        assert!(!c.enabled);
        // A threshold from elsewhere, beyond the knob, only moves the pointer to the end.
        c.enabled = true;
        c.threshold_db = -55.0;
        assert_eq!(comp_knob_value(&c), 40.0);
        assert_eq!(comp_text(&c), "-55 dB");
    }

    #[test]
    fn a_tone_knob_switches_its_band_on_when_it_is_not_zero() {
        let mut b = EqBand::default_for(0);
        assert_eq!(tone_knob_value(&b), 0.0);
        set_band_gain(&mut b, 4.5);
        assert!(b.enabled);
        assert_eq!(tone_text(&b), "+4.5 dB");
        set_band_gain(&mut b, 0.0);
        assert!(!b.enabled);
        // A dynamic band stays on at 0 dB: it still does something.
        b.range_db = -6.0;
        set_band_gain(&mut b, 0.0);
        assert!(b.enabled);
        // A cut has no gain to show.
        b.kind = EqKind::LowCut;
        assert_eq!(tone_knob_value(&b), 0.0);
        assert_eq!(tone_text(&b), "Cut");
    }
}
