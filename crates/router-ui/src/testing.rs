//! A scripted daemon for the tests: a `ControlApi` that keeps a snapshot, records the commands it
//! accepted, and can be switched off or told to refuse. Compiled for tests only.
//!
//! * The stream tables behave like the real daemon's: an enabled incoming row takes over its
//!   strip, conflicting or address-less rows are stored as `Failed` and the command is refused,
//!   and the old network endpoints are refused.
//! * The spectrum is whatever `set_spectrum` last put there; requests are recorded.

use crate::model::apply_command;
use app_core::ControlApi;
use app_core::control::ControlResult;
use app_core::profile::{default_bus, default_strip};
use app_core::types::{
    BusState, Command, ControlError, DiscoveryState, IncomingState, LanRxLevels, LinkState,
    MeterLevels, MeterSnapshot, OutgoingState, PolicyState, ProbeReport, ProbeRequest,
    SPECTRUM_BINS, STREAM_ROWS, Spectrum, StateSnapshot, StreamFacts, StripState, TxState,
};
use app_core::ui_state::UiLayout;
use audio_types::{
    AnalyzerSource, EQ_BANDS, MAX_BUSES, MAX_CHANNELS, MAX_STRIPS, SinkEndpoint, SourceEndpoint,
};
use platform_io::{AppInfo, Capabilities, DeviceInfo, DeviceKind};
use std::sync::{Arc, Mutex, MutexGuard};

pub struct FakeDaemon {
    inner: Mutex<Inner>,
}

struct Inner {
    snapshot: StateSnapshot,
    meters: MeterSnapshot,
    devices: Vec<DeviceInfo>,
    apps: Vec<AppInfo>,
    commands: Vec<Command>,
    down: bool,
    refuse: Option<String>,
    attempts: u32,
    spectrum_bins: Vec<f32>,
    band_gain_db: [f32; EQ_BANDS],
    spectrum_requests: Vec<AnalyzerSource>,
}

pub fn silent_levels() -> MeterLevels {
    MeterLevels {
        peak_db: [-120.0; 8],
        rms_db: [-120.0; 8],
        clipping: false,
    }
}

pub fn sample_snapshot() -> StateSnapshot {
    StateSnapshot {
        protocol: app_core::types::PROTOCOL_VERSION,
        name: "TestRouter".into(),
        backend: "mock".into(),
        capabilities: Capabilities {
            hardware_input: true,
            hardware_output: true,
            device_loopback: true,
            process_loopback: true,
            virtual_inputs: 2,
            virtual_mics: 2,
        },
        rx_port: 6980,
        strips: (0..MAX_STRIPS)
            .map(|i| StripState {
                config: default_strip(i),
                link: LinkState::Idle,
                stream: None,
                network_in: None,
            })
            .collect(),
        buses: (0..MAX_BUSES)
            .map(|b| BusState {
                config: default_bus(b),
                link: LinkState::Idle,
                stream: None,
                recording: None,
                record_error: None,
            })
            .collect(),
        incoming: vec![
            IncomingState {
                stream: None,
                link: LinkState::Idle,
                facts: StreamFacts::default(),
            };
            STREAM_ROWS
        ],
        outgoing: vec![
            OutgoingState {
                stream: None,
                link: LinkState::Idle,
                tx: None,
            };
            STREAM_ROWS
        ],
        policy: PolicyState {
            accept_any: false,
            allowed: Vec::new(),
            trust_discovered: false,
            effective: Vec::new(),
        },
        beacon: false,
        peers: Vec::new(),
        discovery: DiscoveryState::Off,
        discovered: Vec::new(),
        seen_senders: Vec::new(),
        profile: None,
        profiles: Vec::new(),
        ui: UiLayout::default(),
    }
}

pub fn sample_meters() -> MeterSnapshot {
    MeterSnapshot {
        strips: vec![silent_levels(); MAX_STRIPS],
        buses: vec![silent_levels(); MAX_BUSES],
        lan_rx: vec![
            LanRxLevels {
                buffer_ms: 0.0,
                target_ms: 0.0,
                drift_ppm: 0.0,
                packets_lost: 0,
                packets_late: 0,
                underruns: 0,
                last_packet_ms_ago: u32::MAX,
            };
            MAX_STRIPS
        ],
        any_audio_active: false,
        engine: app_core::types::EngineStatus::default(),
    }
}

impl FakeDaemon {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(Inner {
                snapshot: sample_snapshot(),
                meters: sample_meters(),
                devices: vec![
                    DeviceInfo {
                        id: "mock-in-1".into(),
                        name: "Mock Microphone".into(),
                        kind: DeviceKind::Input,
                        channels: 2,
                        is_default: true,
                    },
                    DeviceInfo {
                        id: "mock-out-1".into(),
                        name: "Mock Speakers".into(),
                        kind: DeviceKind::Output,
                        channels: 2,
                        is_default: true,
                    },
                ],
                apps: vec![AppInfo {
                    pid: 4242,
                    name: "music-player".into(),
                    playing: true,
                }],
                commands: Vec::new(),
                down: false,
                refuse: None,
                attempts: 0,
                spectrum_bins: vec![-120.0; SPECTRUM_BINS],
                band_gain_db: [0.0; EQ_BANDS],
                spectrum_requests: Vec::new(),
            }),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// What the connector of a `Session` calls.
    pub fn connect(self: &Arc<Self>) -> ControlResult<Arc<dyn ControlApi>> {
        let mut g = self.lock();
        g.attempts += 1;
        if g.down {
            return Err(ControlError::Disconnected("cannot reach routerd".into()));
        }
        Ok(Arc::clone(self) as Arc<dyn ControlApi>)
    }

    pub fn set_down(&self, down: bool) {
        self.lock().down = down;
    }

    pub fn refuse_commands(&self, why: &str) {
        self.lock().refuse = Some(why.into());
    }

    pub fn commands(&self) -> Vec<Command> {
        self.lock().commands.clone()
    }

    pub fn clear_commands(&self) {
        self.lock().commands.clear();
    }

    pub fn connect_attempts(&self) -> u32 {
        self.lock().attempts
    }

    pub fn snapshot_now(&self) -> StateSnapshot {
        self.lock().snapshot.clone()
    }

    pub fn snapshot_now_with(&self, f: impl FnOnce(&mut StateSnapshot)) -> StateSnapshot {
        let mut s = self.snapshot_now();
        f(&mut s);
        s
    }

    /// Change what the daemon reports, as if the engine had done it.
    pub fn edit(&self, f: impl FnOnce(&mut StateSnapshot)) {
        f(&mut self.lock().snapshot);
    }

    pub fn set_meters(&self, m: MeterSnapshot) {
        self.lock().meters = m;
    }

    /// What `spectrum()` answers from now on.
    pub fn set_spectrum(&self, bins_db: Vec<f32>, band_gain_db: [f32; EQ_BANDS]) {
        let mut g = self.lock();
        g.spectrum_bins = bins_db;
        g.band_gain_db = band_gain_db;
    }

    /// Every source `spectrum()` was asked for, oldest first.
    pub fn spectrum_requests(&self) -> Vec<AnalyzerSource> {
        self.lock().spectrum_requests.clone()
    }

    /// Loud audio on strip 0 and `any_audio_active`.
    pub fn make_noise(&self, active: bool) {
        let mut g = self.lock();
        g.meters.any_audio_active = active;
        g.meters.strips[0].peak_db = [if active { -6.0 } else { -120.0 }; 8];
        g.meters.strips[0].rms_db = [if active { -12.0 } else { -120.0 }; 8];
    }
}

fn gone() -> ControlError {
    ControlError::Disconnected("cannot reach routerd".into())
}

fn invalid(why: impl Into<String>) -> ControlError {
    ControlError::Invalid(why.into())
}

// SECTION: The stream tables
/// Why enabled row `r` cannot run next to the rows already running, if it cannot.
fn incoming_conflict(s: &StateSnapshot, r: usize) -> Option<String> {
    let row = s.incoming[r].stream?;
    let ip = std::net::Ipv4Addr::from(row.config.source_ipv4);
    if ip.is_unspecified() || ip.is_broadcast() || ip.is_multicast() {
        return Some("enter the sender's address".into());
    }
    for (other, o) in s.incoming.iter().enumerate() {
        let (LinkState::Running, Some(running)) = (&o.link, o.stream) else {
            continue;
        };
        if running.strip == row.strip {
            return Some(format!(
                "strip \"{}\" is already fed by incoming stream {}",
                s.strips[usize::from(row.strip)].config.label.as_str(),
                other + 1
            ));
        }
        if running.config.source_ipv4 == row.config.source_ipv4
            && running.config.stream_name == row.config.stream_name
        {
            return Some(format!(
                "incoming stream {} already receives \"{}\" from {ip}",
                other + 1,
                row.config.stream_name.as_str()
            ));
        }
    }
    None
}

/// Start row `edited` and every waiting row, then mark which strips are taken over.
fn reconcile_incoming(s: &mut StateSnapshot, edited: usize) {
    s.incoming[edited].link = LinkState::Idle;
    s.incoming[edited].facts = StreamFacts::default();
    let others = (0..STREAM_ROWS).filter(|&r| r != edited);
    for r in std::iter::once(edited).chain(others) {
        if s.incoming[r].link == LinkState::Running {
            continue;
        }
        s.incoming[r].link = match s.incoming[r].stream.filter(|x| x.enabled) {
            None => LinkState::Idle,
            Some(_) => incoming_conflict(s, r).map_or(LinkState::Running, LinkState::Failed),
        };
    }
    for (i, strip) in s.strips.iter_mut().enumerate() {
        let by = (0_u8..).zip(&s.incoming).find(|(_, r)| {
            r.link == LinkState::Running && r.stream.is_some_and(|x| usize::from(x.strip) == i)
        });
        match by {
            Some((r, _)) => {
                strip.network_in = Some(r);
                strip.link = LinkState::Running;
            }
            // The strip's own source comes back.
            None if strip.network_in.is_some() => {
                strip.network_in = None;
                strip.link = if strip.config.source == SourceEndpoint::Unassigned {
                    LinkState::Idle
                } else {
                    LinkState::Running
                };
            }
            None => {}
        }
    }
}
// !SECTION: The stream tables

impl ControlApi for FakeDaemon {
    fn command(&self, cmd: Command) -> ControlResult<()> {
        let mut g = self.lock();
        if g.down {
            return Err(gone());
        }
        if let Some(why) = &g.refuse {
            return Err(ControlError::Invalid(why.clone()));
        }
        apply_command(&mut g.snapshot, &cmd);
        // The real daemon also opens what it is told to open. The fake just says it worked.
        match &cmd {
            Command::StripSource {
                strip,
                source,
                channels,
            } => {
                if matches!(source, SourceEndpoint::LanIn(_)) {
                    return Err(invalid(
                        "a strip cannot be a network input any more: add a row to the incoming \
                         stream table",
                    ));
                }
                if let Some(s) = g.snapshot.strips.get_mut(usize::from(*strip)) {
                    s.config.source = *source;
                    s.config.channels = *channels;
                    // A taken-over strip only remembers its own source.
                    if s.network_in.is_none() {
                        s.link = if matches!(source, SourceEndpoint::Unassigned) {
                            LinkState::Idle
                        } else {
                            LinkState::Running
                        };
                    }
                }
            }
            Command::BusSink {
                bus,
                sink,
                channels,
            } => {
                if matches!(sink, SinkEndpoint::LanOut(_)) {
                    return Err(invalid(
                        "a bus cannot be a network output any more: add a row to the outgoing \
                         stream table",
                    ));
                }
                if let Some(b) = g.snapshot.buses.get_mut(usize::from(*bus)) {
                    b.config.sink = *sink;
                    b.config.channels = *channels;
                    b.link = if matches!(sink, SinkEndpoint::Unassigned) {
                        LinkState::Idle
                    } else {
                        LinkState::Running
                    };
                }
            }
            Command::SetIncoming { index, stream } => {
                let r = usize::from(*index);
                let fits = |x: &app_core::types::IncomingStream| {
                    usize::from(x.strip) < MAX_STRIPS
                        && (1..=MAX_CHANNELS).contains(&usize::from(x.channels))
                };
                if r >= STREAM_ROWS || !stream.as_ref().is_none_or(fits) {
                    return Err(invalid("no such row, strip or channel count"));
                }
                g.snapshot.incoming[r].stream = *stream;
                reconcile_incoming(&mut g.snapshot, r);
                if let LinkState::Failed(why) = &g.snapshot.incoming[r].link {
                    return Err(invalid(why.clone()));
                }
            }
            Command::SetOutgoing { index, stream } => {
                let r = usize::from(*index);
                let fits = |x: &app_core::types::OutgoingStream| usize::from(x.bus) < MAX_BUSES;
                if r >= STREAM_ROWS || !stream.as_ref().is_none_or(fits) {
                    return Err(invalid("no such row or bus"));
                }
                let row = &mut g.snapshot.outgoing[r];
                row.stream = *stream;
                row.tx = None;
                row.link = LinkState::Idle;
                if let Some(x) = stream.filter(|x| x.enabled) {
                    if x.config.peer_ipv4 == [0; 4] {
                        let why = "enter the destination address";
                        row.link = LinkState::Failed(why.into());
                        return Err(invalid(why));
                    }
                    row.link = LinkState::Running;
                    row.tx = Some(TxState::default());
                }
            }
            _ => {}
        }
        g.commands.push(cmd);
        Ok(())
    }

    fn snapshot(&self) -> ControlResult<StateSnapshot> {
        let g = self.lock();
        if g.down {
            return Err(gone());
        }
        Ok(g.snapshot.clone())
    }

    fn meters(&self) -> ControlResult<MeterSnapshot> {
        let mut g = self.lock();
        if g.down {
            return Err(gone());
        }
        let now = g.meters.clone();
        // Reading the meters clears the clip flags, as in the real daemon.
        let m = &mut g.meters;
        for levels in m.strips.iter_mut().chain(&mut m.buses) {
            levels.clipping = false;
        }
        Ok(now)
    }

    fn spectrum(&self, source: AnalyzerSource) -> ControlResult<Spectrum> {
        let mut g = self.lock();
        if g.down {
            return Err(gone());
        }
        g.spectrum_requests.push(source);
        Ok(Spectrum {
            source,
            bins_db: g.spectrum_bins.clone(),
            band_gain_db: g.band_gain_db,
        })
    }

    fn devices(&self) -> ControlResult<Vec<DeviceInfo>> {
        let g = self.lock();
        if g.down {
            return Err(gone());
        }
        Ok(g.devices.clone())
    }

    fn apps(&self) -> ControlResult<Vec<AppInfo>> {
        let g = self.lock();
        if g.down {
            return Err(gone());
        }
        Ok(g.apps.clone())
    }

    fn probe(&self, _request: ProbeRequest) -> ControlResult<ProbeReport> {
        Ok(ProbeReport::default())
    }
}

// SECTION: The fake keeps the daemon's promises
mod tests {
    use super::*;
    use app_core::types::{IncomingStream, OutgoingStream};
    use audio_types::{FixedStr, LanRxConfig, LanTxConfig};

    fn from(ip: [u8; 4], strip: u8) -> IncomingStream {
        IncomingStream {
            enabled: true,
            config: LanRxConfig {
                source_ipv4: ip,
                stream_name: FixedStr::from_str_trunc("Stream1"),
                ..LanRxConfig::default()
            },
            strip,
            channels: 2,
        }
    }

    #[test]
    fn rows_take_over_conflict_and_give_back() {
        let fake = FakeDaemon::new();
        let set = |index, stream| fake.command(Command::SetIncoming { index, stream });
        fake.command(Command::StripSource {
            strip: 0,
            source: SourceEndpoint::VirtualInput { index: 0 },
            channels: 2,
        })
        .unwrap();
        set(0, Some(from([10, 0, 0, 1], 0))).unwrap();
        assert_eq!(fake.snapshot_now().strips[0].network_in, Some(0));
        let refused = set(1, Some(from([10, 0, 0, 2], 0)));
        assert!(refused.is_err());
        assert!(matches!(
            &fake.snapshot_now().incoming[1].link,
            LinkState::Failed(why) if why.contains("already fed")
        ));
        // The way clears: the waiting row takes the strip.
        set(0, None).unwrap();
        assert_eq!(fake.snapshot_now().strips[0].network_in, Some(1));
        set(1, None).unwrap();
        let strip = fake.snapshot_now().strips[0].clone();
        assert_eq!(strip.network_in, None);
        assert_eq!(strip.link, LinkState::Running, "its own source is back");
        assert!(set(2, Some(from([0; 4], 1))).is_err());

        let out = OutgoingStream {
            enabled: true,
            bus: 1,
            config: LanTxConfig::default(),
        };
        fake.command(Command::SetOutgoing {
            index: 3,
            stream: Some(out),
        })
        .unwrap();
        assert_eq!(fake.snapshot_now().outgoing[3].link, LinkState::Running);
        assert!(
            fake.command(Command::BusSink {
                bus: 1,
                sink: SinkEndpoint::LanOut(LanTxConfig::default()),
                channels: 2,
            })
            .is_err()
        );
    }

    #[test]
    fn the_spectrum_is_scripted_and_clip_flags_clear_on_read() {
        let fake = FakeDaemon::new();
        let mut gains = [0.0; EQ_BANDS];
        gains[0] = -3.0;
        fake.set_spectrum(vec![-20.0; SPECTRUM_BINS], gains);
        let source = AnalyzerSource::Bus(audio_types::BusId(1));
        let s = fake.spectrum(source).unwrap();
        assert_eq!((s.bins_db[5], s.band_gain_db[0]), (-20.0, -3.0));
        assert_eq!(fake.spectrum_requests(), vec![source]);

        let mut m = sample_meters();
        m.strips[0].clipping = true;
        fake.set_meters(m);
        assert!(fake.meters().unwrap().strips[0].clipping);
        assert!(!fake.meters().unwrap().strips[0].clipping);
    }
}
// !SECTION: The fake keeps the daemon's promises
