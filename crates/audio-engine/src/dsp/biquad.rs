//! The audio-rate side of the strip/bus EQ (PLAN.md §7): up to `EQ_BANDS` RBJ biquads in
//! series per channel. Parameter smoothing and the dynamic bands are in `eq_control`; the
//! coefficient design is in `audio_types::eq` (the UI draws its curves with the same code).
//!
//! * Only bands that are in the chain cost CPU: enabled and audible, or still fading out.
//! * Active bands are cascaded in groups of up to `GROUP`, each group a fully unrolled kernel.

use super::Planar;
use super::eq_control::{EQ_STEP, EqControl, StepK, bits};
use super::util::flush_tiny;
pub use audio_types::eq::Coeffs;
use audio_types::{ENGINE_BLOCK_FRAMES, EQ_BANDS, EqBand, MAX_CHANNELS};

/// Bands per kernel pass.
const GROUP: usize = 3;
/// Filter state below this is inaudible (-70 dBFS): a faded-out band may leave the chain.
// ? Was 1e-4 (-80 dBFS). A faded high-Q bass band fed pure DC keeps a rounding-noise offset a
// ? little above 1e-4 forever (NOTES U22); leaving at -70 dBFS drops at most that much state, a
// ? step far below anything audible, and needs no reset logic.
const RING_FLOOR: f32 = 3.0e-4;

// SECTION: Filter state
/// Transposed direct-form II state (best numerics for f32).
#[derive(Clone, Copy, Debug, Default)]
pub struct State {
    pub(super) z1: f32,
    pub(super) z2: f32,
}

#[inline(always)]
fn tick(c: &Coeffs, s: &mut State, x: f32) -> f32 {
    let y = c.b0 * x + s.z1;
    // ? Parenthesised so the loop-carried dependency (through `y`) is as short as possible.
    s.z1 = (c.b1 * x + s.z2) - c.a1 * y;
    s.z2 = c.b2 * x - c.a2 * y;
    y
}

#[inline]
pub(super) fn flush_state(s: State) -> State {
    State {
        z1: flush_tiny(s.z1),
        z2: flush_tiny(s.z2),
    }
}
// !SECTION: Filter state

// SECTION: EQ chain
/// `EQ_BANDS` slots in series, one independent state per channel.
#[derive(Clone, Debug)]
pub struct EqChain {
    coeffs: [Coeffs; EQ_BANDS],
    /// The slots that are in the chain, in slot order; the first `n_active` entries count.
    active: [u8; EQ_BANDS],
    n_active: usize,
    // * Indexed [channel][slot] (not by position in the active list) so enabling one band
    // * never swaps the state of another.
    state: [[State; EQ_BANDS]; MAX_CHANNELS],
    // ? Boxed so the control data (touched only while something moves) does not sit between
    // ? the hot coefficients and states of neighbouring strips. Allocated once, in `new`.
    ctl: Box<EqControl>,
}

impl Default for EqChain {
    fn default() -> Self {
        Self::new()
    }
}

impl EqChain {
    /// !! Allocates: call on the control thread only.
    pub fn new() -> Self {
        Self {
            coeffs: [Coeffs::IDENTITY; EQ_BANDS],
            active: [0; EQ_BANDS],
            n_active: 0,
            state: [[State::default(); EQ_BANDS]; MAX_CHANNELS],
            ctl: Box::new(EqControl::new()),
        }
    }

    /// New settings for one slot. The values glide there while audio is processed, so tweaking
    /// a knob never clicks. `band` must hold finite values (see `params::sanitize_band`).
    pub fn set_band(&mut self, slot: usize, band: EqBand) {
        if slot >= EQ_BANDS {
            return;
        }
        let clear = self.ctl.set_band(slot, band, &mut self.coeffs);
        self.apply_control(clear);
    }

    pub fn set_bands(&mut self, bands: &[EqBand; EQ_BANDS]) {
        for (slot, band) in bands.iter().enumerate() {
            self.set_band(slot, *band);
        }
    }

    pub fn is_bypassed(&self) -> bool {
        self.n_active == 0
    }

    /// How many bands are being filtered right now.
    pub fn active_bands(&self) -> usize {
        self.n_active
    }

    /// The gain slot `slot` applies right now (static plus dynamic), in dB.
    pub fn effective_gain_db(&self, slot: usize) -> f32 {
        self.ctl.effective_gain_db(slot)
    }

    /// Jump to the current settings and forget the detector envelopes. For chains that are not
    /// being heard, so they do not glide from stale values when they are.
    pub fn settle(&mut self) {
        if self.ctl.needs_steps() {
            let clear = self.ctl.settle(&mut self.coeffs);
            self.apply_control(clear);
        }
    }

    /// `settle` plus clearing all filter state (a new source starts clean).
    pub fn reset(&mut self) {
        self.settle();
        self.clear_channels_from(0);
    }

    /// Clear the filter memory of channels `first..`: they are about to carry audio again and
    /// must not ring with whatever they last held.
    pub fn clear_channels_from(&mut self, first: usize) {
        for channel in self.state.iter_mut().skip(first) {
            *channel = [State::default(); EQ_BANDS];
        }
        self.ctl.clear_detectors_from(first);
    }

    /// After the control side changed something: clear the states it asks for and rebuild the
    /// list of active slots.
    fn apply_control(&mut self, clear: u16) {
        for slot in bits(clear) {
            for channel in self.state.iter_mut() {
                channel[slot] = State::default();
            }
        }
        self.n_active = 0;
        for slot in bits(self.ctl.in_chain()) {
            self.active[self.n_active] = slot as u8;
            self.n_active += 1;
        }
    }

    /// One control step. `buf[start..end]` must not be filtered yet (detectors listen to it).
    fn control_step(&mut self, buf: &Planar, channels: usize, start: usize, end: usize, k: &StepK) {
        let mut ringing = 0_u16;
        for slot in bits(self.ctl.leaving()) {
            let loud = |s: &State| s.z1.abs() > RING_FLOOR || s.z2.abs() > RING_FLOOR;
            if self.state[..channels].iter().any(|c| loud(&c[slot])) {
                ringing |= 1 << slot;
            }
        }
        let clear = self
            .ctl
            .step(&mut self.coeffs, buf, channels, start, end, k, ringing);
        self.apply_control(clear);
    }

    pub fn process(&mut self, buf: &mut Planar, channels: usize, frames: usize) {
        let channels = channels.min(MAX_CHANNELS);
        let frames = frames.min(ENGINE_BLOCK_FRAMES);
        if !self.ctl.needs_steps() {
            self.filter(buf, channels, 0, frames);
            return;
        }
        // Something is moving: update the coefficients every `EQ_STEP` samples.
        let full = StepK::new(EQ_STEP);
        let mut start = 0;
        while start < frames {
            let end = (start + EQ_STEP).min(frames);
            let k = full.for_len(end - start);
            self.control_step(buf, channels, start, end, &k);
            self.filter(buf, channels, start, end);
            start = end;
        }
    }

    /// Run the active bands over `[start, end)` with the current coefficients.
    fn filter(&mut self, buf: &mut Planar, channels: usize, start: usize, end: usize) {
        let mut first = 0;
        while first < self.n_active {
            match self.n_active - first {
                1 => self.run::<1>(first, buf, channels, start, end),
                2 => self.run::<2>(first, buf, channels, start, end),
                _ => self.run::<GROUP>(first, buf, channels, start, end),
            }
            first += GROUP;
        }
    }

    // ? `B` is the number of bands in this group. A const generic lets the compiler fully unroll
    // ? the band loop, so the per-sample code is straight-line arithmetic with no branches.
    // ? Channels are processed in pairs inside ONE loop: a biquad is a recursive filter (each
    // ? sample waits for the previous one), so two independent channels in the same loop
    // ? fill the CPU's idle execution slots instead of running one after another.
    fn run<const B: usize>(
        &mut self,
        first: usize,
        buf: &mut Planar,
        channels: usize,
        start: usize,
        end: usize,
    ) {
        let idx: [usize; B] = core::array::from_fn(|k| usize::from(self.active[first + k]));
        let coef: [Coeffs; B] = core::array::from_fn(|k| self.coeffs[idx[k]]);
        let mut c = 0;
        while c + 1 < channels {
            // ? `split_at_mut` hands out two non-overlapping `&mut` rows at once; the borrow
            // ? checker would reject two `&mut buf[..]` borrows taken the normal way.
            let (head, tail) = buf.split_at_mut(c + 1);
            let l = &mut head[c][start..end];
            let r = &mut tail[0][start..end];
            let mut sl: [State; B] = core::array::from_fn(|k| self.state[c][idx[k]]);
            let mut sr: [State; B] = core::array::from_fn(|k| self.state[c + 1][idx[k]]);
            for (xl, xr) in l.iter_mut().zip(r.iter_mut()) {
                let mut vl = *xl;
                let mut vr = *xr;
                for k in 0..B {
                    vl = tick(&coef[k], &mut sl[k], vl);
                    vr = tick(&coef[k], &mut sr[k], vr);
                }
                *xl = vl;
                *xr = vr;
            }
            for k in 0..B {
                self.state[c][idx[k]] = flush_state(sl[k]);
                self.state[c + 1][idx[k]] = flush_state(sr[k]);
            }
            c += 2;
        }
        if c < channels {
            let x = &mut buf[c][start..end];
            let mut s: [State; B] = core::array::from_fn(|k| self.state[c][idx[k]]);
            for v in x.iter_mut() {
                let mut y = *v;
                for k in 0..B {
                    y = tick(&coef[k], &mut s[k], y);
                }
                *v = y;
            }
            for k in 0..B {
                self.state[c][idx[k]] = flush_state(s[k]);
            }
        }
    }
}
// !SECTION: EQ chain

// SECTION: Four stereo chains at once (8 SIMD lanes)
// ? Why this exists: one biquad is a *recursive* filter (each sample waits for the previous
// ? one), so a single stereo chain mostly stalls the CPU. Running 4 independent stereo chains
// ? (= 8 channels) in lockstep fills those stalls, and the compiler turns the 8-wide
// ? element-wise loops into SSE instructions. Measured on the 32-chain A/B bench:
// ? ~27 µs for 32 single chains -> ~9 µs through this kernel (3x).
// ? No `unsafe` and no CPU-specific intrinsics: plain `[f32; 8]` loops, which also become NEON
// ? on ARM (Android). A hand-written 4-lane struct was tried first and was 17 % SLOWER than
// ? the single chains, because LLVM's SLP pass mangled it. Always measure these.

/// Lanes per quad kernel: 4 members x (L, R).
pub const QUAD_LANES: usize = 8;
/// The lane-major scratch the quad kernel transposes into: one `[f32; 8]` per frame.
pub type QuadLanes = [[f32; QUAD_LANES]; ENGINE_BLOCK_FRAMES];

/// One band's coefficients for all 8 lanes. Lane = `member * 2 + channel`.
#[derive(Clone, Copy)]
struct LaneCoeffs {
    b0: [f32; QUAD_LANES],
    b1: [f32; QUAD_LANES],
    b2: [f32; QUAD_LANES],
    a1: [f32; QUAD_LANES],
    a2: [f32; QUAD_LANES],
}

impl LaneCoeffs {
    // ? y = 1·x + z1; z1' = (0·x + z2) - 0·y; z2' = 0·x - 0·y. With zero state that is EXACTLY
    // ? `y = x` forever, so a lane with no band (or no strip) passes through unchanged.
    const IDENTITY: Self = Self {
        b0: [1.0; QUAD_LANES],
        b1: [0.0; QUAD_LANES],
        b2: [0.0; QUAD_LANES],
        a1: [0.0; QUAD_LANES],
        a2: [0.0; QUAD_LANES],
    };

    fn set_member(&mut self, member: usize, c: &Coeffs) {
        for lane in [member * 2, member * 2 + 1] {
            self.b0[lane] = c.b0;
            self.b1[lane] = c.b1;
            self.b2[lane] = c.b2;
            self.a1[lane] = c.a1;
            self.a2[lane] = c.a2;
        }
    }
}

#[derive(Clone, Copy)]
struct LaneState {
    z1: [f32; QUAD_LANES],
    z2: [f32; QUAD_LANES],
}

impl EqChain {
    /// Run the EQ of up to four strips (or buses) in one go.
    ///
    /// * `present[m]` says whether member `m` exists this block (`false` = skip it entirely).
    /// * Members that are present, stereo and not bypassed share the 8-lane kernel (when at
    ///   least two qualify; a lone member is faster through the single path).
    /// * Everything else (mono, 3..8 channels, bypassed) takes the ordinary path.
    ///
    /// The result is **bit-identical** to calling `process` on each member (the tests check
    /// `==`), so callers never need to care which path ran.
    pub fn process_quad(
        eqs: [&mut Self; 4],
        bufs: [&mut Planar; 4],
        channels: [usize; 4],
        present: [bool; 4],
        lanes: &mut QuadLanes,
        frames: usize,
    ) {
        let mut eqs = eqs;
        let mut bufs = bufs;
        let frames = frames.min(ENGINE_BLOCK_FRAMES);
        let channels = channels.map(|c| c.min(MAX_CHANNELS));

        // One member with something moving puts the whole quad on `EQ_STEP` sized steps.
        let stepping = (0..4).any(|m| present[m] && eqs[m].ctl.needs_steps());
        let step = if stepping { EQ_STEP } else { frames };
        let full = stepping.then(|| StepK::new(EQ_STEP));
        let mut start = 0;
        while start < frames {
            let end = (start + step).min(frames);
            if let Some(full) = full {
                let k = full.for_len(end - start);
                for m in 0..4 {
                    if present[m] && eqs[m].ctl.needs_steps() {
                        eqs[m].control_step(bufs[m], channels[m], start, end, &k);
                    }
                }
            }
            filter_quad(&mut eqs, &mut bufs, channels, present, lanes, start, end);
            start = end;
        }
    }
}

fn filter_quad(
    eqs: &mut [&mut EqChain; 4],
    bufs: &mut [&mut Planar; 4],
    channels: [usize; 4],
    present: [bool; 4],
    lanes: &mut QuadLanes,
    start: usize,
    end: usize,
) {
    let mut fast = [false; 4];
    let (mut n_fast, mut bands) = (0, 0);
    for m in 0..4 {
        if present[m] && channels[m] == 2 && eqs[m].n_active > 0 {
            fast[m] = true;
            n_fast += 1;
            bands = bands.max(eqs[m].n_active);
        }
    }

    let use_kernel = n_fast >= 2;
    for m in 0..4 {
        if present[m] && !(use_kernel && fast[m]) {
            eqs[m].filter(bufs[m], channels[m], start, end);
        }
    }
    if !use_kernel {
        return;
    }
    let lanes = &mut lanes[..end - start];

    // 1) Transpose to lane-major. No recursion in this loop, so LLVM vectorises it.
    //    ? Members that are absent or not on the fast path are read too (stale but finite
    //    ? audio) and simply never written back; lanes don't interact.
    {
        let [b0, b1, b2, b3] = &*bufs;
        let r: [&[f32]; QUAD_LANES] = [
            &b0[0][start..end],
            &b0[1][start..end],
            &b1[0][start..end],
            &b1[1][start..end],
            &b2[0][start..end],
            &b2[1][start..end],
            &b3[0][start..end],
            &b3[1][start..end],
        ];
        for (i, lane) in lanes.iter_mut().enumerate() {
            *lane = [
                r[0][i], r[1][i], r[2][i], r[3][i], r[4][i], r[5][i], r[6][i], r[7][i],
            ];
        }
    }

    // 2) The filters, one group of bands after the other, all in lane-major form.
    let mut first = 0;
    while first < bands {
        match bands - first {
            1 => lane_group::<1>(eqs, fast, first, lanes),
            2 => lane_group::<2>(eqs, fast, first, lanes),
            _ => lane_group::<GROUP>(eqs, fast, first, lanes),
        }
        first += GROUP;
    }

    // 3) Transpose back, fast members only.
    for m in 0..4 {
        if !fast[m] {
            continue;
        }
        let (left, right) = bufs[m].split_at_mut(1);
        let (l, r) = (&mut left[0][start..end], &mut right[0][start..end]);
        for (i, lane) in lanes.iter().enumerate() {
            l[i] = lane[m * 2];
            r[i] = lane[m * 2 + 1];
        }
    }
}

// ? `B` = bands in this group of the member that has the most. A member with fewer keeps the
// ? identity coefficients for the rest, which pass the signal through exactly.
fn lane_group<const B: usize>(
    eqs: &mut [&mut EqChain; 4],
    fast: [bool; 4],
    first: usize,
    lanes: &mut [[f32; QUAD_LANES]],
) {
    // Gather coefficients and filter state for every fast member.
    let mut co = [LaneCoeffs::IDENTITY; B];
    let mut st = [LaneState {
        z1: [0.0; QUAD_LANES],
        z2: [0.0; QUAD_LANES],
    }; B];
    for m in 0..4 {
        if !fast[m] {
            continue;
        }
        for k in 0..B {
            if first + k >= eqs[m].n_active {
                break;
            }
            let slot = usize::from(eqs[m].active[first + k]);
            co[k].set_member(m, &eqs[m].coeffs[slot]);
            for ch in 0..2 {
                st[k].z1[m * 2 + ch] = eqs[m].state[ch][slot].z1;
                st[k].z2[m * 2 + ch] = eqs[m].state[ch][slot].z2;
            }
        }
    }

    // The recursive filter: every statement is an independent element-wise loop over the
    // 8 lanes, in exactly the arithmetic order of the single-chain `tick`.
    for lane in lanes.iter_mut() {
        let mut v = *lane;
        for k in 0..B {
            let c = &co[k];
            let s = &mut st[k];
            let mut y = [0.0_f32; QUAD_LANES];
            for l in 0..QUAD_LANES {
                y[l] = c.b0[l] * v[l] + s.z1[l];
            }
            for l in 0..QUAD_LANES {
                s.z1[l] = (c.b1[l] * v[l] + s.z2[l]) - c.a1[l] * y[l];
            }
            for l in 0..QUAD_LANES {
                s.z2[l] = c.b2[l] * v[l] - c.a2[l] * y[l];
            }
            v = y;
        }
        *lane = v;
    }

    for m in 0..4 {
        if !fast[m] {
            continue;
        }
        for (k, band) in st.iter().enumerate() {
            if first + k >= eqs[m].n_active {
                break;
            }
            let slot = usize::from(eqs[m].active[first + k]);
            for ch in 0..2 {
                eqs[m].state[ch][slot] = flush_state(State {
                    z1: band.z1[m * 2 + ch],
                    z2: band.z2[m * 2 + ch],
                });
            }
        }
    }
}
// !SECTION: Four stereo chains at once (8 SIMD lanes)

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::util::SAMPLE_RATE;
    use audio_types::eq::response_db;
    use audio_types::{EqKind, default_eq};

    fn sine_block(freq: f32, start: usize) -> Planar {
        let mut b = [[0.0; ENGINE_BLOCK_FRAMES]; MAX_CHANNELS];
        for ch in b.iter_mut() {
            for (i, v) in ch.iter_mut().enumerate() {
                let t = (start + i) as f32 / SAMPLE_RATE;
                *v = 0.5 * (core::f32::consts::TAU * freq * t).sin();
            }
        }
        b
    }

    fn rms(x: &[f32]) -> f32 {
        (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32).sqrt()
    }

    /// Run a sine through the real `EqChain` (real f32 state) and measure the gain in dB.
    fn measured_db(eq: &mut EqChain, freq: f32, channels: usize) -> f32 {
        let settle_blocks = 150; // 0.4 s
        let measure_blocks = 75; // 0.2 s (9600 samples)
        let mut measured: Vec<f32> = Vec::new();
        let mut input_rms = 0.0;
        for blk in 0..(settle_blocks + measure_blocks) {
            let mut b = sine_block(freq, blk * ENGINE_BLOCK_FRAMES);
            let dry = b[0];
            eq.process(&mut b, channels, ENGINE_BLOCK_FRAMES);
            if blk >= settle_blocks {
                measured.extend_from_slice(&b[0]);
                input_rms += rms(&dry).powi(2);
            }
        }
        let in_rms = (input_rms / measure_blocks as f32).sqrt();
        20.0 * (rms(&measured) / in_rms).log10()
    }

    fn on(slot: usize, kind: EqKind, freq_hz: f32, gain_db: f32, q: f32) -> (usize, EqBand) {
        (
            slot,
            EqBand {
                enabled: true,
                kind,
                freq_hz,
                gain_db,
                q,
                ..EqBand::default_for(slot)
            },
        )
    }

    fn with(list: &[(usize, EqBand)]) -> [EqBand; EQ_BANDS] {
        let mut bands = default_eq();
        for &(slot, band) in list {
            bands[slot] = band;
        }
        bands
    }

    /// A chain already resting at `bands`.
    fn chain(bands: [EqBand; EQ_BANDS]) -> EqChain {
        let mut eq = EqChain::new();
        eq.set_bands(&bands);
        eq.settle();
        eq
    }

    /// All twelve slots, every kind, nothing extreme.
    fn twelve() -> [EqBand; EQ_BANDS] {
        use EqKind::*;
        with(&[
            on(0, LowShelf, 150.0, 5.0, 0.7),
            on(1, Bell, 1500.0, -6.0, 1.5),
            on(2, HighShelf, 7000.0, 4.0, 0.7),
            on(3, LowCut, 40.0, 0.0, 0.707),
            on(4, Bell, 90.0, 3.0, 2.0),
            on(5, Notch, 320.0, 0.0, 4.0),
            on(6, Bell, 500.0, -3.0, 1.0),
            on(7, Bell, 2500.0, 4.0, 3.0),
            on(8, Bell, 3500.0, -5.0, 2.0),
            on(9, Bell, 5000.0, 2.0, 1.0),
            on(10, Bell, 11_000.0, -4.0, 1.4),
            on(11, HighCut, 18_000.0, 0.0, 0.707),
        ])
    }

    #[test]
    fn time_domain_response_matches_analysis_for_every_kind() {
        for kind in EqKind::ALL {
            let bands = with(&[on(4, kind, 1000.0, 9.0, 1.0)]);
            for f in [125.0_f32, 1100.0, 8000.0] {
                let got = measured_db(&mut chain(bands), f, 2);
                let want = response_db(&bands, f);
                // Far down in a stopband the f32 noise floor makes a looser check right.
                let tolerance = if want < -30.0 { 0.5 } else { 0.1 };
                assert!(
                    (got - want).abs() < tolerance,
                    "{kind:?} @ {f} Hz: measured {got:.3}, analytic {want:.3}"
                );
            }
        }
    }

    #[test]
    fn twelve_bands_chain() {
        let bands = twelve();
        let mut eq = chain(bands);
        assert_eq!(eq.active_bands(), 12);
        for f in [60.0_f32, 100.0, 1500.0, 5000.0, 12_000.0] {
            let got = measured_db(&mut eq, f, 2);
            let want = response_db(&bands, f);
            assert!((got - want).abs() < 0.1, "{f} Hz: {got:.3} vs {want:.3}");
            eq.reset();
        }
        // The same chain reached through the fades ends up at the same response.
        let mut faded = EqChain::new();
        faded.set_bands(&bands);
        let got = measured_db(&mut faded, 1500.0, 2);
        assert!((got - response_db(&bands, 1500.0)).abs() < 0.1, "{got}");
    }

    #[test]
    fn only_enabled_audible_bands_are_in_the_chain() {
        let mut eq = EqChain::new();
        assert!(eq.is_bypassed());
        let mut b = sine_block(440.0, 0);
        let orig = b;
        eq.process(&mut b, 8, ENGINE_BLOCK_FRAMES);
        assert_eq!(b, orig);
        // Enabled 0 dB bells and shelves are also a bypass; so are disabled cuts.
        let mut bands = default_eq();
        for band in bands.iter_mut() {
            band.enabled = true;
        }
        bands[3].enabled = false;
        bands[3].kind = EqKind::LowCut;
        eq.set_bands(&bands);
        assert!(eq.is_bypassed());
        eq.process(&mut b, 8, ENGINE_BLOCK_FRAMES);
        assert_eq!(b, orig);
        // Cuts and notches are audible at 0 dB.
        for kind in [EqKind::LowCut, EqKind::HighCut, EqKind::Notch] {
            let eq = chain(with(&[on(6, kind, 440.0, 0.0, 0.707)]));
            assert_eq!(eq.active_bands(), 1, "{kind:?}");
        }
    }

    #[test]
    fn a_disabled_band_fades_out_and_leaves_no_trace() {
        let mut eq = chain(with(&[on(1, EqKind::Bell, 1000.0, 9.0, 1.0)]));
        for blk in 0..10 {
            eq.process(&mut sine_block(1000.0, blk * ENGINE_BLOCK_FRAMES), 2, 128);
        }
        eq.set_band(1, EqBand::default_for(1));
        assert_eq!(eq.active_bands(), 1, "still fading");
        for blk in 10..80 {
            eq.process(&mut sine_block(1000.0, blk * ENGINE_BLOCK_FRAMES), 2, 128);
        }
        assert!(eq.is_bypassed());
        let mut b = sine_block(1000.0, 0);
        let orig = b;
        eq.process(&mut b, 2, ENGINE_BLOCK_FRAMES);
        assert_eq!(b, orig);
    }

    #[test]
    fn odd_and_even_channel_counts_agree() {
        // 3 channels exercises the pair path and the single-channel tail path.
        let mut eq = chain(with(&[
            on(1, EqKind::Bell, 800.0, -10.0, 2.0),
            on(2, EqKind::HighShelf, 5000.0, 7.0, 0.707),
        ]));
        for blk in 0..20 {
            let mut b = sine_block(1234.0, blk * ENGINE_BLOCK_FRAMES);
            eq.process(&mut b, 3, ENGINE_BLOCK_FRAMES);
            assert_eq!(b[0], b[1]);
            assert_eq!(b[1], b[2]);
        }
    }

    /// Deterministic pseudo-noise (LCG) so the test needs no RNG crate.
    fn noise_block(seed: &mut u32, channels: usize) -> Planar {
        let mut b = [[0.0; ENGINE_BLOCK_FRAMES]; MAX_CHANNELS];
        for row in b.iter_mut().take(channels) {
            for v in row.iter_mut() {
                *seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                *v = ((*seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5) * 1.6;
            }
        }
        b
    }

    /// Drive four members through `process_quad` and, in parallel, through four ordinary
    /// `process` calls on identical copies. Every output must be bit-for-bit equal, block
    /// after block (so the persistent filter state must also agree).
    fn assert_quad_matches_singles(
        what: &str,
        members: [([EqBand; EQ_BANDS], usize, bool); 4], // (bands, channels, present)
        block_sizes: &[usize],
    ) {
        let mut quad_eq = members.map(|(b, _, _)| chain(b));
        let mut ref_eq = members.map(|(b, _, _)| chain(b));
        let channels = members.map(|(_, c, _)| c);
        let present = members.map(|(_, _, p)| p);
        let mut lanes: Box<QuadLanes> = Box::new([[0.0; QUAD_LANES]; ENGINE_BLOCK_FRAMES]);
        let mut seed = 424_242_u32;
        for (blk, &frames) in block_sizes.iter().enumerate() {
            let mut xs: [Planar; 4] = core::array::from_fn(|m| noise_block(&mut seed, channels[m]));
            let mut ys = xs;
            {
                let [e0, e1, e2, e3] = &mut quad_eq;
                let [x0, x1, x2, x3] = &mut xs;
                EqChain::process_quad(
                    [e0, e1, e2, e3],
                    [x0, x1, x2, x3],
                    channels,
                    present,
                    &mut lanes,
                    frames,
                );
            }
            for m in 0..4 {
                if present[m] {
                    ref_eq[m].process(&mut ys[m], channels[m], frames);
                }
            }
            for m in 0..4 {
                assert!(
                    xs[m] == ys[m],
                    "{what}: member {m} differs at block {blk} ({frames} frames)"
                );
            }
        }
    }

    fn three_a() -> [EqBand; EQ_BANDS] {
        with(&[
            on(0, EqKind::LowShelf, 90.0, 7.0, 0.7),
            on(1, EqKind::Bell, 1200.0, -9.0, 2.0),
            on(2, EqKind::HighShelf, 7000.0, 5.0, 0.7),
        ])
    }

    fn three_b() -> [EqBand; EQ_BANDS] {
        with(&[
            on(0, EqKind::LowShelf, 200.0, -4.0, 1.1),
            on(1, EqKind::Bell, 3000.0, 6.0, 0.9),
            on(2, EqKind::HighShelf, 12000.0, -8.0, 0.7),
        ])
    }

    /// `a` with only the slots in `keep` left enabled.
    fn only(a: [EqBand; EQ_BANDS], keep: &[usize]) -> [EqBand; EQ_BANDS] {
        let mut out = a;
        for (i, b) in out.iter_mut().enumerate() {
            b.enabled &= keep.contains(&i);
        }
        out
    }

    #[test]
    fn quad_kernel_is_bit_identical_to_single_chains() {
        let (a, b) = (three_a(), three_b());
        let (two_a, two_b) = (only(a, &[0, 2]), only(b, &[1, 2]));
        let (one_a, one_b) = (only(a, &[1]), only(b, &[0]));
        let all = twelve();
        let seven = only(all, &[0, 1, 3, 5, 8, 10, 11]);
        let four = only(all, &[2, 4, 6, 9]);
        let blocks = [128; 50];
        let stereo = |m: [[EqBand; EQ_BANDS]; 4]| m.map(|bands| (bands, 2, true));

        assert_quad_matches_singles("4 x 3 bands", stereo([a, b, a, b]), &blocks);
        assert_quad_matches_singles("4 x 2 bands", stereo([two_a, two_b, two_b, two_a]), &blocks);
        assert_quad_matches_singles("4 x 1 band", stereo([one_a, one_b, one_a, one_b]), &blocks);
        // Different band counts in one quad: the short ones are padded with exact identity bands.
        assert_quad_matches_singles("mixed 3/2/1/3", stereo([a, two_b, one_a, b]), &blocks);
        assert_quad_matches_singles("mixed 1/3/2/1", stereo([one_b, a, two_a, one_a]), &blocks);
        // Several groups of three.
        assert_quad_matches_singles("4 x 12 bands", stereo([all, all, all, all]), &blocks);
        assert_quad_matches_singles("mixed 12/7/4/1", stereo([all, seven, four, one_a]), &blocks);
        assert_quad_matches_singles("mixed 3/12/3/7", stereo([a, all, b, seven]), &blocks);
    }

    #[test]
    fn quad_kernel_falls_back_cleanly_when_members_are_odd_ones_out() {
        let (three, other) = (three_a(), three_b());
        let none = default_eq();
        let blocks = [128; 30];
        // Absent members (present = false) are skipped and never touched.
        assert_quad_matches_singles(
            "two absent",
            [
                (three, 2, true),
                (other, 2, false),
                (three, 2, true),
                (other, 2, false),
            ],
            &blocks,
        );
        assert_quad_matches_singles(
            "one present (single path)",
            [
                (none, 2, false),
                (three, 2, true),
                (none, 2, false),
                (none, 2, false),
            ],
            &blocks,
        );
        assert_quad_matches_singles("none present", [(three, 2, false); 4], &blocks);
        // Bypassed, mono and multichannel members next to fast ones.
        assert_quad_matches_singles(
            "one bypassed",
            [
                (three, 2, true),
                (none, 2, true),
                (other, 2, true),
                (three, 2, true),
            ],
            &blocks,
        );
        assert_quad_matches_singles("all bypassed", [(none, 2, true); 4], &blocks);
        assert_quad_matches_singles(
            "mono among stereo",
            [
                (three, 2, true),
                (twelve(), 1, true),
                (three, 2, true),
                (other, 2, true),
            ],
            &blocks,
        );
        assert_quad_matches_singles(
            "8-channel among stereo",
            [
                (twelve(), 8, true),
                (other, 2, true),
                (three, 2, true),
                (other, 3, true),
            ],
            &blocks,
        );
    }

    #[test]
    fn quad_kernel_handles_partial_blocks_and_state_carry_over() {
        let (a, b) = (three_a(), twelve());
        assert_quad_matches_singles(
            "ragged block sizes",
            [(a, 2, true), (b, 2, true), (b, 2, true), (a, 2, true)],
            &[1, 7, 128, 33, 64, 127, 2, 128, 3, 100],
        );
    }

    #[test]
    fn quad_kernel_follows_live_parameter_changes() {
        // Glides, fades, a kind change and a dynamic band must behave exactly like they do on
        // the single path.
        let mut quad_eq = [
            chain(three_a()),
            chain(three_b()),
            chain(twelve()),
            chain(three_a()),
        ];
        let mut ref_eq = quad_eq.clone();
        let mut lanes: Box<QuadLanes> = Box::new([[0.0; QUAD_LANES]; ENGINE_BLOCK_FRAMES]);
        let mut seed = 7_u32;
        for blk in 0..80 {
            let change = match blk {
                10 => Some((1, on(0, EqKind::LowShelf, 150.0, -6.0, 0.9))),
                11 => Some((1, (1, EqBand::default_for(1)))),
                20 => Some((2, on(1, EqKind::Notch, 900.0, 0.0, 3.0))),
                30 => {
                    let (slot, mut band) = on(6, EqKind::Bell, 700.0, 2.0, 1.0);
                    band.threshold_db = -20.0;
                    band.range_db = -12.0;
                    Some((3, (slot, band)))
                }
                _ => None,
            };
            if let Some((m, (slot, band))) = change {
                quad_eq[m].set_band(slot, band);
                ref_eq[m].set_band(slot, band);
            }
            let mut xs: [Planar; 4] = core::array::from_fn(|_| noise_block(&mut seed, 2));
            let mut ys = xs;
            {
                let [e0, e1, e2, e3] = &mut quad_eq;
                let [x0, x1, x2, x3] = &mut xs;
                EqChain::process_quad(
                    [e0, e1, e2, e3],
                    [x0, x1, x2, x3],
                    [2; 4],
                    [true; 4],
                    &mut lanes,
                    ENGINE_BLOCK_FRAMES,
                );
            }
            for m in 0..4 {
                ref_eq[m].process(&mut ys[m], 2, ENGINE_BLOCK_FRAMES);
                assert!(xs[m] == ys[m], "member {m} differs at block {blk}");
            }
        }
    }

    // SECTION: Dynamic bands
    /// A stereo block of a sine at `freq`, one amplitude per side.
    // ? Starting at a block boundary keeps 4 kHz peaks exactly on a sample.
    fn sides(freq: f32, left: f32, right: f32, blk: usize) -> Planar {
        let mut b = sine_block(freq, blk * ENGINE_BLOCK_FRAMES);
        for (row, amp) in b.iter_mut().zip([left, right]) {
            for v in row.iter_mut() {
                *v *= amp / 0.5;
            }
        }
        b
    }

    /// Play a sine for 0.8 s and return the gain in dB of the last block's left channel.
    fn play(eq: &mut EqChain, freq: f32, left: f32, right: f32) -> f32 {
        let mut gain = 0.0;
        for blk in 0..300 {
            let mut b = sides(freq, left, right, blk);
            let dry = rms(&b[0]);
            eq.process(&mut b, 2, ENGINE_BLOCK_FRAMES);
            gain = 20.0 * (rms(&b[0]) / dry).log10();
        }
        gain
    }

    fn lin(db: f32) -> f32 {
        10f32.powf(db / 20.0)
    }

    /// `(slot, band)` of a dynamic band with threshold -20 dBFS.
    fn dynamic(kind: EqKind, freq_hz: f32, gain_db: f32, range_db: f32) -> (usize, EqBand) {
        let (slot, mut band) = on(1, kind, freq_hz, gain_db, 1.0);
        band.threshold_db = -20.0;
        band.range_db = range_db;
        (slot, band)
    }

    #[test]
    fn dynamic_gain_follows_the_level_above_the_threshold() {
        for (gain_db, range_db) in [(0.0, -12.0), (3.0, -9.0), (-2.0, 8.0)] {
            // (input level, share of the range that applies)
            for (level_db, amount) in [(-40.0, 0.0), (-17.0, 0.25), (-14.0, 0.5), (-4.0, 1.0)] {
                let (slot, band) = dynamic(EqKind::Bell, 4000.0, gain_db, range_db);
                let mut eq = chain(with(&[(slot, band)]));
                // A band at 0 dB is still in the chain: its dynamics can make it audible.
                assert_eq!(eq.active_bands(), 1);
                let heard = play(&mut eq, 4000.0, lin(level_db), lin(level_db));
                let want = gain_db + range_db * amount;
                let said = eq.effective_gain_db(slot);
                assert!(
                    (said - want).abs() < 0.3,
                    "{gain_db}/{range_db} at {level_db}: reports {said}, want {want}"
                );
                assert!(
                    (heard - want).abs() < 0.4,
                    "{gain_db}/{range_db} at {level_db}: sounds {heard}, want {want}"
                );
            }
        }
    }

    #[test]
    fn dynamic_gain_returns_to_exactly_the_static_filter() {
        let (slot, band) = dynamic(EqKind::Bell, 4000.0, 3.0, -9.0);
        let mut eq = chain(with(&[(slot, band)]));
        play(&mut eq, 4000.0, 0.8, 0.8);
        assert!(eq.effective_gain_db(slot) < -5.0);
        for _ in 0..4 {
            play(&mut eq, 4000.0, 1.0e-4, 1.0e-4);
        }
        assert_eq!(eq.effective_gain_db(slot), 3.0);
        assert_eq!(eq.coeffs[slot], band.coeffs());
    }

    #[test]
    fn each_dynamic_band_listens_to_its_own_region() {
        // (kind, band frequency, a tone inside its region, a tone far outside)
        for (kind, freq, inside, outside) in [
            (EqKind::Bell, 4000.0, 4000.0, 150.0),
            (EqKind::LowShelf, 300.0, 60.0, 8000.0),
            (EqKind::HighShelf, 3000.0, 8000.0, 100.0),
        ] {
            let (slot, band) = dynamic(kind, freq, 0.0, -12.0);
            let mut eq = chain(with(&[(slot, band)]));
            play(&mut eq, outside, 0.5, 0.5);
            let ignored = eq.effective_gain_db(slot);
            assert!(
                ignored > -0.5,
                "{kind:?} reacted to {outside} Hz: {ignored}"
            );
            play(&mut eq, inside, 0.5, 0.5);
            let reacted = eq.effective_gain_db(slot);
            assert!(
                reacted < -10.0,
                "{kind:?} ignored {inside} Hz: {reacted} dB"
            );
        }
    }

    #[test]
    fn dynamic_detection_is_linked_across_channels() {
        let (slot, band) = dynamic(EqKind::Bell, 4000.0, 0.0, -12.0);
        // Left is quiet, right is loud: both get the cut (the stereo image stays put).
        let left_gain = play(&mut chain(with(&[(slot, band)])), 4000.0, 0.01, 0.8);
        assert!((left_gain + 12.0).abs() < 0.4, "{left_gain}");
    }

    #[test]
    fn range_is_ignored_where_there_is_no_gain() {
        for kind in [EqKind::LowCut, EqKind::HighCut, EqKind::Notch] {
            let (slot, band) = dynamic(kind, 1000.0, 6.0, -12.0);
            let mut eq = chain(with(&[(slot, band)]));
            play(&mut eq, 4000.0, 0.8, 0.8);
            assert_eq!(eq.effective_gain_db(slot), 0.0, "{kind:?}");
            assert_eq!(eq.coeffs[slot], band.coeffs(), "{kind:?}");
            assert!(!eq.ctl.needs_steps(), "{kind:?} runs no detector");
        }
    }
    // !SECTION: Dynamic bands

    // SECTION: Smoothing
    /// Largest sample-to-sample step of the left channel while `change` edits the chain.
    /// The input is a 0.1 amplitude sine that sits on a crest at the start of every 3rd block.
    fn worst_step(
        eq: &mut EqChain,
        freq: f32,
        blocks: usize,
        mut change: impl FnMut(usize, &mut EqChain),
    ) -> f32 {
        let quarter = (SAMPLE_RATE / freq / 4.0) as usize;
        let block = |blk: usize| {
            let mut b = sine_block(freq, blk * ENGINE_BLOCK_FRAMES + quarter);
            for v in b.iter_mut().flatten() {
                *v *= 0.2;
            }
            b
        };
        let mut last = 0.0;
        for blk in 0..99 {
            let mut b = block(blk);
            eq.process(&mut b, 2, ENGINE_BLOCK_FRAMES);
            last = b[0][ENGINE_BLOCK_FRAMES - 1];
        }
        let mut worst = 0.0_f32;
        for blk in 99..99 + blocks {
            change(blk - 99, eq);
            let mut b = block(blk);
            eq.process(&mut b, 2, ENGINE_BLOCK_FRAMES);
            for &v in &b[0] {
                worst = worst.max((v - last).abs());
                last = v;
            }
        }
        worst
    }

    /// The largest step of a clean sine of amplitude `amp`.
    fn slope(amp: f32, freq: f32) -> f32 {
        amp * core::f32::consts::TAU * freq / SAMPLE_RATE
    }

    #[test]
    fn switching_a_band_on_and_changing_its_gain_does_not_click() {
        // A shelf far below the tone: switching it is a pure level change of up to 18 dB.
        let (slot, up) = on(2, EqKind::HighShelf, 100.0, 18.0, 0.707);
        let (_, down) = on(2, EqKind::HighShelf, 100.0, -18.0, 0.707);
        let loud = slope(0.1 * lin(18.0), 500.0);

        // What a hard switch does to the waveform, for comparison.
        let hard = worst_step(&mut EqChain::new(), 500.0, 20, |i, eq| {
            if i == 0 {
                eq.set_band(slot, up);
                eq.settle();
            }
        });
        assert!(
            hard > 8.0 * loud,
            "the test signal must expose a switch: {hard}"
        );

        let mut eq = EqChain::new();
        let on_off = worst_step(&mut eq, 500.0, 60, |i, eq| {
            if i == 0 {
                eq.set_band(slot, up);
            }
        });
        assert!(on_off < 1.2 * loud, "switch on: {on_off} vs {loud}");
        let swing = worst_step(&mut eq, 500.0, 60, |i, eq| {
            if i == 0 {
                eq.set_band(slot, down);
            }
        });
        // 36 dB at once is the worst case there is; the filter memory adds a little on top.
        assert!(swing < 1.5 * loud, "+18 to -18 dB: {swing} vs {loud}");
        let off = worst_step(&mut eq, 500.0, 60, |i, eq| {
            if i == 0 {
                eq.set_band(slot, EqBand::default_for(slot));
            }
        });
        assert!(off < 1.2 * loud, "switch off: {off} vs {loud}");
        assert!(eq.is_bypassed());
    }

    #[test]
    fn dragging_a_node_and_changing_its_kind_does_not_click() {
        let (slot, start) = on(1, EqKind::Bell, 100.0, 12.0, 4.0);
        let loud = slope(0.1 * lin(12.0), 1000.0);
        let mut eq = chain(with(&[(slot, start)]));
        // One edit per block, 100 Hz to 8 kHz and back: right across the tone, twice.
        let drag = worst_step(&mut eq, 1000.0, 200, |i, eq| {
            let t = 1.0 - (i as f32 / 100.0 - 1.0).abs();
            let mut band = start;
            band.freq_hz = 100.0 * 80f32.powf(t);
            eq.set_band(slot, band);
        });
        assert!(drag < 1.2 * loud, "drag: {drag} vs {loud}");
        for kind in [
            EqKind::Notch,
            EqKind::HighShelf,
            EqKind::LowCut,
            EqKind::Bell,
        ] {
            let mut band = start;
            band.freq_hz = 1000.0;
            band.kind = kind;
            let swap = worst_step(&mut eq, 1000.0, 100, |i, eq| {
                if i == 0 {
                    eq.set_band(slot, band);
                }
            });
            assert!(swap < 1.2 * loud, "to {kind:?}: {swap} vs {loud}");
            assert_eq!(eq.coeffs[slot], band.coeffs(), "arrived at {kind:?}");
        }
    }

    #[test]
    fn a_gain_change_glides_in_about_10_ms_and_lands_exactly() {
        let (slot, from) = on(4, EqKind::Bell, 1000.0, 3.0, 1.0);
        let (_, to) = on(4, EqKind::Bell, 1000.0, 12.0, 1.0);
        let mut eq = chain(with(&[(slot, from)]));
        eq.set_band(slot, to);
        let mut last = 3.0;
        // 480 samples = one time constant.
        for (i, frames) in [128, 128, 128, 96].into_iter().enumerate() {
            eq.process(&mut sine_block(1000.0, 0), 2, frames);
            let now = eq.effective_gain_db(slot);
            assert!(now > last && now - last < 2.5, "block {i}: {last} -> {now}");
            last = now;
        }
        assert!((last - (3.0 + 9.0 * 0.632)).abs() < 0.2, "{last}");
        for _ in 0..60 {
            eq.process(&mut sine_block(1000.0, 0), 2, ENGINE_BLOCK_FRAMES);
        }
        assert_eq!(eq.effective_gain_db(slot), 12.0);
        assert_eq!(eq.coeffs[slot], to.coeffs());
        assert!(!eq.ctl.needs_steps());
    }
    // !SECTION: Smoothing

    #[test]
    fn extreme_parameters_stay_finite() {
        for (f, g, q) in [
            (0.0, 100.0, 0.0),
            (1.0, -100.0, 1000.0),
            (1.0e9, 24.0, 0.001),
            (f32::MAX, f32::MAX, f32::MAX),
        ] {
            for kind in EqKind::ALL {
                let mut bands = default_eq();
                for band in bands.iter_mut() {
                    *band = EqBand {
                        enabled: true,
                        kind,
                        freq_hz: f,
                        gain_db: g,
                        q,
                        threshold_db: -80.0,
                        range_db: g,
                    };
                }
                let mut eq = EqChain::new();
                eq.set_bands(&bands);
                let mut seed = 1;
                for _ in 0..20 {
                    let mut x = noise_block(&mut seed, 2);
                    eq.process(&mut x, 2, ENGINE_BLOCK_FRAMES);
                    assert!(
                        x[..2].iter().flatten().all(|v| v.is_finite()),
                        "{kind:?} {f} {g} {q}"
                    );
                }
            }
        }
    }
}
