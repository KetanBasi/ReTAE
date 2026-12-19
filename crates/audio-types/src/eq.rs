//! Equaliser contract: band parameters, their per-slot defaults, the pure RBJ coefficient
//! design shared by the mixer and the UI response curves, and the profile-compatible serde of
//! the band array.
//!
//! * Nothing here allocates or keeps state, so the RT thread and the UI can both call it.

use crate::ENGINE_SAMPLE_RATE;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Fixed EQ slots per strip and per bus.
pub const EQ_BANDS: usize = 12;

/// Lowest value `magnitude_db` reports (a notch is -inf at its exact centre).
pub const EQ_FLOOR_DB: f32 = -120.0;

// SECTION: Band parameters
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum EqKind {
    #[default]
    Bell,
    LowShelf,
    HighShelf,
    /// High-pass, 12 dB/octave: removes what is *below* the frequency.
    LowCut,
    /// Low-pass, 12 dB/octave: removes what is *above* the frequency.
    HighCut,
    Notch,
}

impl EqKind {
    pub const ALL: [Self; 6] = [
        Self::Bell,
        Self::LowShelf,
        Self::HighShelf,
        Self::LowCut,
        Self::HighCut,
        Self::Notch,
    ];

    /// Bell and shelves have a gain (and can be dynamic); cuts and notch ignore it.
    pub const fn has_gain(self) -> bool {
        matches!(self, Self::Bell | Self::LowShelf | Self::HighShelf)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct EqBand {
    pub enabled: bool,
    pub kind: EqKind,
    pub freq_hz: f32,
    /// Static gain. Ignored by cuts and notch.
    pub gain_db: f32,
    pub q: f32,
    /// Dynamic bands: the detector level (dBFS peak) where the extra gain starts.
    pub threshold_db: f32,
    /// Dynamic bands: extra gain reached `DYNAMIC_SPAN_DB` above the threshold. 0 = static band.
    pub range_db: f32,
}

/// Kind and frequency of every slot's default (all slots start disabled).
// ? Ascending, two thirds of an octave apart (every second ISO third-octave centre from 63 Hz),
// ? with a shelf at each end so the lowest and the highest bands can lift or cut everything
// ? beyond them. The cards and the graph keep the bands in this order (see `sort_by_freq`).
const DEFAULT_SLOTS: [(EqKind, f32); EQ_BANDS] = [
    (EqKind::LowShelf, 63.0),
    (EqKind::Bell, 100.0),
    (EqKind::Bell, 160.0),
    (EqKind::Bell, 250.0),
    (EqKind::Bell, 400.0),
    (EqKind::Bell, 630.0),
    (EqKind::Bell, 1_000.0),
    (EqKind::Bell, 1_600.0),
    (EqKind::Bell, 2_500.0),
    (EqKind::Bell, 4_000.0),
    (EqKind::Bell, 6_300.0),
    (EqKind::HighShelf, 10_000.0),
];

/// Kind and frequency of the three tone knobs: Bass, Mid, Treble.
// ? Not the first three slots above: the knobs are bands of their own (NOTES U15).
const TONE_SLOTS: [(EqKind, f32); TONE_BANDS] = [
    (EqKind::LowShelf, 100.0),
    (EqKind::Bell, 1_000.0),
    (EqKind::HighShelf, 8_000.0),
];

impl EqBand {
    pub const DEFAULT_Q: f32 = 0.707;
    pub const DEFAULT_THRESHOLD_DB: f32 = -24.0;
    /// A dynamic band reaches its full `range_db` this far above its threshold.
    pub const DYNAMIC_SPAN_DB: f32 = 12.0;
    /// Gains and ranges smaller than this are treated as 0 dB.
    pub const MIN_GAIN_DB: f32 = 0.01;
    /// Static gain, and static plus dynamic gain, are limited to ± this.
    pub const MAX_GAIN_DB: f32 = 24.0;

    /// The disabled default of `slot` (`0..EQ_BANDS`; anything else gives a 1 kHz bell).
    pub const fn default_for(slot: usize) -> Self {
        let (kind, freq_hz) = if slot < EQ_BANDS {
            DEFAULT_SLOTS[slot]
        } else {
            (EqKind::Bell, 1_000.0)
        };
        Self::disabled(kind, freq_hz)
    }

    /// The disabled default of tone knob `knob` (0 Bass, 1 Mid, 2 Treble).
    pub const fn default_tone_for(knob: usize) -> Self {
        let (kind, freq_hz) = if knob < TONE_BANDS {
            TONE_SLOTS[knob]
        } else {
            (EqKind::Bell, 1_000.0)
        };
        Self::disabled(kind, freq_hz)
    }

    const fn disabled(kind: EqKind, freq_hz: f32) -> Self {
        Self {
            enabled: false,
            kind,
            freq_hz,
            gain_db: 0.0,
            q: Self::DEFAULT_Q,
            threshold_db: Self::DEFAULT_THRESHOLD_DB,
            range_db: 0.0,
        }
    }

    /// The gain follows the signal level (bells and shelves with a non-zero range).
    pub fn is_dynamic(&self) -> bool {
        self.kind.has_gain() && self.range_db.abs() >= Self::MIN_GAIN_DB
    }

    /// Does the band change the audio at all? A 0 dB static bell or shelf does not; a cut or a
    /// notch always does.
    pub fn is_audible(&self) -> bool {
        self.enabled
            && (!self.kind.has_gain()
                || self.gain_db.abs() >= Self::MIN_GAIN_DB
                || self.is_dynamic())
    }

    /// How much of `range_db` applies at a detector level of `env_db`: 0..=1.
    pub fn dynamic_amount(threshold_db: f32, env_db: f32) -> f32 {
        ((env_db - threshold_db) / Self::DYNAMIC_SPAN_DB).clamp(0.0, 1.0)
    }

    /// `gain_db + range_db * amount`, limited to ±`MAX_GAIN_DB`. 0 for cuts and notch.
    pub fn effective_gain_db(&self, amount: f32) -> f32 {
        if self.kind.has_gain() {
            (self.gain_db + self.range_db * amount).clamp(-Self::MAX_GAIN_DB, Self::MAX_GAIN_DB)
        } else {
            0.0
        }
    }

    /// The filter this band runs at its static gain (identity when disabled).
    pub fn coeffs(&self) -> Coeffs {
        if self.enabled {
            Coeffs::design(self.kind, self.freq_hz, self.gain_db, self.q)
        } else {
            Coeffs::IDENTITY
        }
    }

    /// This band's own static response at `freq_hz` (0 dB when disabled).
    /// ? For a live dynamic curve, copy the band and put the reported gain into `gain_db`.
    pub fn magnitude_db(&self, freq_hz: f32) -> f32 {
        self.coeffs().magnitude_db(freq_hz)
    }
}

impl Default for EqBand {
    /// Slot 1's default (a disabled 1 kHz bell). Use `default_eq` / `default_for` for a slot.
    fn default() -> Self {
        Self::default_for(1)
    }
}

/// All slots at their defaults.
// ? A `while` loop because `for` and iterators are not allowed in a `const fn`.
pub const fn default_eq() -> [EqBand; EQ_BANDS] {
    let mut bands = [EqBand::default_for(0); EQ_BANDS];
    let mut i = 1;
    while i < EQ_BANDS {
        bands[i] = EqBand::default_for(i);
        i += 1;
    }
    bands
}

// SECTION: Tone knobs
/// The Bass, Mid and Treble knobs of a strip or bus.
pub const TONE_BANDS: usize = 3;

/// The knobs at rest: Bass 100 Hz low shelf, Mid 1 kHz bell, Treble 8 kHz high shelf, all off.
pub const fn default_tone() -> [EqBand; TONE_BANDS] {
    [
        EqBand::default_tone_for(0),
        EqBand::default_tone_for(1),
        EqBand::default_tone_for(2),
    ]
}

/// Are the knobs doing anything? While they are, they *replace* the 12 bands.
pub fn tone_in_use(tone: &[EqBand; TONE_BANDS]) -> bool {
    tone.iter().any(EqBand::is_audible)
}

/// The 12 bands the mixer should run: the knobs' three bands in slots 0 to 2 (the rest off) while
/// the knobs are in use, otherwise the full equaliser.
// ? The full equaliser is kept untouched while the knobs are in use, so turning the knobs back to
// ? zero brings the 12 bands back exactly as they were.
// ? `on` is the master switch of the whole equaliser (knobs and bands). Off sends the mixer all
// ? twelve slots disabled, so the stored bands are never touched or reset: switching on again
// ? sends them back exactly as they were. The mixer's own band-leave logic lets a band that is
// ? turned off ring out smoothly, the same as when a band is switched off by hand.
pub fn effective_eq(
    tone: &[EqBand; TONE_BANDS],
    eq: &[EqBand; EQ_BANDS],
    on: bool,
) -> [EqBand; EQ_BANDS] {
    if !on {
        return default_eq();
    }
    if !tone_in_use(tone) {
        return *eq;
    }
    let mut out = default_eq();
    out[..TONE_BANDS].copy_from_slice(tone);
    out
}
// !SECTION: Tone knobs

/// Put the bands in ascending order of frequency (a stable sort, so equal frequencies keep
/// their order). Returns where each new slot came from: `from[i]` is the old index of the band
/// now in slot `i`.
// ? The equaliser is read left to right, so the cards and the numbers of the bands follow the
// ? frequency. Disabled bands are sorted too: they are placeholders at their own frequency.
pub fn sort_by_freq(bands: &mut [EqBand; EQ_BANDS]) -> [usize; EQ_BANDS] {
    let mut from: [usize; EQ_BANDS] = core::array::from_fn(|i| i);
    from.sort_by(|&a, &b| bands[a].freq_hz.total_cmp(&bands[b].freq_hz));
    let old = *bands;
    for (slot, &src) in from.iter().enumerate() {
        bands[slot] = old[src];
    }
    from
}

/// Summed static response of all enabled bands at `freq_hz` (bands are in series, dB add up).
pub fn response_db(bands: &[EqBand], freq_hz: f32) -> f32 {
    bands.iter().map(|b| b.magnitude_db(freq_hz)).sum()
}
// !SECTION: Band parameters

// SECTION: Coefficient design (RBJ cookbook)
/// The part of a design that depends only on frequency and Q (all the trigonometry).
// ? Kept separate so a band whose *gain* moves (a dynamic band) can be rebuilt without
// ? calling sin/cos again.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Prewarp {
    pub sin_w0: f64,
    pub cos_w0: f64,
    /// `sin_w0 / (2 q)`.
    pub alpha: f64,
}

impl Prewarp {
    /// Inputs are clamped to a stable range, so any finite `f32` gives a stable filter.
    pub fn new(freq_hz: f32, q: f32) -> Self {
        let fs = f64::from(ENGINE_SAMPLE_RATE);
        let f0 = f64::from(freq_hz).clamp(20.0, 0.45 * fs);
        let q = f64::from(q).clamp(0.1, 18.0);
        let (sin_w0, cos_w0) = (core::f64::consts::TAU * f0 / fs).sin_cos();
        Self {
            sin_w0,
            cos_w0,
            alpha: sin_w0 / (2.0 * q),
        }
    }
}

/// Normalised biquad: `H(z) = (b0 + b1 z⁻¹ + b2 z⁻²) / (1 + a1 z⁻¹ + a2 z⁻²)`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Coeffs {
    pub b0: f32,
    pub b1: f32,
    pub b2: f32,
    pub a1: f32,
    pub a2: f32,
}

impl Coeffs {
    pub const IDENTITY: Self = Self {
        b0: 1.0,
        b1: 0.0,
        b2: 0.0,
        a1: 0.0,
        a2: 0.0,
    };

    /// RBJ design. Gain is clamped to ±24 dB and ignored by cuts and notch.
    // ? Maths is done in f64 and rounded to f32 at the end: low-frequency shelves at 48 kHz
    // ? have poles very close to z = 1, where f32 intermediate rounding would visibly
    // ? shift the corner frequency.
    pub fn design(kind: EqKind, freq_hz: f32, gain_db: f32, q: f32) -> Self {
        let gain_db = f64::from(gain_db).clamp(-24.0, 24.0);
        let amplitude = 10f64.powf(gain_db / 40.0);
        Self::from_prewarp(kind, &Prewarp::new(freq_hz, q), amplitude)
    }

    /// The same design from a cached `Prewarp`; `amplitude` is `10^(gain_db / 40)`.
    pub fn from_prewarp(kind: EqKind, p: &Prewarp, amplitude: f64) -> Self {
        let a = amplitude;
        let (cos_w0, alpha) = (p.cos_w0, p.alpha);
        let (b0, b1, b2, a0, a1, a2) = match kind {
            EqKind::Bell => (
                1.0 + alpha * a,
                -2.0 * cos_w0,
                1.0 - alpha * a,
                1.0 + alpha / a,
                -2.0 * cos_w0,
                1.0 - alpha / a,
            ),
            EqKind::LowShelf => {
                let t = 2.0 * a.sqrt() * alpha;
                (
                    a * ((a + 1.0) - (a - 1.0) * cos_w0 + t),
                    2.0 * a * ((a - 1.0) - (a + 1.0) * cos_w0),
                    a * ((a + 1.0) - (a - 1.0) * cos_w0 - t),
                    (a + 1.0) + (a - 1.0) * cos_w0 + t,
                    -2.0 * ((a - 1.0) + (a + 1.0) * cos_w0),
                    (a + 1.0) + (a - 1.0) * cos_w0 - t,
                )
            }
            EqKind::HighShelf => {
                let t = 2.0 * a.sqrt() * alpha;
                (
                    a * ((a + 1.0) + (a - 1.0) * cos_w0 + t),
                    -2.0 * a * ((a - 1.0) + (a + 1.0) * cos_w0),
                    a * ((a + 1.0) + (a - 1.0) * cos_w0 - t),
                    (a + 1.0) - (a - 1.0) * cos_w0 + t,
                    2.0 * ((a - 1.0) - (a + 1.0) * cos_w0),
                    (a + 1.0) - (a - 1.0) * cos_w0 - t,
                )
            }
            EqKind::LowCut => (
                (1.0 + cos_w0) / 2.0,
                -(1.0 + cos_w0),
                (1.0 + cos_w0) / 2.0,
                1.0 + alpha,
                -2.0 * cos_w0,
                1.0 - alpha,
            ),
            EqKind::HighCut => (
                (1.0 - cos_w0) / 2.0,
                1.0 - cos_w0,
                (1.0 - cos_w0) / 2.0,
                1.0 + alpha,
                -2.0 * cos_w0,
                1.0 - alpha,
            ),
            EqKind::Notch => (
                1.0,
                -2.0 * cos_w0,
                1.0,
                1.0 + alpha,
                -2.0 * cos_w0,
                1.0 - alpha,
            ),
        };
        Self::normalised(b0, b1, b2, a0, a1, a2)
    }

    /// Band-pass with 0 dB at the centre (the detector of a dynamic bell).
    pub fn band_pass(p: &Prewarp) -> Self {
        Self::normalised(
            p.alpha,
            0.0,
            -p.alpha,
            1.0 + p.alpha,
            -2.0 * p.cos_w0,
            1.0 - p.alpha,
        )
    }

    fn normalised(b0: f64, b1: f64, b2: f64, a0: f64, a1: f64, a2: f64) -> Self {
        Self {
            b0: (b0 / a0) as f32,
            b1: (b1 / a0) as f32,
            b2: (b2 / a0) as f32,
            a1: (a1 / a0) as f32,
            a2: (a2 / a0) as f32,
        }
    }

    /// Dry/wet blend `(1 - mix) + mix * H(z)`, still one biquad with the same poles.
    /// `mix = 0` is an exact pass-through. The mixer uses it to fade bands in and out.
    pub fn mixed(self, mix: f32) -> Self {
        let dry = 1.0 - mix;
        Self {
            b0: dry + mix * self.b0,
            b1: dry * self.a1 + mix * self.b1,
            b2: dry * self.a2 + mix * self.b2,
            ..self
        }
    }

    /// Magnitude response in dB at `freq_hz`, floored at `EQ_FLOOR_DB`.
    pub fn magnitude_db(&self, freq_hz: f32) -> f32 {
        let w = core::f64::consts::TAU * f64::from(freq_hz) / f64::from(ENGINE_SAMPLE_RATE);
        let (s1, c1) = w.sin_cos();
        let (s2, c2) = (2.0 * w).sin_cos();
        // z⁻¹ = e^{-jw} = cos w - j sin w
        let num_re = f64::from(self.b0) + f64::from(self.b1) * c1 + f64::from(self.b2) * c2;
        let num_im = -f64::from(self.b1) * s1 - f64::from(self.b2) * s2;
        let den_re = 1.0 + f64::from(self.a1) * c1 + f64::from(self.a2) * c2;
        let den_im = -f64::from(self.a1) * s1 - f64::from(self.a2) * s2;
        let mag2 = (num_re * num_re + num_im * num_im) / (den_re * den_re + den_im * den_im);
        ((10.0 * mag2.log10()) as f32).max(EQ_FLOOR_DB)
    }
}
// !SECTION: Coefficient design (RBJ cookbook)

// SECTION: Serde for the band array (old profiles)
/// `#[serde(with = "...")]` helpers for `[EqBand; EQ_BANDS]`.
///
/// * Profiles written before the 12-slot EQ hold 3 bands without a `kind`. Missing `kind`,
///   `threshold_db` and `range_db` take the slot's defaults, and so do missing slots.
/// * The same code path serves TOML, JSON and postcard (the IPC format).
pub mod serde_bands {
    use super::*;
    use serde::de::{Error, SeqAccess, Visitor};
    use serde::ser::SerializeTuple;

    /// One band as stored. `kind` is optional only so that old files can omit it.
    // ? postcard writes no field names, so reader and writer must agree on the exact layout.
    // ? Using this one struct for both directions guarantees that.
    #[derive(Serialize, Deserialize)]
    #[serde(rename = "EqBand")]
    struct Stored {
        enabled: bool,
        #[serde(default)]
        kind: Option<EqKind>,
        freq_hz: f32,
        gain_db: f32,
        q: f32,
        #[serde(default = "default_threshold")]
        threshold_db: f32,
        #[serde(default)]
        range_db: f32,
    }

    fn default_threshold() -> f32 {
        EqBand::DEFAULT_THRESHOLD_DB
    }

    impl Stored {
        fn into_band(self, slot: usize) -> EqBand {
            let default = EqBand::default_for(slot);
            let Some(kind) = self.kind else {
                // An old file. A band nobody ever touched was saved as "off, 1 kHz, 0 dB,
                // Q 0.707" in all three places: give it this slot's default instead.
                let untouched = !self.enabled
                    && (self.freq_hz - 1_000.0).abs() < 1.0e-3
                    && self.gain_db.abs() < 1.0e-6
                    && (self.q - EqBand::DEFAULT_Q).abs() < 1.0e-4;
                if untouched {
                    return default;
                }
                // ? The three old bands were a low shelf, a bell and a high shelf, which is what
                // ? the tone knobs are now: the 12 slots have other defaults.
                let kind = if slot < TONE_BANDS {
                    EqBand::default_tone_for(slot).kind
                } else {
                    default.kind
                };
                return EqBand {
                    enabled: self.enabled,
                    kind,
                    freq_hz: self.freq_hz,
                    gain_db: self.gain_db,
                    q: self.q,
                    ..default
                };
            };
            EqBand {
                enabled: self.enabled,
                kind,
                freq_hz: self.freq_hz,
                gain_db: self.gain_db,
                q: self.q,
                threshold_db: self.threshold_db,
                range_db: self.range_db,
            }
        }
    }

    pub fn serialize<S: Serializer>(bands: &[EqBand; EQ_BANDS], s: S) -> Result<S::Ok, S::Error> {
        let mut tuple = s.serialize_tuple(EQ_BANDS)?;
        for b in bands {
            tuple.serialize_element(&Stored {
                enabled: b.enabled,
                kind: Some(b.kind),
                freq_hz: b.freq_hz,
                gain_db: b.gain_db,
                q: b.q,
                threshold_db: b.threshold_db,
                range_db: b.range_db,
            })?;
        }
        tuple.end()
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<[EqBand; EQ_BANDS], D::Error> {
        struct Bands;
        impl<'de> Visitor<'de> for Bands {
            type Value = [EqBand; EQ_BANDS];

            fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                write!(f, "at most {EQ_BANDS} EQ bands")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut bands = default_eq();
                let mut slot = 0;
                while let Some(stored) = seq.next_element::<Stored>()? {
                    let Some(band) = bands.get_mut(slot) else {
                        return Err(Error::invalid_length(slot + 1, &self));
                    };
                    *band = stored.into_band(slot);
                    slot += 1;
                }
                Ok(bands)
            }
        }
        d.deserialize_tuple(EQ_BANDS, Bands)
    }
}
// !SECTION: Serde for the band array (old profiles)

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BusConfig, FixedStr, SinkEndpoint, StripDsp};

    // SECTION: Tone knobs
    #[test]
    fn the_tone_knobs_replace_the_twelve_bands_only_while_they_are_in_use() {
        let mut eq = default_eq();
        eq[6].enabled = true;
        eq[6].gain_db = 5.0;
        let mut tone = default_tone();
        // Untouched knobs: the 12 bands are what plays.
        assert!(!tone_in_use(&tone));
        assert_eq!(effective_eq(&tone, &eq, true), eq);
        // The master switch off: nothing plays, nothing is changed.
        assert!(effective_eq(&tone, &eq, false).iter().all(|b| !b.enabled));
        // One knob turned: the knobs are the whole equaliser, the 12 bands are paused.
        tone[1].enabled = true;
        tone[1].gain_db = -4.0;
        assert!(tone_in_use(&tone));
        assert!(
            effective_eq(&tone, &eq, false).iter().all(|b| !b.enabled),
            "the master switch silences the knobs too"
        );
        let live = effective_eq(&tone, &eq, true);
        assert_eq!(live[1], tone[1]);
        assert!(
            !live[6].is_audible(),
            "band 7 is paused while the knobs work"
        );
        // Back to zero: the bands return exactly as they were.
        tone = default_tone();
        assert_eq!(effective_eq(&tone, &eq, true), eq);
    }
    // !SECTION: Tone knobs

    // SECTION: Response
    /// Independent reference: the analog RBJ prototype evaluated at the pre-warped frequency.
    /// ? The bilinear transform maps analog frequency Ω (in units of w0) to
    /// ? tan(w/2)/tan(w0/2), so this does not share any code with `Coeffs::design`.
    fn reference_db(kind: EqKind, f0: f64, gain_db: f64, q: f64, f: f64) -> f64 {
        let fs = f64::from(ENGINE_SAMPLE_RATE);
        let a = 10f64.powf(gain_db / 40.0);
        let omega =
            (core::f64::consts::PI * f / fs).tan() / (core::f64::consts::PI * f0 / fs).tan();
        // s = jΩ, polynomials p(s) = c2 s² + c1 s + c0 -> (c0 - c2 Ω², c1 Ω)
        let poly = |c2: f64, c1: f64, c0: f64| (c0 - c2 * omega * omega, c1 * omega);
        let flat = poly(1.0, 1.0 / q, 1.0);
        let (num, den, scale) = match kind {
            EqKind::Bell => (poly(1.0, a / q, 1.0), poly(1.0, 1.0 / (a * q), 1.0), 1.0),
            EqKind::LowShelf => (poly(1.0, a.sqrt() / q, a), poly(a, a.sqrt() / q, 1.0), a),
            EqKind::HighShelf => (poly(a, a.sqrt() / q, 1.0), poly(1.0, a.sqrt() / q, a), a),
            EqKind::LowCut => (poly(1.0, 0.0, 0.0), flat, 1.0),
            EqKind::HighCut => (poly(0.0, 0.0, 1.0), flat, 1.0),
            EqKind::Notch => (poly(1.0, 0.0, 1.0), flat, 1.0),
        };
        let mag = scale * (num.0.hypot(num.1)) / (den.0.hypot(den.1));
        20.0 * mag.log10()
    }

    #[test]
    fn every_kind_matches_its_analog_prototype_within_0_1_db() {
        let cases = [
            (EqKind::LowShelf, 200.0_f32, 9.0_f32, 0.707_f32),
            (EqKind::LowShelf, 120.0, -12.0, 1.2),
            (EqKind::Bell, 1000.0, 9.0, 1.0),
            (EqKind::Bell, 3000.0, -15.0, 2.5),
            (EqKind::HighShelf, 6000.0, 8.0, 0.707),
            (EqKind::HighShelf, 9000.0, -10.0, 0.9),
            (EqKind::LowCut, 120.0, 0.0, 0.707),
            (EqKind::LowCut, 2000.0, 12.0, 2.0),
            (EqKind::HighCut, 8000.0, 0.0, 0.707),
            (EqKind::HighCut, 500.0, -9.0, 1.5),
            (EqKind::Notch, 1000.0, 0.0, 4.0),
            (EqKind::Notch, 60.0, 6.0, 8.0),
        ];
        for (kind, f0, g, q) in cases {
            let c = Coeffs::design(kind, f0, g, q);
            // Well below, near, and well above the corner.
            // ? A notch is -inf at f0 and its flanks are nearly vertical there, where f32
            // ? coefficient rounding alone moves a low, narrow one by more than 0.1 dB.
            let near = if kind == EqKind::Notch {
                f0 * 1.2
            } else {
                f0 * 1.03
            };
            for f in [f0 / 8.0, near, (f0 * 6.0).min(20_000.0)] {
                let got = f64::from(c.magnitude_db(f));
                let want = reference_db(
                    kind,
                    f64::from(f0),
                    f64::from(g),
                    f64::from(q),
                    f64::from(f),
                );
                assert!(
                    (got - want).abs() < 0.1,
                    "{kind:?} f0={f0} g={g} q={q} @ {f} Hz: got {got:.3} dB, want {want:.3} dB"
                );
            }
        }
    }

    #[test]
    fn landmark_gains() {
        // Bell: exactly the requested gain at its centre.
        let p = Coeffs::design(EqKind::Bell, 1000.0, 9.0, 1.0);
        assert!((p.magnitude_db(1000.0) - 9.0).abs() < 0.05);
        // Low shelf: full gain at DC-ish, half the dB gain at the corner, flat far above.
        let ls = Coeffs::design(EqKind::LowShelf, 200.0, 12.0, 0.707);
        assert!((ls.magnitude_db(20.0) - 12.0).abs() < 0.5);
        assert!((ls.magnitude_db(200.0) - 6.0).abs() < 0.1);
        assert!(ls.magnitude_db(10_000.0).abs() < 0.2);
        // High shelf mirrors that.
        let hs = Coeffs::design(EqKind::HighShelf, 5000.0, -12.0, 0.707);
        assert!((hs.magnitude_db(5000.0) + 6.0).abs() < 0.1);
        assert!((hs.magnitude_db(23_000.0) + 12.0).abs() < 0.5);
        assert!(hs.magnitude_db(100.0).abs() < 0.2);
        // Cuts: -3 dB at the corner (Butterworth Q), about 12 dB/octave beyond it.
        let lc = Coeffs::design(EqKind::LowCut, 200.0, 0.0, core::f32::consts::FRAC_1_SQRT_2);
        assert!((lc.magnitude_db(200.0) + 3.01).abs() < 0.05);
        assert!((lc.magnitude_db(50.0) + 24.1).abs() < 0.2);
        assert!(lc.magnitude_db(5_000.0).abs() < 0.05);
        let hc = Coeffs::design(
            EqKind::HighCut,
            1000.0,
            0.0,
            core::f32::consts::FRAC_1_SQRT_2,
        );
        assert!((hc.magnitude_db(1000.0) + 3.01).abs() < 0.05);
        assert!(hc.magnitude_db(8_000.0) < -34.0);
        assert!(hc.magnitude_db(50.0).abs() < 0.05);
        // Notch: a deep hole at the centre, flat elsewhere, and a finite floor.
        let n = Coeffs::design(EqKind::Notch, 1000.0, 0.0, 2.0);
        assert!(n.magnitude_db(1000.0) < -40.0);
        assert!(n.magnitude_db(1000.0) >= EQ_FLOOR_DB);
        assert!(n.magnitude_db(100.0).abs() < 0.1);
        assert!(n.magnitude_db(10_000.0).abs() < 0.1);
        // The detector band-pass is 0 dB at its centre.
        let bp = Coeffs::band_pass(&Prewarp::new(2000.0, 3.0));
        assert!(bp.magnitude_db(2000.0).abs() < 0.01);
        assert!(bp.magnitude_db(200.0) < -20.0);
    }

    #[test]
    fn mix_zero_is_identity_in_response_and_mix_one_is_the_filter() {
        for kind in EqKind::ALL {
            let c = Coeffs::design(kind, 700.0, 12.0, 1.3);
            for f in [50.0, 700.0, 9000.0] {
                assert!(c.mixed(0.0).magnitude_db(f).abs() < 1.0e-3, "{kind:?} {f}");
                assert!((c.mixed(1.0).magnitude_db(f) - c.magnitude_db(f)).abs() < 1.0e-3);
            }
            assert_eq!(
                (c.mixed(0.5).a1, c.mixed(0.5).a2),
                (c.a1, c.a2),
                "same poles"
            );
        }
    }

    #[test]
    fn extreme_parameters_stay_finite_and_stable() {
        for (f, g, q) in [
            (0.0, 100.0, 0.0),
            (1.0, -100.0, 1000.0),
            (1.0e9, 24.0, 0.001),
            (f32::MAX, f32::MAX, f32::MAX),
        ] {
            for kind in EqKind::ALL {
                let c = Coeffs::design(kind, f, g, q);
                assert!(c.b0.is_finite() && c.b1.is_finite() && c.b2.is_finite());
                assert!(c.a1.is_finite() && c.a2.is_finite());
                // Stability: poles inside the unit circle <=> |a2| < 1 and |a1| < 1 + a2.
                assert!(
                    c.a2.abs() < 1.0 && c.a1.abs() < 1.0 + c.a2,
                    "{kind:?} {f} {g} {q}: {c:?}"
                );
            }
        }
    }

    #[test]
    fn response_sums_enabled_bands_only() {
        let mut bands = default_eq();
        assert_eq!(response_db(&bands, 1000.0), 0.0);
        bands[6].gain_db = 6.0; // the 1 kHz bell, still disabled
        assert_eq!(response_db(&bands, 1000.0), 0.0);
        bands[6].enabled = true;
        bands[7] = EqBand {
            enabled: true,
            freq_hz: 1000.0,
            gain_db: -2.0,
            ..bands[7]
        };
        assert!((response_db(&bands, 1000.0) - 4.0).abs() < 0.05);
    }
    // !SECTION: Response

    // SECTION: Band semantics
    #[test]
    fn default_slots_are_the_documented_ones() {
        let bands = default_eq();
        let want = [
            63.0, 100.0, 160.0, 250.0, 400.0, 630.0, 1000.0, 1600.0, 2500.0, 4000.0, 6300.0,
            10000.0,
        ];
        assert!(want.windows(2).all(|w| w[0] < w[1]), "ascending");
        for (i, b) in bands.iter().enumerate() {
            assert!(!b.enabled);
            assert_eq!(b.freq_hz, want[i], "slot {i}");
            assert_eq!((b.gain_db, b.range_db, b.q), (0.0, 0.0, 0.707));
            assert_eq!(*b, EqBand::default_for(i));
            let kind = match i {
                0 => EqKind::LowShelf,
                11 => EqKind::HighShelf,
                _ => EqKind::Bell,
            };
            assert_eq!(b.kind, kind, "slot {i}");
        }
        assert_eq!(StripDsp::default().eq, bands);
        assert_eq!(EqBand::default(), bands[1]);
        assert_eq!(EqBand::default_for(99).freq_hz, 1000.0);
    }

    #[test]
    fn the_tone_knobs_keep_their_own_defaults() {
        let tone = default_tone();
        assert_eq!(
            [tone[0].freq_hz, tone[1].freq_hz, tone[2].freq_hz],
            [100.0, 1000.0, 8000.0]
        );
        assert_eq!(
            [tone[0].kind, tone[1].kind, tone[2].kind],
            [EqKind::LowShelf, EqKind::Bell, EqKind::HighShelf]
        );
    }

    #[test]
    fn sorting_puts_the_bands_in_frequency_order_and_says_where_they_came_from() {
        let mut bands = default_eq();
        // The way old profiles left them: a shelf at 8 kHz in slot 2, a bell at 30 Hz in slot 3.
        bands[2].freq_hz = 8000.0;
        bands[3].freq_hz = 30.0;
        bands[3].enabled = true;
        let before = bands;
        let from = sort_by_freq(&mut bands);
        assert!(bands.windows(2).all(|w| w[0].freq_hz <= w[1].freq_hz));
        for (slot, &src) in from.iter().enumerate() {
            assert_eq!(bands[slot], before[src]);
        }
        assert_eq!(from[0], 3, "the 30 Hz bell is first");
        assert!(bands[0].enabled);
        // Sorting a sorted array changes nothing.
        let again = sort_by_freq(&mut bands);
        assert_eq!(again, core::array::from_fn(|i| i));
    }

    #[test]
    fn audibility_and_dynamics_rules() {
        let mut b = EqBand::default();
        assert!(!b.is_audible());
        b.enabled = true;
        assert!(!b.is_audible(), "a 0 dB static bell does nothing");
        b.range_db = -6.0;
        assert!(b.is_dynamic() && b.is_audible());
        b.range_db = 0.0;
        b.gain_db = 0.5;
        assert!(b.is_audible() && !b.is_dynamic());
        for kind in [EqKind::LowCut, EqKind::HighCut, EqKind::Notch] {
            let c = EqBand {
                kind,
                gain_db: 0.0,
                range_db: 12.0,
                ..b
            };
            assert!(c.is_audible(), "{kind:?} is audible at 0 dB");
            assert!(!c.is_dynamic(), "{kind:?} is never dynamic");
            assert_eq!(c.effective_gain_db(1.0), 0.0);
        }
        assert_eq!(EqBand::dynamic_amount(-30.0, -60.0), 0.0);
        assert_eq!(EqBand::dynamic_amount(-30.0, -24.0), 0.5);
        assert_eq!(EqBand::dynamic_amount(-30.0, 0.0), 1.0);
        b.gain_db = 20.0;
        b.range_db = 12.0;
        assert_eq!(b.effective_gain_db(0.25), 23.0);
        assert_eq!(
            b.effective_gain_db(1.0),
            24.0,
            "limited to the design range"
        );
    }
    // !SECTION: Band semantics

    // SECTION: Serde
    fn custom_bands() -> [EqBand; EQ_BANDS] {
        let mut bands = default_eq();
        bands[0] = EqBand {
            enabled: true,
            kind: EqKind::LowCut,
            freq_hz: 80.0,
            gain_db: 0.0,
            q: 0.707,
            threshold_db: -24.0,
            range_db: 0.0,
        };
        bands[5] = EqBand {
            enabled: true,
            kind: EqKind::Notch,
            freq_hz: 50.0,
            gain_db: 0.0,
            q: 8.0,
            threshold_db: -24.0,
            range_db: 0.0,
        };
        bands[11] = EqBand {
            enabled: false,
            kind: EqKind::HighShelf,
            freq_hz: 1000.0,
            gain_db: -3.5,
            q: 1.25,
            threshold_db: -40.0,
            range_db: -9.0,
        };
        bands
    }

    fn bus(eq: [EqBand; EQ_BANDS]) -> BusConfig {
        BusConfig {
            label: FixedStr::from_str_trunc("A1"),
            sink: SinkEndpoint::Unassigned,
            channels: 2,
            gain_db: -3.0,
            mute: false,
            eq,
            tone: default_tone(),
            eq_on: true,
            mode: crate::ChannelMode::Stereo,
            record: false,
        }
    }

    #[test]
    fn bands_roundtrip_through_toml_json_and_postcard() {
        let mut dsp = StripDsp {
            eq: custom_bands(),
            ..StripDsp::default()
        };
        dsp.comp.enabled = true; // a field *after* the array must survive too
        let t = toml::to_string(&dsp).unwrap();
        assert_eq!(toml::from_str::<StripDsp>(&t).unwrap(), dsp, "{t}");
        let j = serde_json::to_string(&dsp).unwrap();
        assert_eq!(serde_json::from_str::<StripDsp>(&j).unwrap(), dsp, "{j}");
        let p = postcard::to_stdvec(&dsp).unwrap();
        assert_eq!(postcard::from_bytes::<StripDsp>(&p).unwrap(), dsp);

        let b = bus(custom_bands());
        let p = postcard::to_stdvec(&b).unwrap();
        assert_eq!(postcard::from_bytes::<BusConfig>(&p).unwrap(), b);
        // postcard has no field names or lengths: a value after the array proves that the
        // reader consumed exactly what the writer wrote.
        let p = postcard::to_stdvec(&(b, 0xABCD_u32)).unwrap();
        let (back, marker) = postcard::from_bytes::<(BusConfig, u32)>(&p).unwrap();
        assert_eq!((back, marker), (b, 0xABCD));
        let t = toml::to_string(&b).unwrap();
        assert_eq!(toml::from_str::<BusConfig>(&t).unwrap(), b, "{t}");

        // A single band (an IPC command) round-trips as well.
        let one = custom_bands()[11];
        let p = postcard::to_stdvec(&one).unwrap();
        assert_eq!(postcard::from_bytes::<EqBand>(&p).unwrap(), one);
    }

    /// Exactly what a profile written with the 3-band EQ looks like.
    const OLD_STRIP_DSP: &str = r#"
[gate]
enabled = false
threshold_db = -50.0
attack_ms = 2.0
release_ms = 80.0

[[eq]]
enabled = true
freq_hz = 150.0
gain_db = 4.0
q = 0.707

[[eq]]
enabled = false
freq_hz = 1000.0
gain_db = 0.0
q = 0.707

[[eq]]
enabled = false
freq_hz = 1000.0
gain_db = 0.0
q = 0.7070000171661377

[comp]
enabled = true
threshold_db = -18.0
ratio = 4.0
attack_ms = 5.0
release_ms = 100.0
makeup_db = 0.0
"#;

    #[test]
    fn old_three_band_profiles_still_load() {
        let dsp: StripDsp = toml::from_str(OLD_STRIP_DSP).unwrap();
        assert!(dsp.comp.enabled);
        // Slot 0 keeps its values and becomes the low shelf it always was.
        assert_eq!(
            dsp.eq[0],
            EqBand {
                enabled: true,
                freq_hz: 150.0,
                gain_db: 4.0,
                ..EqBand::default_for(0)
            }
        );
        assert_eq!(dsp.eq[0].kind, EqKind::LowShelf);
        // Untouched bands take the slot defaults.
        assert_eq!(dsp.eq[1], EqBand::default_for(1));
        assert_eq!(dsp.eq[2], EqBand::default_for(2));
        assert_eq!(dsp.eq[3..], default_eq()[3..]);
    }

    #[test]
    fn an_old_disabled_band_with_its_own_values_keeps_them() {
        let text = OLD_STRIP_DSP.replacen("freq_hz = 1000.0", "freq_hz = 2500.0", 1);
        let dsp: StripDsp = toml::from_str(&text).unwrap();
        assert_eq!(dsp.eq[1].freq_hz, 2500.0);
        assert_eq!(dsp.eq[1].kind, EqKind::Bell);
        assert!(!dsp.eq[1].enabled);
    }

    #[test]
    fn a_new_band_that_looks_like_the_old_default_is_not_replaced() {
        // With a `kind` present the values are the user's own, whatever they are.
        let mut dsp = StripDsp::default();
        dsp.eq[0] = EqBand {
            kind: EqKind::Bell,
            ..EqBand::default()
        };
        let back: StripDsp = toml::from_str(&toml::to_string(&dsp).unwrap()).unwrap();
        assert_eq!(back.eq[0], dsp.eq[0]);
    }

    #[test]
    fn more_than_twelve_bands_is_an_error() {
        let band = r#"{"enabled":false,"freq_hz":100.0,"gain_db":0.0,"q":1.0}"#;
        let list = |n: usize| {
            let dsp = serde_json::to_value(StripDsp::default()).unwrap();
            let mut dsp = dsp.as_object().unwrap().clone();
            let one: serde_json::Value = serde_json::from_str(band).unwrap();
            dsp.insert("eq".into(), serde_json::Value::Array(vec![one; n]));
            serde_json::from_value::<StripDsp>(serde_json::Value::Object(dsp))
        };
        assert!(list(0).is_ok());
        assert!(list(EQ_BANDS).is_ok());
        assert!(list(EQ_BANDS + 1).is_err());
    }
    // !SECTION: Serde
}
