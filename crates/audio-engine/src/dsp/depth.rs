//! "Depth" of the position pad: a source placed farther away gets quieter and duller.
//!
//! * `depth = 0` is a **bit-exact bypass**: the samples are not touched at all.
//! * Otherwise: gain `DEPTH_GAIN_DB * depth`, plus a one-pole low-pass whose cutoff slides from
//!   `DEPTH_NEAR_HZ` towards `DEPTH_FAR_HZ` on a log scale.
//! * Changes are smoothed like pan and gain: the amount steps once per block, and both the gain
//!   and the filter coefficient ramp linearly across the block.

use super::Planar;
use super::smooth::Ramp;
use super::util::{SAMPLE_RATE, db_to_lin, flush_tiny};
use audio_types::MAX_CHANNELS;

/// Level at `depth = 1`.
pub const DEPTH_GAIN_DB: f32 = -12.0;
/// Low-pass cutoff just beyond `depth = 0`.
pub const DEPTH_NEAR_HZ: f32 = 20_000.0;
/// Low-pass cutoff at `depth = 1`.
pub const DEPTH_FAR_HZ: f32 = 2_500.0;

/// `(low-pass coefficient, linear gain)` for a depth in `0..=1`.
// ? Exactly 0 maps to "coefficient 1, gain 1", which is a pass-through. A ramp that starts or
// ? ends there therefore meets the bypass without a step.
fn shape(depth: f32) -> (f32, f32) {
    if depth <= 0.0 {
        return (1.0, 1.0);
    }
    let cutoff = DEPTH_NEAR_HZ * (DEPTH_FAR_HZ / DEPTH_NEAR_HZ).powf(depth);
    let coeff = 1.0 - (-core::f32::consts::TAU * cutoff / SAMPLE_RATE).exp();
    (coeff, db_to_lin(DEPTH_GAIN_DB * depth))
}

#[derive(Clone, Copy, Debug)]
pub struct Depth {
    amount: Ramp,
    /// Filter coefficient and gain that belong to `amount`'s current value.
    // ? Cached so a resting strip needs no `powf`/`exp` per block.
    coeff: f32,
    gain: f32,
    state: [f32; MAX_CHANNELS],
}

impl Default for Depth {
    fn default() -> Self {
        Self::new()
    }
}

impl Depth {
    pub const fn new() -> Self {
        Self {
            amount: Ramp::new(0.0),
            coeff: 1.0,
            gain: 1.0,
            state: [0.0; MAX_CHANNELS],
        }
    }

    /// New target in `0..=1` (see `params::sanitize_depth`).
    pub fn set(&mut self, depth: f32) {
        self.amount.set_target(depth);
    }

    /// Jump to the target and forget the filter memory (a new source starts clean).
    pub fn reset(&mut self) {
        self.amount.snap();
        (self.coeff, self.gain) = shape(self.amount.current());
        self.state = [0.0; MAX_CHANNELS];
    }

    /// Process one block in place. `smooth_k` is the block-rate smoothing coefficient.
    pub fn process(&mut self, buf: &mut Planar, channels: usize, frames: usize, smooth_k: f32) {
        let (d0, d1) = self.amount.advance(smooth_k);
        if (d0 == 0.0 && d1 == 0.0) || frames == 0 {
            return;
        }
        let (a0, g0) = (self.coeff, self.gain);
        let (a1, g1) = if d1 == d0 { (a0, g0) } else { shape(d1) };
        (self.coeff, self.gain) = (a1, g1);

        let inv = 1.0 / frames as f32;
        let (da, dg) = ((a1 - a0) * inv, (g1 - g0) * inv);
        for (row, state) in buf.iter_mut().zip(self.state.iter_mut()).take(channels) {
            let mut y = *state;
            for (i, v) in row[..frames].iter_mut().enumerate() {
                let t = (i + 1) as f32;
                y += (a0 + da * t) * (*v - y);
                *v = y * (g0 + dg * t);
            }
            *state = flush_tiny(y);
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

    /// Settled gain in dB at `freq` through a `Depth` resting at `depth`.
    fn measured_db(depth: f32, freq: f32) -> f32 {
        let mut d = Depth::new();
        d.set(depth);
        d.reset();
        let (mut out, mut inp) = (0.0, 0.0);
        for blk in 0..150 {
            let mut b = sine(freq, blk * N);
            let dry = b[0];
            d.process(&mut b, 2, N, k());
            if blk >= 75 {
                out += b[0].iter().map(|v| v * v).sum::<f32>();
                inp += dry.iter().map(|v| v * v).sum::<f32>();
            }
        }
        10.0 * (out / inp).log10()
    }

    /// Analytic response of `y += a (x - y)`.
    fn one_pole_db(a: f32, freq: f32) -> f32 {
        let w = core::f32::consts::TAU * freq / SAMPLE_RATE;
        let b = 1.0 - a;
        20.0 * (a / (1.0 + b * b - 2.0 * b * w.cos()).sqrt()).log10()
    }

    #[test]
    fn zero_is_a_bit_exact_bypass() {
        let mut d = Depth::new();
        let mut b = sine(5000.0, 0);
        b[3][7] = -0.0;
        let want = b;
        d.process(&mut b, 8, N, k());
        assert_eq!(b, want);
        assert_eq!(b[3][7].to_bits(), (-0.0_f32).to_bits(), "not even the sign");
    }

    #[test]
    fn far_is_quieter_and_duller() {
        // Low frequencies get the plain gain, high ones lose more to the low-pass.
        assert!((measured_db(1.0, 50.0) - DEPTH_GAIN_DB).abs() < 0.05);
        assert!((measured_db(0.5, 50.0) - DEPTH_GAIN_DB / 2.0).abs() < 0.05);
        for depth in [0.25, 0.5, 1.0] {
            let cutoff = DEPTH_NEAR_HZ * (DEPTH_FAR_HZ / DEPTH_NEAR_HZ).powf(depth);
            let a = 1.0 - (-core::f32::consts::TAU * cutoff / SAMPLE_RATE).exp();
            for f in [1000.0, 8000.0] {
                let want = DEPTH_GAIN_DB * depth + one_pole_db(a, f);
                let got = measured_db(depth, f);
                assert!(
                    (got - want).abs() < 0.1,
                    "depth {depth} @ {f}: {got} {want}"
                );
            }
        }
        assert!(measured_db(1.0, 10_000.0) < measured_db(1.0, 100.0) - 9.0);
    }

    #[test]
    fn moving_in_and_out_has_no_steps_and_ends_in_bypass() {
        // DC makes the gain trajectory directly visible.
        let dc = [[0.5; N]; MAX_CHANNELS];
        let mut d = Depth::new();
        // The strip has been running at depth 0, then the pad is dragged to the far end.
        d.set(1.0);
        let mut last = 0.5_f32;
        let mut worst = 0.0_f32;
        for blk in 0..40 {
            if blk == 20 {
                d.set(0.0);
            }
            let mut b = dc;
            d.process(&mut b, 1, N, k());
            for &v in &b[0] {
                worst = worst.max((v - last).abs());
                last = v;
            }
        }
        // A hard switch would be a step of 0.375.
        assert!(worst < 0.005, "step of {worst}");
        for _ in 0..40 {
            d.process(&mut dc.clone(), 1, N, k());
        }
        let mut b = sine(3000.0, 0);
        let want = b;
        d.process(&mut b, 8, N, k());
        assert_eq!(b, want, "back at 0 the bypass is exact again");
    }

    #[test]
    fn reset_jumps_to_the_target_with_clean_memory() {
        let mut d = Depth::new();
        d.set(1.0);
        d.reset();
        let mut b = [[0.0; N]; MAX_CHANNELS];
        d.process(&mut b, 2, N, k());
        assert_eq!(b, [[0.0; N]; MAX_CHANNELS], "no leftover tail");
    }
}
