//! RT-safety: no allocation in `process_block`, no poisoning by hostile input or commands.
//! (CLAUDE.md law 1; PLAN.md §11 S1 "10 000 x process_block(128) inside assert_no_alloc while
//! another thread floods commands".)

mod common;

use assert_no_alloc::assert_no_alloc;
use audio_engine::{EngineHandles, create_engine, input_slot, output_slot, tap_slot};
use audio_types::{
    AnalyzerSource, BusId, ClockDomain, Compressor, ENGINE_BLOCK_FRAMES, EQ_BANDS,
    EngineCommand as C, EqBand, EqKind, Gate, Intellipan, PortSlot, RouteSend, StripDsp, StripId,
    default_eq,
};
use common::{BLOCK, bus_eq_commands, dsp_commands, sine};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::Arc;
use std::thread;

// SECTION: Proof that the guard works
/// If the checking allocator were silently not installed, every "no alloc" test in this
/// crate would pass vacuously. So prove it fires: a child copy of this test binary allocates
/// inside `assert_no_alloc` and must die.
#[cfg(debug_assertions)]
#[test]
fn the_allocation_guard_is_armed() {
    const CHILD: &str = "AUDIO_ENGINE_GUARD_CHILD";
    if std::env::var_os(CHILD).is_some() {
        assert_no_alloc(|| {
            let v = vec![1_u8; 64];
            std::hint::black_box(&v);
        });
        // Only reachable if the allocator did not abort us.
        std::process::exit(42);
    }
    let status = std::process::Command::new(std::env::current_exe().expect("test exe path"))
        .args([
            "the_allocation_guard_is_armed",
            "--exact",
            "--test-threads=1",
        ])
        .env(CHILD, "1")
        .stderr(std::process::Stdio::null())
        .status()
        .expect("spawn child test");
    assert_ne!(
        status.code(),
        Some(42),
        "allocation inside assert_no_alloc was NOT caught"
    );
    assert!(
        !status.success(),
        "child should have been aborted by the allocator"
    );
}
// !SECTION: Proof that the guard works

// SECTION: Random command generator
// * xorshift, so the test needs no external RNG crate.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    /// Mostly sane values, sometimes extreme or non-finite.
    fn float(&mut self, lo: f32, hi: f32) -> f32 {
        match self.below(20) {
            0 => f32::NAN,
            1 => f32::INFINITY,
            2 => f32::NEG_INFINITY,
            3 => f32::MAX,
            4 => f32::MIN,
            5 => 0.0,
            _ => lo + (hi - lo) * (self.below(10_001) as f32 / 10_000.0),
        }
    }
    fn strip(&mut self) -> StripId {
        StripId(self.below(20) as u8) // 16..20 are invalid on purpose
    }
    fn bus(&mut self) -> BusId {
        BusId(self.below(20) as u8)
    }
}

fn random_band(r: &mut Rng) -> EqBand {
    EqBand {
        enabled: r.below(3) != 0,
        kind: EqKind::ALL[r.below(6) as usize],
        freq_hz: r.float(1.0, 30_000.0),
        gain_db: r.float(-30.0, 30.0),
        q: r.float(0.0, 30.0),
        threshold_db: r.float(-90.0, 6.0),
        // Half static, half dynamic.
        range_db: if r.below(2) == 0 {
            0.0
        } else {
            r.float(-30.0, 30.0)
        },
    }
}

fn random_command(r: &mut Rng) -> C {
    match r.below(30) {
        // IntelliPan: values partly out of range (the engine clamps), often exactly zero so the
        // bypass switches on and off while the delay lines hold sound.
        29 => {
            let v = |r: &mut Rng, lo: f32| {
                if r.below(3) == 0 {
                    0.0
                } else {
                    r.float(lo, 1.2)
                }
            };
            C::SetStripFx {
                strip: r.strip(),
                fx: Intellipan {
                    bright: v(r, -1.2),
                    echo: v(r, -0.2),
                    mod_rate: v(r, -0.2),
                    mod_depth: v(r, -0.2),
                    mod_bass: v(r, -0.2),
                    mod_bass_hz: v(r, -0.2),
                },
            }
        }
        18 | 19 => C::SetStripEqBand {
            strip: r.strip(),
            band: r.below(14) as u8, // 12 and 13 are invalid on purpose
            params: random_band(r),
        },
        20 => C::SetBusEqBand {
            bus: r.bus(),
            band: r.below(14) as u8,
            params: random_band(r),
        },
        21 => C::SetStripDepth {
            strip: r.strip(),
            depth: r.float(-0.5, 1.5),
        },
        22 | 23 => C::AttachBusTap {
            bus: r.bus(),
            slot: PortSlot(44 + r.below(24) as u8),
            channels: r.below(11) as u8,
        },
        24 => C::DetachBusTap {
            slot: PortSlot(44 + r.below(24) as u8),
        },
        25 => C::SetAnalyzer {
            source: match r.below(3) {
                0 => AnalyzerSource::Off,
                1 => AnalyzerSource::Strip(r.strip()),
                _ => AnalyzerSource::Bus(r.bus()),
            },
        },
        26 => C::SetStripGate {
            strip: r.strip(),
            gate: Gate {
                enabled: r.below(2) == 0,
                threshold_db: r.float(-90.0, -10.0),
                attack_ms: r.float(0.0, 50.0),
                release_ms: r.float(0.0, 500.0),
            },
        },
        27 => C::SetStripComp {
            strip: r.strip(),
            comp: Compressor {
                enabled: r.below(2) == 0,
                threshold_db: r.float(-60.0, 0.0),
                ratio: r.float(0.0, 30.0),
                attack_ms: r.float(0.0, 100.0),
                release_ms: r.float(0.0, 1000.0),
                makeup_db: r.float(-10.0, 30.0),
            },
        },
        28 => C::SetStripLimit {
            strip: r.strip(),
            limit_db: r.float(-60.0, 30.0),
        },
        // Clock-domain churn: strips flip between the master clock and drift-corrected
        // external clocks (with hostile targets) while audio is flowing through the adapters.
        16 | 17 => C::SetStripClock {
            strip: r.strip(),
            clock: if r.below(3) == 0 {
                ClockDomain::Master
            } else {
                ClockDomain::External {
                    target_ms: r.float(0.0, 600.0),
                }
            },
        },
        0 => C::SetStripGain {
            strip: r.strip(),
            gain_db: r.float(-90.0, 24.0),
        },
        1 => C::SetStripPan {
            strip: r.strip(),
            pan: r.float(-1.0, 1.0),
        },
        2 => C::SetStripMute {
            strip: r.strip(),
            mute: r.below(4) == 0,
        },
        3 => C::SetStripSolo {
            strip: r.strip(),
            solo: r.below(6) == 0,
        },
        // A few slots of one strip get changed again and again, so they glide, fade and
        // swap kinds while audio runs through them.
        4 | 5 => C::SetStripEqBand {
            strip: StripId(r.below(4) as u8),
            band: r.below(3) as u8,
            params: random_band(r),
        },
        6 | 7 => C::SetRouteSend {
            strip: r.strip(),
            bus: r.bus(),
            send: RouteSend {
                enabled: r.below(3) != 0,
                gain_db: r.float(-60.0, 12.0),
                pre_fader: r.below(2) == 0,
            },
        },
        8 => C::SetBusGain {
            bus: r.bus(),
            gain_db: r.float(-60.0, 12.0),
        },
        9 => C::SetBusMute {
            bus: r.bus(),
            mute: r.below(5) == 0,
        },
        10 => C::SetBusEqBand {
            bus: BusId(r.below(2) as u8),
            band: r.below(12) as u8,
            params: random_band(r),
        },
        11 => C::SetBusRecord {
            bus: r.bus(),
            enabled: r.below(2) == 0,
        },
        // Attach/detach churn, with valid and invalid slots and channel counts.
        12 => C::AttachStripInput {
            strip: r.strip(),
            slot: PortSlot(r.below(68) as u8),
            channels: r.below(11) as u8,
        },
        13 => C::DetachStripInput { strip: r.strip() },
        14 => C::AttachBusOutput {
            bus: r.bus(),
            slot: PortSlot(r.below(68) as u8),
            channels: r.below(11) as u8,
        },
        _ => C::DetachBusOutput { bus: r.bus() },
    }
}
// !SECTION: Random command generator

/// Ordinary commands that put the engine back into a known-good state: everything detached,
/// all parameters at defaults, strips `0..n_strips` -> bus 0 post-fader at unity, then
/// strips `0..n_strips` re-attached to their own input slots and buses `0..n_buses` to theirs.
fn reset_commands(n_strips: u8, n_buses: u8) -> Vec<C> {
    let mut v = Vec::new();
    for i in 0..16u8 {
        v.push(C::DetachStripInput { strip: StripId(i) });
        v.push(C::DetachBusOutput { bus: BusId(i) });
        v.push(C::DetachBusTap {
            slot: tap_slot(usize::from(i)),
        });
    }
    v.push(C::SetAnalyzer {
        source: AnalyzerSource::Off,
    });
    for i in 0..16u8 {
        let s = StripId(i);
        let b = BusId(i);
        v.push(C::SetStripGain {
            strip: s,
            gain_db: 0.0,
        });
        v.push(C::SetStripPan { strip: s, pan: 0.0 });
        v.push(C::SetStripMute {
            strip: s,
            mute: false,
        });
        v.push(C::SetStripSolo {
            strip: s,
            solo: false,
        });
        v.push(C::SetStripClock {
            strip: s,
            clock: ClockDomain::Master,
        });
        v.extend(dsp_commands(i, &StripDsp::default()));
        v.push(C::SetStripDepth {
            strip: s,
            depth: 0.0,
        });
        v.push(C::SetStripFx {
            strip: s,
            fx: Intellipan::NEUTRAL,
        });
        for j in 0..16u8 {
            v.push(C::SetRouteSend {
                strip: s,
                bus: BusId(j),
                send: RouteSend {
                    enabled: i < n_strips && j == 0,
                    gain_db: 0.0,
                    pre_fader: false,
                },
            });
        }
        v.push(C::SetBusGain {
            bus: b,
            gain_db: 0.0,
        });
        v.push(C::SetBusMute {
            bus: b,
            mute: false,
        });
        v.extend(bus_eq_commands(i, &default_eq()));
        v.push(C::SetBusRecord {
            bus: b,
            enabled: false,
        });
    }
    for i in 0..n_strips {
        v.push(C::AttachStripInput {
            strip: StripId(i),
            slot: input_slot(i as usize),
            channels: 2,
        });
    }
    for j in 0..n_buses {
        v.push(C::AttachBusOutput {
            bus: BusId(j),
            slot: output_slot(j as usize),
            channels: 2,
        });
    }
    v
}

#[test]
fn ten_thousand_blocks_under_a_command_flood_never_allocate() {
    let (mut engine, h) = create_engine();
    let EngineHandles {
        commands,
        mut ports,
        telemetry,
        stats,
    } = h;

    // ? `commands` is a `Producer`, which is single-owner: it moves into the flooder thread
    // ? below and comes back through `join()` when the flood is over.
    // 4 stereo strips -> bus 0, 2 stereo buses, recorder on bus 0.
    let mut ins: Vec<_> = (0..4).map(|_| ports.acquire_input().unwrap()).collect();
    let mut outs: Vec<_> = (0..2).map(|_| ports.acquire_output().unwrap()).collect();
    let mut rec = ports.acquire_recorder(BusId(0)).unwrap();
    // The flood attaches, moves and detaches taps and the analyzer at random: drain them all.
    let mut taps: Vec<_> = (0..16).map(|_| ports.acquire_tap().unwrap()).collect();
    let mut analyzer = ports.acquire_analyzer().unwrap();
    let mut analyzed = 0_u64;
    let mut tapped = 0_u64;
    let mut commands = commands;
    for (i, p) in ins.iter().enumerate() {
        commands
            .push(C::AttachStripInput {
                strip: StripId(i as u8),
                slot: p.slot(),
                channels: 2,
            })
            .unwrap();
        commands
            .push(C::SetRouteSend {
                strip: StripId(i as u8),
                bus: BusId(0),
                send: RouteSend {
                    enabled: true,
                    gain_db: 0.0,
                    pre_fader: i % 2 == 0,
                },
            })
            .unwrap();
    }
    for (j, p) in outs.iter().enumerate() {
        commands
            .push(C::AttachBusOutput {
                bus: BusId(j as u8),
                slot: p.slot(),
                channels: 2,
            })
            .unwrap();
    }
    commands
        .push(C::SetBusRecord {
            bus: BusId(0),
            enabled: true,
        })
        .unwrap();
    engine.process_block(BLOCK); // apply the setup before the flood starts
    let setup_rejected = stats.rejected_commands.load(Relaxed);
    assert_eq!(setup_rejected, 0, "setup commands must all be valid");

    // The flooder owns the producer half of the queue from now on.
    let stop = Arc::new(AtomicBool::new(false));
    let sent = Arc::new(AtomicU64::new(0));
    let flooder = {
        let (stop, sent) = (Arc::clone(&stop), Arc::clone(&sent));
        thread::spawn(move || {
            let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
            while !stop.load(Relaxed) {
                if commands.push(random_command(&mut rng)).is_ok() {
                    sent.fetch_add(1, Relaxed);
                } else {
                    std::hint::spin_loop(); // queue full: the RT thread is behind, keep pushing
                }
            }
            commands // hand the producer back so we can reset the engine afterwards
        })
    };

    let block = sine(2, 0.3, 440.0, 0, BLOCK);
    let mut sink = vec![0.0_f32; BLOCK * 2 * 4];
    let mut non_finite = 0_u64;
    for _ in 0..10_000 {
        for p in ins.iter_mut() {
            p.push(&block); // partial pushes are fine: a detached strip's ring just fills up
        }
        // Explicit guard in addition to the one inside process_block.
        assert_no_alloc(|| engine.process_block(ENGINE_BLOCK_FRAMES));
        for p in outs.iter_mut() {
            let n = p.pop(&mut sink);
            non_finite += sink[..n].iter().filter(|v| !v.is_finite()).count() as u64;
        }
        let n = rec.pop(&mut sink);
        non_finite += sink[..n].iter().filter(|v| !v.is_finite()).count() as u64;
        for tap in taps.iter_mut() {
            let n = tap.pop(&mut sink);
            tapped += n as u64;
            non_finite += sink[..n].iter().filter(|v| !v.is_finite()).count() as u64;
        }
        let n = analyzer.pop(&mut sink);
        analyzed += n as u64;
        non_finite += sink[..n].iter().filter(|v| !v.is_finite()).count() as u64;
    }
    stop.store(true, Relaxed);
    let mut commands = flooder.join().expect("flooder thread");

    let sent = sent.load(Relaxed);
    let rejected = stats.rejected_commands.load(Relaxed);
    println!("flood: {sent} commands sent, {rejected} rejected, {non_finite} non-finite samples");
    assert!(sent > 10_000, "flood too weak to mean anything: {sent}");
    assert!(
        rejected > 1_000,
        "garbage commands should have been rejected: {rejected}"
    );
    assert_eq!(non_finite, 0, "NaN/inf reached a ring");
    // The new paths really ran inside the allocation guard.
    assert!(tapped > 0, "no tap was ever written");
    assert!(analyzed > 0, "the analyzer was never written");

    // ---- The engine must still work normally after all that abuse. ----
    for c in reset_commands(4, 2) {
        while commands.push(c).is_err() {
            engine.process_block(BLOCK); // queue full: let the engine drain some
        }
    }
    for _ in 0..8 {
        engine.process_block(BLOCK); // 8 x 256 = a full queue of 2048
    }
    // Clear what's left in the output rings, then feed DC and check the exact mix.
    for p in outs.iter_mut() {
        while p.pop(&mut sink) > 0 {}
    }
    while rec.pop(&mut sink) > 0 {}
    let dc: Vec<f32> = vec![0.1; BLOCK * 2];
    let mut last = [0.0_f32; 2];
    for _ in 0..common::SETTLE * 3 {
        for p in ins.iter_mut() {
            p.push(&dc);
        }
        engine.process_block(BLOCK);
        while outs[1].pop(&mut sink) > 0 {}
        let n = outs[0].pop(&mut sink);
        last = [sink[n - 2], sink[n - 1]];
    }
    for v in last {
        assert!((v - 0.4).abs() < 1.0e-5, "engine did not recover: {v}");
    }
    assert!(telemetry.rt_load_permille.load(Relaxed) < u32::MAX);
}

/// The most violent band there is: +24 dB at Q 18, dynamic when `range_db` is non-zero.
fn hot_band(freq_hz: f32, range_db: f32) -> EqBand {
    EqBand {
        enabled: true,
        kind: EqKind::Bell,
        freq_hz,
        gain_db: 24.0,
        q: 18.0,
        threshold_db: -80.0,
        range_db,
    }
}

#[test]
fn hostile_audio_at_maximum_gain_cannot_poison_the_engine() {
    let (mut engine, h) = create_engine();
    let EngineHandles {
        mut commands,
        mut ports,
        telemetry,
        ..
    } = h;
    let mut ins: Vec<_> = (0..2).map(|_| ports.acquire_input().unwrap()).collect();
    let mut out = ports.acquire_output().unwrap();

    let max_dsp = StripDsp {
        gate: Gate {
            enabled: true,
            threshold_db: -100.0,
            attack_ms: 0.1,
            release_ms: 1.0,
        },
        eq: [hot_band(100.0, 0.0); EQ_BANDS],
        comp: Compressor {
            enabled: true,
            threshold_db: 0.0,
            ratio: 100.0,
            attack_ms: 0.1,
            release_ms: 5.0,
            makeup_db: 24.0,
        },
        // Worst case: the limiter is on and has to act on every block.
        limit_db: -20.0,
        ..StripDsp::default()
    };
    for (i, p) in ins.iter().enumerate() {
        let s = StripId(i as u8);
        commands
            .push(C::AttachStripInput {
                strip: s,
                slot: p.slot(),
                channels: 2,
            })
            .unwrap();
        commands
            .push(C::SetStripGain {
                strip: s,
                gain_db: 24.0,
            })
            .unwrap();
        // Strip 1 also gets dynamic bands and the full depth filter.
        let mut dsp = max_dsp;
        if i == 1 {
            dsp.eq = [hot_band(100.0, 24.0); EQ_BANDS];
            commands
                .push(C::SetStripDepth {
                    strip: s,
                    depth: 1.0,
                })
                .unwrap();
        }
        // Every IntelliPan effect at its strongest, on both strips, under hostile audio.
        commands
            .push(C::SetStripFx {
                strip: s,
                fx: Intellipan {
                    bright: 1.0,
                    echo: 1.0,
                    mod_rate: 1.0,
                    mod_depth: 1.0,
                    mod_bass: 4.0,
                    mod_bass_hz: 4000.0,
                },
            })
            .unwrap();
        for c in dsp_commands(i as u8, &dsp) {
            commands.push(c).unwrap();
        }
        commands
            .push(C::SetRouteSend {
                strip: s,
                bus: BusId(0),
                send: RouteSend {
                    enabled: true,
                    gain_db: 24.0,
                    pre_fader: false,
                },
            })
            .unwrap();
    }
    commands
        .push(C::AttachBusOutput {
            bus: BusId(0),
            slot: out.slot(),
            channels: 2,
        })
        .unwrap();
    commands
        .push(C::SetBusGain {
            bus: BusId(0),
            gain_db: 24.0,
        })
        .unwrap();
    for c in bus_eq_commands(0, &[hot_band(80.0, 24.0); EQ_BANDS]) {
        commands.push(c).unwrap();
    }
    engine.process_block(BLOCK);

    // Hostile input: the worst finite values, NaN and infinity, in a rotating pattern.
    let poison = [
        f32::MAX,
        f32::MIN,
        f32::NAN,
        f32::INFINITY,
        f32::NEG_INFINITY,
        3.0e38,
        -1.0e30,
        0.5,
    ];
    let mut sink = vec![0.0_f32; BLOCK * 2 * 2];
    let mut bad = 0;
    for blk in 0..300 {
        let samples: Vec<f32> = (0..BLOCK * 2)
            .map(|i| poison[(i / 2 + blk) % poison.len()])
            .collect();
        for p in ins.iter_mut() {
            p.push(&samples);
        }
        engine.process_block(BLOCK);
        let n = out.pop(&mut sink);
        bad += sink[..n].iter().filter(|v| !v.is_finite()).count();
    }
    assert_eq!(bad, 0, "non-finite samples reached the output ring");
    for s in 0..2 {
        for ch in 0..2 {
            assert!(audio_types::load_f32(&telemetry.strips[s].peak_db[ch]).is_finite());
            assert!(audio_types::load_f32(&telemetry.strips[s].rms_db[ch]).is_finite());
            assert!(audio_types::load_f32(&telemetry.buses[0].peak_db[ch]).is_finite());
        }
    }

    // Back to normal parameters and normal audio: the output must be exactly clean again.
    for i in 0..2u8 {
        let s = StripId(i);
        commands
            .push(C::SetStripGain {
                strip: s,
                gain_db: 0.0,
            })
            .unwrap();
        for c in dsp_commands(i, &StripDsp::default()) {
            commands.push(c).unwrap();
        }
        commands
            .push(C::SetStripDepth {
                strip: s,
                depth: 0.0,
            })
            .unwrap();
        commands
            .push(C::SetStripFx {
                strip: s,
                fx: Intellipan::NEUTRAL,
            })
            .unwrap();
        commands
            .push(C::SetRouteSend {
                strip: s,
                bus: BusId(0),
                send: RouteSend {
                    enabled: true,
                    gain_db: 0.0,
                    pre_fader: false,
                },
            })
            .unwrap();
    }
    commands
        .push(C::SetBusGain {
            bus: BusId(0),
            gain_db: 0.0,
        })
        .unwrap();
    for c in bus_eq_commands(0, &default_eq()) {
        commands.push(c).unwrap();
    }
    let dc = vec![0.25_f32; BLOCK * 2];
    let mut last = 0.0;
    // ? Twelve +24 dB, Q 18 filters full of +60 dBFS audio ring for a long time while they fade
    // ? out (a band only leaves the chain once it is inaudible), so give them a few seconds.
    for _ in 0..2_000 {
        for p in ins.iter_mut() {
            p.push(&dc);
        }
        engine.process_block(BLOCK);
        let n = out.pop(&mut sink);
        last = sink[n - 1];
    }
    // ? The bound is -70 dBFS, not 1e-5. A faded-out, low-frequency, high-Q band stays in the chain
    // ? while its state is above `RING_FLOOR` (1e-4), and with pure DC in (this test) f32 rounding
    // ? in its pass-through coefficients feeds the old resonator a constant that its DC gain
    // ? (about 9000 at 80 Hz) turns into an offset of about 7e-5, just under the floor (NOTES
    // ? U22). Real audio has no DC to speak of. A poisoned engine is off by far more than this.
    assert!(
        (last - 0.5).abs() < 3.0e-4,
        "engine stayed poisoned: {last}"
    );
}
