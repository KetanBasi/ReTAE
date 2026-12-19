//! The 12-band EQ and the depth effect, driven through the real engine by commands.

mod common;

use audio_types::{BusId, EngineCommand as C, EqBand, EqKind, Intellipan, StripId, default_eq};
use common::*;

fn set_depth(r: &mut Rig, depth: f32) {
    r.send(C::SetStripDepth {
        strip: StripId(0),
        depth,
    });
}

fn strip_band(r: &mut Rig, slot: u8, params: EqBand) {
    r.send(C::SetStripEqBand {
        strip: StripId(0),
        band: slot,
        params,
    });
}

/// Settled gain in dB of strip 0 -> bus 0 at `freq`.
fn gain_at(r: &mut Rig, freq: f32) -> f32 {
    let out = r.run(0, 0, SETTLE * 6, tone(0.25, freq));
    db(rms(&tail(&out, 2, 0, 4800)) / (0.25 / 2f32.sqrt()))
}

// SECTION: Depth
#[test]
fn depth_zero_is_bit_exact() {
    let mut r = Rig::unity();
    set_depth(&mut r, 0.0);
    r.run(0, 0, SETTLE, dc(0.0));
    let sig = |t: usize, c: usize| tone(0.7, 5000.0)(t, c) + 1.0e-3 * (c as f32 + 1.0);
    let check = |r: &mut Rig| {
        let start = r.frames();
        let got = r.run(0, 0, 4, sig);
        let want: Vec<f32> = (start..start + 4 * BLOCK)
            .flat_map(|f| [sig(f, 0), sig(f, 1)])
            .collect();
        assert_eq!(got, want);
    };
    check(&mut r);

    // Away and back again: the bypass is exact once the ramp has arrived.
    set_depth(&mut r, 0.8);
    let far = r.run(0, 0, SETTLE, sig);
    assert!(peak(&tail(&far, 2, 0, BLOCK)) < 0.5, "depth did something");
    set_depth(&mut r, 0.0);
    r.run(0, 0, SETTLE, sig);
    check(&mut r);
}

#[test]
fn depth_makes_a_source_quieter_and_duller() {
    let mut r = Rig::unity();
    set_depth(&mut r, 1.0);
    let low = gain_at(&mut r, 100.0);
    let high = gain_at(&mut r, 10_000.0);
    assert!((low + 12.0).abs() < 0.1, "{low}");
    assert!(high < low - 9.0, "{high} vs {low}");
    // Out-of-range values are clamped, not refused.
    set_depth(&mut r, 7.0);
    let clamped = gain_at(&mut r, 100.0);
    assert!((clamped - low).abs() < 0.01, "{clamped}");
}

#[test]
fn depth_applies_to_pre_and_post_fader_sends_alike() {
    let mut r = Rig::unity();
    r.attach_output(1, 2);
    r.route(0, 1, 0.0, true);
    set_depth(&mut r, 0.5);
    for bus in [0, 1] {
        let out = r.run(0, bus, SETTLE * 2, tone(0.25, 100.0));
        let gain = db(rms(&tail(&out, 2, 0, 4800)) / (0.25 / 2f32.sqrt()));
        assert!((gain + 6.0).abs() < 0.1, "bus {bus}: {gain}");
    }
}

#[test]
fn dragging_depth_does_not_step() {
    let mut r = Rig::unity();
    r.run(0, 0, SETTLE, dc(0.5));
    set_depth(&mut r, 1.0);
    let out = r.run(0, 0, SETTLE, dc(0.5));
    let mut last = 0.5;
    let mut worst = 0.0_f32;
    for v in chan(&out, 2, 0) {
        worst = worst.max((v - last).abs());
        last = v;
    }
    assert!(worst < 0.005, "{worst}");
    assert!(
        (last - 0.5 * 10f32.powf(-12.0 / 20.0)).abs() < 1.0e-4,
        "{last}"
    );
}

#[test]
fn a_new_source_starts_at_its_depth_without_a_tail() {
    let mut r = Rig::new();
    r.attach_output(0, 2);
    r.route(0, 0, 0.0, false);
    set_depth(&mut r, 1.0);
    r.attach_input(0, 2);
    let out = r.run(0, 0, 1, dc(0.0));
    assert_eq!(peak(&out), 0.0);
    // No ramp from "near" either: the first block is already at -12 dB.
    let out = r.run(0, 0, 1, dc(0.5));
    assert!(peak(&out) < 0.13, "{}", peak(&out));
}
// !SECTION: Depth

// SECTION: IntelliPan
fn set_fx(r: &mut Rig, fx: Intellipan) {
    r.send(C::SetStripFx {
        strip: StripId(0),
        fx,
    });
}

#[test]
fn a_neutral_intellipan_changes_not_one_bit_and_is_exact_again_after_use() {
    let mut r = Rig::unity();
    let sig = |t: usize, c: usize| tone(0.7, 3000.0)(t, c) + 1.0e-3 * (c as f32 + 1.0);
    let check = |r: &mut Rig| {
        let start = r.frames();
        let got = r.run(0, 0, 4, sig);
        let want: Vec<f32> = (start..start + 4 * BLOCK)
            .flat_map(|f| [sig(f, 0), sig(f, 1)])
            .collect();
        assert_eq!(got, want);
    };
    set_fx(&mut r, Intellipan::NEUTRAL);
    r.run(0, 0, SETTLE, dc(0.0));
    check(&mut r);

    set_fx(
        &mut r,
        Intellipan {
            bright: 1.0,
            echo: 1.0,
            mod_rate: 0.8,
            mod_depth: 1.0,
            mod_bass: 1.0,
            mod_bass_hz: 1000.0,
        },
    );
    let start = r.frames();
    let busy = r.run(0, 0, SETTLE, sig);
    let dry: Vec<f32> = (start..start + SETTLE * BLOCK).map(|f| sig(f, 0)).collect();
    assert_ne!(chan(&busy, 2, 0), dry, "the effects did nothing");
    set_fx(&mut r, Intellipan::NEUTRAL);
    r.run(0, 0, SETTLE * 2, sig);
    check(&mut r);
}

#[test]
fn brightness_and_echo_reach_the_bus_and_out_of_range_values_are_clamped() {
    let mut r = Rig::unity();
    set_fx(
        &mut r,
        Intellipan {
            bright: -1.0,
            ..Intellipan::NEUTRAL
        },
    );
    let dark_high = gain_at(&mut r, 10_000.0);
    let dark_low = gain_at(&mut r, 100.0);
    assert!(dark_low > dark_high + 8.0, "{dark_low} vs {dark_high}");
    set_fx(
        &mut r,
        Intellipan {
            bright: -50.0,
            ..Intellipan::NEUTRAL
        },
    );
    assert!((gain_at(&mut r, 100.0) - dark_low).abs() < 0.01);

    // Echo: a click comes back about 320 ms later.
    set_fx(
        &mut r,
        Intellipan {
            echo: 1.0,
            ..Intellipan::NEUTRAL
        },
    );
    let start = r.frames();
    let click = move |t: usize, _c: usize| if t == start { 1.0 } else { 0.0 };
    let out = r.run(0, 0, 130, click);
    let ch = chan(&out, 2, 0);
    let first_repeat = ch
        .iter()
        .enumerate()
        .skip(100)
        .find(|(_, v)| v.abs() > 0.05)
        .map(|(i, _)| i + start);
    let expect = (0.32 * FS) as usize;
    assert!(
        first_repeat.is_some_and(|i| i.abs_diff(start + expect) < 4),
        "{first_repeat:?} vs {}",
        start + expect
    );
}

#[test]
fn a_non_finite_intellipan_is_refused_and_changes_nothing() {
    let mut r = Rig::unity();
    set_fx(
        &mut r,
        Intellipan {
            echo: f32::NAN,
            ..Intellipan::NEUTRAL
        },
    );
    set_fx(
        &mut r,
        Intellipan {
            bright: f32::INFINITY,
            ..Intellipan::NEUTRAL
        },
    );
    let out = r.run(0, 0, SETTLE, tone(0.5, 440.0));
    assert!(out.iter().all(|v| v.is_finite()));
    assert!(gain_at(&mut r, 440.0).abs() < 1.0e-3);
}
// !SECTION: IntelliPan

// SECTION: EQ through the engine
#[test]
fn single_band_commands_edit_one_slot_each() {
    let mut r = Rig::unity();
    // Slot 11 is as good as any other.
    strip_band(&mut r, 11, band(11, EqKind::Bell, 1000.0, 9.0, 2.0));
    assert!((gain_at(&mut r, 1000.0) - 9.0).abs() < 0.1);
    strip_band(&mut r, 3, band(3, EqKind::LowCut, 1000.0, 0.0, 0.707));
    let cut = gain_at(&mut r, 1000.0);
    assert!((cut - (9.0 - 3.01)).abs() < 0.1, "both bands: {cut}");
    strip_band(&mut r, 11, EqBand::default_for(11));
    assert!((gain_at(&mut r, 1000.0) + 3.01).abs() < 0.1);
    strip_band(&mut r, 3, EqBand::default_for(3));
    assert!(gain_at(&mut r, 1000.0).abs() < 0.001);
}

#[test]
fn bus_eq_runs_all_twelve_slots() {
    let mut r = Rig::unity();
    let mut eq = default_eq();
    for (slot, b) in eq.iter_mut().enumerate() {
        *b = band(slot, EqKind::Bell, 1000.0, 1.0, 1.0);
    }
    for c in bus_eq_commands(0, &eq) {
        r.send(c);
    }
    let gain = gain_at(&mut r, 1000.0);
    assert!((gain - 12.0).abs() < 0.1, "{gain}");
}

#[test]
fn a_dynamic_band_ducks_loud_audio_only() {
    let mut r = Rig::unity();
    let mut b = band(1, EqKind::Bell, 4000.0, 0.0, 1.0);
    b.threshold_db = -24.0;
    b.range_db = -10.0;
    strip_band(&mut r, 1, b);
    let quiet = r.run(0, 0, SETTLE * 4, tone(0.02, 4000.0));
    let loud = r.run(0, 0, SETTLE * 4, tone(0.5, 4000.0));
    let quiet = db(peak(&tail(&quiet, 2, 0, 480)) / 0.02);
    let loud = db(peak(&tail(&loud, 2, 0, 480)) / 0.5);
    assert!(quiet.abs() < 0.1, "{quiet}");
    assert!((loud + 10.0).abs() < 0.3, "{loud}");
}

#[test]
fn eq_set_before_audio_arrives_is_in_place_from_the_first_block() {
    // The profile is applied while the strip has no input: no audible sweep afterwards.
    let mut r = Rig::new();
    r.attach_output(0, 2);
    r.route(0, 0, 0.0, false);
    strip_band(&mut r, 0, band(0, EqKind::LowShelf, 1000.0, -12.0, 0.707));
    r.process(1);
    r.attach_input(0, 2);
    let out = r.run(0, 0, SETTLE, dc(0.5));
    let want = 0.5 * 10f32.powf(-12.0 / 20.0);
    // ? The filter itself still has to charge up; the very first sample already shows the
    // ? full coefficient (a gliding band would start near 0.5).
    assert!(out[0] < 0.47, "first sample {}", out[0]);
    assert!((out[out.len() - 1] - want).abs() < 1.0e-4);
}

#[test]
fn a_bus_that_becomes_wider_does_not_replay_old_filter_memory() {
    let mut r = Rig::new();
    r.attach_input(0, 4);
    r.route(0, 0, 0.0, false);
    // A very resonant bus band keeps ringing in whatever state it is left in.
    r.send(C::SetBusEqBand {
        bus: BusId(0),
        band: 1,
        params: band(1, EqKind::Bell, 100.0, 24.0, 18.0),
    });
    let mut wide = r.h.ports.acquire_tap().expect("tap");
    let attach_wide = C::AttachBusTap {
        bus: BusId(0),
        slot: wide.slot(),
        channels: 4,
    };
    r.send(attach_wide);
    r.run(0, 0, 100, tone(0.5, 100.0));
    // Narrow the bus (only a stereo tap left), then widen it again over silence.
    let narrow = r.h.ports.acquire_tap().expect("tap");
    r.send(C::AttachBusTap {
        bus: BusId(0),
        slot: narrow.slot(),
        channels: 2,
    });
    r.send(C::DetachBusTap { slot: wide.slot() });
    r.run(0, 0, 1, dc(0.0));
    let mut sink = vec![0.0; 1 << 15];
    while wide.pop(&mut sink) > 0 {}
    r.send(attach_wide);
    r.run(0, 0, 2, dc(0.0));
    let n = wide.pop(&mut sink);
    assert_eq!(n, 2 * BLOCK * 4);
    assert_eq!(peak(&chan(&sink[..n], 4, 2)), 0.0);
    assert_eq!(peak(&chan(&sink[..n], 4, 3)), 0.0);
}
// !SECTION: EQ through the engine
