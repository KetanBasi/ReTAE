//! Validation of parameters that arrive through `EngineCommand`.
//!
//! * A command is applied **whole or not at all**: if any field is NaN/infinite the entire
//!   command is rejected (and counted). Finite-but-silly values are clamped.
//! * ? Ranges here are the engine's safety limits, not UI limits. A UI is free to offer less.

use crate::dsp::util::finite_clamp;
use audio_types::{
    Compressor, EQ_BANDS, EqBand, Gate, LIMIT_MIN_DB, LIMIT_OFF_DB, StripDsp, TONE_BANDS,
};

pub fn sanitize_band(b: &EqBand) -> Option<EqBand> {
    Some(EqBand {
        enabled: b.enabled,
        kind: b.kind,
        freq_hz: finite_clamp(b.freq_hz, 20.0, 20_000.0)?,
        gain_db: finite_clamp(b.gain_db, -EqBand::MAX_GAIN_DB, EqBand::MAX_GAIN_DB)?,
        q: finite_clamp(b.q, 0.1, 18.0)?,
        threshold_db: finite_clamp(b.threshold_db, -80.0, 0.0)?,
        range_db: finite_clamp(b.range_db, -EqBand::MAX_GAIN_DB, EqBand::MAX_GAIN_DB)?,
    })
}

pub fn sanitize_bands(b: &[EqBand; EQ_BANDS]) -> Option<[EqBand; EQ_BANDS]> {
    let mut out = *b;
    for band in out.iter_mut() {
        *band = sanitize_band(band)?;
    }
    Some(out)
}

pub fn sanitize_tone(b: &[EqBand; TONE_BANDS]) -> Option<[EqBand; TONE_BANDS]> {
    let mut out = *b;
    for band in out.iter_mut() {
        *band = sanitize_band(band)?;
    }
    Some(out)
}

/// Limiter line: anything at or above `LIMIT_OFF_DB` means off.
pub fn sanitize_limit(db: f32) -> Option<f32> {
    finite_clamp(db, LIMIT_MIN_DB, LIMIT_OFF_DB)
}

pub fn sanitize_gate(g: &Gate) -> Option<Gate> {
    Some(Gate {
        enabled: g.enabled,
        threshold_db: finite_clamp(g.threshold_db, -100.0, 0.0)?,
        attack_ms: finite_clamp(g.attack_ms, 0.1, 1000.0)?,
        release_ms: finite_clamp(g.release_ms, 1.0, 5000.0)?,
    })
}

pub fn sanitize_comp(c: &Compressor) -> Option<Compressor> {
    Some(Compressor {
        enabled: c.enabled,
        threshold_db: finite_clamp(c.threshold_db, -80.0, 0.0)?,
        ratio: finite_clamp(c.ratio, 1.0, 100.0)?,
        attack_ms: finite_clamp(c.attack_ms, 0.1, 500.0)?,
        release_ms: finite_clamp(c.release_ms, 5.0, 5000.0)?,
        makeup_db: finite_clamp(c.makeup_db, -24.0, 24.0)?,
    })
}

/// Position-pad distance: 0 (near) ..= 1 (far).
pub fn sanitize_depth(depth: f32) -> Option<f32> {
    finite_clamp(depth, 0.0, 1.0)
}

pub fn sanitize_dsp(d: &StripDsp) -> Option<StripDsp> {
    Some(StripDsp {
        gate: sanitize_gate(&d.gate)?,
        eq: sanitize_bands(&d.eq)?,
        comp: sanitize_comp(&d.comp)?,
        tone: sanitize_tone(&d.tone)?,
        limit_db: sanitize_limit(d.limit_db)?,
        eq_on: d.eq_on,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_pass_unchanged() {
        let d = StripDsp::default();
        assert_eq!(sanitize_dsp(&d), Some(d));
        assert_eq!(sanitize_depth(0.0), Some(0.0));
    }

    #[test]
    fn one_nan_rejects_the_whole_command() {
        let mut d = StripDsp::default();
        d.comp.ratio = f32::NAN;
        assert_eq!(sanitize_dsp(&d), None);
        let mut d = StripDsp::default();
        d.eq[11].freq_hz = f32::INFINITY;
        assert_eq!(sanitize_dsp(&d), None);
        let mut d = StripDsp::default();
        d.eq[0].range_db = f32::NAN;
        assert_eq!(sanitize_dsp(&d), None);
        let mut d = StripDsp::default();
        d.eq[5].threshold_db = f32::NEG_INFINITY;
        assert_eq!(sanitize_dsp(&d), None);
        assert_eq!(sanitize_depth(f32::NAN), None);
    }

    #[test]
    fn silly_values_are_clamped() {
        let mut d = StripDsp::default();
        d.comp.ratio = 0.0;
        d.gate.attack_ms = -5.0;
        d.eq[0].gain_db = 1000.0;
        d.eq[1].q = 0.0;
        d.eq[10].range_db = -90.0;
        d.eq[11].threshold_db = 12.0;
        let s = sanitize_dsp(&d).unwrap();
        assert_eq!(s.comp.ratio, 1.0);
        assert_eq!(s.gate.attack_ms, 0.1);
        assert_eq!(s.eq[0].gain_db, 24.0);
        assert_eq!(s.eq[1].q, 0.1);
        assert_eq!(s.eq[10].range_db, -24.0);
        assert_eq!(s.eq[11].threshold_db, 0.0);
        assert_eq!(sanitize_depth(7.0), Some(1.0));
        assert_eq!(sanitize_depth(-1.0), Some(0.0));
    }
}
