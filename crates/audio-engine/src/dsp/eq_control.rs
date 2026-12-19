//! The control side of the EQ: parameter glides, band fade in/out and the dynamic detectors.
//! The audio-rate kernels are in `biquad`.
//!
//! * A chain is processed in steps of `EQ_STEP` samples only while something is moving (a glide,
//!   or a dynamic band). A settled static EQ costs nothing here.
//! * Changes glide with an `EQ_SMOOTH_MS` time constant: frequency and Q on a log scale, gain in
//!   dB. Bands switch on and off (and change kind) through a dry/wet fade, and a faded-out band
//!   leaves the chain only once its filter has rung out, so removing it cannot click.
//! * A dynamic band listens to its own region of the *unfiltered* input: band-pass for a bell,
//!   low-pass for a low shelf, high-pass for a high shelf. The loudest channel wins (linked).

use super::Planar;
use super::biquad::{State, flush_state};
use super::util::{DB_PER_LOG2, SILENCE_DB, SILENCE_LIN, fast_exp2, fast_log2, pole_coeff};
use audio_types::eq::{Coeffs, Prewarp};
use audio_types::{EQ_BANDS, EqBand, EqKind, MAX_CHANNELS};

/// Samples between two coefficient updates while something is moving (0.67 ms).
pub const EQ_STEP: usize = 32;
/// Time constant of parameter changes.
pub const EQ_SMOOTH_MS: f32 = 10.0;
/// A band's static gain never moves more than this in one `EQ_STEP`.
// ? A one-pole alone starts a jump of 36 dB with 2.3 dB in its first step, which clicks. With
// ? the cap, changes below about 7 dB are still the plain 10 ms glide.
pub const EQ_MAX_STEP_DB: f32 = 0.5;
/// Detector envelope of dynamic bands.
pub const DYN_ATTACK_MS: f32 = 10.0;
pub const DYN_RELEASE_MS: f32 = 150.0;

/// A glide this close to its target (dB, octaves or mix) jumps there.
// ? Must be well above one f32 step at the largest value (about 1e-5 near 80), or a glide
// ? could stop moving just short of its target and never count as settled.
const SNAP: f32 = 1.0e-3;
/// A dynamic band is rebuilt only when its gain moved at least this much.
const REBUILD_DB: f32 = 0.01;
/// `log2(10) / 40`: turns a gain in dB into the base-2 exponent of the RBJ amplitude `A`.
const LOG2_AMPLITUDE_PER_DB: f32 = 0.083_048_2;
/// Detector bands that run side by side (each as a left and a right lane).
const DET_BANDS: usize = 4;
const DET_LANES: usize = 2 * DET_BANDS;

/// The positions of the set bits, lowest first.
#[inline]
pub(crate) fn bits(mut mask: u16) -> impl Iterator<Item = usize> {
    core::iter::from_fn(move || {
        (mask != 0).then(|| {
            let i = mask.trailing_zeros() as usize;
            mask &= mask - 1;
            i
        })
    })
}

/// One-pole coefficients for one step of `len` samples.
#[derive(Clone, Copy, Debug)]
pub(crate) struct StepK {
    pub len: usize,
    smooth: f32,
    attack: f32,
    release: f32,
    /// `EQ_MAX_STEP_DB` scaled to `len`.
    gain_cap: f32,
}

impl StepK {
    pub fn new(len: usize) -> Self {
        let n = len as f32;
        Self {
            len,
            smooth: pole_coeff(EQ_SMOOTH_MS, n),
            attack: pole_coeff(DYN_ATTACK_MS, n),
            release: pole_coeff(DYN_RELEASE_MS, n),
            gain_cap: EQ_MAX_STEP_DB * n / EQ_STEP as f32,
        }
    }

    /// `self` when it already fits `len` (the normal case), else freshly computed.
    // ? Saves three `exp` calls on every full-sized step.
    pub fn for_len(self, len: usize) -> Self {
        if len == self.len {
            self
        } else {
            Self::new(len)
        }
    }
}

/// A value on its way to a target.
#[derive(Clone, Copy, Debug)]
struct Glide {
    now: f32,
    to: f32,
}

impl Glide {
    fn at(v: f32) -> Self {
        Self { now: v, to: v }
    }

    fn jump(&mut self, v: f32) {
        *self = Self::at(v);
    }

    fn settled(&self) -> bool {
        self.now == self.to
    }

    /// One step. Returns `true` when the value changed.
    fn advance(&mut self, k: f32) -> bool {
        self.advance_capped(k, f32::INFINITY)
    }

    /// `advance`, moving by at most `cap`.
    fn advance_capped(&mut self, k: f32, cap: f32) -> bool {
        if self.settled() {
            return false;
        }
        let next = self.now + (k * (self.to - self.now)).clamp(-cap, cap);
        self.now = if (self.to - next).abs() < SNAP {
            self.to
        } else {
            next
        };
        true
    }
}

// SECTION: One band
#[derive(Clone, Copy, Debug)]
struct Band {
    /// What the control plane asked for.
    target: EqBand,
    /// The kind the filter is running now (follows `target.kind` through a fade).
    kind: EqKind,
    log_freq: Glide,
    gain_db: Glide,
    log_q: Glide,
    threshold_db: Glide,
    range_db: Glide,
    /// Dry/wet: 0 = out of the chain, 1 = fully in.
    mix: Glide,
    prewarp: Prewarp,
    detector: Coeffs,
    /// Detector envelope, linear.
    env: f32,
    /// The gain the current coefficients were built with.
    applied_db: f32,
}

// ? `max` keeps `log2` away from zero and negative numbers (it also maps NaN to the limit).
fn log_freq_of(b: &EqBand) -> f32 {
    b.freq_hz.max(1.0).log2()
}
fn log_q_of(b: &EqBand) -> f32 {
    b.q.max(0.01).log2()
}

impl Band {
    fn new(target: EqBand) -> Self {
        let prewarp = Prewarp::new(target.freq_hz, target.q);
        Self {
            target,
            kind: target.kind,
            log_freq: Glide::at(log_freq_of(&target)),
            gain_db: Glide::at(target.gain_db),
            log_q: Glide::at(log_q_of(&target)),
            threshold_db: Glide::at(target.threshold_db),
            range_db: Glide::at(target.range_db),
            mix: Glide::at(0.0),
            prewarp,
            detector: Coeffs::IDENTITY,
            env: 0.0,
            applied_db: target.gain_db,
        }
    }

    /// Take every target value at once (`mix` is left alone).
    fn jump_to_target(&mut self) {
        let t = self.target;
        self.kind = t.kind;
        self.log_freq.jump(log_freq_of(&t));
        self.gain_db.jump(t.gain_db);
        self.log_q.jump(log_q_of(&t));
        self.threshold_db.jump(t.threshold_db);
        self.range_db.jump(t.range_db);
        self.retune();
    }

    fn glide_to_target(&mut self) {
        let t = self.target;
        self.log_freq.to = log_freq_of(&t);
        self.gain_db.to = t.gain_db;
        self.log_q.to = log_q_of(&t);
        self.threshold_db.to = t.threshold_db;
        self.range_db.to = t.range_db;
    }

    /// Redo the trigonometry after frequency, Q or kind changed.
    fn retune(&mut self) {
        // ? A settled value is taken from the target itself, so the resting filter is exactly
        // ? the one `Coeffs::design` (and therefore the UI curve) describes.
        let freq = if self.log_freq.settled() {
            self.target.freq_hz
        } else {
            fast_exp2(self.log_freq.now)
        };
        let q = if self.log_q.settled() {
            self.target.q
        } else {
            fast_exp2(self.log_q.now)
        };
        self.prewarp = Prewarp::new(freq, q);
        self.detector = match self.kind {
            EqKind::Bell => Coeffs::band_pass(&self.prewarp),
            EqKind::LowShelf => shelf_detector(EqKind::HighCut, freq),
            EqKind::HighShelf => shelf_detector(EqKind::LowCut, freq),
            EqKind::LowCut | EqKind::HighCut | EqKind::Notch => Coeffs::IDENTITY,
        };
    }

    fn settled(&self) -> bool {
        self.mix.settled()
            && self.log_freq.settled()
            && self.gain_db.settled()
            && self.log_q.settled()
            && self.threshold_db.settled()
            && self.range_db.settled()
    }

    fn wants_detector(&self) -> bool {
        self.kind.has_gain() && (self.range_db.now != 0.0 || self.range_db.to != 0.0)
    }

    /// Static plus dynamic gain right now.
    fn effective_db(&self) -> f32 {
        if !self.kind.has_gain() {
            return 0.0;
        }
        let amount = if self.env > 0.0 {
            let env_db = DB_PER_LOG2 * fast_log2(self.env.max(SILENCE_LIN));
            EqBand::dynamic_amount(self.threshold_db.now, env_db)
        } else {
            EqBand::dynamic_amount(self.threshold_db.now, SILENCE_DB)
        };
        (self.gain_db.now + self.range_db.now * amount)
            .clamp(-EqBand::MAX_GAIN_DB, EqBand::MAX_GAIN_DB)
    }

    fn design(&mut self, gain_db: f32) -> Coeffs {
        self.applied_db = gain_db;
        // ? Only `A` depends on the gain, so a moving gain needs no sin/cos. The exact `powf`
        // ? is used for the resting filter, the cheap `fast_exp2` while the gain is moving.
        let amplitude = if self.gain_db.settled() && gain_db == self.gain_db.now {
            10f64.powf(f64::from(gain_db) / 40.0)
        } else {
            f64::from(fast_exp2(gain_db * LOG2_AMPLITUDE_PER_DB))
        };
        let full = Coeffs::from_prewarp(self.kind, &self.prewarp, amplitude);
        if self.mix.now < 1.0 {
            full.mixed(self.mix.now)
        } else {
            full
        }
    }
}

/// Butterworth low- or high-pass at the shelf's corner.
fn shelf_detector(kind: EqKind, freq_hz: f32) -> Coeffs {
    Coeffs::from_prewarp(kind, &Prewarp::new(freq_hz, EqBand::DEFAULT_Q), 1.0)
}
// !SECTION: One band

// SECTION: All bands of one chain
/// Control state of one EQ chain. The coefficients it produces live in the chain.
// ? Every method that can drop a band returns a bit mask of the slots whose *filter* state the
// ? chain must clear, so a band that comes back later starts clean.
#[derive(Clone, Debug)]
pub(crate) struct EqControl {
    bands: [Band; EQ_BANDS],
    /// Detector filter state, `[channel][slot]`.
    detector_state: [[State; EQ_BANDS]; MAX_CHANNELS],
    /// Slots that are part of the filter chain (audible, or still fading out).
    in_chain: u16,
    /// Slots with a glide still running.
    moving: u16,
    /// Slots whose detector is running.
    dynamic: u16,
}

impl EqControl {
    pub fn new() -> Self {
        Self {
            bands: core::array::from_fn(|i| Band::new(EqBand::default_for(i))),
            detector_state: [[State::default(); EQ_BANDS]; MAX_CHANNELS],
            in_chain: 0,
            moving: 0,
            dynamic: 0,
        }
    }

    pub fn in_chain(&self) -> u16 {
        self.in_chain
    }

    /// Must `step` be called while processing?
    pub fn needs_steps(&self) -> bool {
        self.moving | self.dynamic != 0
    }

    /// Slots on their way out of the chain. The chain reports which of these still ring.
    pub fn leaving(&self) -> u16 {
        bits(self.moving)
            .filter(|&slot| self.bands[slot].mix.to == 0.0)
            .fold(0, |mask, slot| mask | (1 << slot))
    }

    /// See `Telemetry::analyzer_gain_db`.
    pub fn effective_gain_db(&self, slot: usize) -> f32 {
        let Some(b) = self.bands.get(slot) else {
            return 0.0;
        };
        if !b.target.enabled || !b.target.kind.has_gain() {
            0.0
        } else if self.in_chain & (1 << slot) != 0 {
            b.applied_db
        } else {
            b.gain_db.now
        }
    }

    pub fn set_band(&mut self, slot: usize, new: EqBand, coeffs: &mut [Coeffs; EQ_BANDS]) -> u16 {
        let Some(b) = self.bands.get_mut(slot) else {
            return 0;
        };
        if b.target == new {
            return 0;
        }
        let bit = 1_u16 << slot;
        b.target = new;
        let audible = new.is_audible();
        let mut clear = 0;
        if self.in_chain & bit == 0 {
            // Not heard yet: take the values at once, only the fade-in is smoothed.
            b.jump_to_target();
            b.env = 0.0;
            b.applied_db = b.gain_db.now;
            b.mix.to = if audible { 1.0 } else { 0.0 };
            coeffs[slot] = Coeffs::IDENTITY;
            clear = bit;
            self.in_chain = (self.in_chain & !bit) | if audible { bit } else { 0 };
            self.moving = (self.moving & !bit) | if audible { bit } else { 0 };
        } else {
            b.glide_to_target();
            // A different kind cannot be glided to: fade out first (`step` swaps it).
            b.mix.to = if audible && new.kind == b.kind {
                1.0
            } else {
                0.0
            };
            self.moving |= bit;
        }
        self.update_detector(slot);
        clear
    }

    fn update_detector(&mut self, slot: usize) {
        let bit = 1_u16 << slot;
        let want = self.in_chain & bit != 0 && self.bands[slot].wants_detector();
        if want && self.dynamic & bit == 0 {
            // A detector that starts listening has no memory.
            self.bands[slot].env = 0.0;
            for channel in self.detector_state.iter_mut() {
                channel[slot] = State::default();
            }
        }
        self.dynamic = (self.dynamic & !bit) | if want { bit } else { 0 };
    }

    /// Advance everything by one step. `buf[start..end]` must still hold the *unfiltered* input
    /// of that step. `ringing` marks leaving slots whose filter still holds audible energy.
    // ? Many arguments, but they are exactly what one step reads; bundling them into a struct
    // ? would only move the list elsewhere.
    #[allow(clippy::too_many_arguments)]
    pub fn step(
        &mut self,
        coeffs: &mut [Coeffs; EQ_BANDS],
        buf: &Planar,
        channels: usize,
        start: usize,
        end: usize,
        k: &StepK,
        ringing: u16,
    ) -> u16 {
        let mut clear = 0_u16;
        let mut rebuild = 0_u16;
        // 1) Glides.
        for slot in bits(self.moving) {
            let bit = 1_u16 << slot;
            let b = &mut self.bands[slot];
            b.mix.advance(k.smooth);
            let moved_freq = b.log_freq.advance(k.smooth);
            let moved_q = b.log_q.advance(k.smooth);
            b.gain_db.advance_capped(k.smooth, k.gain_cap);
            b.threshold_db.advance(k.smooth);
            b.range_db.advance(k.smooth);
            if moved_freq || moved_q {
                b.retune();
            }
            rebuild |= bit;
            let faded = b.mix.now == 0.0 && b.mix.to == 0.0;
            if faded && ringing & bit == 0 {
                // Faded out. Still wanted means the kind changed: swap it and fade back in.
                let again = b.target.is_audible();
                b.jump_to_target();
                b.env = 0.0;
                b.applied_db = b.gain_db.now;
                clear |= bit;
                rebuild &= !bit;
                coeffs[slot] = Coeffs::IDENTITY;
                if again {
                    b.mix.to = 1.0;
                } else {
                    self.in_chain &= !bit;
                    self.moving &= !bit;
                }
            } else if !faded && b.settled() {
                self.moving &= !bit;
            }
            self.update_detector(slot);
        }
        // 2) Detectors.
        if self.dynamic != 0 {
            self.listen(buf, channels, start, end, k);
        }
        // 3) Coefficients, only where something changed.
        for slot in bits(rebuild | self.dynamic) {
            let b = &mut self.bands[slot];
            let gain = b.effective_db();
            // ? Arriving back at the static gain always rebuilds, so a released band rests on
            // ? exactly the static filter and not up to `REBUILD_DB` beside it.
            let landed = gain == b.gain_db.now && gain != b.applied_db;
            if rebuild & (1 << slot) != 0 || landed || (gain - b.applied_db).abs() >= REBUILD_DB {
                coeffs[slot] = b.design(gain);
            }
        }
        clear
    }

    /// Run the detector filters of all dynamic bands over one step and update the envelopes.
    fn listen(&mut self, buf: &Planar, channels: usize, start: usize, end: usize, k: &StepK) {
        let mut slots = [0_usize; EQ_BANDS];
        let mut n = 0;
        for slot in bits(self.dynamic) {
            slots[n] = slot;
            n += 1;
        }
        for group in slots[..n].chunks(DET_BANDS) {
            let peaks = self.detector_peaks(group, buf, channels, start, end);
            for (&slot, peak) in group.iter().zip(peaks) {
                let b = &mut self.bands[slot];
                let coeff = if peak > b.env { k.attack } else { k.release };
                b.env += coeff * (peak - b.env);
                // ? Also keeps the decaying envelope out of the denormal range.
                if b.env < SILENCE_LIN {
                    b.env = 0.0;
                }
            }
        }
    }

    /// Peak of each band's detector output over `[start, end)`, the loudest channel.
    // ? Same trick as the quad EQ kernel: up to 4 detector filters on 2 channels run as 8
    // ? independent lanes, which the compiler turns into SIMD.
    fn detector_peaks(
        &mut self,
        group: &[usize],
        buf: &Planar,
        channels: usize,
        start: usize,
        end: usize,
    ) -> [f32; DET_BANDS] {
        // Unused lanes keep all-zero coefficients and stay silent.
        let mut b0 = [0.0_f32; DET_LANES];
        let mut b1 = [0.0_f32; DET_LANES];
        let mut b2 = [0.0_f32; DET_LANES];
        let mut a1 = [0.0_f32; DET_LANES];
        let mut a2 = [0.0_f32; DET_LANES];
        for (i, &slot) in group.iter().enumerate() {
            let c = self.bands[slot].detector;
            for lane in [2 * i, 2 * i + 1] {
                (b0[lane], b1[lane], b2[lane]) = (c.b0, c.b1, c.b2);
                (a1[lane], a2[lane]) = (c.a1, c.a2);
            }
        }
        let mut peaks = [0.0_f32; DET_BANDS];
        let channels = channels.min(MAX_CHANNELS);
        let mut ch = 0;
        while ch < channels {
            // A last unpaired channel feeds both sides.
            let right = if ch + 1 < channels { ch + 1 } else { ch };
            let mut z1 = [0.0_f32; DET_LANES];
            let mut z2 = [0.0_f32; DET_LANES];
            for (i, &slot) in group.iter().enumerate() {
                for (side, row) in [ch, ch + 1].into_iter().enumerate() {
                    let s = self.detector_state[row][slot];
                    (z1[2 * i + side], z2[2 * i + side]) = (s.z1, s.z2);
                }
            }
            let mut pk = [0.0_f32; DET_LANES];
            for (&l, &r) in buf[ch][start..end].iter().zip(&buf[right][start..end]) {
                let x = [l, r, l, r, l, r, l, r];
                let mut y = [0.0_f32; DET_LANES];
                for i in 0..DET_LANES {
                    y[i] = b0[i] * x[i] + z1[i];
                }
                for i in 0..DET_LANES {
                    z1[i] = (b1[i] * x[i] + z2[i]) - a1[i] * y[i];
                }
                for i in 0..DET_LANES {
                    z2[i] = b2[i] * x[i] - a2[i] * y[i];
                }
                for i in 0..DET_LANES {
                    let level = y[i].abs();
                    if level > pk[i] {
                        pk[i] = level;
                    }
                }
            }
            for (i, &slot) in group.iter().enumerate() {
                for (side, row) in [ch, ch + 1].into_iter().enumerate() {
                    self.detector_state[row][slot] = flush_state(State {
                        z1: z1[2 * i + side],
                        z2: z2[2 * i + side],
                    });
                }
                peaks[i] = peaks[i].max(pk[2 * i]).max(pk[2 * i + 1]);
            }
            ch += 2;
        }
        peaks
    }

    /// Finish every glide and forget the envelopes. Used for a chain that is not being heard,
    /// so that it starts at its current settings when it is.
    pub fn settle(&mut self, coeffs: &mut [Coeffs; EQ_BANDS]) -> u16 {
        let mut clear = 0_u16;
        for slot in bits(self.moving | self.dynamic) {
            let bit = 1_u16 << slot;
            let b = &mut self.bands[slot];
            if self.moving & bit == 0 && b.env == 0.0 {
                continue;
            }
            let audible = b.target.is_audible();
            let old_kind = b.kind;
            b.jump_to_target();
            b.env = 0.0;
            b.mix.jump(if audible { 1.0 } else { 0.0 });
            let gain = b.effective_db();
            coeffs[slot] = if audible {
                b.design(gain)
            } else {
                b.applied_db = gain;
                Coeffs::IDENTITY
            };
            if !audible || old_kind != b.kind {
                clear |= bit;
            }
            self.in_chain = (self.in_chain & !bit) | if audible { bit } else { 0 };
        }
        for slot in bits(core::mem::take(&mut self.moving) | self.dynamic) {
            self.update_detector(slot);
        }
        clear
    }

    /// Clear the detector filters of channels `first..`.
    pub fn clear_detectors_from(&mut self, first: usize) {
        for channel in self.detector_state.iter_mut().skip(first) {
            *channel = [State::default(); EQ_BANDS];
        }
    }
}
// !SECTION: All bands of one chain

#[cfg(test)]
mod tests {
    use super::*;
    use audio_types::ENGINE_BLOCK_FRAMES;

    /// A sine in every channel, `len` samples starting at absolute sample `start`.
    fn tone(freq: f32, amp: f32, start: usize) -> Planar {
        let mut b = [[0.0; ENGINE_BLOCK_FRAMES]; MAX_CHANNELS];
        for row in b.iter_mut() {
            for (i, v) in row.iter_mut().enumerate() {
                let t = (start + i) as f32 / 48_000.0;
                *v = amp * (core::f32::consts::TAU * freq * t).sin();
            }
        }
        b
    }

    /// Run `ctl` over `steps` steps of a sine and return the envelope of `slot`.
    fn listen_for(
        ctl: &mut EqControl,
        coeffs: &mut [Coeffs; EQ_BANDS],
        slot: usize,
        steps: usize,
        amp: f32,
    ) -> f32 {
        let k = StepK::new(EQ_STEP);
        for i in 0..steps {
            // ? 4 kHz has a sample exactly on its crest, so the peak of a step is `amp`.
            let buf = tone(4000.0, amp, i * EQ_STEP);
            ctl.step(coeffs, &buf, 2, 0, EQ_STEP, &k, 0);
        }
        ctl.bands[slot].env
    }

    #[test]
    fn bits_lists_set_positions_in_order() {
        assert_eq!(bits(0).count(), 0);
        assert!(bits(0b1010_0000_0000_0101).eq([0, 2, 13, 15]));
    }

    #[test]
    fn envelope_attacks_in_about_10_ms_and_releases_in_about_150_ms() {
        let mut ctl = EqControl::new();
        let mut coeffs = [Coeffs::IDENTITY; EQ_BANDS];
        let band = EqBand {
            enabled: true,
            freq_hz: 4000.0,
            range_db: -6.0,
            ..EqBand::default_for(1)
        };
        ctl.set_band(1, band, &mut coeffs);
        // 10 ms = 480 samples = 15 steps: one time constant, 63 %.
        let env = listen_for(&mut ctl, &mut coeffs, 1, 15, 0.5);
        assert!((env / 0.5 - 0.63).abs() < 0.06, "attack: {env}");
        let full = listen_for(&mut ctl, &mut coeffs, 1, 300, 0.5);
        assert!((full - 0.5).abs() < 0.02, "settled: {full}");
        // 150 ms of silence = 225 steps: down to 37 %.
        let env = listen_for(&mut ctl, &mut coeffs, 1, 225, 0.0);
        assert!((env / full - 0.37).abs() < 0.04, "release: {env}");
        // And in the end it reaches exact zero (no denormals).
        let env = listen_for(&mut ctl, &mut coeffs, 1, 4000, 0.0);
        assert_eq!(env, 0.0);
        assert_eq!(ctl.effective_gain_db(1), 0.0);
    }

    #[test]
    fn a_glide_always_arrives() {
        // ? A one-pole that stalls one f32 step short of its target would keep a chain on the
        // ? expensive stepped path for ever.
        let k = StepK::new(EQ_STEP).smooth;
        for (from, to) in [(-80.0, 0.0), (24.0, -24.0), (14.3, 4.32), (1.0, 0.0)] {
            let mut g = Glide { now: from, to };
            let mut steps = 0;
            while g.advance(k) {
                steps += 1;
                assert!(steps < 400, "{from} -> {to} stuck at {}", g.now);
            }
            assert_eq!(g.now, to);
        }
    }

    #[test]
    fn only_glides_and_dynamic_bands_need_steps() {
        let mut ctl = EqControl::new();
        let mut coeffs = [Coeffs::IDENTITY; EQ_BANDS];
        assert!(!ctl.needs_steps());
        let static_band = EqBand {
            enabled: true,
            gain_db: 6.0,
            ..EqBand::default_for(1)
        };
        ctl.set_band(1, static_band, &mut coeffs);
        assert!(ctl.needs_steps(), "fading in");
        listen_for(&mut ctl, &mut coeffs, 1, 400, 0.1);
        assert!(!ctl.needs_steps(), "a resting static band costs nothing");
        assert_eq!(coeffs[1], static_band.coeffs(), "exactly the UI's curve");

        let dynamic = EqBand {
            range_db: -3.0,
            ..static_band
        };
        ctl.set_band(1, dynamic, &mut coeffs);
        listen_for(&mut ctl, &mut coeffs, 1, 400, 0.1);
        assert!(ctl.needs_steps(), "a dynamic band keeps listening");
        ctl.set_band(1, static_band, &mut coeffs);
        listen_for(&mut ctl, &mut coeffs, 1, 400, 0.1);
        assert!(!ctl.needs_steps(), "range back to 0 stops the detector");
        assert_eq!(coeffs[1], static_band.coeffs());
    }
}
