//! Allocation-free DSP building blocks used by the RT mixer.
//!
//! * Everything here works on planar blocks (`Planar`) and fixed-size state, so it is
//!   safe to call from `process_block` (CLAUDE.md law 1).

use audio_types::{ENGINE_BLOCK_FRAMES, MAX_CHANNELS};

pub mod biquad;
pub mod depth;
pub mod dynamics;
mod eq_control;
pub mod intellipan;
pub mod smooth;
pub mod util;

/// One channel of one engine block.
pub type Block = [f32; ENGINE_BLOCK_FRAMES];
/// `MAX_CHANNELS` planar channels. Only the first `channels` rows carry signal.
// ? Planar (one array per channel) makes every per-channel DSP loop a plain slice loop
// ? that the compiler can auto-vectorize. The port rings are interleaved because a FIFO
// ? has to carry frames in order; we (de)interleave exactly once at the edges.
pub type Planar = [Block; MAX_CHANNELS];

/// A zeroed planar block (a `static`, so every use shares one address and no copy is made).
pub static SILENT: Planar = [[0.0; ENGINE_BLOCK_FRAMES]; MAX_CHANNELS];

/// The Mono button: `Mono` puts (L + R) / 2 on both of the first two channels, `Swap` trades
/// them, `Stereo` does nothing. Channels beyond the second, and blocks of fewer than two
/// channels, are left alone.
// ? `split_at_mut` is how Rust lets us hold the left and right rows as two `&mut` at once: they
// ? are different elements of the same array, and the borrow checker cannot see that unless the
// ? array is cut in two first. No unsafe is needed.
pub fn apply_mode(
    buf: &mut Planar,
    channels: usize,
    frames: usize,
    mode: audio_types::ChannelMode,
) {
    use audio_types::ChannelMode;
    if channels < 2 || mode == ChannelMode::Stereo {
        return;
    }
    let (first, rest) = buf.split_at_mut(1);
    let (l, r) = (&mut first[0][..frames], &mut rest[0][..frames]);
    match mode {
        ChannelMode::Stereo => {}
        ChannelMode::Mono => {
            for (a, b) in l.iter_mut().zip(r.iter_mut()) {
                let m = 0.5 * (*a + *b);
                *a = m;
                *b = m;
            }
        }
        ChannelMode::Swap => l.swap_with_slice(r),
    }
}

/// Frames a change of channel mode is spread over (5.3 ms at 48 kHz).
pub const MODE_RAMP_FRAMES: usize = 256;

/// The Mono button's state with a short cross-fade, so changing the mode never clicks.
///
/// While a change is under way the block is made twice (the old mode and the new one) and the
/// two are mixed with a rising weight. Outside a change it is exactly `apply_mode`.
pub struct ModeSwitch {
    mode: audio_types::ChannelMode,
    from: audio_types::ChannelMode,
    // * Frames of the cross-fade still to play; 0 = settled on `mode`.
    left: usize,
}

impl ModeSwitch {
    pub const fn new() -> Self {
        Self {
            mode: audio_types::ChannelMode::Stereo,
            from: audio_types::ChannelMode::Stereo,
            left: 0,
        }
    }

    /// Asks for a mode; the fade starts at the next block. No allocation, safe from the RT thread.
    pub fn set(&mut self, mode: audio_types::ChannelMode) {
        if mode != self.mode {
            self.from = self.mode;
            self.mode = mode;
            self.left = MODE_RAMP_FRAMES;
        }
    }

    pub fn mode(&self) -> audio_types::ChannelMode {
        self.mode
    }

    pub fn process(&mut self, buf: &mut Planar, channels: usize, frames: usize) {
        if self.left == 0 {
            apply_mode(buf, channels, frames, self.mode);
            return;
        }
        // ? `Planar` is a plain array of arrays and `Copy`, so this copy lives on the stack: no heap.
        let mut old = *buf;
        apply_mode(&mut old, channels, frames, self.from);
        apply_mode(buf, channels, frames, self.mode);
        for f in 0..frames {
            let w = 1.0 - self.left as f32 / MODE_RAMP_FRAMES as f32;
            for c in 0..channels.min(2) {
                buf[c][f] = old[c][f] * (1.0 - w) + buf[c][f] * w;
            }
            self.left = self.left.saturating_sub(1);
        }
    }
}

impl Default for ModeSwitch {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod mode_tests {
    use super::*;
    use audio_types::ChannelMode;

    fn block() -> Planar {
        let mut b = SILENT;
        b[0][..4].copy_from_slice(&[1.0, 0.5, 0.0, -1.0]);
        b[1][..4].copy_from_slice(&[0.0, 0.5, 1.0, 1.0]);
        b[2][..4].copy_from_slice(&[7.0; 4]);
        b
    }

    #[test]
    fn stereo_is_a_bit_exact_bypass() {
        let (mut b, want) = (block(), block());
        apply_mode(&mut b, 2, 4, ChannelMode::Stereo);
        assert_eq!(b, want);
    }

    #[test]
    fn mono_puts_the_average_on_both_channels_and_leaves_the_third_alone() {
        let mut b = block();
        apply_mode(&mut b, 3, 4, ChannelMode::Mono);
        assert_eq!(b[0][..4], [0.5, 0.5, 0.5, 0.0]);
        assert_eq!(b[1][..4], b[0][..4]);
        assert_eq!(b[2][..4], [7.0; 4]);
    }

    #[test]
    fn swap_trades_left_and_right_and_twice_is_the_original() {
        let (mut b, orig) = (block(), block());
        apply_mode(&mut b, 2, 4, ChannelMode::Swap);
        assert_eq!(b[0][..4], orig[1][..4]);
        assert_eq!(b[1][..4], orig[0][..4]);
        apply_mode(&mut b, 2, 4, ChannelMode::Swap);
        assert_eq!(b, orig);
    }

    #[test]
    fn a_change_of_mode_fades_in_over_the_ramp_and_never_jumps() {
        // A constant left channel with a silent right one: Swap moves it across.
        let mut sw = ModeSwitch::new();
        sw.set(ChannelMode::Swap);
        let mut out_l = Vec::new();
        for _ in 0..(MODE_RAMP_FRAMES / 64 + 1) {
            let mut b = SILENT;
            b[0][..64].fill(1.0);
            sw.process(&mut b, 2, 64);
            out_l.extend_from_slice(&b[0][..64]);
        }
        assert!(
            out_l[0] > 0.99,
            "starts where the old mode was: {}",
            out_l[0]
        );
        assert!(*out_l.last().unwrap() < 1e-6, "ends fully swapped");
        let biggest_step = out_l
            .windows(2)
            .map(|w| (w[1] - w[0]).abs())
            .fold(0.0, f32::max);
        assert!(biggest_step < 0.01, "no step: {biggest_step}");
        // Settled: exactly the plain swap.
        let mut b = block();
        let want = {
            let mut w = block();
            apply_mode(&mut w, 2, 4, ChannelMode::Swap);
            w
        };
        sw.process(&mut b, 2, 4);
        assert_eq!(b, want);
    }

    #[test]
    fn one_channel_has_nothing_to_do() {
        let (mut b, want) = (block(), block());
        apply_mode(&mut b, 1, 4, ChannelMode::Mono);
        assert_eq!(b, want);
    }
}
