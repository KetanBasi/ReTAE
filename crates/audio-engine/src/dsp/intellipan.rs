//! The Voice ("Color") and Modulation ("Fx") IntelliPan panels of a strip.
//!
//! One stage, three effects in a fixed order: **brightness tilt -> echo -> chorus**.
//!
//! * Brightness: one low-pass splits the signal at `TILT_HZ`; the lows are turned down and the
//!   highs up by the same number of dB (or the other way round), so the level in the middle of the
//!   voice stays put. `bright = +1` is "Hi", `-1` is "Lo".
//! * Echo: one delay of `ECHO_MS` with feedback and a dulled return, mixed in by `echo`.
//! * Modulation: one swept delay with feedback, shaped by where the dot is (`mod_params`). The
//!   map was measured on VoiceMeeter's own pad (see NOTES U21): the dot rests at the bottom
//!   middle; along the bottom edge it is a fixed 2 ms comb; going up, an oscillator (a sine on
//!   the left, a triangle on the right) sweeps the delay between 2 ms and `2 + 25 * up` ms,
//!   slowly on the left (feedback there) and quickly on the right (up to 12.7 Hz, a pitch
//!   wobble), and near the top, off the left half, the dry voice fades out (vibrato). The delayed
//!   voice is low-passed, more the higher the dot is, and has a bass boost on the right half.
//! * Neutral (all of `bright`, `echo`, the modulation pad's height and its across position at
//!   rest, and their ramps settled) is a **bit-exact bypass**: the block is not touched and none
//!   of the delay memory is read.
//! * Everything is allocated in `new` (control thread, engine construction). The block code
//!   only indexes into those buffers.

use super::Planar;
use super::smooth::Ramp;
use super::util::{SAMPLE_RATE, db_to_lin, flush_tiny};
use audio_types::{Intellipan, MAX_CHANNELS, MOD_BASS_HZ, MOD_BASS_HZ_MAX, MOD_BASS_HZ_MIN};

/// Where the tilt turns around.
pub const TILT_HZ: f32 = 1_000.0;
/// Boost of the highs (and cut of the lows) at `bright = 1`.
pub const TILT_DB: f32 = 7.0;
/// Length of the echo, and how much of each repeat comes back round.
pub const ECHO_MS: f32 = 320.0;
pub const ECHO_FEEDBACK: f32 = 0.42;
/// Cutoff of the low-pass in the echo's feedback, so each repeat is duller than the last.
const ECHO_DAMP_HZ: f32 = 3_500.0;
/// The echo's level at `echo = 1`, relative to the dry voice.
const ECHO_WET: f32 = 0.75;
const ECHO_LEN: usize = (ECHO_MS * 0.001 * SAMPLE_RATE) as usize;

/// The modulation delay line: long enough for the longest delay below, with room to interpolate.
const MOD_LEN: usize = 2_048;
const MS_TO_SAMPLES: f32 = 0.001 * SAMPLE_RATE;

// SECTION: modulation map
// * Every number here was read off VoiceMeeter's own pad with a noise + sine test signal looped
// * through it (56 positions, 2026-12-19). They are measurements, not guesses, but the sound has
// * not been compared by ear yet.

/// Delay of the fixed comb along the bottom edge (measured: notches every 504 Hz = 1.98 ms).
const MOD_D0_MS: f32 = 1.98;
/// The delay sweeps between `MOD_D0_MS` and `MOD_D0_MS + MOD_SWEEP_MS_PER_UP * up` (measured with
/// click trains: the lowest echo is always 2.0 ms, the highest 4.5, 8.2, 14.5 and 26.9 ms at a
/// height of 0.1, 0.25, 0.5 and 1.0), whatever the position across.
const MOD_SWEEP_MS_PER_UP: f32 = 25.0;
/// Dry gain (measured: 0.70 at the bottom edge) and wet gain, which falls with height: 0.64 at
/// the bottom to 0.28 at the top (echo size against the dry click on the left half, where the dry
/// voice stays put).
const MOD_DRY: f32 = 0.70;
const MOD_WET: f32 = 0.64;
const MOD_WET_PER_UP: f32 = 0.36;
/// Feedback of the left half (measured: the bottom edge gains 3.3 dB more on the left), growing
/// with height because the late repeats of a click are 2 to 4 times bigger than 0.5 would give
/// (fitted by simulation, not read off).
const MOD_FEEDBACK: f32 = 0.5;
const MOD_FEEDBACK_PER_UP: f32 = 0.42;
/// Cutoff of the low-pass in the feedback (the ripple of the real return falls from 7.8 dB under
/// 1 kHz to 3.8 dB over 8 kHz at the top of the left half). Fitted by simulation.
const MOD_DAMP_HZ: f32 = 3_000.0;
/// The dry voice fades from `MOD_DRY` at this height to `MOD_DRY_TOP` at the top, except on the
/// left half, where it stays (measured 0.45 -> 0.2 on the centre line and right half).
const MOD_FADE_FROM: f32 = 0.5;
const MOD_DRY_TOP: f32 = 0.20;
/// The oscillator's speed depends on the distance from the middle line only: 25.4 Hz per unit to
/// the right (12.7 Hz at the right edge, 6.4 Hz a quarter across) and 2.4 Hz per unit to the left
/// (1.2 Hz at the left edge), never under 0.33 Hz (the middle line).
const MOD_RIGHT_HZ_PER_UNIT: f32 = 25.4;
const MOD_LEFT_HZ_PER_UNIT: f32 = 2.4;
const MOD_HZ_FLOOR: f32 = 0.33;
/// How far the right channel's oscillator trails the left, in turns. The click probes read 0.30
/// to 0.33 off the delay-against-phase plots. Listening: 0 sounds inside the head, 0.30 / 0.33
/// is the right idea but spreads too wide (a wave running from right to left); the real pad's
/// lag is slight, just enough to put the sound outside the head. So about a third of the
/// measured lag, on both halves. Tune here.
const MOD_PHASE_LEFT: f32 = 0.10;
const MOD_PHASE_RIGHT: f32 = 0.10;
/// How much stronger than the measured pad the wet voice is made (a deliberate step past the
/// original, by request: it covers the whole measured range and goes beyond it).
const MOD_STRENGTH: f32 = 1.35;
/// What is added to `MOD_STRENGTH` at the top of the pad (it grows with the height, `y`).
// ? 1.35 still sounded softer than VoiceMeeter's on both top corners (the top right lacked
// ? low-frequency weight, the top left felt coarser), and the owner asked for 110 to 150 % of the
// ? real effect. The bottom edge keeps 1.35: it is a fixed comb whose notches get shallow when
// ? the wet voice outgrows the dry one (test `off_the_middle_along_the_bottom_is_a_fixed_comb`).
// ? So the extra grows with the height: 1.9 at the top, a by-ear guess, tune it.
const MOD_STRENGTH_EXTRA: f32 = 0.55;

/// The wet voice's strength at height `y` (`0..=1`).
fn mod_strength(y: f32) -> f32 {
    MOD_STRENGTH + MOD_STRENGTH_EXTRA * y
}
/// How triangular the left half's oscillator is (0 = a sine). 0.3 was tried against the far
/// sidebands (`sinespread.py`) and made the level and the AM rate fit worse, so it stays a sine.
const MOD_LEFT_TRIANGLE: f32 = 0.0;
/// Where the effect starts to come in, so the bottom middle stays exactly dry and nothing
/// jumps when the dot just leaves it.
const MOD_EDGE: f32 = 0.05;

fn smooth01(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Cutoff of the low-pass the delayed voice goes through: open at the bottom edge (a plain comb),
/// closing with height (read off the band levels of noise through the real pad: at the top the
/// low frequencies come back 4 to 5 dB louder than the highs, which also hides most of the wet
/// energy from a click's peak).
const MOD_WET_HZ_BOTTOM: f32 = 20_000.0;
const MOD_WET_HZ_TOP: f32 = 3_900.0;

/// On the right half the delayed voice also has a bass boost that grows with the square of the
/// height: at the top its levels below 1 kHz are 4.5 dB over the middle line's, falling away to
/// nothing by 10 kHz. Modelled as a second low-pass at `MOD_LOW_HZ` added on top at `MOD_LOW_GAIN`.
const MOD_LOW_HZ: f32 = MOD_BASS_HZ;
// ? Measured 0.5; raised to 1.0 and then to 2.0 (x3.0 against x1.5 below 1 kHz at the top right,
// ? 6 dB more than measured) because by ear VoiceMeeter's top right is still stronger, mostly in
// ? the bass. `Intellipan::mod_bass` scales it from the pad's right-click box (0 to 4 times).
const MOD_LOW_GAIN: f32 = 2.0;

/// One-pole low-pass coefficient of the wet voice at height `y`.
fn wet_lowpass(y: f32) -> f32 {
    let hz = MOD_WET_HZ_BOTTOM * (MOD_WET_HZ_TOP / MOD_WET_HZ_BOTTOM).powf(y);
    1.0 - (-core::f32::consts::TAU * hz / SAMPLE_RATE).exp()
}

/// What the modulation stage does at one position of the pad.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ModParams {
    /// Gain of the dry voice and of the delayed one. Dry is exactly 1 and wet exactly 0 at rest.
    pub dry: f32,
    pub wet: f32,
    pub feedback: f32,
    /// Centre of the delay and how far the oscillator swings it, in milliseconds.
    pub base_ms: f32,
    pub swing_ms: f32,
    /// Speed of the triangle oscillator and the right channel's lag behind the left, in turns.
    pub hz: f32,
    pub phase_turns: f32,
    /// 0 = sine oscillator (left half), 1 = triangle (right half).
    pub triangle: f32,
    /// Coefficient of the one-pole low-pass on the delayed voice (1 = open).
    pub wet_lp: f32,
    /// How much of the delayed voice, low-passed at `MOD_LOW_HZ`, is added on top of it.
    pub wet_low: f32,
}

/// The stage's settings for the dot at `across` (`-0.5..=0.5`, 0 = middle, as VoiceMeeter's
/// `fx_x`) and `up` (`0..=1`, 0 = the bottom edge, as its `fx_y`).
pub fn mod_params(across: f32, up: f32) -> ModParams {
    let u = across.clamp(-0.5, 0.5);
    let y = up.clamp(0.0, 1.0);
    // How much of the effect is in: 0 only at the exact rest position (the bypass tests for it).
    let on = smooth01(u.abs().max(y) / MOD_EDGE);
    let left = smooth01(-u / 0.1);
    let right = smooth01(u / 0.1);

    let fade = ((y - MOD_FADE_FROM) / (1.0 - MOD_FADE_FROM)).clamp(0.0, 1.0);
    let dry_open = MOD_DRY + (MOD_DRY_TOP - MOD_DRY) * fade;
    let dry = MOD_DRY + (dry_open - MOD_DRY) * (1.0 - left);

    // ? A triangle oscillator moves the delay between the floor and the ceiling; the ceiling
    // ? rises with the height and the speed with the distance from the middle line. The bottom
    // ? edge has no sweep at all (a fixed comb).
    let half_ms = 0.5 * MOD_SWEEP_MS_PER_UP * y;
    let hz = if u >= 0.0 {
        MOD_RIGHT_HZ_PER_UNIT * u
    } else {
        MOD_LEFT_HZ_PER_UNIT * -u
    }
    .max(MOD_HZ_FLOOR);

    ModParams {
        dry: 1.0 + on * (dry - 1.0),
        // ? A click's echo peaks at 0.64 - 0.36 * up, but the wet voice is low-passed, and a
        // ? one-pole low-pass cuts a click's peak to its own coefficient: so the gain before the
        // ? filter is the peak divided by that (its steady gain at low frequencies).
        wet: on * mod_strength(y) * (MOD_WET - MOD_WET_PER_UP * y) / wet_lowpass(y),
        wet_lp: wet_lowpass(y),
        wet_low: MOD_LOW_GAIN * right * y * y,
        feedback: on * (MOD_FEEDBACK + MOD_FEEDBACK_PER_UP * y) * left,
        base_ms: MOD_D0_MS + half_ms,
        swing_ms: half_ms,
        hz,
        phase_turns: MOD_PHASE_LEFT + (MOD_PHASE_RIGHT - MOD_PHASE_LEFT) * right,
        triangle: MOD_LEFT_TRIANGLE + (1.0 - MOD_LEFT_TRIANGLE) * right,
    }
}
// !SECTION: modulation map

pub struct IntelliFx {
    bright: Ramp,
    echo: Ramp,
    /// Where the dot is on the modulation pad: across (`-0.5..=0.5`) and up (`0..=1`).
    mod_x: Ramp,
    mod_y: Ramp,
    /// Multiple of the built-in bass boost (`Intellipan::mod_bass`).
    mod_bass: Ramp,

    /// Low-pass memory of the tilt, per channel.
    tilt_lp: [f32; MAX_CHANNELS],
    tilt_a: f32,

    // ? Boxed slices, made once here: `MAX_CHANNELS` rows of one delay line each, side by side.
    // ? The block code indexes them and never grows them.
    echo_buf: Box<[f32]>,
    echo_pos: usize,
    echo_damp: [f32; MAX_CHANNELS],
    echo_damp_a: f32,
    /// The modulation's feedback low-pass: one state per channel, and its coefficient.
    mod_damp: [f32; MAX_CHANNELS],
    mod_damp_a: f32,
    /// State of the low-pass on the modulation's delayed voice, per channel.
    mod_wet: [f32; MAX_CHANNELS],
    /// A second, lower low-pass on the same voice, added on top (the right half's bass boost).
    mod_low: [f32; MAX_CHANNELS],
    /// Corner of that second low-pass in Hz (`Intellipan::mod_bass_hz`); its coefficient is
    /// worked out once per block from the end of the glide.
    mod_low_hz: Ramp,
    /// The echo buffer holds something, so it has to be wiped before the echo is used again.
    echo_dirty: bool,

    chorus_buf: Box<[f32]>,
    chorus_pos: usize,
    chorus_phase: f32,
    chorus_dirty: bool,
}

impl Default for IntelliFx {
    fn default() -> Self {
        Self::new()
    }
}

fn one_pole(hz: f32) -> f32 {
    1.0 - (-core::f32::consts::TAU * hz / SAMPLE_RATE).exp()
}

impl IntelliFx {
    pub fn new() -> Self {
        Self {
            bright: Ramp::new(0.0),
            echo: Ramp::new(0.0),
            mod_x: Ramp::new(0.0),
            mod_y: Ramp::new(0.0),
            mod_bass: Ramp::new(1.0),
            tilt_lp: [0.0; MAX_CHANNELS],
            tilt_a: one_pole(TILT_HZ),
            echo_buf: vec![0.0; ECHO_LEN * MAX_CHANNELS].into_boxed_slice(),
            echo_pos: 0,
            echo_damp: [0.0; MAX_CHANNELS],
            echo_damp_a: one_pole(ECHO_DAMP_HZ),
            mod_damp: [0.0; MAX_CHANNELS],
            mod_damp_a: one_pole(MOD_DAMP_HZ),
            mod_wet: [0.0; MAX_CHANNELS],
            mod_low: [0.0; MAX_CHANNELS],
            mod_low_hz: Ramp::new(MOD_LOW_HZ),
            echo_dirty: false,
            chorus_buf: vec![0.0; MOD_LEN * MAX_CHANNELS].into_boxed_slice(),
            chorus_pos: 0,
            chorus_phase: 0.0,
            chorus_dirty: false,
        }
    }

    /// New targets (see `Intellipan::sanitized`). The block code glides to them.
    pub fn set(&mut self, fx: Intellipan) {
        self.bright.set_target(fx.bright);
        self.echo.set_target(fx.echo);
        // ? `mod_rate` is the pad's across position, 0 to 1 with 0.5 in the middle; the map wants
        // ? it as VoiceMeeter's `fx_x`, -0.5 to 0.5. 0.5 - 0.5 is exactly 0, which the bypass needs.
        self.mod_x.set_target(fx.mod_rate - 0.5);
        self.mod_y.set_target(fx.mod_depth);
        self.mod_bass.set_target(fx.mod_bass);
        self.mod_low_hz.set_target(fx.mod_bass_hz);
    }

    /// Jump to the targets and forget all memory (a new source starts clean).
    pub fn reset(&mut self) {
        self.bright.snap();
        self.echo.snap();
        self.mod_x.snap();
        self.mod_y.snap();
        self.mod_bass.snap();
        self.mod_low_hz.snap();
        self.tilt_lp = [0.0; MAX_CHANNELS];
        self.echo_damp = [0.0; MAX_CHANNELS];
        self.mod_damp = [0.0; MAX_CHANNELS];
        self.mod_wet = [0.0; MAX_CHANNELS];
        self.mod_low = [0.0; MAX_CHANNELS];
        self.echo_buf.fill(0.0);
        self.chorus_buf.fill(0.0);
        self.echo_dirty = false;
        self.chorus_dirty = false;
    }

    /// Process one block in place. `smooth_k` is the block-rate smoothing coefficient.
    pub fn process(&mut self, buf: &mut Planar, channels: usize, frames: usize, smooth_k: f32) {
        let (b0, b1) = self.bright.advance(smooth_k);
        let (e0, e1) = self.echo.advance(smooth_k);
        let (x0, x1) = self.mod_x.advance(smooth_k);
        let (y0, y1) = self.mod_y.advance(smooth_k);
        let (bass0, bass1) = self.mod_bass.advance(smooth_k);
        let (_, low_hz) = self.mod_low_hz.advance(smooth_k);
        // ? One coefficient per block: the corner glides between blocks, which is smooth enough
        // ? for a filter this gentle, and `exp` is a few dozen cycles, once per block per strip.
        let low_a = one_pole(low_hz.clamp(MOD_BASS_HZ_MIN, MOD_BASS_HZ_MAX));
        let tilt = b0 != 0.0 || b1 != 0.0;
        let echo = e0 != 0.0 || e1 != 0.0;
        let chorus = x0 != 0.0 || x1 != 0.0 || y0 != 0.0 || y1 != 0.0;

        // A stage that has just been switched off leaves its memory behind; clear it once, so
        // switching it on again does not play what was said a minute ago.
        if !tilt {
            self.tilt_lp = [0.0; MAX_CHANNELS];
        }
        if !echo && self.echo_dirty {
            self.echo_buf.fill(0.0);
            self.echo_damp = [0.0; MAX_CHANNELS];
            self.echo_dirty = false;
        }
        if !chorus && self.chorus_dirty {
            self.chorus_buf.fill(0.0);
            self.mod_damp = [0.0; MAX_CHANNELS];
            self.mod_wet = [0.0; MAX_CHANNELS];
            self.mod_low = [0.0; MAX_CHANNELS];
            self.chorus_dirty = false;
        }
        if (!tilt && !echo && !chorus) || frames == 0 {
            return;
        }
        let inv = 1.0 / frames as f32;

        if tilt {
            let (hi0, hi1) = (db_to_lin(b0 * TILT_DB), db_to_lin(b1 * TILT_DB));
            let (dhi, a) = ((hi1 - hi0) * inv, self.tilt_a);
            for (row, lp) in buf.iter_mut().zip(self.tilt_lp.iter_mut()).take(channels) {
                let mut y = *lp;
                for (i, v) in row[..frames].iter_mut().enumerate() {
                    let hi = hi0 + dhi * (i + 1) as f32;
                    y += a * (*v - y);
                    // ? Lows by 1/hi, highs by hi: the same number of dB each way.
                    *v = y / hi + (*v - y) * hi;
                }
                *lp = flush_tiny(y);
            }
        }

        if echo {
            self.echo_dirty = true;
            let (w0, w1) = (e0 * ECHO_WET, e1 * ECHO_WET);
            let dw = (w1 - w0) * inv;
            let (a, start) = (self.echo_damp_a, self.echo_pos);
            for (c, (row, damp)) in buf
                .iter_mut()
                .zip(self.echo_damp.iter_mut())
                .take(channels)
                .enumerate()
            {
                let line = &mut self.echo_buf[c * ECHO_LEN..(c + 1) * ECHO_LEN];
                let (mut pos, mut d) = (start, *damp);
                for (i, v) in row[..frames].iter_mut().enumerate() {
                    let heard = line[pos];
                    d += a * (heard - d);
                    line[pos] = flush_tiny(*v + ECHO_FEEDBACK * d);
                    *v += heard * (w0 + dw * (i + 1) as f32);
                    pos += 1;
                    if pos == ECHO_LEN {
                        pos = 0;
                    }
                }
                *damp = flush_tiny(d);
            }
            self.echo_pos = (start + frames) % ECHO_LEN;
        }

        if chorus {
            self.chorus_dirty = true;
            // ? The settings are worked out at both ends of the block and glide between them, so
            // ? moving the dot never clicks.
            let (p0, p1) = (mod_params(x0, y0), mod_params(x1, y1));
            // ? The oscillator's phase is in turns (0..1), so a triangle needs no trigonometry.
            let step = p1.hz / SAMPLE_RATE;
            let (start, phase0) = (self.chorus_pos, self.chorus_phase);
            for (c, row) in buf.iter_mut().take(channels).enumerate() {
                let line = &mut self.chorus_buf[c * MOD_LEN..(c + 1) * MOD_LEN];
                // ? Each channel's oscillator trails the last, so a stereo voice widens instead
                // ? of moving as one (the lag is part of the measured map).
                let mut phase = phase0 + c as f32 * p1.phase_turns;
                let mut pos = start;
                for (i, v) in row[..frames].iter_mut().enumerate() {
                    let t = (i + 1) as f32 * inv;
                    let mix = |a: f32, b: f32| a + (b - a) * t;
                    // ? Sine on the left half, triangle on the right (read off the sidebands and
                    // ? the pitch track of a held tone); both start at the top of the delay.
                    let tri = 4.0 * (phase.fract() - 0.5).abs() - 1.0;
                    let sin = (core::f32::consts::TAU * phase).cos();
                    let lfo = sin + (tri - sin) * p1.triangle;
                    let delay = (mix(p0.base_ms, p1.base_ms) + mix(p0.swing_ms, p1.swing_ms) * lfo)
                        * MS_TO_SAMPLES;
                    // ? Never closer than two samples (the line is read before it is written to,
                    // ? and the cubic reads one sample past the point) and never past the
                    // ? line's end.
                    let delay = delay.clamp(2.0, (MOD_LEN - 3) as f32);
                    let at = pos as f32 + MOD_LEN as f32 - delay;
                    let (whole, frac) = (at.floor(), at.fract());
                    let i0 = whole as usize % MOD_LEN;
                    // ? Linear read. A cubic read was smoother, but by ear the real pad is
                    // ? coarser, and it keeps a click's peak higher (the probes read 10 to 40 %
                    // ? higher than the cubic gave).
                    let (y0, y1) = (line[i0], line[(i0 + 1) % MOD_LEN]);
                    let heard = y0 + (y1 - y0) * frac;
                    let dry = *v;
                    // Feedback goes back into the line through a low-pass, so each repeat is duller
                    // than the last; the output is dry plus the delayed copy through its own
                    // low-pass (closing with height).
                    self.mod_damp[c] =
                        flush_tiny(self.mod_damp[c] + self.mod_damp_a * (heard - self.mod_damp[c]));
                    line[pos] = flush_tiny(dry + mix(p0.feedback, p1.feedback) * self.mod_damp[c]);
                    // ? `flush_tiny` also turns a NaN or infinity (from hostile audio) back into
                    // ? zero, so a filter state can never stay poisoned.
                    self.mod_wet[c] = flush_tiny(
                        self.mod_wet[c] + mix(p0.wet_lp, p1.wet_lp) * (heard - self.mod_wet[c]),
                    );
                    self.mod_low[c] =
                        flush_tiny(self.mod_low[c] + low_a * (heard - self.mod_low[c]));
                    let wet = self.mod_wet[c]
                        + mix(p0.wet_low * bass0, p1.wet_low * bass1) * self.mod_low[c];
                    *v = dry * mix(p0.dry, p1.dry) + wet * mix(p0.wet, p1.wet);
                    phase += step;
                    pos += 1;
                    if pos == MOD_LEN {
                        pos = 0;
                    }
                }
            }
            self.chorus_pos = (start + frames) % MOD_LEN;
            self.chorus_phase = (phase0 + step * frames as f32).fract();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::util::pole_coeff;
    use audio_types::ENGINE_BLOCK_FRAMES as N;

    fn k() -> f32 {
        pole_coeff(5.0, N as f32)
    }

    fn sine(freq: f32, start: usize) -> Planar {
        let mut b = [[0.0; N]; MAX_CHANNELS];
        for row in b.iter_mut() {
            for (i, v) in row.iter_mut().enumerate() {
                let t = (start + i) as f32 / SAMPLE_RATE;
                *v = 0.5 * (core::f32::consts::TAU * freq * t).sin();
            }
        }
        b
    }

    fn settled(fx: Intellipan) -> IntelliFx {
        let mut p = IntelliFx::new();
        p.set(fx);
        p.reset();
        p
    }

    /// Settled gain in dB at `freq`.
    fn measured_db(fx: Intellipan, freq: f32) -> f32 {
        let mut p = settled(fx);
        let (mut out, mut inp) = (0.0, 0.0);
        for blk in 0..200 {
            let mut b = sine(freq, blk * N);
            let dry = b[0];
            p.process(&mut b, 2, N, k());
            if blk >= 100 {
                out += b[0].iter().map(|v| v * v).sum::<f32>();
                inp += dry.iter().map(|v| v * v).sum::<f32>();
            }
        }
        10.0 * (out / inp).log10()
    }

    #[test]
    fn neutral_is_a_bit_exact_bypass() {
        let mut p = IntelliFx::new();
        let mut b = sine(2500.0, 0);
        b[5][9] = -0.0;
        let want = b;
        p.process(&mut b, 8, N, k());
        assert_eq!(b, want);
        assert_eq!(b[5][9].to_bits(), (-0.0_f32).to_bits(), "not even the sign");
        // The pad at rest (middle, bottom) is the same thing, said out loud.
        p.set(Intellipan {
            mod_rate: 0.5,
            mod_depth: 0.0,
            ..Intellipan::NEUTRAL
        });
        p.process(&mut b, 8, N, k());
        assert_eq!(b, want);
    }

    #[test]
    fn off_the_middle_along_the_bottom_is_a_fixed_comb_not_a_bypass() {
        // Measured on VoiceMeeter: the dry voice plus a copy 1.98 ms later. Peaks every 504 Hz,
        // notches half way between (252 Hz, 757 Hz, ...).
        let right = Intellipan {
            mod_rate: 0.75,
            ..Intellipan::NEUTRAL
        };
        let peak = measured_db(right, 504.0);
        let notch = measured_db(right, 757.5);
        assert!(peak > 2.0, "{peak}");
        assert!(notch < -12.0, "{notch}");
        // The left half has feedback: the peaks are taller.
        let left = Intellipan {
            mod_rate: 0.25,
            ..Intellipan::NEUTRAL
        };
        assert!(measured_db(left, 504.0) > peak + 2.0);
    }

    #[test]
    fn brightness_tilts_the_tone_around_the_middle() {
        let hi = Intellipan {
            bright: 1.0,
            ..Intellipan::NEUTRAL
        };
        let lo = Intellipan {
            bright: -1.0,
            ..Intellipan::NEUTRAL
        };
        // Highs go up and lows down by about the whole tilt at the far ends.
        assert!(
            measured_db(hi, 10_000.0) > TILT_DB - 1.0,
            "{}",
            measured_db(hi, 10_000.0)
        );
        assert!(
            measured_db(hi, 60.0) < -(TILT_DB - 1.0),
            "{}",
            measured_db(hi, 60.0)
        );
        // ? The cut at 10 kHz is a little shallower than the boost: the low-pass that splits the
        // ? two is a single pole, so some of the lows (turned up) still leak into 10 kHz.
        assert!(
            measured_db(lo, 10_000.0) < -3.5,
            "{}",
            measured_db(lo, 10_000.0)
        );
        assert!(measured_db(lo, 60.0) > TILT_DB - 1.0);
        // Half way is half the tilt (in dB), and the same sign on both sides.
        let half = Intellipan {
            bright: 0.5,
            ..Intellipan::NEUTRAL
        };
        let got = measured_db(half, 10_000.0);
        assert!((got - measured_db(hi, 10_000.0) / 2.0).abs() < 0.5, "{got}");
    }

    #[test]
    fn an_impulse_comes_back_as_echoes_that_fade() {
        let mut p = settled(Intellipan {
            echo: 1.0,
            ..Intellipan::NEUTRAL
        });
        let mut heard = Vec::new();
        for blk in 0..(3 * ECHO_LEN / N + 4) {
            let mut b = [[0.0; N]; MAX_CHANNELS];
            if blk == 0 {
                b[0][0] = 1.0;
            }
            p.process(&mut b, 2, N, k());
            for (i, v) in b[0].iter().enumerate() {
                if v.abs() > 1e-4 {
                    heard.push((blk * N + i, *v));
                }
            }
        }
        // The dry click, then a repeat every ECHO_LEN samples, each one quieter.
        assert_eq!(heard[0].0, 0);
        let repeats: Vec<_> = heard.iter().filter(|(i, _)| *i > 0).collect();
        assert!(repeats.len() >= 2, "{repeats:?}");
        let first = repeats[0];
        assert!((first.0 as i64 - ECHO_LEN as i64).abs() <= 1, "{first:?}");
        assert!(first.1 > 0.5 && first.1 <= ECHO_WET + 1e-3, "{first:?}");
        let second_peak = repeats
            .iter()
            .filter(|(i, _)| *i > ECHO_LEN + 100)
            .map(|(_, v)| v.abs())
            .fold(0.0, f32::max);
        assert!(second_peak < first.1.abs(), "{second_peak} vs {first:?}");
    }

    #[test]
    fn switching_the_echo_off_wipes_it() {
        let mut p = settled(Intellipan {
            echo: 1.0,
            ..Intellipan::NEUTRAL
        });
        for blk in 0..40 {
            let mut b = sine(300.0, blk * N);
            p.process(&mut b, 2, N, k());
        }
        p.set(Intellipan::NEUTRAL);
        for _ in 0..60 {
            let mut b = [[0.0; N]; MAX_CHANNELS];
            p.process(&mut b, 2, N, k());
        }
        // Back on, with silence in: nothing old comes out.
        p.set(Intellipan {
            echo: 1.0,
            ..Intellipan::NEUTRAL
        });
        for _ in 0..(2 * ECHO_LEN / N) {
            let mut b = [[0.0; N]; MAX_CHANNELS];
            p.process(&mut b, 2, N, k());
            assert!(b[0].iter().all(|v| v.abs() < 1e-6));
        }
    }

    #[test]
    fn the_map_is_exactly_dry_at_rest_and_follows_the_measurements() {
        let rest = mod_params(0.0, 0.0);
        assert_eq!((rest.dry, rest.wet, rest.feedback), (1.0, 0.0, 0.0));
        // The bottom edge, off the middle: 0.70 dry + 0.64 wet at 1.98 ms, nothing moving; the
        // left half has feedback, the right does not.
        for across in [-0.25, -0.5, 0.25, 0.5] {
            let p = mod_params(across, 0.0);
            assert!(
                // The wet gain times the low-pass's coefficient is a click's echo size.
                (p.dry - 0.70).abs() < 1e-3
                    && (p.wet * p.wet_lp - 0.64 * MOD_STRENGTH).abs() < 1e-3,
                "{p:?}"
            );
            assert!(
                (p.base_ms - 1.98).abs() < 1e-3 && p.swing_ms == 0.0,
                "{p:?}"
            );
            assert_eq!(p.feedback > 0.4, across < 0.0, "{p:?}");
        }
        // The delay sweeps from 2 ms up to 4.5, 8.2, 14.5 and 26.9 ms at a height of 0.1, 0.25,
        // 0.5 and 1 (measured), whatever the position across.
        for (up, top) in [(0.1, 4.5), (0.25, 8.2), (0.5, 14.5), (1.0, 26.9)] {
            for across in [-0.5, -0.25, 0.0, 0.25, 0.5] {
                let p = mod_params(across, up);
                assert!((p.base_ms - p.swing_ms - 1.98).abs() < 1e-3, "{p:?}");
                assert!((p.base_ms + p.swing_ms - top).abs() < 0.6, "{up} {p:?}");
            }
        }
        // The speed depends on the distance from the middle line only: 12.7 Hz at the right
        // edge, 6.4 Hz a quarter across, 1.2 Hz at the left edge, 0.6 Hz a quarter across,
        // and never under the floor.
        for up in [0.25, 0.5, 1.0] {
            assert!((mod_params(0.5, up).hz - 12.7).abs() < 0.1);
            assert!((mod_params(0.25, up).hz - 6.35).abs() < 0.1);
            assert!((mod_params(-0.5, up).hz - 1.2).abs() < 0.05);
            assert!((mod_params(-0.25, up).hz - 0.6).abs() < 0.05);
        }
        assert!(mod_params(0.0, 0.5).hz >= MOD_HZ_FLOOR);
        // Sine oscillator on the left half, triangle on the right, the right channel trailing
        // slightly (well under the measured 0.30: that sounded too wide).
        assert_eq!(mod_params(-0.25, 0.5).triangle, 0.0);
        assert_eq!(mod_params(0.25, 0.5).triangle, 1.0);
        for a in [-0.25, 0.25] {
            let lag = mod_params(a, 0.5).phase_turns;
            assert!((0.05..=0.2).contains(&lag), "{lag}");
        }
        // The wet voice's click echo gets quieter with height: 0.64 at the bottom, 0.28 at the
        // top, 0.46 half way up (gain times the low-pass coefficient, times the strength), and
        // it is darker the higher it is. The bass boost is on the right half only.
        let echo = |a: f32, up: f32| {
            let p = mod_params(a, up);
            p.wet * p.wet_lp
        };
        assert!((echo(-0.25, 1.0) - 0.28 * mod_strength(1.0)).abs() < 1e-3);
        assert!((echo(-0.25, 0.5) - 0.46 * mod_strength(0.5)).abs() < 1e-3);
        assert!(mod_params(-0.25, 1.0).wet_lp < mod_params(-0.25, 0.5).wet_lp);
        assert_eq!(mod_params(-0.25, 1.0).wet_low, 0.0);
        assert!(mod_params(0.25, 1.0).wet_low > mod_params(0.25, 0.5).wet_low);
        // The dry voice fades near the top, except on the left half.
        assert!((mod_params(0.25, 1.0).dry - 0.20).abs() < 0.01);
        assert!((mod_params(-0.25, 1.0).dry - 0.70).abs() < 0.01);
        assert!(mod_params(0.25, 0.4).dry > 0.69);
        // Everywhere on the pad it is finite and bounded, and it never takes more than the
        // measured amount of dry or wet.
        for xi in -50..=50 {
            for yi in 0..=100 {
                let p = mod_params(xi as f32 / 100.0, yi as f32 / 100.0);
                assert!(
                    [p.dry, p.wet, p.feedback, p.base_ms, p.swing_ms, p.hz]
                        .iter()
                        .all(|v| v.is_finite())
                        && (0.19..=1.0).contains(&p.dry)
                        && p.wet * (1.0 + p.wet_low)
                            <= 1.1 * (MOD_STRENGTH + MOD_STRENGTH_EXTRA) * (1.0 + MOD_LOW_GAIN)
                                / 1.5
                        && p.feedback <= MOD_FEEDBACK + MOD_FEEDBACK_PER_UP + 1e-6
                        && p.base_ms + p.swing_ms < 40.0,
                    "{xi} {yi}: {p:?}"
                );
            }
        }
        // And the dot just leaving rest changes almost nothing.
        let near = mod_params(0.001, 0.001);
        assert!((near.dry - 1.0).abs() < 0.01 && near.wet < 0.01, "{near:?}");
        // Values outside the pad are held at its ends.
        assert_eq!(mod_params(9.0, 9.0), mod_params(0.5, 1.0));
    }

    #[test]
    fn the_modulation_adds_a_moving_copy_and_stays_bounded() {
        for (rate, depth) in [(0.25, 0.5), (0.0, 1.0), (0.75, 0.5), (1.0, 1.0), (0.5, 0.5)] {
            let mut p = settled(Intellipan {
                mod_rate: rate,
                mod_depth: depth,
                ..Intellipan::NEUTRAL
            });
            let mut peak = 0.0_f32;
            let mut differs = false;
            for blk in 0..400 {
                let mut b = sine(500.0, blk * N);
                let dry = b[0];
                p.process(&mut b, 2, N, k());
                for (a, d) in b[0].iter().zip(dry.iter()) {
                    peak = peak.max(a.abs());
                    differs |= (a - d).abs() > 0.05;
                }
                assert!(b[0].iter().chain(b[1].iter()).all(|v| v.is_finite()));
            }
            assert!(differs, "{rate} {depth}: nothing changed");
            // The input peaks at 0.5; dry plus the wet voice with its feedback's repeats add up
            // to at most dry + wet / (1 - feedback) times that.
            let m = mod_params(rate - 0.5, depth);
            assert!(
                peak <= 0.5 * (m.dry + m.wet * (1.0 + m.wet_low) / (1.0 - m.feedback)) + 1e-3,
                "{rate} {depth}: {peak}"
            );
        }
    }

    #[test]
    fn moving_the_dot_while_playing_does_not_click() {
        let mut p = settled(Intellipan {
            mod_rate: 0.25,
            mod_depth: 0.3,
            ..Intellipan::NEUTRAL
        });
        let mut last = 0.0_f32;
        let mut worst = 0.0_f32;
        for blk in 0..300 {
            // Sweep the dot all over the pad while a tone plays.
            let t = blk as f32 / 300.0;
            p.set(Intellipan {
                mod_rate: 0.5 + 0.5 * (t * 17.0).sin(),
                mod_depth: 0.5 + 0.5 * (t * 11.0).cos(),
                ..Intellipan::NEUTRAL
            });
            let mut b = sine(200.0, blk * N);
            p.process(&mut b, 2, N, k());
            for v in b[0] {
                worst = worst.max((v - last).abs());
                last = v;
            }
        }
        // A 200 Hz tone at 0.5 moves 0.013 per sample; a click is many times that. (0.2, not 0.1:
        // the right half's bass boost was raised twice and the sweep got louder, not clicking. It
        // measured 0.114 at gain 1.0 and 0.145 at 2.0.)
        assert!(worst < 0.2, "{worst}");
    }

    #[test]
    fn the_bass_tune_scales_only_the_low_end_of_the_right_half() {
        let at = |across: f32, bass: f32, hz: f32| {
            measured_db(
                Intellipan {
                    mod_rate: across,
                    mod_depth: 1.0,
                    mod_bass: bass,
                    ..Intellipan::NEUTRAL
                },
                hz,
            )
        };
        // Top right, 150 Hz: more bass is louder, none is quieter, in that order.
        let (none, normal, double, most) = (
            at(1.0, 0.0, 150.0),
            at(1.0, 1.0, 150.0),
            at(1.0, 2.0, 150.0),
            at(1.0, audio_types::MOD_BASS_MAX, 150.0),
        );
        assert!(
            none < normal && normal < double && double < most,
            "{none} {normal} {double} {most}"
        );
        assert!(
            double - normal > 1.0,
            "a visible step: {normal} -> {double}"
        );
        // ? The boost is one low-pass at 1 kHz, so it falls off slowly above it: the tune is a
        // ? "bass and low mids" control, and it still adds a few dB at 8 kHz. Measured at the top
        // ? right (dB, for 0, 1, 2, 3 and 4 times):
        // ?   150 Hz  2.5  11.9  16.3  19.2  21.4
        // ?   8 kHz  -2.1   2.3   5.5   7.8   9.6
        assert!(
            at(1.0, 4.0, 150.0) - at(1.0, 0.0, 150.0)
                > at(1.0, 4.0, 8_000.0) - at(1.0, 0.0, 8_000.0),
            "the tune lifts the bass more than the treble"
        );
        // The left half has no bass boost at all, so the tune cannot change it.
        assert!((at(0.0, 0.0, 150.0) - at(0.0, 4.0, 150.0)).abs() < 1e-3);
    }

    #[test]
    fn the_bass_corner_moves_the_boost_down_the_spectrum() {
        let at = |hz_corner: f32, hz: f32| {
            measured_db(
                Intellipan {
                    mod_rate: 1.0,
                    mod_depth: 1.0,
                    mod_bass_hz: hz_corner,
                    ..Intellipan::NEUTRAL
                },
                hz,
            )
        };
        // A lower corner keeps the boost on the low tones and takes it off the mids.
        assert!(at(200.0, 1_500.0) < at(1_000.0, 1_500.0) - 1.0);
        assert!(at(200.0, 1_500.0) < at(4_000.0, 1_500.0) - 2.0);
        // Far below the corner nothing changes, whatever the corner is.
        assert!((at(200.0, 60.0) - at(1_000.0, 60.0)).abs() < 1.0);
    }

    #[test]
    fn going_back_to_neutral_ends_in_the_exact_bypass() {
        let loud = Intellipan {
            bright: 1.0,
            echo: 1.0,
            mod_rate: 1.0,
            mod_depth: 1.0,
            mod_bass: 1.0,
            mod_bass_hz: MOD_BASS_HZ,
        };
        let mut p = settled(loud);
        for blk in 0..50 {
            let mut b = sine(900.0, blk * N);
            p.process(&mut b, 2, N, k());
        }
        p.set(Intellipan::NEUTRAL);
        for _ in 0..80 {
            let mut b = sine(900.0, 0);
            p.process(&mut b, 2, N, k());
        }
        let mut b = sine(900.0, 0);
        let want = b;
        p.process(&mut b, 8, N, k());
        assert_eq!(b, want);
    }
}
