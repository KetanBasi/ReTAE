//! `LocalControl` against the mock backend and a real (timer-clocked) mixer.
//!
//! Timing-sensitive checks read the host's measured noise first. The dev container is a
//! microVM where 1 ms sleeps sometimes wake 3 to 30 ms late; there the checks relax and say so.

use app_core::ipc::{IpcServer, RemoteControl};
use app_core::profile::Profile;
use app_core::recorder::RecordFormat;
use app_core::spectrum::bin_of_hz;
use app_core::types::{
    Command, ControlError, DiscoveryState, IncomingStream, LinkState, OutgoingStream, ProbeRequest,
    StateSnapshot, format_name,
};
use app_core::{ControlApi, DaemonConfig, LocalControl};
use audio_engine::create_engine;
use audio_types::{
    AnalyzerSource, BusId, FixedStr, LanRxConfig, LanTxConfig, NetworkBufferPreset, RouteSend,
    SinkEndpoint, SourceEndpoint, StripDsp, StripId, default_eq,
};
use net_vban::service::{TextCommand, TextSender};
use platform_io::{MockBackend, MockControl, Signal, TimerMaster};
use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

// SECTION: Rig
struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("retae-local-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// One daemon's worth of parts, in-process.
struct Rig {
    control: Arc<LocalControl>,
    mock: MockControl,
    master: Option<TimerMaster>,
    _dir: TempDir,
}

impl Rig {
    fn new(tag: &str) -> Self {
        Self::build(tag, true)
    }

    fn build(tag: &str, run_mixer: bool) -> Self {
        let dir = TempDir::new(tag);
        let (engine, handles) = create_engine();
        let (backend, mock) = MockBackend::new();
        let control = Arc::new(
            LocalControl::new(
                handles,
                Box::new(backend),
                DaemonConfig {
                    name: format!("test-{tag}"),
                    rx_port: 0,
                    discovery: false,
                    device_target_ms: 8.0,
                    config_dir: dir.0.clone(),
                    recordings_dir: dir.0.join("recordings"),
                    record_format: RecordFormat::default(),
                },
            )
            .expect("LocalControl::new"),
        );
        let master = run_mixer.then(|| TimerMaster::spawn(engine, 0.0).unwrap());
        Self {
            control,
            mock,
            master,
            _dir: dir,
        }
    }

    fn cmd(&self, c: Command) {
        self.control
            .command(c)
            .unwrap_or_else(|e| panic!("command failed: {e}"));
    }

    fn mic(&self) -> SourceEndpoint {
        SourceEndpoint::HardwareInput {
            device_id: FixedStr::from_str_trunc("mock-in-1"),
        }
    }

    fn speakers(&self) -> SinkEndpoint {
        SinkEndpoint::HardwareOutput {
            device_id: FixedStr::from_str_trunc("mock-out-1"),
        }
    }

    /// strip 0 <- mock-in-1 (sine) --> bus 0 -> mock-out-1
    fn wire_sine_to_speakers(&self) {
        self.mock.set_signal(
            "mock-in-1",
            Signal::Sine {
                freq_hz: 1000.0,
                amp: 0.5,
            },
        );
        self.cmd(Command::BusSink {
            bus: 0,
            sink: self.speakers(),
            channels: 2,
        });
        self.cmd(Command::Route {
            strip: 0,
            bus: 0,
            send: RouteSend {
                enabled: true,
                gain_db: 0.0,
                pre_fader: false,
            },
        });
        self.cmd(Command::StripSource {
            strip: 0,
            source: self.mic(),
            channels: 2,
        });
    }

    fn rejected(&self) -> u32 {
        self.control.meters().unwrap().engine.rejected_commands
    }
}

fn wait_until(what: &str, timeout: Duration, mut cond: impl FnMut() -> bool) {
    let start = Instant::now();
    while !cond() {
        assert!(start.elapsed() < timeout, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}
// !SECTION: Rig

// SECTION: Commands and state
#[test]
fn commands_change_the_snapshot_and_the_engine_accepts_all_of_them() {
    let rig = Rig::new("cmds");
    rig.cmd(Command::StripGain {
        strip: 2,
        gain_db: -7.5,
    });
    rig.cmd(Command::StripPan { strip: 2, pan: 0.5 });
    rig.cmd(Command::StripMute {
        strip: 2,
        mute: true,
    });
    rig.cmd(Command::StripSolo {
        strip: 3,
        solo: true,
    });
    rig.cmd(Command::StripLabel {
        strip: 2,
        label: "Guitar".into(),
    });
    rig.cmd(Command::BusGain {
        bus: 1,
        gain_db: -3.0,
    });
    rig.cmd(Command::BusMute { bus: 1, mute: true });
    rig.cmd(Command::BusLabel {
        bus: 1,
        label: "Phones".into(),
    });
    rig.cmd(Command::Route {
        strip: 2,
        bus: 1,
        send: RouteSend {
            enabled: true,
            gain_db: -2.0,
            pre_fader: true,
        },
    });
    rig.cmd(Command::Beacon { on: true });

    let s = rig.control.snapshot().unwrap();
    assert_eq!(s.strips.len(), 16);
    assert_eq!(s.buses.len(), 16);
    let st = &s.strips[2].config;
    assert_eq!((st.gain_db, st.pan, st.mute), (-7.5, 0.5, true));
    assert_eq!(st.label.as_str(), "Guitar");
    assert!(s.strips[3].config.solo);
    assert_eq!(s.buses[1].config.label.as_str(), "Phones");
    assert!(s.buses[1].config.mute);
    assert!(st.sends[1].enabled && st.sends[1].pre_fader);
    assert!(s.beacon);
    assert_eq!(s.backend, "mock");
    assert!(s.rx_port != 0);

    // The mixer applies commands at its next block; give it a few.
    std::thread::sleep(Duration::from_millis(60));
    assert_eq!(
        rig.rejected(),
        0,
        "the engine refused a command the control plane accepted"
    );
}

#[test]
fn bad_requests_are_refused_before_they_reach_the_engine() {
    let rig = Rig::new("bad");
    let invalid = |c: Command| {
        assert!(
            matches!(
                rig.control.command(c.clone()),
                Err(ControlError::Invalid(_))
            ),
            "{c:?} should be Invalid"
        );
    };
    invalid(Command::StripGain {
        strip: 16,
        gain_db: 0.0,
    });
    invalid(Command::StripGain {
        strip: 0,
        gain_db: f32::NAN,
    });
    invalid(Command::StripPan {
        strip: 0,
        pan: f32::INFINITY,
    });
    invalid(Command::BusGain {
        bus: 99,
        gain_db: 0.0,
    });
    invalid(Command::Route {
        strip: 0,
        bus: 16,
        send: RouteSend::default(),
    });
    invalid(Command::StripSource {
        strip: 0,
        source: SourceEndpoint::Unassigned,
        channels: 0,
    });
    invalid(Command::StripSource {
        strip: 0,
        source: SourceEndpoint::Unassigned,
        channels: 9,
    });
    assert!(matches!(
        rig.control.command(Command::SaveProfile {
            name: "../escape".into()
        }),
        Err(ControlError::Profile(_))
    ));
    assert!(!std::path::Path::new("../escape.toml").exists());
    // Silly but finite values are clamped, not refused.
    rig.cmd(Command::StripGain {
        strip: 0,
        gain_db: 500.0,
    });
    assert_eq!(
        rig.control.snapshot().unwrap().strips[0].config.gain_db,
        24.0
    );
    std::thread::sleep(Duration::from_millis(40));
    assert_eq!(rig.rejected(), 0);
}

#[test]
fn a_strip_or_bus_is_reset_only_when_nothing_is_attached() {
    let rig = Rig::new("reset");
    let refused = |c: Command| {
        assert!(
            matches!(
                rig.control.command(c.clone()),
                Err(ControlError::Invalid(_))
            ),
            "{c:?} should be refused"
        );
    };
    // The first strip and bus always stay; out-of-range numbers are bad requests.
    refused(Command::ResetStrip { strip: 0 });
    refused(Command::ResetBus { bus: 0 });
    refused(Command::ResetStrip { strip: 16 });
    refused(Command::ResetBus { bus: 16 });

    // A shaped strip and bus with nothing attached go back to factory settings.
    rig.cmd(Command::StripGain {
        strip: 2,
        gain_db: -9.0,
    });
    rig.cmd(Command::StripDsp {
        strip: 2,
        dsp: StripDsp {
            limit_db: -6.0,
            ..StripDsp::default()
        },
    });
    rig.cmd(Command::BusGain {
        bus: 2,
        gain_db: -3.0,
    });
    rig.cmd(Command::ResetStrip { strip: 2 });
    rig.cmd(Command::ResetBus { bus: 2 });
    let snap = rig.control.snapshot().unwrap();
    assert_eq!(snap.strips[2].config.gain_db, 0.0);
    assert_eq!(
        snap.strips[2].config.dsp.limit_db,
        audio_types::LIMIT_OFF_DB
    );
    assert_eq!(snap.buses[2].config.gain_db, 0.0);
    assert!(snap.strip_deletable(2) && snap.bus_deletable(2));

    // A device, or a route into the bus, makes them refuse.
    rig.cmd(Command::StripSource {
        strip: 3,
        source: rig.mic(),
        channels: 2,
    });
    refused(Command::ResetStrip { strip: 3 });
    assert!(!rig.control.snapshot().unwrap().strip_deletable(3));
    rig.cmd(Command::Route {
        strip: 1,
        bus: 4,
        send: RouteSend {
            enabled: true,
            gain_db: 0.0,
            pre_fader: false,
        },
    });
    refused(Command::ResetBus { bus: 4 });
    rig.cmd(Command::BusSink {
        bus: 5,
        sink: rig.speakers(),
        channels: 2,
    });
    refused(Command::ResetBus { bus: 5 });
    // The reason is in words for the tooltip.
    let snap = rig.control.snapshot().unwrap();
    assert!(
        snap.bus_delete_blocker(4)
            .is_some_and(|s| s.contains("route"))
    );
    assert!(
        snap.bus_delete_blocker(0)
            .is_some_and(|s| s.contains("always"))
    );
    std::thread::sleep(Duration::from_millis(40));
    assert_eq!(rig.rejected(), 0);
}

#[test]
fn the_limiter_holds_the_speakers_below_its_ceiling() {
    let rig = Rig::new("limiter");
    rig.wire_sine_to_speakers();
    wait_until("the full-level signal", Duration::from_secs(5), || {
        rig.mock.capture("mock-out-1").peak > 0.45
    });
    // The 0.5 sine is -6 dBFS; a ceiling at -12 dB (0.251) must hold it down.
    rig.cmd(Command::StripDsp {
        strip: 0,
        dsp: StripDsp {
            limit_db: -12.0,
            ..StripDsp::default()
        },
    });
    std::thread::sleep(Duration::from_millis(250));
    rig.mock.reset_capture("mock-out-1");
    std::thread::sleep(Duration::from_millis(250));
    let peak = rig.mock.capture("mock-out-1").peak;
    let ceiling = 10f32.powf(-12.0 / 20.0);
    assert!(
        peak > 0.2 && peak <= ceiling * 1.001,
        "peak {peak}, ceiling {ceiling}"
    );
    // Off again: the full level returns.
    rig.cmd(Command::StripDsp {
        strip: 0,
        dsp: StripDsp::default(),
    });
    std::thread::sleep(Duration::from_millis(250));
    rig.mock.reset_capture("mock-out-1");
    wait_until("the full level again", Duration::from_secs(5), || {
        rig.mock.capture("mock-out-1").peak > 0.45
    });
    assert_eq!(rig.rejected(), 0);
}

#[test]
fn a_buss_tone_knobs_are_kept_apart_from_its_twelve_bands() {
    let rig = Rig::new("tone");
    let mut tone = audio_types::default_tone();
    tone[0].enabled = true;
    tone[0].gain_db = 6.0;
    let mut eq = default_eq();
    eq[7].enabled = true;
    eq[7].gain_db = -5.0;
    // A new bus has its equaliser off; the knobs only count once it is on.
    rig.cmd(Command::BusEqOn { bus: 1, on: true });
    rig.cmd(Command::BusEq { bus: 1, eq, tone });
    let snap = rig.control.snapshot().unwrap();
    assert_eq!(snap.buses[1].config.tone[0].gain_db, 6.0);
    assert_eq!(
        snap.buses[1].config.eq[7].gain_db, -5.0,
        "the 12 bands are kept"
    );
    // The knobs replace the 12 bands while they are in use.
    let live = audio_types::effective_eq(
        &snap.buses[1].config.tone,
        &snap.buses[1].config.eq,
        snap.buses[1].config.eq_on,
    );
    assert!(live[0].enabled && !live[7].enabled);
    std::thread::sleep(Duration::from_millis(40));
    assert_eq!(rig.rejected(), 0);
}
// !SECTION: Commands and state

// SECTION: Devices and ports
#[test]
fn audio_flows_from_a_mock_input_through_the_mixer_to_a_mock_output() {
    let rig = Rig::new("flow");
    rig.wire_sine_to_speakers();

    let snap = rig.control.snapshot().unwrap();
    assert_eq!(snap.strips[0].link, LinkState::Running);
    assert_eq!(snap.buses[0].link, LinkState::Running);
    assert!(rig.mock.is_open("mock-in-1") && rig.mock.is_open("mock-out-1"));

    // The fader ramps up from silence when a strip starts, so wait for the full level.
    wait_until(
        "a full-level signal at the speakers",
        Duration::from_secs(5),
        || rig.mock.capture("mock-out-1").peak > 0.45,
    );
    let cap = rig.mock.capture("mock-out-1");
    // A stereo source at centre pan passes unchanged: the 0.5 sine arrives at 0.5.
    assert!((0.45..0.55).contains(&cap.peak), "peak {}", cap.peak);

    let m = rig.control.meters().unwrap();
    assert!(
        m.strips[0].peak_db[0] > -15.0,
        "strip meter {:?}",
        m.strips[0].peak_db
    );
    assert!(m.buses[0].peak_db[0] > -15.0);
    assert!(m.any_audio_active);

    // Muting the strip silences the speakers.
    rig.cmd(Command::StripMute {
        strip: 0,
        mute: true,
    });
    std::thread::sleep(Duration::from_millis(150));
    rig.mock.reset_capture("mock-out-1");
    std::thread::sleep(Duration::from_millis(200));
    assert!(
        rig.mock.capture("mock-out-1").peak < 0.01,
        "still audible after mute"
    );
}

// SECTION: Recording
/// The one file in `<rig dir>/recordings` with this extension.
fn recorded_files(rig: &Rig, ext: &str) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = std::fs::read_dir(rig._dir.0.join("recordings"))
        .map(|d| {
            d.flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|e| e == ext))
                .collect()
        })
        .unwrap_or_default();
    v.sort();
    v
}

fn recorded_frames(rig: &Rig, bus: usize) -> u64 {
    rig.control.snapshot().unwrap().buses[bus]
        .recording
        .as_ref()
        .map_or(0, |r| r.frames)
}

#[test]
fn recording_a_bus_writes_the_mixer_output_to_a_wav_file() {
    let rig = Rig::new("rec-wav");
    rig.wire_sine_to_speakers();
    rig.cmd(Command::BusRecord {
        bus: 0,
        enabled: true,
    });

    let snap = rig.control.snapshot().unwrap();
    assert!(snap.buses[0].config.record);
    assert!(snap.buses[0].record_error.is_none());
    wait_until("one second recorded", Duration::from_secs(10), || {
        recorded_frames(&rig, 0) >= 48_000
    });
    rig.cmd(Command::BusRecord {
        bus: 0,
        enabled: false,
    });
    let snap = rig.control.snapshot().unwrap();
    assert!(!snap.buses[0].config.record);
    assert!(snap.buses[0].recording.is_none(), "stopping ends the take");

    let files = recorded_files(&rig, "wav");
    assert_eq!(files.len(), 1, "{files:?}");
    let name = files[0].file_name().unwrap().to_string_lossy().to_string();
    assert!(
        name.contains("bus1") && name.starts_with("test-rec-wav"),
        "{name}"
    );

    let mut reader = hound::WavReader::open(&files[0]).unwrap();
    let spec = reader.spec();
    assert_eq!((spec.channels, spec.sample_rate), (2, 48_000));
    assert_eq!(spec.bits_per_sample, 24);
    assert!(reader.duration() >= 48_000, "{} frames", reader.duration());
    let samples: Vec<f32> = reader
        .samples::<i32>()
        .map(|s| s.unwrap() as f32 / 8_388_607.0)
        .collect();
    // Skip the fader ramp at the start; the rest is a 0.5 sine at 1 kHz on both channels.
    let tail = &samples[samples.len() / 2..];
    let peak = tail.iter().fold(0.0f32, |m, s| m.max(s.abs()));
    assert!((0.45..0.55).contains(&peak), "peak {peak}");
    let left: Vec<f32> = tail.iter().step_by(2).copied().collect();
    let crossings = left
        .windows(2)
        .filter(|w| w[0] <= 0.0 && w[1] > 0.0)
        .count();
    let seconds = left.len() as f32 / 48_000.0;
    let hz = crossings as f32 / seconds;
    assert!((980.0..1020.0).contains(&hz), "{hz} Hz");

    // The ring went back to the pool: a second take works and is a second file.
    rig.cmd(Command::BusRecord {
        bus: 0,
        enabled: true,
    });
    wait_until("a second take", Duration::from_secs(10), || {
        recorded_frames(&rig, 0) >= 4_800
    });
    rig.cmd(Command::BusRecord {
        bus: 0,
        enabled: false,
    });
    assert_eq!(recorded_files(&rig, "wav").len(), 2);
    assert_eq!(rig.rejected(), 0);
}

#[test]
fn a_flac_recording_decodes() {
    let dir = TempDir::new("rec-flac");
    let (engine, handles) = create_engine();
    let (backend, mock) = MockBackend::new();
    let control = Arc::new(
        LocalControl::new(
            handles,
            Box::new(backend),
            DaemonConfig {
                name: "flac".into(),
                rx_port: 0,
                config_dir: dir.0.clone(),
                recordings_dir: dir.0.join("rec"),
                record_format: RecordFormat::Flac,
                ..DaemonConfig::default()
            },
        )
        .unwrap(),
    );
    let _master = TimerMaster::spawn(engine, 0.0).unwrap();
    mock.set_signal(
        "mock-in-1",
        Signal::Sine {
            freq_hz: 440.0,
            amp: 0.5,
        },
    );
    let speakers = SinkEndpoint::HardwareOutput {
        device_id: FixedStr::from_str_trunc("mock-out-1"),
    };
    let mic = SourceEndpoint::HardwareInput {
        device_id: FixedStr::from_str_trunc("mock-in-1"),
    };
    control
        .command(Command::BusSink {
            bus: 0,
            sink: speakers,
            channels: 2,
        })
        .unwrap();
    control
        .command(Command::Route {
            strip: 0,
            bus: 0,
            send: RouteSend {
                enabled: true,
                gain_db: 0.0,
                pre_fader: false,
            },
        })
        .unwrap();
    control
        .command(Command::StripSource {
            strip: 0,
            source: mic,
            channels: 2,
        })
        .unwrap();
    control
        .command(Command::BusRecord {
            bus: 0,
            enabled: true,
        })
        .unwrap();
    wait_until("1.5 s recorded", Duration::from_secs(10), || {
        control.snapshot().unwrap().buses[0]
            .recording
            .as_ref()
            .is_some_and(|r| r.frames >= 72_000)
    });
    // Dropping the control closes the file, like a daemon shutting down mid-take.
    drop(control);

    let files: Vec<PathBuf> = std::fs::read_dir(dir.0.join("rec"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .collect();
    assert_eq!(files.len(), 1, "{files:?}");
    assert_eq!(files[0].extension().unwrap(), "flac");
    let bytes = std::fs::read(&files[0]).unwrap();
    assert_eq!(&bytes[..4], b"fLaC");

    // A real decoder, when the machine has one. `-count_frames` decodes every frame and `-v error`
    // prints a line for each damaged one.
    if let Ok(out) = std::process::Command::new("ffprobe")
        .args(["-v", "error", "-count_frames", "-select_streams", "a:0"])
        .args([
            "-show_entries",
            "stream=codec_name,channels,sample_rate,nb_read_frames",
        ])
        .args(["-of", "default=nw=1"])
        .arg(&files[0])
        .output()
    {
        let text = String::from_utf8_lossy(&out.stdout);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success() && err.trim().is_empty(), "{text}{err}");
        assert!(text.contains("codec_name=flac"), "{text}");
        assert!(
            text.contains("channels=2") && text.contains("sample_rate=48000"),
            "{text}"
        );
    }
}

#[test]
fn a_recording_that_cannot_start_says_why_and_leaves_the_bus_alone() {
    let rig = Rig::new("rec-fail");
    // A file where the recordings folder should be.
    std::fs::write(rig._dir.0.join("recordings"), b"not a folder").unwrap();
    let err = rig
        .control
        .command(Command::BusRecord {
            bus: 0,
            enabled: true,
        })
        .unwrap_err();
    assert!(matches!(err, ControlError::Backend(_)), "{err:?}");
    let snap = rig.control.snapshot().unwrap();
    assert!(!snap.buses[0].config.record);
    assert!(snap.buses[0].record_error.is_some());
    assert!(snap.buses[0].recording.is_none());
    // The ring is back in the pool: after the folder is fixed, recording works.
    std::fs::remove_file(rig._dir.0.join("recordings")).unwrap();
    rig.cmd(Command::BusRecord {
        bus: 0,
        enabled: true,
    });
    assert!(
        rig.control.snapshot().unwrap().buses[0]
            .record_error
            .is_none()
    );
    assert_eq!(rig.rejected(), 0);
}

#[test]
fn a_recording_follows_the_buses_channel_count() {
    let rig = Rig::new("rec-ch");
    rig.wire_sine_to_speakers();
    rig.cmd(Command::BusRecord {
        bus: 0,
        enabled: true,
    });
    // Re-open the bus with 1 channel: the stereo file is closed (empty, so removed) and a mono one
    // is started.
    rig.cmd(Command::BusSink {
        bus: 0,
        sink: rig.speakers(),
        channels: 1,
    });
    wait_until("mono audio recorded", Duration::from_secs(10), || {
        recorded_frames(&rig, 0) >= 4_800
    });
    rig.cmd(Command::BusRecord {
        bus: 0,
        enabled: false,
    });
    let files = recorded_files(&rig, "wav");
    let channels: Vec<u16> = files
        .iter()
        .map(|p| hound::WavReader::open(p).unwrap().spec().channels)
        .collect();
    assert!(channels.contains(&1), "{channels:?}");
}
// !SECTION: Recording

#[test]
fn closing_an_endpoint_frees_the_device_and_the_ring() {
    let rig = Rig::new("close");
    rig.wire_sine_to_speakers();
    rig.cmd(Command::StripSource {
        strip: 0,
        source: SourceEndpoint::Unassigned,
        channels: 2,
    });
    rig.cmd(Command::BusSink {
        bus: 0,
        sink: SinkEndpoint::Unassigned,
        channels: 2,
    });
    assert!(!rig.mock.is_open("mock-in-1") && !rig.mock.is_open("mock-out-1"));
    let s = rig.control.snapshot().unwrap();
    assert_eq!(s.strips[0].link, LinkState::Idle);
    assert!(s.strips[0].stream.is_none());
}

#[test]
fn failed_opens_report_why_and_never_leak_a_ring() {
    let rig = Rig::new("leak");
    let missing = SourceEndpoint::HardwareInput {
        device_id: FixedStr::from_str_trunc("no-such-device"),
    };
    // The pool has 16 input rings: far more failures than that must all fail the same way.
    for _ in 0..40 {
        match rig.control.command(Command::StripSource {
            strip: 1,
            source: missing,
            channels: 2,
        }) {
            Err(ControlError::Backend(m)) => assert!(m.contains("no-such-device"), "{m}"),
            other => panic!("expected a backend error, got {other:?}"),
        }
    }
    let s = rig.control.snapshot().unwrap();
    assert!(matches!(&s.strips[1].link, LinkState::Failed(m) if m.contains("no-such-device")));
    // The failed request is kept, so a UI can show what the user asked for.
    assert_eq!(s.strips[1].config.source, missing);

    // Open and close one device far more often than there are rings.
    for _ in 0..40 {
        rig.cmd(Command::StripSource {
            strip: 1,
            source: rig.mic(),
            channels: 2,
        });
        rig.cmd(Command::StripSource {
            strip: 1,
            source: SourceEndpoint::Unassigned,
            channels: 2,
        });
    }
    // The pool is whole: a real device still opens, and a second strip cannot take the same one.
    rig.cmd(Command::StripSource {
        strip: 0,
        source: rig.mic(),
        channels: 2,
    });
    assert!(matches!(
        rig.control.command(Command::StripSource { strip: 5, source: rig.mic(), channels: 2 }),
        Err(ControlError::Backend(m)) if m.contains("busy")
    ));
    assert!(rig.mock.is_open("mock-in-1"));
}

#[test]
fn dropping_the_control_closes_every_device() {
    let rig = Rig::new("drop");
    rig.wire_sine_to_speakers();
    let mock = rig.mock.clone();
    let Rig {
        control, master, ..
    } = rig;
    drop(master); // stop the mixer first, as the daemon does
    drop(control);
    assert!(!mock.is_open("mock-in-1") && !mock.is_open("mock-out-1"));
}
// !SECTION: Devices and ports

// SECTION: Profiles
#[test]
fn a_saved_profile_restores_the_whole_setup() {
    let rig = Rig::new("profile");
    rig.wire_sine_to_speakers();
    rig.cmd(Command::StripGain {
        strip: 0,
        gain_db: -4.0,
    });
    rig.cmd(Command::StripLabel {
        strip: 0,
        label: "Mic".into(),
    });
    rig.cmd(Command::RxPolicy {
        accept_any: false,
        allowed: vec![[127, 0, 0, 1]],
        trust_discovered: false,
    });
    rig.cmd(Command::SaveProfile {
        name: "stage".into(),
    });
    let saved = rig.control.snapshot().unwrap();
    assert_eq!(saved.profile.as_deref(), Some("stage"));
    assert_eq!(saved.profiles, ["stage"]);

    // Tear everything down, then load.
    rig.cmd(Command::StripSource {
        strip: 0,
        source: SourceEndpoint::Unassigned,
        channels: 2,
    });
    rig.cmd(Command::BusSink {
        bus: 0,
        sink: SinkEndpoint::Unassigned,
        channels: 2,
    });
    rig.cmd(Command::StripGain {
        strip: 0,
        gain_db: 0.0,
    });
    rig.cmd(Command::RxPolicy {
        accept_any: true,
        allowed: vec![],
        trust_discovered: false,
    });
    assert!(!rig.mock.is_open("mock-in-1"));

    rig.cmd(Command::LoadProfile {
        name: "stage".into(),
    });
    let loaded = rig.control.snapshot().unwrap();
    assert_eq!(loaded.strips[0].config, saved.strips[0].config);
    assert_eq!(loaded.buses[0].config, saved.buses[0].config);
    assert_eq!(loaded.policy, saved.policy);
    assert_eq!(loaded.strips[0].link, LinkState::Running);
    assert!(rig.mock.is_open("mock-in-1") && rig.mock.is_open("mock-out-1"));
    wait_until("audio after the load", Duration::from_secs(5), || {
        rig.mock.capture("mock-out-1").peak > 0.1
    });
    std::thread::sleep(Duration::from_millis(40));
    assert_eq!(rig.rejected(), 0);

    assert!(matches!(
        rig.control.command(Command::LoadProfile {
            name: "nothing".into()
        }),
        Err(ControlError::Profile(_))
    ));
    rig.cmd(Command::DeleteProfile {
        name: "stage".into(),
    });
    assert!(rig.control.snapshot().unwrap().profiles.is_empty());
}

#[test]
fn a_profile_naming_a_missing_device_still_loads_the_rest() {
    let rig = Rig::new("partial");
    rig.wire_sine_to_speakers();
    let gone = SourceEndpoint::HardwareInput {
        device_id: FixedStr::from_str_trunc("usb-gone"),
    };
    // Fails, but the request stays in the config, so the profile records it.
    assert!(
        rig.control
            .command(Command::StripSource {
                strip: 1,
                source: gone,
                channels: 2
            })
            .is_err()
    );
    rig.cmd(Command::SaveProfile {
        name: "partial".into(),
    });
    rig.cmd(Command::StripSource {
        strip: 0,
        source: SourceEndpoint::Unassigned,
        channels: 2,
    });

    rig.cmd(Command::LoadProfile {
        name: "partial".into(),
    }); // Ok even though one device is gone
    let s = rig.control.snapshot().unwrap();
    assert_eq!(s.strips[0].link, LinkState::Running);
    assert!(matches!(&s.strips[1].link, LinkState::Failed(m) if m.contains("usb-gone")));
}
// !SECTION: Profiles

// SECTION: Network
fn loopback(port: u16) -> SocketAddrV4 {
    SocketAddrV4::new(Ipv4Addr::LOCALHOST, port)
}

/// An enabled incoming row: stream `name` from loopback into `strip`, 2 channels.
fn incoming(strip: u8, name: &str) -> IncomingStream {
    IncomingStream {
        enabled: true,
        config: LanRxConfig {
            source_ipv4: [127, 0, 0, 1],
            stream_name: FixedStr::from_str_trunc(name),
            buffer: NetworkBufferPreset::Fast,
            adaptive: false,
        },
        strip,
        channels: 2,
    }
}

/// An enabled outgoing row: `bus` to `port` on loopback as stream `name`.
fn outgoing(bus: u8, port: u16, name: &str) -> OutgoingStream {
    OutgoingStream {
        enabled: true,
        bus,
        config: LanTxConfig {
            peer_ipv4: [127, 0, 0, 1],
            port,
            stream_name: FixedStr::from_str_trunc(name),
            ..LanTxConfig::default()
        },
    }
}

fn set_incoming(rig: &Rig, index: u8, stream: Option<IncomingStream>) {
    rig.cmd(Command::SetIncoming { index, stream });
}

fn set_outgoing(rig: &Rig, index: u8, stream: Option<OutgoingStream>) {
    rig.cmd(Command::SetOutgoing { index, stream });
}

fn route(rig: &Rig, strip: u8, bus: u8) {
    rig.cmd(Command::Route {
        strip,
        bus,
        send: RouteSend {
            enabled: true,
            gain_db: 0.0,
            pre_fader: false,
        },
    });
}

/// strip 0 <- mock-in-1 (a sine) --> bus 0, with no sink of its own.
fn sine_on_bus_0(rig: &Rig) {
    rig.mock.set_signal(
        "mock-in-1",
        Signal::Sine {
            freq_hz: 1000.0,
            amp: 0.5,
        },
    );
    route(rig, 0, 0);
    rig.cmd(Command::StripSource {
        strip: 0,
        source: rig.mic(),
        channels: 2,
    });
}

fn failed_with(link: &LinkState, text: &str) -> bool {
    matches!(link, LinkState::Failed(m) if m.contains(text))
}

#[test]
fn an_incoming_row_takes_over_its_strip_and_gives_the_source_back() {
    let rig = Rig::new("takeover");
    rig.cmd(Command::StripSource {
        strip: 2,
        source: rig.mic(),
        channels: 1,
    });
    assert!(rig.mock.is_open("mock-in-1"));
    let snap = rig.control.snapshot().unwrap();
    assert_eq!((snap.incoming.len(), snap.outgoing.len()), (16, 16));
    assert_eq!(snap.strips[2].network_in, None);

    let row = incoming(2, "Take");
    set_incoming(&rig, 5, Some(row));
    let snap = rig.control.snapshot().unwrap();
    assert!(!rig.mock.is_open("mock-in-1"), "the own device was closed");
    assert_eq!(snap.strips[2].network_in, Some(5));
    assert_eq!(snap.strips[2].link, LinkState::Running);
    assert!(snap.strips[2].stream.is_none());
    // The strip's own source is kept.
    assert_eq!(snap.strips[2].config.source, rig.mic());
    assert_eq!(snap.strips[2].config.channels, 1);
    assert_eq!(snap.incoming[5].stream, Some(row));
    assert_eq!(snap.incoming[5].link, LinkState::Running);
    assert_eq!(snap.incoming[5].facts, Default::default(), "no packet yet");
    // The same row again changes nothing.
    set_incoming(&rig, 5, Some(row));

    // A new source chosen meanwhile is only remembered.
    let line_in = SourceEndpoint::HardwareInput {
        device_id: FixedStr::from_str_trunc("mock-in-2"),
    };
    rig.cmd(Command::StripSource {
        strip: 2,
        source: line_in,
        channels: 2,
    });
    assert!(!rig.mock.is_open("mock-in-2"));
    assert_eq!(
        rig.control.snapshot().unwrap().strips[2].network_in,
        Some(5)
    );

    // Switched off: the row stays in the table, the strip has its source again.
    set_incoming(
        &rig,
        5,
        Some(IncomingStream {
            enabled: false,
            ..row
        }),
    );
    let snap = rig.control.snapshot().unwrap();
    assert!(rig.mock.is_open("mock-in-2"));
    assert_eq!(snap.strips[2].network_in, None);
    assert_eq!(snap.strips[2].link, LinkState::Running);
    assert_eq!(snap.incoming[5].link, LinkState::Idle);

    // On, moved to another strip, then cleared.
    set_incoming(&rig, 5, Some(row));
    assert!(!rig.mock.is_open("mock-in-2"));
    set_incoming(&rig, 5, Some(incoming(3, "Take")));
    let snap = rig.control.snapshot().unwrap();
    assert!(rig.mock.is_open("mock-in-2"), "strip 2 was given back");
    assert_eq!(snap.strips[2].network_in, None);
    assert_eq!(snap.strips[3].network_in, Some(5));
    set_incoming(&rig, 5, None);
    let snap = rig.control.snapshot().unwrap();
    assert_eq!(snap.strips[3].network_in, None);
    assert_eq!(snap.strips[3].link, LinkState::Idle);
    assert_eq!(snap.incoming[5].stream, None);

    // The rings all came back: far more open/close cycles than there are rings.
    for _ in 0..40 {
        set_incoming(&rig, 0, Some(incoming(2, "Take")));
        set_incoming(&rig, 0, None);
    }
    assert!(rig.mock.is_open("mock-in-2"));
    std::thread::sleep(Duration::from_millis(40));
    assert_eq!(rig.rejected(), 0);
}

#[test]
fn conflicting_incoming_rows_say_why_and_start_once_the_way_is_clear() {
    let rig = Rig::new("conflict");
    set_incoming(&rig, 0, Some(incoming(0, "A")));

    // The same strip.
    let second = rig.control.command(Command::SetIncoming {
        index: 1,
        stream: Some(incoming(0, "B")),
    });
    assert!(
        matches!(second, Err(ControlError::Invalid(_))),
        "{second:?}"
    );
    let snap = rig.control.snapshot().unwrap();
    assert_eq!(snap.incoming[1].stream, Some(incoming(0, "B")));
    assert!(
        failed_with(&snap.incoming[1].link, "already fed by incoming stream 1"),
        "{:?}",
        snap.incoming[1].link
    );
    assert_eq!(snap.strips[0].network_in, Some(0));

    // The same sender and name.
    let third = rig.control.command(Command::SetIncoming {
        index: 2,
        stream: Some(incoming(4, "A")),
    });
    assert!(third.is_err());
    let snap = rig.control.snapshot().unwrap();
    assert!(
        failed_with(
            &snap.incoming[2].link,
            "incoming stream 1 already receives \"A\" from 127.0.0.1"
        ),
        "{:?}",
        snap.incoming[2].link
    );
    assert_eq!(
        snap.strips[4].network_in, None,
        "a failed row takes nothing"
    );

    // Clearing the row that was in the way starts the waiting ones.
    set_incoming(&rig, 0, None);
    let snap = rig.control.snapshot().unwrap();
    assert_eq!(snap.incoming[1].link, LinkState::Running);
    assert_eq!(snap.incoming[2].link, LinkState::Running);
    assert_eq!(snap.strips[0].network_in, Some(1));
    assert_eq!(snap.strips[4].network_in, Some(2));
}

#[test]
fn the_row_that_was_running_still_wins_after_a_save_and_load() {
    let rig = Rig::new("winner");
    let refuse = |index, stream| {
        let r = rig.control.command(Command::SetIncoming {
            index,
            stream: Some(stream),
        });
        assert!(r.is_err(), "row {index}: {r:?}");
    };
    // In both conflicts the higher row came first, so the lower one is the one refused: once
    // over a strip, once over a sender and stream name.
    set_incoming(&rig, 2, Some(incoming(1, "GameAudio")));
    refuse(0, incoming(1, "Voice"));
    set_incoming(&rig, 5, Some(incoming(4, "Same")));
    refuse(3, incoming(6, "Same"));
    rig.cmd(Command::SaveProfile {
        name: "winner".into(),
    });
    rig.cmd(Command::LoadProfile {
        name: "winner".into(),
    });

    let s = rig.control.snapshot().unwrap();
    assert_eq!(s.incoming[2].link, LinkState::Running);
    assert!(
        failed_with(&s.incoming[0].link, "already fed by incoming stream 3"),
        "{:?}",
        s.incoming[0].link
    );
    assert_eq!(s.incoming[5].link, LinkState::Running);
    assert!(
        failed_with(&s.incoming[3].link, "incoming stream 6 already receives"),
        "{:?}",
        s.incoming[3].link
    );
    assert_eq!(
        [1, 4, 6].map(|i: usize| s.strips[i].network_in),
        [Some(2), Some(5), None]
    );

    // The refused rows are still on, and start once the way is clear.
    set_incoming(&rig, 2, None);
    set_incoming(&rig, 5, None);
    let s = rig.control.snapshot().unwrap();
    assert_eq!(s.incoming[0].link, LinkState::Running);
    assert_eq!(s.incoming[3].link, LinkState::Running);
}

#[test]
fn an_empty_stream_name_overlaps_every_name_from_that_sender() {
    let rig = Rig::new("any-name");
    let refused = |index, stream, text: &str| {
        let r = rig.control.command(Command::SetIncoming {
            index,
            stream: Some(stream),
        });
        assert!(
            matches!(&r, Err(ControlError::Invalid(m)) if m.contains(text)),
            "expected {text:?}, got {r:?}"
        );
    };
    set_incoming(&rig, 0, Some(incoming(2, "")));
    refused(
        1,
        incoming(3, "Stream1"),
        "incoming stream 1 already receives every stream from 127.0.0.1",
    );
    assert_eq!(rig.control.snapshot().unwrap().strips[3].network_in, None);

    // The other way round: the named row is there first.
    set_incoming(&rig, 0, None);
    assert_eq!(
        rig.control.snapshot().unwrap().incoming[1].link,
        LinkState::Running
    );
    refused(
        0,
        incoming(2, ""),
        "incoming stream 2 already receives \"Stream1\" from 127.0.0.1",
    );

    // Another sender is a different matter.
    let mut other = incoming(5, "");
    other.config.source_ipv4 = [127, 0, 0, 2];
    set_incoming(&rig, 2, Some(other));
    assert_eq!(
        rig.control.snapshot().unwrap().incoming[2].link,
        LinkState::Running
    );
}

#[test]
fn rows_without_an_address_and_old_style_endpoints_are_refused() {
    let rig = Rig::new("refused");
    rig.cmd(Command::StripSource {
        strip: 0,
        source: rig.mic(),
        channels: 2,
    });
    rig.cmd(Command::BusSink {
        bus: 0,
        sink: rig.speakers(),
        channels: 2,
    });
    let refused = |c: Command, text: &str| match rig.control.command(c) {
        Err(ControlError::Invalid(m)) => assert!(m.contains(text), "{m}"),
        other => panic!("expected a refusal with {text:?}, got {other:?}"),
    };

    let mut anyone = incoming(0, "A");
    anyone.config.source_ipv4 = [0; 4];
    refused(
        Command::SetIncoming {
            index: 0,
            stream: Some(anyone),
        },
        "enter the sender's address",
    );
    let mut nowhere = outgoing(0, 9, "A");
    nowhere.config.peer_ipv4 = [0; 4];
    refused(
        Command::SetOutgoing {
            index: 0,
            stream: Some(nowhere),
        },
        "enter the destination address",
    );
    let snap = rig.control.snapshot().unwrap();
    assert_eq!(
        snap.incoming[0].link,
        LinkState::Failed("enter the sender's address".into())
    );
    assert!(failed_with(
        &snap.outgoing[0].link,
        "enter the destination address"
    ));
    // The strip kept its own source.
    assert_eq!(snap.strips[0].network_in, None);
    assert!(rig.mock.is_open("mock-in-1"));

    // The old endpoint kinds change nothing and point at the tables.
    refused(
        Command::StripSource {
            strip: 0,
            source: SourceEndpoint::LanIn(incoming(0, "A").config),
            channels: 2,
        },
        "incoming stream table",
    );
    refused(
        Command::BusSink {
            bus: 0,
            sink: SinkEndpoint::LanOut(outgoing(0, 6980, "A").config),
            channels: 2,
        },
        "outgoing stream table",
    );
    let snap = rig.control.snapshot().unwrap();
    assert_eq!(snap.strips[0].config.source, rig.mic());
    assert_eq!(snap.buses[0].config.sink, rig.speakers());
    assert!(rig.mock.is_open("mock-in-1") && rig.mock.is_open("mock-out-1"));

    // Rows, strips and buses that do not exist are not stored.
    for c in [
        Command::SetIncoming {
            index: 16,
            stream: None,
        },
        Command::SetIncoming {
            index: 3,
            stream: Some(incoming(16, "A")),
        },
        Command::SetOutgoing {
            index: 3,
            stream: Some(outgoing(16, 6980, "A")),
        },
    ] {
        assert!(matches!(
            rig.control.command(c),
            Err(ControlError::Invalid(_))
        ));
    }
    let snap = rig.control.snapshot().unwrap();
    assert_eq!(snap.incoming[3].stream, None);
    assert_eq!(snap.outgoing[3].stream, None);
}

#[test]
fn several_outgoing_rows_share_a_bus_with_its_device() {
    let rx = Rig::new("fan-rx");
    let tx = Rig::new("fan-tx");
    let port = rx.control.rx_port();
    // Two incoming rows on two strips, each to its own output.
    for (strip, name, out) in [(0, "One", "mock-out-1"), (1, "Two", "mock-out-2")] {
        rx.cmd(Command::BusSink {
            bus: strip,
            sink: SinkEndpoint::HardwareOutput {
                device_id: FixedStr::from_str_trunc(out),
            },
            channels: 2,
        });
        route(&rx, strip, strip);
        set_incoming(&rx, strip, Some(incoming(strip, name)));
    }

    sine_on_bus_0(&tx);
    tx.cmd(Command::BusSink {
        bus: 0,
        sink: tx.speakers(),
        channels: 2,
    });
    set_outgoing(&tx, 0, Some(outgoing(0, port, "One")));
    set_outgoing(&tx, 7, Some(outgoing(0, port, "Two")));

    wait_until("audio on every path", Duration::from_secs(8), || {
        tx.mock.capture("mock-out-1").peak > 0.4
            && rx.mock.capture("mock-out-1").peak > 0.2
            && rx.mock.capture("mock-out-2").peak > 0.2
    });
    let snap = tx.control.snapshot().unwrap();
    assert_eq!(snap.buses[0].link, LinkState::Running);
    for r in [0, 7] {
        assert_eq!(snap.outgoing[r].link, LinkState::Running);
        assert!(snap.outgoing[r].tx.is_some_and(|t| t.send_errors == 0));
    }

    // Taking the device away leaves both taps running.
    tx.cmd(Command::BusSink {
        bus: 0,
        sink: SinkEndpoint::Unassigned,
        channels: 2,
    });
    std::thread::sleep(Duration::from_millis(100));
    rx.mock.reset_capture("mock-out-1");
    rx.mock.reset_capture("mock-out-2");
    wait_until("audio without a device", Duration::from_secs(5), || {
        rx.mock.capture("mock-out-1").peak > 0.2 && rx.mock.capture("mock-out-2").peak > 0.2
    });

    // Closing one row leaves the other alone.
    set_outgoing(&tx, 0, None);
    std::thread::sleep(Duration::from_millis(200));
    rx.mock.reset_capture("mock-out-1");
    rx.mock.reset_capture("mock-out-2");
    std::thread::sleep(Duration::from_millis(300));
    assert!(rx.mock.capture("mock-out-1").peak < 0.01, "still sending");
    assert!(rx.mock.capture("mock-out-2").peak > 0.2);
    assert_eq!(tx.control.snapshot().unwrap().outgoing[0].tx, None);
    assert_eq!(tx.rejected(), 0);
    assert_eq!(rx.rejected(), 0);
}

#[test]
fn a_new_bus_width_restarts_the_buses_taps() {
    let rx = Rig::new("width-rx");
    let tx = Rig::new("width-tx");
    let port = rx.control.rx_port();
    let mut row = incoming(0, "Width");
    row.channels = 8;
    set_incoming(&rx, 0, Some(row));
    sine_on_bus_0(&tx);
    let mut out = outgoing(0, port, "Width");
    // The wire carries as many channels as the bus has, up to 8.
    out.config.channels = 8;
    set_outgoing(&tx, 0, Some(out));
    // And a recording of the same bus, to see what the mixer thinks its width is.
    tx.cmd(Command::BusRecord {
        bus: 0,
        enabled: true,
    });
    wait_until("stereo takes", Duration::from_secs(10), || {
        recorded_frames(&tx, 0) >= 4_800
    });

    let packets = |rig: &Rig| rig.control.snapshot().unwrap().outgoing[0].tx.unwrap();
    wait_until("packets", Duration::from_secs(5), || {
        packets(&tx).packets > 100
    });
    let before = packets(&tx).packets;

    // 6 channels and no device: the tap alone decides the width.
    tx.cmd(Command::BusSink {
        bus: 0,
        sink: SinkEndpoint::Unassigned,
        channels: 6,
    });
    let after = packets(&tx).packets;
    assert!(after < before, "a restarted sender counts from 0: {after}");
    assert_eq!(
        tx.control.snapshot().unwrap().outgoing[0].link,
        LinkState::Running
    );
    wait_until("6-channel takes", Duration::from_secs(10), || {
        recorded_frames(&tx, 0) >= 4_800 && packets(&tx).packets > 100
    });

    // The same width again does not restart the sender.
    let before = packets(&tx).packets;
    tx.cmd(Command::BusSink {
        bus: 0,
        sink: SinkEndpoint::Unassigned,
        channels: 6,
    });
    assert!(packets(&tx).packets >= before);
    tx.cmd(Command::BusRecord {
        bus: 0,
        enabled: false,
    });
    let widths: Vec<u16> = recorded_files(&tx, "wav")
        .iter()
        .map(|p| hound::WavReader::open(p).unwrap().spec().channels)
        .collect();
    assert!(widths.contains(&2) && widths.contains(&6), "{widths:?}");
    std::thread::sleep(Duration::from_millis(40));
    assert_eq!(tx.rejected(), 0);
}

#[test]
fn a_saved_profile_restores_both_stream_tables() {
    let rig = Rig::new("tables-profile");
    rig.cmd(Command::StripSource {
        strip: 1,
        source: rig.mic(),
        channels: 2,
    });
    let taken = incoming(1, "In");
    let parked = IncomingStream {
        enabled: false,
        ..incoming(6, "Later")
    };
    // Nobody listens on this port: sending to it is harmless.
    let out = outgoing(3, 9, "Out");
    set_incoming(&rig, 4, Some(taken));
    set_incoming(&rig, 9, Some(parked));
    set_outgoing(&rig, 15, Some(out));
    rig.cmd(Command::SaveProfile {
        name: "tables".into(),
    });
    let saved = rig.control.snapshot().unwrap();

    set_incoming(&rig, 4, None);
    set_incoming(&rig, 9, None);
    set_outgoing(&rig, 15, None);
    set_incoming(&rig, 0, Some(incoming(0, "Other")));
    assert!(rig.mock.is_open("mock-in-1"));

    rig.cmd(Command::LoadProfile {
        name: "tables".into(),
    });
    let loaded = rig.control.snapshot().unwrap();
    let rows = |s: &StateSnapshot| {
        let i: Vec<_> = s
            .incoming
            .iter()
            .map(|r| (r.stream, r.link.clone()))
            .collect();
        let o: Vec<_> = s
            .outgoing
            .iter()
            .map(|r| (r.stream, r.link.clone()))
            .collect();
        (i, o)
    };
    assert_eq!(rows(&loaded), rows(&saved));
    assert_eq!(loaded.strips[1].network_in, Some(4));
    assert_eq!(loaded.strips[1].config.source, rig.mic());
    assert!(!rig.mock.is_open("mock-in-1"), "taken over, not opened");
    set_incoming(&rig, 4, None);
    assert!(rig.mock.is_open("mock-in-1"));
}

#[test]
fn a_version_1_profile_with_lan_endpoints_loads_into_the_tables() {
    let rig = Rig::new("migrate");
    // What an old program saved: the streams sat on a strip and on a bus.
    let mut old = Profile::default();
    old.strips[2].source = SourceEndpoint::LanIn(incoming(2, "In").config);
    old.buses[1].sink = SinkEndpoint::LanOut(outgoing(1, 9, "Out").config);
    let text = app_core::profile::to_toml(&old)
        .unwrap()
        .replacen("version = 2", "version = 1", 1);
    let dir = rig._dir.0.join("profiles");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("old.toml"), text).unwrap();

    rig.cmd(Command::LoadProfile { name: "old".into() });
    let s = rig.control.snapshot().unwrap();
    assert_eq!(s.strips[2].config.source, SourceEndpoint::Unassigned);
    assert_eq!(s.buses[1].config.sink, SinkEndpoint::Unassigned);
    assert_eq!(s.incoming[0].stream, Some(incoming(2, "In")));
    assert_eq!(s.incoming[0].link, LinkState::Running);
    assert_eq!(s.strips[2].network_in, Some(0));
    assert_eq!(s.outgoing[0].stream, Some(outgoing(1, 9, "Out")));
    assert_eq!(s.outgoing[0].link, LinkState::Running);
}

#[test]
fn remote_text_commands_obey_the_receive_policy() {
    let rig = Rig::new("text");
    let dest = loopback(rig.control.rx_port());
    let mut sender = TextSender::new("Command1").unwrap();

    // Nobody is allowed yet: the command is dropped.
    sender
        .send_command(dest, &TextCommand::StripGain { index: 0, db: -6.0 })
        .unwrap();
    std::thread::sleep(Duration::from_millis(150));
    assert_eq!(
        rig.control.snapshot().unwrap().strips[0].config.gain_db,
        0.0
    );

    rig.cmd(Command::RxPolicy {
        accept_any: false,
        allowed: vec![[127, 0, 0, 1]],
        trust_discovered: false,
    });
    assert_eq!(
        rig.control.snapshot().unwrap().policy.effective,
        vec![[127, 0, 0, 1]]
    );
    // ? The socket thread picks the new policy up between receives (at most one 5 ms timeout
    // ? later), so a packet sent in that instant could still meet the old policy.
    std::thread::sleep(Duration::from_millis(30));
    sender
        .send_command(dest, &TextCommand::StripGain { index: 0, db: -6.0 })
        .unwrap();
    sender
        .send_command(
            dest,
            &TextCommand::BusMute {
                index: 1,
                muted: true,
            },
        )
        .unwrap();
    wait_until("the remote gain", Duration::from_secs(3), || {
        rig.control.snapshot().unwrap().strips[0].config.gain_db == -6.0
    });
    wait_until("the remote mute", Duration::from_secs(3), || {
        rig.control.snapshot().unwrap().buses[1].config.mute
    });
}

/// A second rig that trusts loopback, so it obeys the first one's remote commands.
fn trusting_peer(tag: &str) -> Rig {
    let peer = Rig::new(tag);
    peer.cmd(Command::RxPolicy {
        accept_any: false,
        allowed: vec![[127, 0, 0, 1]],
        trust_discovered: false,
    });
    // ? The socket thread picks the policy up between receives (<= 5 ms).
    std::thread::sleep(Duration::from_millis(30));
    peer
}

#[test]
fn one_control_can_command_another_over_vban_text() {
    let me = Rig::new("peer-a");
    let peer = trusting_peer("peer-b");
    let dest = loopback(peer.control.rx_port());

    me.cmd(Command::PeerText {
        peer: dest,
        text: "Strip[0].Gain=-4.5; Bus[1].Mute=1; Strip[1].Solo=1; Strip[1].Pan_x=0.25;".into(),
    });
    wait_until("the remote commands", Duration::from_secs(3), || {
        let s = peer.control.snapshot().unwrap();
        s.strips[0].config.gain_db == -4.5
            && s.buses[1].config.mute
            && s.strips[1].config.solo
            && (s.strips[1].config.pan - 0.5).abs() < 1e-6
    });
    // The sender's own state is untouched.
    let mine = me.control.snapshot().unwrap();
    assert_eq!(mine.strips[0].config.gain_db, 0.0);
    assert!(!mine.buses[1].config.mute);
}

#[test]
fn a_remote_route_switch_keeps_the_sends_gain() {
    let me = Rig::new("route-a");
    let peer = trusting_peer("route-b");
    peer.cmd(Command::Route {
        strip: 0,
        bus: 1,
        send: RouteSend {
            enabled: false,
            gain_db: -7.0,
            pre_fader: true,
        },
    });
    let dest = loopback(peer.control.rx_port());
    // ? VoiceMeeter's A flags are our buses (A2 = Bus[1]); its B flags are not mapped.
    me.cmd(Command::PeerText {
        peer: dest,
        text: "Strip[0].A2=1;".into(),
    });
    wait_until("the route", Duration::from_secs(3), || {
        peer.control.snapshot().unwrap().strips[0].config.sends[1].enabled
    });
    let send = peer.control.snapshot().unwrap().strips[0].config.sends[1];
    assert_eq!(send.gain_db, -7.0);
    assert!(send.pre_fader);
}

#[test]
fn peer_commands_must_be_unicast_short_plain_text() {
    let me = Rig::new("peer-bad");
    let send = |peer: SocketAddrV4, text: &str| {
        me.control.command(Command::PeerText {
            peer,
            text: text.into(),
        })
    };
    let good = loopback(6980);
    assert!(
        send(
            SocketAddrV4::new(Ipv4Addr::BROADCAST, 6980),
            "Bus[0].Mute=1;"
        )
        .is_err()
    );
    assert!(
        send(
            SocketAddrV4::new(Ipv4Addr::new(224, 0, 0, 1), 6980),
            "Bus[0].Mute=1;"
        )
        .is_err()
    );
    assert!(
        send(
            SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 6980),
            "Bus[0].Mute=1;"
        )
        .is_err()
    );
    assert!(send(loopback(0), "Bus[0].Mute=1;").is_err());
    assert!(send(good, "   ").is_err());
    assert!(send(good, &"a".repeat(513)).is_err());
    assert!(send(good, "Bus[0].Mute=1;\u{0}").is_err());
    // A well-formed one to a unicast address is accepted (UDP: nobody has to be listening).
    assert!(send(good, "Bus[0].Mute=1;").is_ok());
}

#[test]
fn a_lan_stream_from_a_named_source_arrives_and_unnamed_senders_are_listed() {
    let rx = Rig::new("lan-rx");
    // Receive "Link" from 127.0.0.1 on strip 0, play it on bus 0.
    rx.cmd(Command::BusSink {
        bus: 0,
        sink: rx.speakers(),
        channels: 2,
    });
    route(&rx, 0, 0);
    set_incoming(&rx, 0, Some(incoming(0, "Link")));

    // The sender is another control in the same process: mic -> bus 0 -> outgoing row.
    let tx = Rig::new("lan-tx");
    sine_on_bus_0(&tx);
    set_outgoing(&tx, 0, Some(outgoing(0, rx.control.rx_port(), "Link")));

    wait_until(
        "LAN audio at the receiver's speakers",
        Duration::from_secs(8),
        || rx.mock.capture("mock-out-1").peak > 0.2,
    );
    wait_until("50 packets sent", Duration::from_secs(5), || {
        tx.control.snapshot().unwrap().outgoing[0]
            .tx
            .is_some_and(|t| t.packets > 50)
    });
    let t = tx.control.snapshot().unwrap().outgoing[0]
        .tx
        .expect("sender stats");
    assert_eq!(t.send_errors, 0, "{t:?}");
    let lan = rx.control.meters().unwrap().lan_rx[0];
    assert!(
        lan.target_ms > 0.0 && lan.last_packet_ms_ago < 1000,
        "{lan:?}"
    );
    // The row reports what is on the wire.
    let facts = rx.control.snapshot().unwrap().incoming[0].facts;
    assert_eq!(
        (facts.sample_rate, facts.channels, facts.frames_per_packet),
        (48_000, 2, 128),
        "{facts:?}"
    );
    assert_eq!(format_name(facts.format), "Int16");
    assert_eq!(
        (facts.wrong_rate, facts.unsupported, facts.bad_payload),
        (0, 0, 0)
    );

    // Another sender with a different name is not routed anywhere: it is offered to the UI.
    set_outgoing(&tx, 0, None);
    set_outgoing(&tx, 1, Some(outgoing(1, rx.control.rx_port(), "Stranger")));
    route(&tx, 0, 1);
    wait_until("the stranger to be listed", Duration::from_secs(5), || {
        rx.control.snapshot().unwrap().seen_senders.iter().any(|s| {
            s.stream_name == "Stranger"
                && s.ip == [127, 0, 0, 1]
                && format_name(s.format) == "Int16"
        })
    });
    assert_eq!(
        rx.control.snapshot().unwrap().discovery,
        DiscoveryState::Off
    );

    // Closing the row leaves no stale figures behind on its strip.
    set_incoming(&rx, 0, None);
    wait_until(
        "the jitter figures to clear",
        Duration::from_secs(3),
        || {
            let l = rx.control.meters().unwrap().lan_rx[0];
            l.buffer_ms == 0.0
                && l.target_ms == 0.0
                && l.drift_ppm == 0.0
                && (l.packets_lost, l.packets_late, l.underruns) == (0, 0, 0)
                && l.last_packet_ms_ago == u32::MAX
        },
    );
}
#[test]
fn the_mixer_follows_the_receive_streams_target_when_the_packet_size_is_learned() {
    // Optimal is a 6 ms floor, but 256-frame packets last 5.33 ms and the stream wants two of
    // them (10.67 ms). The strip is attached before any packet arrives, so only the housekeeping
    // tuner can bring the mixer's target to the same number.
    let rx = Rig::new("tune-rx");
    rx.cmd(Command::BusSink {
        bus: 0,
        sink: rx.speakers(),
        channels: 2,
    });
    route(&rx, 0, 0);
    let mut row = incoming(0, "Tune");
    row.config.buffer = NetworkBufferPreset::Optimal;
    row.config.adaptive = true;
    set_incoming(&rx, 0, Some(row));
    wait_until("the attach-time target", Duration::from_secs(3), || {
        (rx.control.meters().unwrap().lan_rx[0].target_ms - 6.0).abs() < 0.1
    });

    let tx = Rig::new("tune-tx");
    tx.mock.set_signal(
        "mock-in-1",
        Signal::Sine {
            freq_hz: 500.0,
            amp: 0.5,
        },
    );
    route(&tx, 0, 0);
    tx.cmd(Command::StripSource {
        strip: 0,
        source: tx.mic(),
        channels: 2,
    });
    let mut out = outgoing(0, rx.control.rx_port(), "Tune");
    out.config.frames_per_packet = 256;
    set_outgoing(&tx, 0, Some(out));
    wait_until(
        "the mixer's target to reach two packets",
        Duration::from_secs(8),
        || (rx.control.meters().unwrap().lan_rx[0].target_ms - 10.667).abs() < 0.2,
    );
    assert_eq!(rx.rejected(), 0);
}
// !SECTION: Network

// SECTION: Probe
/// Strict on a quiet host; on a noisy one the numbers are printed and only sanity is checked.
const QUIET_HOST_MS: f32 = 4.0;

#[test]
fn the_click_loop_measures_the_configured_pipeline_within_one_block() {
    let rig = Rig::new("probe");
    let report = rig
        .control
        .probe(ProbeRequest {
            peer: None,
            pings: 0,
            click_loop: true,
            clicks: 12,
        })
        .unwrap();
    let c = report.click_loop.expect("click-loop report");
    println!("click-loop: {c:#?}");
    assert!(report.notes.is_empty(), "{:?}", report.notes);
    assert_eq!(c.clicks_sent, 12);
    assert!(
        c.clicks_found >= 10,
        "{} of 12 clicks came back",
        c.clicks_found
    );
    assert_eq!(c.expected_ms, 8.0, "the configured device_target_ms");
    if c.host_noise_ms < QUIET_HOST_MS {
        assert!(
            c.within_one_block,
            "p50 {:.2} ms against {:.2} ms expected (one block = {:.2} ms)",
            c.p50_ms, c.expected_ms, c.block_ms
        );
    } else {
        println!(
            "NOTE: noisy host ({:.1} ms late wakes): only sanity-checking the probe",
            c.host_noise_ms
        );
        assert!(
            c.p50_ms > 2.0 && c.p50_ms < c.expected_ms + 40.0,
            "p50 {:.2} ms",
            c.p50_ms
        );
    }

    // The borrowed strip and bus were put back: the setup is as it was.
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(rig.rejected(), 0);
    let s = rig.control.snapshot().unwrap();
    assert!(s.strips.iter().all(|s| s.link == LinkState::Idle));
    assert!(
        s.strips
            .iter()
            .all(|s| s.config.sends.iter().all(|x| !x.enabled))
    );
    let m = rig.control.meters().unwrap();
    assert_eq!(m.engine.output_overruns, 0);
    // And a second probe works (the rings really came back).
    let again = rig
        .control
        .probe(ProbeRequest {
            peer: None,
            pings: 0,
            click_loop: true,
            clicks: 3,
        })
        .unwrap();
    assert!(again.click_loop.unwrap().clicks_found >= 2);
}

#[test]
fn the_click_loop_says_so_when_no_mixer_is_running() {
    let rig = Rig::build("probe-dead", false);
    let report = rig
        .control
        .probe(ProbeRequest {
            peer: None,
            pings: 0,
            click_loop: true,
            clicks: 3,
        })
        .unwrap();
    assert!(report.click_loop.is_none());
    assert!(
        report.notes.iter().any(|n| n.contains("mixer")),
        "notes: {:?}",
        report.notes
    );
    assert!(rig.master.is_none());
}

#[test]
fn a_probe_cannot_start_while_another_runs_and_limits_are_enforced() {
    let rig = Rig::new("probe-busy");
    let control = rig.control.clone();
    let first = std::thread::spawn(move || {
        loop {
            let result = control.probe(ProbeRequest {
                peer: None,
                pings: 0,
                click_loop: true,
                clicks: 6,
            });
            // ? The polling below is itself a short probe and can get in first: then try again.
            if !matches!(result, Err(ControlError::Busy(_))) {
                break result;
            }
        }
    });
    wait_until("the first probe to start", Duration::from_secs(2), || {
        matches!(
            rig.control.probe(ProbeRequest {
                peer: None,
                pings: 0,
                click_loop: false,
                clicks: 1
            }),
            Err(ControlError::Busy(_))
        )
    });
    assert!(first.join().unwrap().is_ok());
    assert!(matches!(
        rig.control.probe(ProbeRequest {
            peer: None,
            pings: 200,
            click_loop: false,
            clicks: 1
        }),
        Err(ControlError::Invalid(_))
    ));
}

#[test]
fn the_rtt_probe_pings_another_router() {
    let a = Rig::new("rtt-a");
    let b = Rig::new("rtt-b");
    let report = a
        .control
        .probe(ProbeRequest {
            peer: Some(loopback(b.control.rx_port())),
            pings: 4,
            click_loop: false,
            clicks: 1,
        })
        .unwrap();
    let rtt = report.rtt.expect("rtt report");
    println!("rtt: {rtt:#?}");
    assert_eq!(rtt.sent, 4);
    assert!(rtt.received >= 3, "{} of 4 pings answered", rtt.received);
    assert!(
        rtt.p50_ms > 0.0 && rtt.p50_ms < 50.0,
        "p50 {} ms",
        rtt.p50_ms
    );
    // B shows up as a peer in A's state, with the name it announced.
    let peers = a.control.snapshot().unwrap().peers;
    assert!(
        peers
            .iter()
            .any(|p| p.device_name == "test-rtt-b" && p.rtt_ms.is_some()),
        "{peers:?}"
    );

    let nobody = a
        .control
        .probe(ProbeRequest {
            peer: Some(loopback(1)),
            pings: 1,
            click_loop: false,
            clicks: 1,
        })
        .unwrap();
    assert_eq!(nobody.rtt.unwrap().received, 0);
    assert!(nobody.notes.iter().any(|n| n.contains("did not answer")));
}
// !SECTION: Probe

// SECTION: Meters and analyzer
#[test]
fn the_spectrum_of_a_sine_peaks_in_its_bin() {
    let rig = Rig::new("spectrum");
    rig.wire_sine_to_speakers(); // 1 kHz at half scale
    let loudest = |source: AnalyzerSource| {
        let s = rig.control.spectrum(source).unwrap();
        assert_eq!((s.source, s.bins_db.len()), (source, 96));
        s.bins_db
            .iter()
            .copied()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .unwrap()
    };
    let want = bin_of_hz(1000.0);
    for source in [
        AnalyzerSource::Strip(StripId(0)),
        AnalyzerSource::Bus(BusId(0)),
    ] {
        wait_until("the sine in its bin", Duration::from_secs(5), || {
            let (bin, db) = loudest(source);
            bin == want && (-9.0..-4.0).contains(&db)
        });
    }
    // A channel with nothing on it is silent, not a leftover of the last one.
    wait_until("silence on an idle bus", Duration::from_secs(5), || {
        loudest(AnalyzerSource::Bus(BusId(5))).1 < -100.0
    });

    // The live band gains are the analyzed channel's.
    let mut eq = default_eq();
    eq[1].enabled = true;
    eq[1].gain_db = 6.0;
    // ? A new bus has its equaliser off, which would show flat bands.
    rig.cmd(Command::BusEqOn { bus: 0, on: true });
    rig.cmd(Command::BusEq {
        bus: 0,
        eq,
        tone: audio_types::default_tone(),
    });
    wait_until("the band gain", Duration::from_secs(5), || {
        let s = rig.control.spectrum(AnalyzerSource::Bus(BusId(0))).unwrap();
        (s.band_gain_db[1] - 6.0).abs() < 0.1 && s.band_gain_db[0] == 0.0
    });

    // Left alone for more than a second the analyzer stops, and asking again starts it anew.
    std::thread::sleep(Duration::from_millis(1300));
    let first = rig.control.spectrum(AnalyzerSource::Bus(BusId(0))).unwrap();
    // Had it kept running, this would read the full -6 dB; a restarted buffer is still filling.
    assert!(
        first.bins_db[want] < -9.0,
        "after a pause the buffer starts over: {}",
        first.bins_db[want]
    );
    wait_until("the sine again", Duration::from_secs(5), || {
        loudest(AnalyzerSource::Bus(BusId(0))).0 == want
    });

    for bad in [
        AnalyzerSource::Strip(StripId(16)),
        AnalyzerSource::Bus(BusId(16)),
    ] {
        assert!(matches!(
            rig.control.spectrum(bad),
            Err(ControlError::Invalid(_))
        ));
    }
    let off = rig.control.spectrum(AnalyzerSource::Off).unwrap();
    assert!(off.bins_db.iter().all(|&db| db <= -120.0));
    std::thread::sleep(Duration::from_millis(40));
    assert_eq!(rig.rejected(), 0);
}

#[test]
fn reading_the_meters_clears_the_clip_flag() {
    let rig = Rig::new("clip");
    rig.wire_sine_to_speakers(); // half scale: +12 dB takes it well past full scale
    rig.cmd(Command::StripGain {
        strip: 0,
        gain_db: 12.0,
    });
    wait_until("a clip", Duration::from_secs(5), || {
        rig.control.meters().unwrap().buses[0].clipping
    });
    // It latches until somebody reads it, also after the audio is gone.
    std::thread::sleep(Duration::from_millis(50));
    rig.cmd(Command::StripSource {
        strip: 0,
        source: SourceEndpoint::Unassigned,
        channels: 2,
    });
    std::thread::sleep(Duration::from_millis(150));
    assert!(rig.control.meters().unwrap().buses[0].clipping);
    let after = rig.control.meters().unwrap();
    assert!(!after.buses[0].clipping && !after.strips[0].clipping);
}
// !SECTION: Meters and analyzer

// SECTION: Over IPC
#[test]
fn a_remote_control_behaves_like_the_local_one() {
    let rig = Rig::new("ipc");
    let name = format!("retae-test-local-ipc-{}", std::process::id());
    let as_dyn: Arc<dyn ControlApi> = rig.control.clone();
    let server = IpcServer::start(&name, Arc::downgrade(&as_dyn)).unwrap();
    let remote = RemoteControl::connect(&name).unwrap();

    remote
        .command(Command::StripGain {
            strip: 4,
            gain_db: -9.0,
        })
        .unwrap();
    assert_eq!(remote.snapshot().unwrap(), rig.control.snapshot().unwrap());
    assert_eq!(remote.devices().unwrap().len(), 4);
    assert_eq!(remote.apps().unwrap().len(), 2);
    assert!(matches!(
        remote.command(Command::StripGain {
            strip: 99,
            gain_db: 0.0
        }),
        Err(ControlError::Invalid(_))
    ));
    assert_eq!(remote.meters().unwrap().strips.len(), 16);

    // A fully populated snapshot (devices open) also survives the trip.
    rig.wire_sine_to_speakers();
    assert_eq!(
        remote.snapshot().unwrap().strips[0].link,
        LinkState::Running
    );
    drop(server);
}
// !SECTION: Over IPC
