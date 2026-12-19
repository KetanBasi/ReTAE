//! The spectrum analyzer behind `ControlApi::spectrum`.
//!
//! The mixer only copies one channel (mono, post-EQ) into a ring. Everything here, the window,
//! the FFT and the binning, runs on whichever control thread asks, never on the RT thread.
//!
//! The analyzer is "on" only while somebody keeps asking: after [`IDLE_OFF`] without a request
//! the control plane tells the mixer to stop feeding the ring.

use crate::types::SPECTRUM_BINS;
use audio_engine::{ANALYZER_RING_SAMPLES, AnalyzerPort};
use audio_types::{AnalyzerSource, ENGINE_SAMPLE_RATE};
use std::f32::consts::PI;
use std::time::{Duration, Instant};

/// Samples per transform: 85 ms at 48 kHz, so FFT bins are 11.7 Hz apart.
pub const FFT_SIZE: usize = 4096;
/// The lowest level reported.
pub const FLOOR_DB: f32 = -120.0;
/// Lower edge of the first bin.
pub const MIN_HZ: f32 = 20.0;
/// Upper edge of the last bin.
pub const MAX_HZ: f32 = 20_000.0;
/// The analyzer is switched off when nobody asked for this long.
pub const IDLE_OFF: Duration = Duration::from_secs(1);

// SECTION: Bins
/// Lower edge of display bin `i` in Hz (`i == SPECTRUM_BINS` is the upper edge of the last one).
/// The bins are evenly spaced on a logarithmic frequency axis.
pub fn bin_edge_hz(i: f32) -> f32 {
    MIN_HZ * (MAX_HZ / MIN_HZ).powf(i / SPECTRUM_BINS as f32)
}

/// The middle of bin `i` on the logarithmic axis: where to draw its point.
pub fn bin_center_hz(i: usize) -> f32 {
    bin_edge_hz(i as f32 + 0.5)
}

/// The bin that holds `hz`, clamped to the first and last one.
pub fn bin_of_hz(hz: f32) -> usize {
    let x = (hz.max(MIN_HZ) / MIN_HZ).ln() / (MAX_HZ / MIN_HZ).ln();
    ((x * SPECTRUM_BINS as f32) as usize).min(SPECTRUM_BINS - 1)
}
// !SECTION: Bins

// SECTION: Transform
/// In-place radix-2 FFT (decimation in time). Both slices have the same power-of-two length.
fn fft(re: &mut [f32], im: &mut [f32]) {
    let n = re.len();
    debug_assert!(n.is_power_of_two() && im.len() == n);
    // * Put the input into bit-reversed order, so the butterflies below can work in place.
    let mut j = 0;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }
    // * Combine pairs of half-size transforms: 2, 4, 8, ... n points.
    let mut len = 2;
    while len <= n {
        let step = -2.0 * PI / len as f32;
        for k in 0..len / 2 {
            // ? Each twiddle factor is computed from its angle rather than by repeated
            // ? multiplication, which would let rounding errors pile up.
            let (sin, cos) = (step * k as f32).sin_cos();
            for start in (0..n).step_by(len) {
                let (a, b) = (start + k, start + k + len / 2);
                let (tr, ti) = (re[b] * cos - im[b] * sin, re[b] * sin + im[b] * cos);
                re[b] = re[a] - tr;
                im[b] = im[a] - ti;
                re[a] += tr;
                im[a] += ti;
            }
        }
        len <<= 1;
    }
}

/// `SPECTRUM_BINS` levels in dBFS for `FFT_SIZE` samples (Hann window).
///
/// A bin takes the strongest FFT bin inside its edges, so a single tone reads its own level
/// however wide the display bin is. Low display bins are narrower than the FFT spacing; those
/// are interpolated between the two neighbouring FFT bins.
pub fn analyze(samples: &[f32]) -> Vec<f32> {
    let mut re = vec![0.0_f32; FFT_SIZE];
    let mut im = vec![0.0_f32; FFT_SIZE];
    for (i, (out, &x)) in re.iter_mut().zip(samples).enumerate() {
        let hann = 0.5 - 0.5 * (2.0 * PI * i as f32 / FFT_SIZE as f32).cos();
        *out = if x.is_finite() { x * hann } else { 0.0 };
    }
    fft(&mut re, &mut im);
    // * A sine of amplitude A gives a peak of A * N / 4 through a Hann window.
    let amplitude: Vec<f32> = re[..=FFT_SIZE / 2]
        .iter()
        .zip(&im)
        .map(|(r, i)| r.hypot(*i) * 4.0 / FFT_SIZE as f32)
        .collect();
    let spacing = ENGINE_SAMPLE_RATE as f32 / FFT_SIZE as f32;
    (0..SPECTRUM_BINS)
        .map(|i| {
            let first = (bin_edge_hz(i as f32) / spacing).ceil() as usize;
            let end = (bin_edge_hz(i as f32 + 1.0) / spacing).ceil() as usize;
            let end = end.min(amplitude.len());
            let level = if first < end {
                amplitude[first..end].iter().copied().fold(0.0, f32::max)
            } else {
                let at = bin_center_hz(i) / spacing;
                let low = (at as usize).min(amplitude.len() - 2);
                let t = (at - low as f32).clamp(0.0, 1.0);
                amplitude[low] + (amplitude[low + 1] - amplitude[low]) * t
            };
            (20.0 * level.max(1e-12).log10()).max(FLOOR_DB)
        })
        .collect()
}
// !SECTION: Transform

// SECTION: Analyzer state
/// The control side of the analyzer ring: which channel is selected, and its latest samples.
pub(crate) struct Analyzer {
    /// `None` only if the ring was already taken, which does not happen with one control plane.
    port: Option<AnalyzerPort>,
    /// The last `FFT_SIZE` samples, oldest first.
    history: Vec<f32>,
    pub(crate) source: AnalyzerSource,
    pub(crate) last_asked: Instant,
}

impl Analyzer {
    pub(crate) fn new(port: Option<AnalyzerPort>) -> Self {
        Self {
            port,
            history: vec![0.0; FFT_SIZE],
            source: AnalyzerSource::Off,
            last_asked: Instant::now(),
        }
    }

    /// Forget everything heard so far (the source just changed).
    pub(crate) fn flush(&mut self) {
        if let Some(port) = &mut self.port {
            port.clear();
        }
        self.history.fill(0.0);
    }

    /// Take what the mixer wrote since the last call and return the spectrum of the newest
    /// `FFT_SIZE` samples.
    pub(crate) fn read(&mut self) -> Vec<f32> {
        if let Some(port) = &mut self.port {
            let mut chunk = [0.0_f32; 1024];
            let mut taken = 0;
            // ? Bounded by the ring size: the mixer keeps writing while we read, and we must not
            // ? chase it forever.
            while taken < ANALYZER_RING_SAMPLES {
                let n = port.pop(&mut chunk);
                if n == 0 {
                    break;
                }
                taken += n;
                self.history.copy_within(n.., 0);
                self.history[FFT_SIZE - n..].copy_from_slice(&chunk[..n]);
            }
        }
        analyze(&self.history)
    }
}
// !SECTION: Analyzer state

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(hz: f32, amp: f32) -> Vec<f32> {
        (0..FFT_SIZE)
            .map(|i| amp * (2.0 * PI * hz * i as f32 / ENGINE_SAMPLE_RATE as f32).sin())
            .collect()
    }

    fn loudest(bins: &[f32]) -> (usize, f32) {
        let mut best = (0, f32::MIN);
        for (i, &db) in bins.iter().enumerate() {
            if db > best.1 {
                best = (i, db);
            }
        }
        best
    }

    #[test]
    fn the_fft_agrees_with_the_direct_sum() {
        let n = 16;
        let input: Vec<f32> = (0..n).map(|i| ((i * i) % 7) as f32 - 3.0).collect();
        let (mut re, mut im) = (input.clone(), vec![0.0; n]);
        fft(&mut re, &mut im);
        for k in 0..n {
            let (mut sr, mut si) = (0.0_f32, 0.0_f32);
            for (t, x) in input.iter().enumerate() {
                let (s, c) = (-2.0 * PI * (k * t) as f32 / n as f32).sin_cos();
                sr += x * c;
                si += x * s;
            }
            assert!(
                (re[k] - sr).abs() < 1e-3 && (im[k] - si).abs() < 1e-3,
                "{k}"
            );
        }
    }

    #[test]
    fn the_bins_cover_20_hz_to_20_khz_logarithmically() {
        assert!((bin_edge_hz(0.0) - 20.0).abs() < 1e-3);
        assert!((bin_edge_hz(SPECTRUM_BINS as f32) - 20_000.0).abs() < 1.0);
        assert_eq!(bin_of_hz(1.0), 0);
        assert_eq!(bin_of_hz(30_000.0), SPECTRUM_BINS - 1);
        for i in 0..SPECTRUM_BINS {
            assert_eq!(bin_of_hz(bin_center_hz(i)), i);
        }
    }

    #[test]
    fn a_sine_lands_in_its_bin_at_its_level() {
        for hz in [100.0, 440.0, 1_000.0, 5_000.0, 12_000.0] {
            let bins = analyze(&sine(hz, 0.5));
            assert_eq!(bins.len(), SPECTRUM_BINS);
            let (bin, db) = loudest(&bins);
            // The peak sits on an FFT line, so it can be drawn as far off as one line spacing:
            // its own bin, or the neighbour when the tone is close to an edge.
            let spacing = ENGINE_SAMPLE_RATE as f32 / FFT_SIZE as f32;
            let (low, high) = (bin_edge_hz(bin as f32), bin_edge_hz(bin as f32 + 1.0));
            assert!(
                (low - spacing..high + spacing).contains(&hz),
                "{hz} Hz showed in bin {bin} ({low}..{high} Hz)"
            );
            if hz == 1_000.0 || hz == 5_000.0 {
                assert_eq!(bin, bin_of_hz(hz), "{hz} Hz");
            }
            // -6 dBFS, less at most the window's scalloping.
            assert!((-8.0..=-5.5).contains(&db), "{hz} Hz read {db} dB");
        }
    }

    #[test]
    fn silence_and_nonsense_read_the_floor() {
        for input in [vec![0.0; FFT_SIZE], vec![f32::NAN; FFT_SIZE]] {
            assert!(analyze(&input).iter().all(|&db| db == FLOOR_DB));
        }
    }
}
