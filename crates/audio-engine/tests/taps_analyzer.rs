//! Bus taps (network sends) and the analyzer ring, through the real engine.

mod common;

use audio_engine::{AnalyzerPort, TapPort, tap_slot};
use audio_types::{
    AnalyzerSource, BusId, EQ_BANDS, EngineCommand as C, EqKind, StripId, default_eq, load_f32,
};
use common::*;
use std::sync::atomic::Ordering::Relaxed;

// SECTION: Helpers
fn attach_tap(r: &mut Rig, bus: u8, channels: u8) -> TapPort {
    let port = r.h.ports.acquire_tap().expect("free tap");
    r.send(C::AttachBusTap {
        bus: BusId(bus),
        slot: port.slot(),
        channels,
    });
    port
}

fn drain_tap(port: &mut TapPort) -> Vec<f32> {
    let mut all = Vec::new();
    let mut tmp = [0.0; 4096];
    loop {
        let n = port.pop(&mut tmp);
        if n == 0 {
            return all;
        }
        all.extend_from_slice(&tmp[..n]);
    }
}

fn drain_analyzer(port: &mut AnalyzerPort) -> Vec<f32> {
    let mut all = Vec::new();
    let mut tmp = [0.0; 4096];
    loop {
        let n = port.pop(&mut tmp);
        if n == 0 {
            return all;
        }
        all.extend_from_slice(&tmp[..n]);
    }
}

/// A different constant on every channel: channel `c` carries `0.1 * (c + 1)`.
fn numbered() -> impl Fn(usize, usize) -> f32 {
    |_, c| 0.1 * (c + 1) as f32
}

/// Every frame of `x` (interleaved, `channels` wide) is `want`.
fn assert_frames(x: &[f32], want: &[f32]) {
    assert_eq!(x.len() % want.len(), 0, "partial frame");
    for (i, frame) in x.chunks(want.len()).enumerate() {
        for (c, (&got, &w)) in frame.iter().zip(want).enumerate() {
            assert!(
                (got - w).abs() < 1.0e-6,
                "frame {i} channel {c}: {got} instead of {w}"
            );
        }
    }
}

fn analyze(r: &mut Rig, source: AnalyzerSource) {
    r.send(C::SetAnalyzer { source });
}

fn band_gain(r: &Rig, slot: usize) -> f32 {
    load_f32(&r.tel().analyzer_gain_db[slot])
}

/// Strip 0 (stereo) routed to bus 0 at unity, with no output device anywhere.
fn input_only() -> Rig {
    let mut r = Rig::new();
    r.attach_input(0, 2);
    r.route(0, 0, 0.0, false);
    r.run(0, 0, SETTLE, dc(0.0));
    r
}
// !SECTION: Helpers

// SECTION: Bus taps
#[test]
fn a_tapped_bus_without_a_device_is_active() {
    let mut r = input_only();
    let mut tap = attach_tap(&mut r, 0, 2);
    r.run(0, 0, 4, numbered());
    let got = drain_tap(&mut tap);
    assert_eq!(got.len(), 4 * BLOCK * 2);
    assert_frames(&got, &[0.1, 0.2]);
    // The bus is metered like any other active bus.
    assert!(load_f32(&r.tel().buses[0].peak_db[0]) > -21.0);
    assert_eq!(r.h.stats.tap_overruns.load(Relaxed), 0);
}

#[test]
fn several_taps_of_one_bus_get_the_same_audio_beside_the_device_output() {
    let mut r = Rig::unity();
    r.run(0, 0, SETTLE, dc(0.0));
    let mut a = attach_tap(&mut r, 0, 2);
    let mut b = attach_tap(&mut r, 0, 2);
    let mut mono = attach_tap(&mut r, 0, 1);
    let mut wide = attach_tap(&mut r, 0, 4);
    let out = r.run(0, 0, 8, |t, c| tone(0.5, 997.0)(t, c) * (c + 1) as f32);
    let (a, b) = (drain_tap(&mut a), drain_tap(&mut b));
    assert_eq!(a, out, "a tap carries exactly what the device gets");
    assert_eq!(b, out);
    // Fewer channels: the first ones. More channels than the device has: silence.
    assert_eq!(drain_tap(&mut mono), chan(&out, 2, 0));
    let wide = drain_tap(&mut wide);
    assert_eq!(chan(&wide, 4, 0), chan(&out, 2, 0));
    assert_eq!(chan(&wide, 4, 1), chan(&out, 2, 1));
    assert_eq!(peak(&chan(&wide, 4, 2)), 0.0);
    assert_eq!(peak(&chan(&wide, 4, 3)), 0.0);
}

#[test]
fn a_tap_does_not_need_the_device_output_and_survives_its_detach() {
    let mut r = Rig::unity();
    r.run(0, 0, SETTLE, dc(0.0));
    let mut tap = attach_tap(&mut r, 0, 2);
    r.run(0, 0, 2, numbered());
    assert_frames(&drain_tap(&mut tap), &[0.1, 0.2]);
    r.send(C::DetachBusOutput { bus: BusId(0) });
    let out = r.run(0, 0, 2, numbered());
    assert!(out.is_empty());
    assert_frames(&drain_tap(&mut tap), &[0.1, 0.2]);
}

#[test]
fn bus_width_comes_from_the_device_else_from_the_widest_tap() {
    let mut r = Rig::new();
    r.attach_input(0, 6);
    r.route(0, 0, 0.0, false);
    r.run(0, 0, SETTLE, dc(0.0));
    // No device: the 4-channel tap makes the bus 4 wide (it starts as stereo).
    let mut quad = attach_tap(&mut r, 0, 4);
    let mut stereo = attach_tap(&mut r, 0, 2);
    r.run(0, 0, SETTLE, numbered());
    let got = drain_tap(&mut quad);
    // ? The strip folds channels 5 and 6 into the narrower bus, so only compare the tail's
    // ? first two channels against the stereo tap and check that 3 and 4 carry signal.
    assert!(peak(&tail(&got, 4, 2, BLOCK)) > 0.2, "channel 3 is carried");
    assert!(peak(&tail(&got, 4, 3, BLOCK)) > 0.3, "channel 4 is carried");
    let narrow = drain_tap(&mut stereo);
    assert_eq!(chan(&narrow, 2, 0), chan(&got, 4, 0));
    assert_eq!(chan(&narrow, 2, 1), chan(&got, 4, 1));

    // A stereo device now decides the width; the 4-channel tap gets silence above it.
    r.attach_output(0, 2);
    drain_tap(&mut quad);
    r.run(0, 0, 4, numbered());
    let got = drain_tap(&mut quad);
    assert_eq!(peak(&chan(&got, 4, 2)), 0.0);
    assert_eq!(peak(&chan(&got, 4, 3)), 0.0);
}

#[test]
fn a_reused_ring_starts_empty_and_frame_aligned() {
    let mut r = Rig::unity();
    r.run(0, 0, SETTLE, dc(0.0));
    let mut first = attach_tap(&mut r, 0, 1);
    let slot = first.slot();
    r.run(0, 0, 3, dc(0.9));
    assert!(!drain_tap(&mut first).is_empty());
    r.run(0, 0, 3, dc(0.9)); // leftovers stay in the ring

    // While the engine still writes, the ring is not given out again.
    r.send(C::DetachBusTap { slot });
    assert!(!r.h.ports.tap_quiet(slot));
    r.h.ports.release_tap(first);
    let other = r.h.ports.acquire_tap().expect("another ring");
    assert_ne!(other.slot(), slot, "still busy");
    r.h.ports.release_tap(other);

    r.settle();
    assert!(r.h.ports.tap_quiet(slot));
    let mut again = r.h.ports.acquire_tap().expect("free tap");
    assert_eq!(again.slot(), slot);
    assert!(drain_tap(&mut again).is_empty(), "no stale audio");
    r.send(C::AttachBusTap {
        bus: BusId(0),
        slot,
        channels: 2,
    });
    r.run(0, 0, 3, numbered());
    let got = drain_tap(&mut again);
    assert_eq!(got.len(), 3 * BLOCK * 2);
    assert_frames(&got, &[0.1, 0.2]);
}

#[test]
fn re_attaching_with_another_width_keeps_the_reader_on_frame_boundaries() {
    let mut r = Rig::unity();
    r.run(0, 0, SETTLE, dc(0.0));
    let mut tap = attach_tap(&mut r, 0, 1);
    r.run(0, 0, 1, numbered());
    // The reader is not done: an odd number of samples is left in the ring.
    let mut three = [0.0; 3];
    assert_eq!(tap.pop(&mut three), 3);
    r.send(C::AttachBusTap {
        bus: BusId(0),
        slot: tap.slot(),
        channels: 2,
    });
    r.run(0, 0, 2, numbered());
    let got = drain_tap(&mut tap);
    // 125 old mono samples, one sample of padding, then whole stereo frames.
    assert_eq!(got.len(), 126 + 2 * BLOCK * 2);
    assert_frames(&got[..125], &[0.1]);
    assert_eq!(got[125], 0.0);
    assert_frames(&got[126..], &[0.1, 0.2]);
}

#[test]
fn a_full_tap_ring_drops_blocks_and_counts_them() {
    let mut r = input_only();
    let mut tap = attach_tap(&mut r, 0, 2);
    // The ring holds 128 stereo blocks; nobody reads it.
    r.run(0, 0, 150, numbered());
    assert_eq!(r.h.stats.tap_overruns.load(Relaxed), 22);
    let got = drain_tap(&mut tap);
    assert_eq!(got.len(), 128 * BLOCK * 2);
    assert_frames(&got, &[0.1, 0.2]);
}

#[test]
fn a_muted_bus_that_gets_its_first_tap_is_silent_from_the_first_sample() {
    // The bus is idle (no device, no sends) while it is muted and turned up.
    let mut r = Rig::new();
    r.attach_input(0, 2);
    r.send(C::SetBusMute {
        bus: BusId(0),
        mute: true,
    });
    r.settle();
    let mut tap = attach_tap(&mut r, 0, 2);
    r.route(0, 0, 0.0, false);
    r.run(0, 0, 10, dc(0.5));
    assert_eq!(peak(&drain_tap(&mut tap)), 0.0);
}

#[test]
fn taps_follow_bus_gain_and_eq() {
    let mut r = input_only();
    let mut tap = attach_tap(&mut r, 0, 2);
    r.send(C::SetBusGain {
        bus: BusId(0),
        gain_db: -6.0,
    });
    for c in bus_eq_commands(0, &{
        let mut eq = default_eq();
        eq[1] = band(1, EqKind::Bell, 1000.0, -6.0, 1.0);
        eq
    }) {
        r.send(c);
    }
    r.run(0, 0, SETTLE * 3, tone(0.5, 1000.0));
    // -6 dB from the fader and -6 dB from the bell at the tone's own frequency.
    let got = drain_tap(&mut tap);
    let gain = db(rms(&tail(&got, 2, 0, 4800)) / (0.5 / 2f32.sqrt()));
    assert!((gain + 12.0).abs() < 0.1, "{gain}");
}
// !SECTION: Bus taps

// SECTION: Analyzer
#[test]
fn analyzer_gets_the_post_eq_mono_mix_of_a_strip() {
    let mut r = Rig::unity();
    let mut an = r.h.ports.acquire_analyzer().expect("analyzer");
    assert!(r.h.ports.acquire_analyzer().is_none(), "there is only one");
    r.run(0, 0, SETTLE, dc(0.0));
    assert!(drain_analyzer(&mut an).is_empty(), "off by default");

    analyze(&mut r, AnalyzerSource::Strip(StripId(0)));
    let lr = |_: usize, c: usize| if c == 0 { 0.2 } else { 0.6 };
    r.run(0, 0, 3, lr);
    let got = drain_analyzer(&mut an);
    assert_eq!(got.len(), 3 * BLOCK);
    assert_frames(&got, &[0.4]);

    // Mute and fader come later in the strip: the analyzer still sees the signal.
    r.send(C::SetStripMute {
        strip: StripId(0),
        mute: true,
    });
    r.send(C::SetStripGain {
        strip: StripId(0),
        gain_db: -40.0,
    });
    r.run(0, 0, SETTLE, lr);
    drain_analyzer(&mut an);
    let out = r.run(0, 0, 2, lr);
    assert_eq!(peak(&out), 0.0);
    assert_frames(&drain_analyzer(&mut an), &[0.4]);

    // The EQ is before the tap.
    r.send(C::SetStripEqBand {
        strip: StripId(0),
        band: 0,
        params: band(0, EqKind::LowShelf, 500.0, -12.0, 0.707),
    });
    r.run(0, 0, SETTLE * 4, lr);
    drain_analyzer(&mut an);
    r.run(0, 0, 1, lr);
    let got = drain_analyzer(&mut an);
    let want = 0.4 * 10f32.powf(-12.0 / 20.0);
    assert!((got[BLOCK - 1] - want).abs() < 1.0e-3, "{}", got[BLOCK - 1]);

    analyze(&mut r, AnalyzerSource::Off);
    r.run(0, 0, 3, lr);
    assert!(drain_analyzer(&mut an).is_empty());
}

#[test]
fn analyzer_gets_a_bus_before_its_gain_and_silence_when_nothing_is_there() {
    let mut r = Rig::unity();
    let mut an = r.h.ports.acquire_analyzer().expect("analyzer");
    r.send(C::SetBusMute {
        bus: BusId(0),
        mute: true,
    });
    r.run(0, 0, SETTLE, numbered());
    analyze(&mut r, AnalyzerSource::Bus(BusId(0)));
    r.run(0, 0, 3, numbered());
    let got = drain_analyzer(&mut an);
    assert_eq!(got.len(), 3 * BLOCK);
    assert_frames(&got, &[0.15]);

    // An unattached strip and an idle bus give silence, never another channel's old audio.
    // (Strip 4 shares its scratch block with strip 0, which has signal.)
    for source in [
        AnalyzerSource::Strip(StripId(4)),
        AnalyzerSource::Strip(StripId(1)),
        AnalyzerSource::Bus(BusId(9)),
    ] {
        analyze(&mut r, source);
        r.run(0, 0, 3, numbered());
        let got = drain_analyzer(&mut an);
        assert_eq!(got.len(), 3 * BLOCK, "{source:?}");
        assert_eq!(peak(&got), 0.0, "{source:?}");
    }
}

#[test]
fn a_full_analyzer_ring_drops_blocks() {
    let mut r = Rig::unity();
    let mut an = r.h.ports.acquire_analyzer().expect("analyzer");
    analyze(&mut r, AnalyzerSource::Strip(StripId(0)));
    r.run(0, 0, 200, dc(0.25));
    let got = drain_analyzer(&mut an);
    assert_eq!(got.len(), audio_engine::ANALYZER_RING_SAMPLES);
    // And it carries on once there is room again.
    r.run(0, 0, 1, dc(0.25));
    assert_eq!(drain_analyzer(&mut an).len(), BLOCK);
}

#[test]
fn telemetry_reports_the_gain_each_band_of_the_analyzed_channel_applies() {
    let mut r = Rig::unity();
    let mut eq = default_eq();
    eq[1] = band(1, EqKind::Bell, 4000.0, 5.0, 1.0);
    eq[4] = band(4, EqKind::Bell, 4000.0, 0.0, 1.0);
    eq[4].threshold_db = -30.0;
    eq[4].range_db = -9.0;
    eq[5] = band(5, EqKind::LowCut, 40.0, 7.0, 0.707);
    eq[6] = band(6, EqKind::Bell, 200.0, 8.0, 1.0);
    eq[6].enabled = false;
    for (slot, &params) in (0_u8..).zip(&eq) {
        r.send(C::SetStripEqBand {
            strip: StripId(0),
            band: slot,
            params,
        });
    }
    r.run(0, 0, SETTLE, tone(0.5, 4000.0));
    for slot in 0..EQ_BANDS {
        assert_eq!(band_gain(&r, slot), 0.0, "nothing is analyzed yet");
    }

    analyze(&mut r, AnalyzerSource::Strip(StripId(0)));
    r.run(0, 0, SETTLE * 4, tone(0.5, 4000.0));
    assert_eq!(band_gain(&r, 1), 5.0);
    assert!((band_gain(&r, 4) + 9.0).abs() < 0.3, "{}", band_gain(&r, 4));
    assert_eq!(band_gain(&r, 5), 0.0, "a cut has no gain");
    assert_eq!(band_gain(&r, 6), 0.0, "disabled");
    // Quiet again: the dynamic part lets go.
    r.run(0, 0, 800, dc(0.0));
    assert_eq!(band_gain(&r, 4), 0.0);

    // Another source must not inherit these numbers.
    analyze(&mut r, AnalyzerSource::Bus(BusId(0)));
    r.run(0, 0, 1, tone(0.5, 4000.0));
    for slot in 0..EQ_BANDS {
        assert_eq!(band_gain(&r, slot), 0.0, "slot {slot}");
    }
    r.send(C::SetBusEqBand {
        bus: BusId(0),
        band: 2,
        params: band(2, EqKind::HighShelf, 8000.0, -3.0, 0.707),
    });
    r.run(0, 0, SETTLE * 2, tone(0.5, 4000.0));
    assert_eq!(band_gain(&r, 2), -3.0);
    analyze(&mut r, AnalyzerSource::Off);
    r.run(0, 0, 1, dc(0.0));
    assert_eq!(band_gain(&r, 2), 0.0);
}

#[test]
fn invalid_tap_commands_leave_the_rings_alone() {
    let mut r = input_only();
    let mut tap = attach_tap(&mut r, 0, 2);
    r.run(0, 0, 1, numbered());
    drain_tap(&mut tap);
    let before = r.h.stats.rejected_commands.load(Relaxed);
    r.send(C::AttachBusTap {
        bus: BusId(16),
        slot: tap.slot(),
        channels: 2,
    });
    r.send(C::AttachBusTap {
        bus: BusId(0),
        slot: tap.slot(),
        channels: 9,
    });
    r.send(C::DetachBusTap {
        slot: audio_engine::output_slot(0),
    });
    r.run(0, 0, 1, numbered());
    assert_eq!(r.h.stats.rejected_commands.load(Relaxed) - before, 3);
    assert_frames(&drain_tap(&mut tap), &[0.1, 0.2]);
    // Detaching a tap that was never attached is harmless and not an error.
    r.send(C::DetachBusTap { slot: tap_slot(7) });
    r.run(0, 0, 1, numbered());
    assert_eq!(r.h.stats.rejected_commands.load(Relaxed) - before, 3);
}
// !SECTION: Analyzer
