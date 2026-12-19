//! Equaliser presets: gain presets and frequency presets (PLAN.md §9.2, NOTES U20).
//!
//! * A **gain preset** is a curve (dB over frequency), not twelve numbers. Applying it reads the
//!   curve at each band's own frequency, so it works with any frequency layout.
//! * A **frequency preset** is a list of band frequencies, ascending. Applying it moves the first
//!   bands to those frequencies and switches off the bands it has no frequency for.
//! * The built-in ones are constants; the ones people save live in `UiLayout::eq_presets`, so
//!   they are in the profile and every UI attached to the daemon sees them.
//!
//! Nothing here touches the mixer: the UI edits a copy of the bands with these functions and
//! sends it like any other edit.

use audio_types::{EQ_BANDS, EqBand};
use serde::{Deserialize, Serialize};

/// Lowest and highest frequency a band can have.
pub const MIN_HZ: f32 = 20.0;
pub const MAX_HZ: f32 = 20_000.0;
/// Saved presets per kind, and the longest name.
pub const MAX_USER_PRESETS: usize = 32;
pub const MAX_NAME_CHARS: usize = 24;
/// Gains below this are "no change": the band stays off.
const SILENT_DB: f32 = 0.05;

// SECTION: Types
/// A saved gain curve: `(frequency Hz, gain dB)` points, ascending in frequency.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct GainPreset {
    pub name: String,
    pub points: Vec<(f32, f32)>,
}

/// A saved list of band frequencies, ascending, at most `EQ_BANDS`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FreqPreset {
    pub name: String,
    pub freqs: Vec<f32>,
}

/// The presets somebody saved. The built-in ones are not in here.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct EqPresets {
    pub gain: Vec<GainPreset>,
    pub freq: Vec<FreqPreset>,
}
// !SECTION: Types

// SECTION: Built-in presets
/// `(name, curve)`. The curves are gentle on purpose: a preset is a starting point.
pub const BUILTIN_GAIN: &[(&str, &[(f32, f32)])] = &[
    ("Flat", &[(20.0, 0.0), (20_000.0, 0.0)]),
    (
        "Bass boost",
        &[
            (40.0, 5.0),
            (100.0, 5.0),
            (250.0, 1.5),
            (500.0, 0.0),
            (20_000.0, 0.0),
        ],
    ),
    (
        "Treble boost",
        &[
            (20.0, 0.0),
            (2_000.0, 0.0),
            (4_000.0, 2.0),
            (8_000.0, 5.0),
            (16_000.0, 5.0),
        ],
    ),
    (
        "Vocal presence",
        &[
            (100.0, -2.0),
            (200.0, 0.0),
            (1_000.0, 1.0),
            (3_000.0, 3.5),
            (5_000.0, 2.5),
            (8_000.0, 0.0),
            (20_000.0, 0.0),
        ],
    ),
    (
        "Warm",
        &[
            (60.0, 2.0),
            (200.0, 2.5),
            (1_000.0, 0.0),
            (8_000.0, -2.0),
            (16_000.0, -3.0),
        ],
    ),
    (
        "Smile",
        &[
            (40.0, 5.0),
            (100.0, 3.5),
            (400.0, -1.0),
            (1_000.0, -3.0),
            (2_500.0, -1.0),
            (6_000.0, 3.0),
            (12_000.0, 5.0),
        ],
    ),
    (
        "De-mud",
        &[
            (100.0, 0.0),
            (250.0, -3.0),
            (400.0, -4.0),
            (630.0, -1.0),
            (1_000.0, 0.0),
            (20_000.0, 0.0),
        ],
    ),
];

/// `(name, frequencies)`. The first one is what a fresh equaliser starts with.
pub const BUILTIN_FREQ: &[(&str, &[f32])] = &[
    (
        "2/3 octave",
        &[
            63.0, 100.0, 160.0, 250.0, 400.0, 630.0, 1_000.0, 1_600.0, 2_500.0, 4_000.0, 6_300.0,
            10_000.0,
        ],
    ),
    (
        "Octave",
        &[
            31.0, 63.0, 125.0, 250.0, 500.0, 1_000.0, 2_000.0, 4_000.0, 8_000.0, 16_000.0,
        ],
    ),
    (
        "1/2 octave, mids",
        &[
            125.0, 180.0, 250.0, 355.0, 500.0, 710.0, 1_000.0, 1_400.0, 2_000.0, 2_800.0, 4_000.0,
            5_600.0,
        ],
    ),
    (
        "1/3 octave, bass",
        &[
            25.0, 31.5, 40.0, 50.0, 63.0, 80.0, 100.0, 125.0, 160.0, 200.0, 250.0, 315.0,
        ],
    ),
    (
        "Voice",
        &[
            80.0, 120.0, 200.0, 320.0, 500.0, 800.0, 1_200.0, 2_000.0, 3_200.0, 5_000.0, 8_000.0,
            12_000.0,
        ],
    ),
    // ? Not an ISO series and not plain octaves. From 1 kHz up the bands double (1, 2, 4, 8,
    // ? 16 kHz, then 20 kHz as the last). Below 1 kHz they are 1 kHz / 3, 6, 12, 24, 48
    // ? (333, 166, 83, 42, 21 Hz), and 577 Hz = 1 kHz / sqrt(3) is the geometric middle between
    // ? 333 and 1000. So 577 is deliberate, not a typo for 666.
    (
        "Wide, 21 Hz to 20 kHz",
        &[
            21.0, 42.0, 83.0, 166.0, 333.0, 577.0, 1_000.0, 2_000.0, 4_000.0, 8_000.0, 16_000.0,
            20_000.0,
        ],
    ),
];
// !SECTION: Built-in presets

// SECTION: Using a preset
/// The curve's value at `hz`: straight lines between the points on a logarithmic frequency
/// axis, and the end values held beyond them. An empty curve is flat.
pub fn gain_at(points: &[(f32, f32)], hz: f32) -> f32 {
    let (Some(&(first_hz, first_db)), Some(&(last_hz, last_db))) = (points.first(), points.last())
    else {
        return 0.0;
    };
    if hz <= first_hz {
        return first_db;
    }
    if hz >= last_hz {
        return last_db;
    }
    for w in points.windows(2) {
        let ((f0, g0), (f1, g1)) = (w[0], w[1]);
        if hz <= f1 {
            if f1 <= f0 {
                return g1;
            }
            let t = (hz / f0).log2() / (f1 / f0).log2();
            return g0 + (g1 - g0) * t;
        }
    }
    last_db
}

/// Set the gain of every band that has one from the curve read at the band's frequency, and
/// switch it on when the gain is audible. Kinds, frequencies, Q and the dynamic part stay.
// ? A cut or a notch has no gain, so a preset leaves it alone. A band whose gain falls to ~0 is
// ? switched off unless it is dynamic, so a preset does not leave a row of idle "on" bands.
pub fn apply_gains(bands: &mut [EqBand; EQ_BANDS], points: &[(f32, f32)]) {
    for b in bands.iter_mut().filter(|b| b.kind.has_gain()) {
        let g = (gain_at(points, b.freq_hz) * 10.0).round() / 10.0;
        let g = g.clamp(-EqBand::MAX_GAIN_DB, EqBand::MAX_GAIN_DB);
        b.gain_db = if g.abs() < SILENT_DB { 0.0 } else { g };
        b.enabled = g.abs() >= SILENT_DB || b.is_dynamic();
    }
}

/// The curve the bands make: one `(frequency, gain)` point per band that has a gain, ascending.
/// A band that is off counts as 0 dB, so it is not lost when the preset is applied elsewhere.
pub fn gains_of(bands: &[EqBand; EQ_BANDS]) -> Vec<(f32, f32)> {
    let mut points: Vec<(f32, f32)> = bands
        .iter()
        .filter(|b| b.kind.has_gain())
        .map(|b| (b.freq_hz, if b.enabled { b.gain_db } else { 0.0 }))
        .collect();
    points.sort_by(|a, b| a.0.total_cmp(&b.0));
    points
}

/// Move the bands to the frequencies in the list, in order. Bands beyond the end of the list
/// are switched off and parked at the top of the range, so the order stays ascending.
pub fn apply_freqs(bands: &mut [EqBand; EQ_BANDS], freqs: &[f32]) {
    for (k, b) in bands.iter_mut().enumerate() {
        match freqs.get(k) {
            Some(&f) => b.freq_hz = f.clamp(MIN_HZ, MAX_HZ),
            None => {
                b.enabled = false;
                b.freq_hz = MAX_HZ;
            }
        }
    }
}

/// The frequencies of the bands, in slot order.
pub fn freqs_of(bands: &[EqBand; EQ_BANDS]) -> Vec<f32> {
    bands.iter().map(|b| b.freq_hz).collect()
}

/// "63 100 160 1k 1.6k 12.5k": the frequencies as short as they read well.
pub fn freq_list_text(freqs: &[f32]) -> String {
    freqs
        .iter()
        .map(|&f| short_hz(f))
        .collect::<Vec<_>>()
        .join(" ")
}

fn short_hz(hz: f32) -> String {
    let trim = |s: String| {
        if s.contains('.') {
            s.trim_end_matches('0').trim_end_matches('.').to_owned()
        } else {
            s
        }
    };
    if hz >= 1_000.0 {
        format!("{}k", trim(format!("{:.2}", hz / 1_000.0)))
    } else {
        trim(format!("{hz:.1}"))
    }
}
// !SECTION: Using a preset

// SECTION: Saved presets
/// A name as it is kept: trimmed, without control characters, at most `MAX_NAME_CHARS` long.
/// `None` when nothing is left.
pub fn clean_name(name: &str) -> Option<String> {
    let name: String = name
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .chars()
        .take(MAX_NAME_CHARS)
        .collect();
    let name = name.trim().to_owned();
    (!name.is_empty()).then_some(name)
}

fn same_name(a: &str, b: &str) -> bool {
    a.to_lowercase() == b.to_lowercase()
}

impl EqPresets {
    /// Keep a gain curve under `name`, replacing a preset of the same name. False when the name is
    /// empty or there is no room for another one.
    pub fn save_gain(&mut self, name: &str, points: Vec<(f32, f32)>) -> bool {
        let Some(name) = clean_name(name) else {
            return false;
        };
        let preset = GainPreset { name, points };
        // ? `position`, not `iter_mut().find`: a borrow of the list held by the match would
        // ? still be alive in the arm that pushes to it.
        match self
            .gain
            .iter()
            .position(|p| same_name(&p.name, &preset.name))
        {
            Some(i) => self.gain[i] = preset,
            None if self.gain.len() < MAX_USER_PRESETS => self.gain.push(preset),
            None => return false,
        }
        true
    }

    /// Keep a frequency list under `name`, replacing a preset of the same name.
    pub fn save_freq(&mut self, name: &str, freqs: Vec<f32>) -> bool {
        let Some(name) = clean_name(name) else {
            return false;
        };
        let preset = FreqPreset { name, freqs };
        match self
            .freq
            .iter()
            .position(|p| same_name(&p.name, &preset.name))
        {
            Some(i) => self.freq[i] = preset,
            None if self.freq.len() < MAX_USER_PRESETS => self.freq.push(preset),
            None => return false,
        }
        true
    }

    /// Fix what a hand-edited profile or a misbehaving client could put in: too many presets,
    /// odd names, numbers that are not finite or out of range, curves out of order.
    pub fn sanitized(mut self) -> Self {
        self.gain.truncate(MAX_USER_PRESETS);
        self.freq.truncate(MAX_USER_PRESETS);
        self.gain = self
            .gain
            .into_iter()
            .filter_map(|p| {
                let name = clean_name(&p.name)?;
                let mut points: Vec<(f32, f32)> = p
                    .points
                    .into_iter()
                    .filter(|(f, g)| f.is_finite() && g.is_finite())
                    .map(|(f, g)| {
                        (
                            f.clamp(MIN_HZ, MAX_HZ),
                            g.clamp(-EqBand::MAX_GAIN_DB, EqBand::MAX_GAIN_DB),
                        )
                    })
                    .collect();
                points.sort_by(|a, b| a.0.total_cmp(&b.0));
                points.truncate(EQ_BANDS);
                Some(GainPreset { name, points })
            })
            .collect();
        self.freq = self
            .freq
            .into_iter()
            .filter_map(|p| {
                let name = clean_name(&p.name)?;
                let mut freqs: Vec<f32> = p
                    .freqs
                    .into_iter()
                    .filter(|f| f.is_finite())
                    .map(|f| f.clamp(MIN_HZ, MAX_HZ))
                    .collect();
                freqs.sort_by(f32::total_cmp);
                freqs.truncate(EQ_BANDS);
                (!freqs.is_empty()).then_some(FreqPreset { name, freqs })
            })
            .collect();
        self
    }
}
// !SECTION: Saved presets

#[cfg(test)]
mod tests {
    use super::*;
    use audio_types::{EqKind, default_eq};

    fn bands_at(freqs: &[f32]) -> [EqBand; EQ_BANDS] {
        let mut b = default_eq();
        apply_freqs(&mut b, freqs);
        b
    }

    #[test]
    fn the_curve_is_read_between_its_points_on_a_log_axis() {
        let c = [(100.0, 0.0), (400.0, 6.0)];
        assert_eq!(gain_at(&c, 50.0), 0.0, "held below the first point");
        assert_eq!(gain_at(&c, 9_000.0), 6.0, "held above the last");
        assert!((gain_at(&c, 200.0) - 3.0).abs() < 1e-4, "one octave of two");
        assert_eq!(gain_at(&[], 1_000.0), 0.0);
    }

    #[test]
    fn every_builtin_is_in_range_and_ascending() {
        for (name, pts) in BUILTIN_GAIN {
            assert!(pts.windows(2).all(|w| w[0].0 < w[1].0), "{name}");
            assert!(
                pts.iter()
                    .all(|&(f, g)| (MIN_HZ..=MAX_HZ).contains(&f) && g.abs() <= 12.0)
            );
        }
        for (name, fs) in BUILTIN_FREQ {
            assert!(fs.windows(2).all(|w| w[0] < w[1]), "{name}");
            assert!((1..=EQ_BANDS).contains(&fs.len()), "{name}");
            assert!(fs.iter().all(|f| (MIN_HZ..=MAX_HZ).contains(f)), "{name}");
        }
        // A fresh equaliser starts on the first frequency preset.
        let fresh: Vec<f32> = default_eq().iter().map(|b| b.freq_hz).collect();
        assert_eq!(fresh, BUILTIN_FREQ[0].1);
    }

    #[test]
    fn a_gain_preset_works_on_any_frequency_layout() {
        let bass = BUILTIN_GAIN.iter().find(|p| p.0 == "Bass boost").unwrap().1;
        for layout in BUILTIN_FREQ {
            let mut b = bands_at(layout.1);
            apply_gains(&mut b, bass);
            let lowest = b.iter().find(|b| b.kind.has_gain()).unwrap();
            assert!(lowest.enabled && lowest.gain_db >= 4.0, "{}", layout.0);
            // Nothing above 500 Hz moves.
            for hi in b.iter().filter(|b| b.freq_hz > 600.0 && b.freq_hz < MAX_HZ) {
                assert!(
                    !hi.enabled && hi.gain_db == 0.0,
                    "{} {}",
                    layout.0,
                    hi.freq_hz
                );
            }
        }
    }

    #[test]
    fn flat_switches_idle_bands_off_but_keeps_a_dynamic_one() {
        let mut b = default_eq();
        for (k, band) in b.iter_mut().enumerate() {
            band.enabled = true;
            band.gain_db = 3.0;
            band.range_db = if k == 4 { -6.0 } else { 0.0 };
        }
        b[7].kind = EqKind::Notch;
        apply_gains(&mut b, BUILTIN_GAIN[0].1);
        assert!(b[7].enabled, "a notch has no gain: untouched");
        for (k, band) in b.iter().enumerate().filter(|(k, _)| *k != 7) {
            assert_eq!(band.gain_db, 0.0);
            assert_eq!(band.enabled, k == 4, "band {k}");
        }
    }

    #[test]
    fn the_gains_of_the_bands_make_a_curve_that_gives_them_back() {
        let mut b = default_eq();
        for (k, g) in [(2, 4.0), (6, -3.0)] {
            b[k].enabled = true;
            b[k].gain_db = g;
        }
        let curve = gains_of(&b);
        assert_eq!(curve.len(), EQ_BANDS);
        let mut again = default_eq();
        apply_gains(&mut again, &curve);
        assert_eq!(again, {
            let mut want = b;
            for band in want.iter_mut() {
                band.threshold_db = EqBand::DEFAULT_THRESHOLD_DB;
            }
            want
        });
    }

    #[test]
    fn a_short_frequency_list_parks_the_rest_off_at_the_top() {
        let mut b = default_eq();
        b[11].enabled = true;
        b[11].gain_db = 5.0;
        apply_freqs(&mut b, BUILTIN_FREQ[1].1);
        assert_eq!(b[9].freq_hz, 16_000.0);
        for band in &b[10..] {
            assert!(!band.enabled);
            assert_eq!(band.freq_hz, MAX_HZ);
        }
        assert!(b.windows(2).all(|w| w[0].freq_hz <= w[1].freq_hz));
        assert_eq!(freqs_of(&b)[0], 31.0);
    }

    #[test]
    fn frequencies_are_listed_the_short_way() {
        assert_eq!(
            freq_list_text(&[20.0, 31.5, 63.0, 1_000.0, 1_600.0, 12_500.0, 20_000.0]),
            "20 31.5 63 1k 1.6k 12.5k 20k"
        );
        assert_eq!(freq_list_text(&[355.0, 2_800.0, 6_300.0]), "355 2.8k 6.3k");
    }

    #[test]
    fn saving_replaces_by_name_and_is_bounded() {
        let mut p = EqPresets::default();
        assert!(!p.save_gain("   ", vec![]), "no name, no preset");
        assert!(p.save_gain("  My curve ", vec![(100.0, 2.0)]));
        assert!(
            p.save_gain("my CURVE", vec![(100.0, 3.0)]),
            "same name, any case"
        );
        assert_eq!(p.gain.len(), 1);
        assert_eq!(p.gain[0].name, "my CURVE");
        assert_eq!(p.gain[0].points, vec![(100.0, 3.0)]);
        for i in 0..MAX_USER_PRESETS {
            p.save_freq(&format!("f{i}"), vec![100.0]);
        }
        assert!(!p.save_freq("one too many", vec![100.0]));
        assert!(
            p.save_freq("F3", vec![200.0]),
            "replacing still works when full"
        );
        assert_eq!(p.freq.len(), MAX_USER_PRESETS);
    }

    #[test]
    fn a_hand_edited_profile_is_cleaned() {
        let p = EqPresets {
            gain: vec![
                GainPreset {
                    name: "x".repeat(60),
                    points: vec![(9_000.0, 40.0), (f32::NAN, 1.0), (5.0, -50.0)],
                },
                GainPreset {
                    name: "\n".into(),
                    points: vec![],
                },
            ],
            freq: vec![
                FreqPreset {
                    name: "ok".into(),
                    freqs: vec![5_000.0, f32::INFINITY, 100.0],
                },
                FreqPreset {
                    name: "empty".into(),
                    freqs: vec![f32::NAN],
                },
            ],
        }
        .sanitized();
        assert_eq!(p.gain.len(), 1);
        assert_eq!(p.gain[0].name.chars().count(), MAX_NAME_CHARS);
        assert_eq!(p.gain[0].points, vec![(20.0, -24.0), (9_000.0, 24.0)]);
        assert_eq!(p.freq.len(), 1);
        assert_eq!(p.freq[0].freqs, vec![100.0, 5_000.0]);
    }
}
