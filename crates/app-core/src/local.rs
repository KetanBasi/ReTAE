//! `LocalControl`: the control plane that owns the audio backend, the sockets and the engine's
//! command queue (CLAUDE.md law 1: devices and sockets are opened here, wired to a slot of the
//! pre-allocated port pool, then attached to the engine with `Attach*{slot}`).
//!
//! The mixer itself is started separately (a device callback or `platform_io::TimerMaster`);
//! this type only talks to it through `EngineHandles`.

use crate::control::{ControlApi, ControlResult};
use crate::paths;
use crate::probe;
use crate::profile::{self, NetworkProfile, Profile, TableRow, default_bus, default_strip};
use crate::recorder::{self, RecordFormat, Recorder};
use crate::spectrum::{Analyzer, FLOOR_DB, IDLE_OFF};
use crate::types::{
    BusState, Command, ControlError, DiscoveredState, DiscoveryState, EngineStatus, IncomingState,
    IncomingStream, LanRxLevels, LinkState, MeterLevels, MeterSnapshot, OutgoingState,
    OutgoingStream, PROTOCOL_VERSION, PeerState, PolicyState, ProbeReport, ProbeRequest,
    SPECTRUM_BINS, STREAM_ROWS, SeenSenderState, Spectrum, StateSnapshot, StreamFacts, StripState,
    TxState,
};
use crate::ui_state::UiLayout;
use audio_engine::{
    ControlPorts, EngineHandles, EngineStats, InputPort, OutputPort, TapPort, sanitize_bands,
    sanitize_depth, sanitize_dsp, sanitize_tone,
};
use audio_types::{
    AnalyzerSource, BusConfig, BusId, ChannelMode, ClockDomain, EQ_BANDS, EngineCommand, EqBand,
    FixedStr, Intellipan, MAX_BUSES, MAX_CHANNELS, MAX_STRIPS, PortSlot, RouteSend, SinkEndpoint,
    SourceEndpoint, StripDsp, StripId, Telemetry, default_eq, effective_eq, load_f32,
};
use net_vban::discovery::{Advert, Discovery};
use net_vban::jitter::AdaptiveTarget;
use net_vban::rx::{RxPolicy, RxSocket, StreamKey};
use net_vban::service::{Identity, Service, TextCommand, TextSender};
use net_vban::stream::{StreamCounters, StreamRx};
use net_vban::tx::TxStream;
use platform_io::{AppInfo, AudioBackend, AudioStream, Capabilities, ClosedPort, DeviceInfo};
use rtrb::Producer;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const GAIN_MIN_DB: f32 = -200.0;
const GAIN_MAX_DB: f32 = 24.0;
/// How long a command waits for room in the engine's queue (the mixer drains it each block).
const QUEUE_WAIT: Duration = Duration::from_millis(500);
const HOUSEKEEPING_TICK: Duration = Duration::from_millis(20);
const DISCOVERY_EVERY: Duration = Duration::from_millis(500);
/// Peers answer one ping per 250 ms each; stay a little above that.
const PING_SPACING: Duration = Duration::from_millis(300);
const MAX_PINGS: u8 = 32;
/// Longest remote command text we send (one VBAN-TEXT packet holds far more, this is a sanity cap).
const MAX_PEER_TEXT: usize = 512;
const MAX_CLICKS: u8 = 50;
/// How long opening an outgoing stream waits for the mixer to let go of a just-detached ring.
const TAP_WAIT: Duration = Duration::from_millis(100);
/// What a command gets that still puts a network stream on a strip or a bus.
const USE_INCOMING_TABLE: &str =
    "a strip cannot be a network input any more: add a row to the incoming stream table";
const USE_OUTGOING_TABLE: &str =
    "a bus cannot be a network output any more: add a row to the outgoing stream table";

// SECTION: Configuration
/// How the daemon identifies itself and where it keeps things.
#[derive(Clone, Debug)]
pub struct DaemonConfig {
    /// Shown to other machines (mDNS name, VBAN-SERVICE device name).
    pub name: String,
    /// UDP port of the VBAN receive socket. 0 picks a free one (tests).
    pub rx_port: u16,
    /// Announce and browse over mDNS.
    pub discovery: bool,
    /// Jitter-buffer target for hardware devices that are not the master clock.
    pub device_target_ms: f32,
    pub config_dir: PathBuf,
    /// Where `Command::BusRecord` writes its files (created on first use).
    pub recordings_dir: PathBuf,
    pub record_format: RecordFormat,
}

impl Default for DaemonConfig {
    fn default() -> Self {
        Self {
            name: "ReTAE".to_owned(),
            rx_port: audio_types::VBAN_DEFAULT_PORT,
            discovery: false,
            // ? Windows hands over 10 ms at a time (measured up to 18 ms apart): an 8 ms queue
            // ? ran dry about 54 times a second on a real laptop, 30 ms not at all.
            device_target_ms: if cfg!(windows) { 30.0 } else { 8.0 },
            config_dir: paths::config_dir(),
            recordings_dir: paths::recordings_dir(),
            record_format: RecordFormat::default(),
        }
    }
}
// !SECTION: Configuration

// SECTION: Runtime state
// ? What is open for one strip. The `Box<dyn AudioStream>` owns a thread and (inside it) the
// ? ring's producer; `close()` returns the port so the pool never loses a ring.
enum StripLink {
    None,
    Device(Box<dyn AudioStream>),
}

// * Network streams are not strip or bus links: they live in their own two tables.
struct IncomingLink {
    key: StreamKey,
    slot: PortSlot,
    tuner: LanTuner,
    /// The strip this stream feeds.
    strip: usize,
}

struct IncomingRow {
    stream: Option<IncomingStream>,
    /// Present while the row is running.
    link: Option<IncomingLink>,
    state: LinkState,
}

struct OutgoingLink {
    /// Owns the send thread, and inside it the tap ring's reading half.
    tx: TxStream,
    slot: PortSlot,
    bus: usize,
    /// The bus width the tap was attached with.
    channels: u8,
}

struct OutgoingRow {
    stream: Option<OutgoingStream>,
    link: Option<OutgoingLink>,
    state: LinkState,
}

// SECTION: LAN target tuning
/// Keeps the engine's jitter target equal to the receive stream's, and runs the adaptive mode.
// ? The receive thread owns the jitter FIFO and knows the real target (preset, or 2 packets once
// ? the packet size is learned, or the adaptive raise); the mixer's drift adapter needs the same
// ? number to steer the FIFO fill toward. They agree at attach time only by luck of the packet
// ? size, so the control plane re-sends the target whenever the stream's own figure moves.
struct LanTuner {
    counters: Arc<StreamCounters>,
    adaptive: Option<AdaptiveTarget>,
    /// The target the engine was last told, in ms.
    sent_ms: f32,
    started: Instant,
}

/// Highest target adaptive mode may reach (the "VerySlow" preset's 96 ms).
const ADAPTIVE_MAX_MS: f32 = 96.0;

impl LanTuner {
    fn new(cfg: &audio_types::LanRxConfig, counters: Arc<StreamCounters>) -> Self {
        let floor = f32::from(cfg.buffer.target_ms());
        Self {
            sent_ms: counters.target_ms(),
            counters,
            adaptive: cfg
                .adaptive
                .then(|| AdaptiveTarget::new(floor, ADAPTIVE_MAX_MS, 0.0)),
            started: Instant::now(),
        }
    }

    /// One look at the stream. Returns what to tell the receive thread and the engine.
    fn poll(&mut self, underruns: u32) -> TunerAction {
        let now = self.started.elapsed().as_secs_f64();
        let override_ms = self
            .adaptive
            .as_mut()
            .and_then(|a| a.update(now, underruns));
        let t = self.counters.target_ms();
        // ? 0 means the stream has not published a target yet.
        let engine = (t > 0.0 && (t - self.sent_ms).abs() > 0.05).then(|| {
            self.sent_ms = t;
            t
        });
        TunerAction {
            override_ms,
            engine_ms: engine,
        }
    }
}

struct TunerAction {
    /// New adaptive target for the receive thread.
    override_ms: Option<f32>,
    /// New target for the mixer's drift adapter.
    engine_ms: Option<f32>,
}
// !SECTION: LAN target tuning

enum BusLink {
    None,
    Device(Box<dyn AudioStream>),
}

struct StripSlot {
    config: audio_types::StripConfig,
    /// The strip's own source (`config.source`). Empty while a network row has taken over.
    link: StripLink,
    state: LinkState,
    /// The incoming-table row that feeds this strip instead of its own source.
    net: Option<u8>,
}

struct BusSlot {
    config: BusConfig,
    link: BusLink,
    state: LinkState,
    /// How many channels the mixer writes into this bus's rings: the device output's while one
    /// is attached, else the widest outgoing tap's, else whatever it was (2 at start). The
    /// recorder file is opened with this, not with `config.channels`.
    engine_channels: u8,
    recorder: Option<Recorder>,
    /// Why the last attempt to start a recording failed, until the next attempt.
    record_error: Option<String>,
}

struct PolicySetting {
    accept_any: bool,
    manual: Vec<[u8; 4]>,
    trust_discovered: bool,
}

struct Inner {
    cfg: DaemonConfig,
    commands: Producer<EngineCommand>,
    ports: ControlPorts,
    backend: Box<dyn AudioBackend>,
    telemetry: Arc<Telemetry>,
    strips: Vec<StripSlot>,
    buses: Vec<BusSlot>,
    /// Both tables are `STREAM_ROWS` long.
    incoming: Vec<IncomingRow>,
    outgoing: Vec<OutgoingRow>,
    rx: RxSocket,
    service: Service,
    /// Opened on the first remote command (`Command::PeerText`).
    text_sender: Option<TextSender>,
    discovery: Option<Discovery>,
    discovery_state: DiscoveryState,
    policy: PolicySetting,
    applied_policy: RxPolicy,
    beacon: bool,
    ui: UiLayout,
    profile: Option<String>,
    probe_running: bool,
    last_discovery_poll: Instant,
}

struct Shared {
    inner: Mutex<Inner>,
    /// Apart from `inner`, so polling the spectrum never waits for a slow device open.
    // !! Lock order when both are needed: `analyzer` first, then `inner`.
    analyzer: Mutex<Analyzer>,
    telemetry: Arc<Telemetry>,
    stats: Arc<EngineStats>,
    rx_port: u16,
    name: String,
    backend_name: &'static str,
    capabilities: Capabilities,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    // ? A panic in one request must not make every later request fail with "poisoned".
    m.lock().unwrap_or_else(PoisonError::into_inner)
}
// !SECTION: Runtime state

// SECTION: Validation helpers
fn finite(v: f32, what: &str) -> ControlResult<f32> {
    if v.is_finite() {
        Ok(v)
    } else {
        Err(ControlError::Invalid(format!("{what} is not a number")))
    }
}

fn gain(v: f32, what: &str) -> ControlResult<f32> {
    Ok(finite(v, what)?.clamp(GAIN_MIN_DB, GAIN_MAX_DB))
}

fn strip_index(i: u8) -> ControlResult<usize> {
    let i = usize::from(i);
    if i < MAX_STRIPS {
        Ok(i)
    } else {
        Err(ControlError::Invalid(format!(
            "strip {i} does not exist (0..{MAX_STRIPS})"
        )))
    }
}

fn bus_index(i: u8) -> ControlResult<usize> {
    let i = usize::from(i);
    if i < MAX_BUSES {
        Ok(i)
    } else {
        Err(ControlError::Invalid(format!(
            "bus {i} does not exist (0..{MAX_BUSES})"
        )))
    }
}

fn channel_count(c: u8) -> ControlResult<u8> {
    if (1..=MAX_CHANNELS as u8).contains(&c) {
        Ok(c)
    } else {
        Err(ControlError::Invalid(format!(
            "{c} channels (1..={MAX_CHANNELS})"
        )))
    }
}

fn row_index(i: u8) -> ControlResult<usize> {
    let i = usize::from(i);
    if i < STREAM_ROWS {
        Ok(i)
    } else {
        Err(ControlError::Invalid(format!(
            "stream row {i} does not exist (0..{STREAM_ROWS})"
        )))
    }
}

/// The text for `LinkState::Failed`. A refusal already reads as a sentence, without the
/// "invalid request:" that the error type puts in front of it.
fn why(e: &ControlError) -> String {
    match e {
        ControlError::Invalid(reason) => reason.clone(),
        other => other.to_string(),
    }
}
// !SECTION: Validation helpers

impl Inner {
    // SECTION: Engine commands
    /// Queue a command for the mixer. If the queue is full, wait for the mixer to drain it.
    fn send(&mut self, cmd: EngineCommand) -> ControlResult<()> {
        let deadline = Instant::now() + QUEUE_WAIT;
        loop {
            match self.commands.push(cmd) {
                Ok(()) => return Ok(()),
                Err(_) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(1)),
                Err(_) => {
                    return Err(ControlError::Backend(
                        "the mixer is not taking commands (is it running?)".into(),
                    ));
                }
            }
        }
    }

    /// Send everything about strip `i` that is not its input: fader, pan, mute, solo, DSP, sends.
    fn push_strip_params(&mut self, i: usize) -> ControlResult<()> {
        let (strip, c) = (StripId(i as u8), self.strips[i].config);
        self.send(EngineCommand::SetStripGain {
            strip,
            gain_db: c.gain_db,
        })?;
        self.send(EngineCommand::SetStripPan { strip, pan: c.pan })?;
        self.send(EngineCommand::SetStripDepth {
            strip,
            depth: c.depth,
        })?;
        self.send(EngineCommand::SetStripFx { strip, fx: c.fx })?;
        self.send(EngineCommand::SetStripMute {
            strip,
            mute: c.mute,
        })?;
        self.send(EngineCommand::SetStripSolo {
            strip,
            solo: c.solo,
        })?;
        self.send(EngineCommand::SetStripMode {
            strip,
            mode: c.mode,
        })?;
        self.send_strip_dsp(strip, &c.dsp, None)?;
        for (b, send) in c.sends.iter().enumerate() {
            self.send(EngineCommand::SetRouteSend {
                strip,
                bus: BusId(b as u8),
                send: *send,
            })?;
        }
        Ok(())
    }

    fn push_bus_params(&mut self, b: usize) -> ControlResult<()> {
        let (bus, c) = (BusId(b as u8), self.buses[b].config);
        self.send(EngineCommand::SetBusGain {
            bus,
            gain_db: c.gain_db,
        })?;
        self.send(EngineCommand::SetBusMute { bus, mute: c.mute })?;
        self.send(EngineCommand::SetBusMode { bus, mode: c.mode })?;
        self.send_bus_eq(bus, &effective_eq(&c.tone, &c.eq, c.eq_on), None)?;
        self.set_record(b, c.record)
    }

    // ? One engine command is at most 128 bytes, too small for a whole DSP block, so the gate,
    // ? the compressor and each EQ band travel separately. With `old`, only what changed is
    // ? sent, so dragging one knob does not flood the queue.
    fn send_strip_dsp(
        &mut self,
        strip: StripId,
        dsp: &StripDsp,
        old: Option<&StripDsp>,
    ) -> ControlResult<()> {
        if old.is_none_or(|o| o.gate != dsp.gate) {
            self.send(EngineCommand::SetStripGate {
                strip,
                gate: dsp.gate,
            })?;
        }
        if old.is_none_or(|o| o.comp != dsp.comp) {
            self.send(EngineCommand::SetStripComp {
                strip,
                comp: dsp.comp,
            })?;
        }
        if old.is_none_or(|o| o.limit_db != dsp.limit_db) {
            self.send(EngineCommand::SetStripLimit {
                strip,
                limit_db: dsp.limit_db,
            })?;
        }
        // ? The mixer knows 12 bands only. While the Bass/Mid/Treble knobs are audible they are
        // ? what it runs (in slots 0..3, the rest off); the stored 12 bands wait untouched.
        // ? The master switch (`eq_on`) off sends all twelve slots disabled; the stored bands
        // ? and knobs stay as they are, so switching on again restores them.
        let now = effective_eq(&dsp.tone, &dsp.eq, dsp.eq_on);
        let before = old.map(|o| effective_eq(&o.tone, &o.eq, o.eq_on));
        for (band, params) in now.iter().enumerate() {
            if before.is_none_or(|o| o[band] != *params) {
                self.send(EngineCommand::SetStripEqBand {
                    strip,
                    band: band as u8,
                    params: *params,
                })?;
            }
        }
        Ok(())
    }

    fn send_bus_eq(
        &mut self,
        bus: BusId,
        eq: &[EqBand; EQ_BANDS],
        old: Option<&[EqBand; EQ_BANDS]>,
    ) -> ControlResult<()> {
        for (band, params) in eq.iter().enumerate() {
            if old.is_none_or(|o| o[band] != *params) {
                self.send(EngineCommand::SetBusEqBand {
                    bus,
                    band: band as u8,
                    params: *params,
                })?;
            }
        }
        Ok(())
    }
    // !SECTION: Engine commands

    // SECTION: Deleting a strip or a bus
    // ? "Delete" in the UI hides the column; what the daemon does is put it back to factory
    // ? settings, so adding the column again starts fresh. It refuses while the column is
    // ? connected to anything, so a delete can never silence a running route, and the first strip
    // ? and bus always stay (the expert panel needs one route).
    fn reset_strip(&mut self, i: usize) -> ControlResult<()> {
        if i == 0 {
            return Err(ControlError::Invalid("strip 1 cannot be deleted".into()));
        }
        let fed = self
            .incoming
            .iter()
            .any(|r| r.stream.is_some_and(|s| usize::from(s.strip) == i));
        if self.strips[i].config.source != SourceEndpoint::Unassigned
            || self.strips[i].net.is_some()
            || fed
        {
            return Err(ControlError::Invalid(
                "the strip still has a device or a network stream".into(),
            ));
        }
        self.strips[i].config = default_strip(i);
        self.push_strip_params(i)
    }

    fn reset_bus(&mut self, b: usize) -> ControlResult<()> {
        if b == 0 {
            return Err(ControlError::Invalid("bus 1 cannot be deleted".into()));
        }
        let sent = self
            .outgoing
            .iter()
            .any(|r| r.stream.is_some_and(|s| usize::from(s.bus) == b));
        let routed = self.strips.iter().any(|s| s.config.sends[b].enabled);
        if self.buses[b].config.sink != SinkEndpoint::Unassigned || sent || routed {
            return Err(ControlError::Invalid(
                "the bus still has a device, a network stream or a route into it".into(),
            ));
        }
        if self.buses[b].config.record {
            self.set_record(b, false)?;
        }
        self.buses[b].config = default_bus(b);
        self.push_bus_params(b)
    }
    // !SECTION: Deleting a strip or a bus

    // SECTION: Recording
    // ? The order matters at both ends. Starting: open the file and the writer thread first, then
    // ? tell the mixer to fill the ring, so no block meets a ring nobody drains. Stopping: tell the
    // ? mixer to stop first, then close the writer, so the ring is quiet when it is handed back.
    fn set_record(&mut self, b: usize, enabled: bool) -> ControlResult<()> {
        let bus = BusId(b as u8);
        if enabled {
            self.buses[b].config.record = true;
            self.sync_recorder(b);
            if self.buses[b].recorder.is_none() {
                self.buses[b].config.record = false;
                let why = self.buses[b].record_error.clone().unwrap_or_default();
                let _ = self.send(EngineCommand::SetBusRecord {
                    bus,
                    enabled: false,
                });
                return Err(ControlError::Backend(why));
            }
            self.send(EngineCommand::SetBusRecord { bus, enabled: true })
        } else {
            self.buses[b].config.record = false;
            let sent = self.send(EngineCommand::SetBusRecord {
                bus,
                enabled: false,
            });
            self.sync_recorder(b);
            sent
        }
    }

    /// Make the writer match `config.record` and the engine's channel count for bus `b`.
    fn sync_recorder(&mut self, b: usize) {
        let slot = &self.buses[b];
        let mismatch = slot
            .recorder
            .as_ref()
            .is_some_and(|r| r.channels() != slot.engine_channels);
        if !slot.config.record || mismatch {
            self.stop_recorder(b);
        }
        if self.buses[b].config.record && self.buses[b].recorder.is_none() {
            self.start_recorder(b);
        }
    }

    fn stop_recorder(&mut self, b: usize) {
        let Some(rec) = self.buses[b].recorder.take() else {
            return;
        };
        let (port, report) = rec.stop();
        if let Some(port) = port {
            self.ports.release_recorder(port);
        }
        // ? A take of zero frames (started, then stopped or re-opened with another channel count
        // ? before any audio) is not worth keeping.
        if report.frames == 0 && report.error.is_none() {
            let _ = std::fs::remove_file(&report.path);
        }
        if let Some(e) = report.error {
            self.buses[b].record_error = Some(format!("{}: {e}", report.path.display()));
        }
    }

    fn start_recorder(&mut self, b: usize) {
        let bus = BusId(b as u8);
        let Some(port) = self.ports.acquire_recorder(bus) else {
            self.buses[b].record_error =
                Some("the recorder ring of this bus is not available".into());
            return;
        };
        let slot = &self.buses[b];
        let stem = format!(
            "{}-bus{}-{}-{}",
            recorder::file_safe(&self.cfg.name),
            b + 1,
            recorder::file_safe(slot.config.label.as_str()),
            recorder::utc_stamp(),
        );
        let started = Recorder::start(
            port,
            &self.cfg.recordings_dir,
            &stem,
            self.cfg.record_format,
            slot.engine_channels,
            audio_types::ENGINE_SAMPLE_RATE,
        );
        match started {
            Ok(rec) => {
                self.buses[b].recorder = Some(rec);
                self.buses[b].record_error = None;
            }
            Err((e, port)) => {
                self.ports.release_recorder(port);
                self.buses[b].record_error = Some(format!(
                    "cannot record to {}: {e}",
                    self.cfg.recordings_dir.display()
                ));
            }
        }
    }
    // !SECTION: Recording

    // SECTION: Strip sources
    /// Detach whatever the mixer reads into `strip`. Putting the clock back to `Master` also
    /// clears the jitter-buffer figures the mixer published for it.
    fn detach_strip_input(&mut self, strip: StripId) {
        let _ = self.send(EngineCommand::DetachStripInput { strip });
        let _ = self.send(EngineCommand::SetStripClock {
            strip,
            clock: ClockDomain::Master,
        });
    }

    /// Close the strip's own source and give its ring back to the pool. A network row feeding
    /// the strip is not touched.
    fn close_strip(&mut self, i: usize) {
        match std::mem::replace(&mut self.strips[i].link, StripLink::None) {
            StripLink::None => {}
            StripLink::Device(stream) => {
                // Detach first so the mixer stops reading before the ring can be reused.
                self.detach_strip_input(StripId(i as u8));
                if let Some(ClosedPort::Input(port)) = stream.close() {
                    self.ports.release_input(port);
                }
            }
        }
        self.strips[i].state = LinkState::Idle;
    }

    /// Record the request, close the old input, open the new one. A failure leaves the request
    /// in the config with `LinkState::Failed` so the UI can show what did not work.
    fn open_strip(&mut self, i: usize, source: SourceEndpoint, channels: u8) -> ControlResult<()> {
        self.close_strip(i);
        self.strips[i].config.source = source;
        self.strips[i].config.channels = channels;
        let result = self.try_open_strip(i, source, channels);
        self.strips[i].state = match &result {
            Ok(()) if source == SourceEndpoint::Unassigned => LinkState::Idle,
            Ok(()) => LinkState::Running,
            Err(e) => LinkState::Failed(e.to_string()),
        };
        result
    }

    fn try_open_strip(
        &mut self,
        i: usize,
        source: SourceEndpoint,
        channels: u8,
    ) -> ControlResult<()> {
        let strip = StripId(i as u8);
        match source {
            SourceEndpoint::Unassigned => Ok(()),
            // ? Refused by the command and converted by the profile loader; kept for the match.
            SourceEndpoint::LanIn(_) => Err(ControlError::Invalid(USE_INCOMING_TABLE.into())),
            device_source => {
                let port = self.ports.acquire_input().ok_or(ControlError::NoFreePort)?;
                let slot = port.slot();
                match self.backend.open_input(&device_source, channels, port) {
                    Ok(stream) => {
                        let clock = if stream.is_master_clocked() {
                            None
                        } else {
                            Some(self.cfg.device_target_ms)
                        };
                        self.strips[i].link = StripLink::Device(stream);
                        match clock {
                            None => self.attach_strip_master(strip, slot, channels),
                            Some(t) => self.attach_strip(strip, slot, channels, t),
                        }
                    }
                    Err((e, port)) => {
                        self.ports.release_input(port);
                        Err(ControlError::Backend(e.to_string()))
                    }
                }
            }
        }
    }

    fn attach_strip(
        &mut self,
        strip: StripId,
        slot: PortSlot,
        channels: u8,
        target_ms: f32,
    ) -> ControlResult<()> {
        self.send(EngineCommand::AttachStripInput {
            strip,
            slot,
            channels,
        })?;
        self.send(EngineCommand::SetStripClock {
            strip,
            clock: ClockDomain::External { target_ms },
        })
    }

    fn attach_strip_master(
        &mut self,
        strip: StripId,
        slot: PortSlot,
        channels: u8,
    ) -> ControlResult<()> {
        self.send(EngineCommand::AttachStripInput {
            strip,
            slot,
            channels,
        })?;
        self.send(EngineCommand::SetStripClock {
            strip,
            clock: ClockDomain::Master,
        })
    }
    // !SECTION: Strip sources

    // SECTION: Incoming streams
    /// Stop row `r` and give its ring back. Its strip stays marked as taken over until
    /// `restore_strips` (or another row) claims it, so an edit does not reopen the strip's own
    /// device just to close it again.
    fn close_incoming(&mut self, r: usize) {
        self.incoming[r].state = LinkState::Idle;
        let Some(link) = self.incoming[r].link.take() else {
            return;
        };
        self.detach_strip_input(StripId(link.strip as u8));
        if let Ok(Some(stream)) = self.rx.remove_stream(link.key) {
            self.ports
                .release_input(InputPort::from_parts(link.slot, stream.into_producer()));
        }
        // !! Only after `remove_stream`: the receive thread writes these until the stream is
        // !! gone.
        let t = &self.telemetry.lan_rx[link.strip];
        t.packets_lost.store(0, Relaxed);
        t.packets_late.store(0, Relaxed);
        t.last_packet_ms_ago.store(u32::MAX, Relaxed);
    }

    /// (Re)start row `r` as its settings say. Empty and disabled rows just stay closed.
    fn open_incoming(&mut self, r: usize) -> ControlResult<()> {
        self.close_incoming(r);
        let Some(row) = self.incoming[r].stream.filter(|s| s.enabled) else {
            return Ok(());
        };
        let result = self.try_open_incoming(r, row);
        self.incoming[r].state = match &result {
            Ok(()) => LinkState::Running,
            Err(e) => LinkState::Failed(why(e)),
        };
        result
    }

    fn try_open_incoming(&mut self, r: usize, row: IncomingStream) -> ControlResult<()> {
        let ip = Ipv4Addr::from(row.config.source_ipv4);
        if ip.is_unspecified() || ip.is_broadcast() || ip.is_multicast() {
            return Err(ControlError::Invalid("enter the sender's address".into()));
        }
        let i = usize::from(row.strip);
        let key = StreamKey::from_config(&row.config);
        // One running row per strip, and one per sender and stream name. The receive thread
        // takes an empty name as "any stream", so it overlaps every name from that sender.
        for (other, o) in self.incoming.iter().enumerate() {
            let Some(link) = &o.link else {
                continue;
            };
            if link.strip == i {
                return Err(ControlError::Invalid(format!(
                    "strip \"{}\" is already fed by incoming stream {}",
                    self.strips[i].config.label.as_str(),
                    other + 1
                )));
            }
            let (theirs, ours) = (link.key.name.as_str(), key.name.as_str());
            if link.key.source == key.source
                && (theirs == ours || theirs.is_empty() || ours.is_empty())
            {
                let what = if theirs.is_empty() {
                    "every stream".to_owned()
                } else {
                    format!("\"{theirs}\"")
                };
                return Err(ControlError::Invalid(format!(
                    "incoming stream {} already receives {what} from {ip}",
                    other + 1,
                )));
            }
        }
        // The strip's own device lets go; `config.source` stays for later.
        self.close_strip(i);
        self.strips[i].net = Some(r as u8);

        let port = self.ports.acquire_input().ok_or(ControlError::NoFreePort)?;
        let (slot, producer) = port.into_parts();
        let counters = Arc::new(StreamCounters::default());
        let mut stream = StreamRx::new(
            producer,
            usize::from(row.channels),
            row.config.buffer,
            Arc::clone(&counters),
        );
        stream.attach_telemetry(Arc::clone(&self.telemetry), i);
        if let Err((e, back)) = self.rx.add_stream(key, stream) {
            if let Some(back) = back {
                self.ports
                    .release_input(InputPort::from_parts(slot, back.into_producer()));
            }
            return Err(ControlError::Network(e.to_string()));
        }
        let tuner = LanTuner::new(&row.config, counters);
        let first_target = tuner.sent_ms;
        self.incoming[r].link = Some(IncomingLink {
            key,
            slot,
            tuner,
            strip: i,
        });
        self.attach_strip(StripId(row.strip), slot, row.channels, first_target)
    }

    /// Is strip `i` fed by a running network row right now?
    fn is_taken_over(&self, i: usize) -> bool {
        self.strips[i].net.is_some_and(|r| {
            self.incoming[usize::from(r)]
                .link
                .as_ref()
                .is_some_and(|l| l.strip == i)
        })
    }

    /// Give every strip that no row feeds any more its own source back.
    fn restore_strips(&mut self) {
        for i in 0..MAX_STRIPS {
            if self.strips[i].net.is_some() && !self.is_taken_over(i) {
                self.strips[i].net = None;
                let c = self.strips[i].config;
                let _ = self.open_strip(i, c.source, c.channels);
            }
        }
    }

    /// Start row `edited`, then every other enabled row that is waiting (the edit may have
    /// freed the strip or the sender it wanted), then restore strips nobody feeds. Returns what
    /// happened to row `edited`.
    fn reconcile_incoming(&mut self, edited: usize) -> ControlResult<()> {
        let result = self.open_incoming(edited);
        for r in 0..STREAM_ROWS {
            if r != edited && self.incoming[r].link.is_none() {
                let _ = self.open_incoming(r);
            }
        }
        self.restore_strips();
        result
    }

    fn set_incoming(&mut self, r: usize, stream: Option<IncomingStream>) -> ControlResult<()> {
        if let Some(s) = &stream {
            strip_index(s.strip)?;
            channel_count(s.channels)?;
        }
        // Sending a running row again unchanged must not interrupt its audio.
        if self.incoming[r].stream == stream && self.incoming[r].link.is_some() {
            return Ok(());
        }
        self.close_incoming(r);
        self.incoming[r].stream = stream;
        self.reconcile_incoming(r)
    }
    // !SECTION: Incoming streams

    // SECTION: Outgoing streams
    fn close_outgoing(&mut self, r: usize) {
        self.outgoing[r].state = LinkState::Idle;
        let Some(link) = self.outgoing[r].link.take() else {
            return;
        };
        // ? Detach before releasing: the pool only hands the ring out again once the mixer has
        // ? processed the detach.
        let _ = self.send(EngineCommand::DetachBusTap { slot: link.slot });
        if let Some(consumer) = link.tx.stop() {
            self.ports
                .release_tap(TapPort::from_parts(link.slot, consumer));
        }
        self.refresh_bus_width(link.bus);
    }

    fn open_outgoing(&mut self, r: usize) -> ControlResult<()> {
        self.close_outgoing(r);
        let Some(row) = self.outgoing[r].stream.filter(|s| s.enabled) else {
            return Ok(());
        };
        let result = self.try_open_outgoing(r, row);
        self.outgoing[r].state = match &result {
            Ok(()) => LinkState::Running,
            Err(e) => LinkState::Failed(why(e)),
        };
        result
    }

    fn acquire_tap(&mut self) -> ControlResult<TapPort> {
        let deadline = Instant::now() + TAP_WAIT;
        loop {
            if let Some(port) = self.ports.acquire_tap() {
                return Ok(port);
            }
            // A ring detached a moment ago is free but not quiet until the mixer's next block.
            if self.ports.free_taps() == 0 || Instant::now() >= deadline {
                return Err(ControlError::NoFreePort);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    fn try_open_outgoing(&mut self, r: usize, row: OutgoingStream) -> ControlResult<()> {
        if Ipv4Addr::from(row.config.peer_ipv4).is_unspecified() {
            return Err(ControlError::Invalid(
                "enter the destination address".into(),
            ));
        }
        let b = usize::from(row.bus);
        let channels = self.buses[b].config.channels;
        let (slot, consumer) = self.acquire_tap()?.into_parts();
        match TxStream::spawn(row.config, consumer, usize::from(channels)) {
            Ok(tx) => {
                self.outgoing[r].link = Some(OutgoingLink {
                    tx,
                    slot,
                    bus: b,
                    channels,
                });
                self.send(EngineCommand::AttachBusTap {
                    bus: BusId(row.bus),
                    slot,
                    channels,
                })?;
                self.refresh_bus_width(b);
                Ok(())
            }
            Err((e, back)) => {
                if let Some(consumer) = back {
                    self.ports.release_tap(TapPort::from_parts(slot, consumer));
                }
                Err(ControlError::Network(e.to_string()))
            }
        }
    }

    /// Restart the rows of bus `b` whose tap does not have the bus's channel count (also rows
    /// that failed before: the new width may suit them).
    fn restart_taps(&mut self, b: usize) {
        let channels = self.buses[b].config.channels;
        for r in 0..STREAM_ROWS {
            let row = &self.outgoing[r];
            let on_this_bus = row
                .stream
                .is_some_and(|s| s.enabled && usize::from(s.bus) == b);
            let stale = row.link.as_ref().is_none_or(|l| l.channels != channels);
            if on_this_bus && stale {
                let _ = self.open_outgoing(r);
            }
        }
    }

    fn set_outgoing(&mut self, r: usize, stream: Option<OutgoingStream>) -> ControlResult<()> {
        if let Some(s) = &stream {
            bus_index(s.bus)?;
        }
        if self.outgoing[r].stream == stream && self.outgoing[r].link.is_some() {
            return Ok(());
        }
        self.close_outgoing(r);
        self.outgoing[r].stream = stream;
        self.open_outgoing(r)
    }
    // !SECTION: Outgoing streams

    // SECTION: Bus sinks
    /// Keep `engine_channels` equal to what the mixer does, and the recorder file with it.
    fn refresh_bus_width(&mut self, b: usize) {
        let width = match self.buses[b].link {
            BusLink::Device(_) => Some(self.buses[b].config.channels),
            BusLink::None => self
                .outgoing
                .iter()
                .filter_map(|r| r.link.as_ref())
                .filter(|l| l.bus == b)
                .map(|l| l.channels)
                .max(),
        };
        if let Some(width) = width {
            self.buses[b].engine_channels = width;
        }
        self.sync_recorder(b);
    }

    fn close_bus(&mut self, b: usize) {
        let bus = BusId(b as u8);
        match std::mem::replace(&mut self.buses[b].link, BusLink::None) {
            BusLink::None => {}
            BusLink::Device(stream) => {
                let _ = self.send(EngineCommand::DetachBusOutput { bus });
                if let Some(ClosedPort::Output(port)) = stream.close() {
                    self.ports.release_output(port);
                }
            }
        }
        self.buses[b].state = LinkState::Idle;
    }

    fn open_bus(&mut self, b: usize, sink: SinkEndpoint, channels: u8) -> ControlResult<()> {
        self.close_bus(b);
        self.buses[b].config.sink = sink;
        self.buses[b].config.channels = channels;
        let result = self.try_open_bus(b, sink, channels);
        self.buses[b].state = match &result {
            Ok(()) if sink == SinkEndpoint::Unassigned => LinkState::Idle,
            Ok(()) => LinkState::Running,
            Err(e) => LinkState::Failed(e.to_string()),
        };
        // The taps carry the bus's width, and a new width means a new recorder file.
        self.restart_taps(b);
        self.refresh_bus_width(b);
        result
    }

    fn try_open_bus(&mut self, b: usize, sink: SinkEndpoint, channels: u8) -> ControlResult<()> {
        let bus = BusId(b as u8);
        match sink {
            SinkEndpoint::Unassigned => Ok(()),
            SinkEndpoint::LanOut(_) => Err(ControlError::Invalid(USE_OUTGOING_TABLE.into())),
            device_sink => {
                let port = self
                    .ports
                    .acquire_output()
                    .ok_or(ControlError::NoFreePort)?;
                let slot = port.slot();
                match self.backend.open_output(&device_sink, channels, port) {
                    Ok(stream) => {
                        self.buses[b].link = BusLink::Device(stream);
                        self.send(EngineCommand::AttachBusOutput {
                            bus,
                            slot,
                            channels,
                        })
                    }
                    Err((e, port)) => {
                        self.ports.release_output(port);
                        Err(ControlError::Backend(e.to_string()))
                    }
                }
            }
        }
    }
    // !SECTION: Bus sinks

    // SECTION: LAN target tuning
    /// Run each incoming stream's tuner: follow the receive thread's target in the mixer and
    /// drive the adaptive mode. Called from the housekeeping thread.
    fn tune_lan_targets(&mut self) {
        let mut moves: Vec<(usize, StreamKey, TunerAction)> = Vec::new();
        for row in &mut self.incoming {
            let Some(link) = &mut row.link else {
                continue;
            };
            let underruns = self.telemetry.lan_rx[link.strip].underruns.load(Relaxed);
            let act = link.tuner.poll(underruns);
            if act.override_ms.is_some() || act.engine_ms.is_some() {
                moves.push((link.strip, link.key, act));
            }
        }
        for (i, key, act) in moves {
            if let Some(ms) = act.override_ms {
                let _ = self.rx.set_target_override(key, Some(ms));
            }
            if let Some(ms) = act.engine_ms {
                let _ = self.send(EngineCommand::SetStripTarget {
                    strip: StripId(i as u8),
                    target_ms: ms,
                });
            }
        }
    }
    // !SECTION: LAN target tuning

    // SECTION: Network policy and discovery
    fn wanted_policy(&self) -> RxPolicy {
        let mut allowed: Vec<Ipv4Addr> = self.policy.manual.iter().map(|&o| o.into()).collect();
        if self.policy.trust_discovered {
            if let Some(d) = &self.discovery {
                for device in d.devices() {
                    allowed.extend(device.addrs.iter().copied());
                }
            }
        }
        allowed.sort();
        allowed.dedup();
        RxPolicy {
            accept_any: self.policy.accept_any,
            allowed,
        }
    }

    /// Hand the socket the current policy if it changed.
    fn refresh_policy(&mut self) {
        let wanted = self.wanted_policy();
        if wanted != self.applied_policy && self.rx.set_policy(wanted.clone()).is_ok() {
            self.applied_policy = wanted;
        }
    }

    fn poll_discovery(&mut self) {
        let Some(d) = &mut self.discovery else {
            return;
        };
        if !d.poll().is_empty() {
            self.refresh_policy();
        }
    }
    // !SECTION: Network policy and discovery

    // SECTION: Commands
    fn apply(&mut self, cmd: Command) -> ControlResult<()> {
        match cmd {
            Command::StripGain { strip, gain_db } => {
                let i = strip_index(strip)?;
                let db = gain(gain_db, "gain")?;
                self.strips[i].config.gain_db = db;
                self.send(EngineCommand::SetStripGain {
                    strip: StripId(strip),
                    gain_db: db,
                })
            }
            Command::StripPan { strip, pan } => {
                let i = strip_index(strip)?;
                let pan = finite(pan, "pan")?.clamp(-1.0, 1.0);
                self.strips[i].config.pan = pan;
                self.send(EngineCommand::SetStripPan {
                    strip: StripId(strip),
                    pan,
                })
            }
            Command::StripDepth { strip, depth } => {
                let i = strip_index(strip)?;
                let depth = sanitize_depth(depth)
                    .ok_or_else(|| ControlError::Invalid("depth is not a number".into()))?;
                self.strips[i].config.depth = depth;
                self.send(EngineCommand::SetStripDepth {
                    strip: StripId(strip),
                    depth,
                })
            }
            Command::StripFx { strip, fx } => {
                let i = strip_index(strip)?;
                let fx = fx.sanitized().ok_or_else(|| {
                    ControlError::Invalid("an IntelliPan value is not a number".into())
                })?;
                self.strips[i].config.fx = fx;
                self.send(EngineCommand::SetStripFx {
                    strip: StripId(strip),
                    fx,
                })
            }
            Command::StripMute { strip, mute } => {
                let i = strip_index(strip)?;
                self.strips[i].config.mute = mute;
                self.send(EngineCommand::SetStripMute {
                    strip: StripId(strip),
                    mute,
                })
            }
            Command::StripSolo { strip, solo } => {
                let i = strip_index(strip)?;
                self.strips[i].config.solo = solo;
                self.send(EngineCommand::SetStripSolo {
                    strip: StripId(strip),
                    solo,
                })
            }
            Command::StripMode { strip, mode } => {
                let i = strip_index(strip)?;
                self.strips[i].config.mode = mode;
                self.send(EngineCommand::SetStripMode {
                    strip: StripId(strip),
                    mode,
                })
            }
            Command::StripLabel { strip, label } => {
                let i = strip_index(strip)?;
                self.strips[i].config.label = FixedStr::from_str_trunc(&label);
                Ok(())
            }
            Command::StripDsp { strip, dsp } => {
                let i = strip_index(strip)?;
                let dsp = sanitize_dsp(&dsp)
                    .ok_or_else(|| ControlError::Invalid("a DSP value is not a number".into()))?;
                let old = std::mem::replace(&mut self.strips[i].config.dsp, dsp);
                self.send_strip_dsp(StripId(strip), &dsp, Some(&old))
            }
            Command::StripSource {
                strip,
                source,
                channels,
            } => {
                let i = strip_index(strip)?;
                let channels = channel_count(channels)?;
                if matches!(source, SourceEndpoint::LanIn(_)) {
                    return Err(ControlError::Invalid(USE_INCOMING_TABLE.into()));
                }
                if self.strips[i].net.is_some() {
                    // Taken over by a network row: remember it for when the row lets go.
                    self.strips[i].config.source = source;
                    self.strips[i].config.channels = channels;
                    return Ok(());
                }
                self.open_strip(i, source, channels)
            }
            Command::Route { strip, bus, send } => {
                let (i, b) = (strip_index(strip)?, bus_index(bus)?);
                let send = RouteSend {
                    gain_db: gain(send.gain_db, "send gain")?,
                    ..send
                };
                self.strips[i].config.sends[b] = send;
                self.send(EngineCommand::SetRouteSend {
                    strip: StripId(strip),
                    bus: BusId(bus),
                    send,
                })
            }
            Command::BusGain { bus, gain_db } => {
                let b = bus_index(bus)?;
                let db = gain(gain_db, "gain")?;
                self.buses[b].config.gain_db = db;
                self.send(EngineCommand::SetBusGain {
                    bus: BusId(bus),
                    gain_db: db,
                })
            }
            Command::BusMute { bus, mute } => {
                let b = bus_index(bus)?;
                self.buses[b].config.mute = mute;
                self.send(EngineCommand::SetBusMute {
                    bus: BusId(bus),
                    mute,
                })
            }
            Command::BusMode { bus, mode } => {
                let b = bus_index(bus)?;
                self.buses[b].config.mode = mode;
                self.send(EngineCommand::SetBusMode {
                    bus: BusId(bus),
                    mode,
                })
            }
            Command::BusLabel { bus, label } => {
                let b = bus_index(bus)?;
                self.buses[b].config.label = FixedStr::from_str_trunc(&label);
                Ok(())
            }
            Command::BusEq { bus, eq, tone } => {
                let b = bus_index(bus)?;
                let bad = || ControlError::Invalid("an EQ value is not a number".into());
                let eq = sanitize_bands(&eq).ok_or_else(bad)?;
                let tone = sanitize_tone(&tone).ok_or_else(bad)?;
                let c = &mut self.buses[b].config;
                let before = effective_eq(&c.tone, &c.eq, c.eq_on);
                (c.eq, c.tone) = (eq, tone);
                let now = effective_eq(&tone, &eq, c.eq_on);
                self.send_bus_eq(BusId(bus), &now, Some(&before))
            }
            Command::BusEqOn { bus, on } => {
                let b = bus_index(bus)?;
                let c = &mut self.buses[b].config;
                let before = effective_eq(&c.tone, &c.eq, c.eq_on);
                c.eq_on = on;
                let now = effective_eq(&c.tone, &c.eq, on);
                self.send_bus_eq(BusId(bus), &now, Some(&before))
            }
            Command::ResetStrip { strip } => self.reset_strip(strip_index(strip)?),
            Command::ResetBus { bus } => self.reset_bus(bus_index(bus)?),
            Command::BusRecord { bus, enabled } => {
                let b = bus_index(bus)?;
                self.set_record(b, enabled)
            }
            Command::BusSink {
                bus,
                sink,
                channels,
            } => {
                let b = bus_index(bus)?;
                let channels = channel_count(channels)?;
                if matches!(sink, SinkEndpoint::LanOut(_)) {
                    return Err(ControlError::Invalid(USE_OUTGOING_TABLE.into()));
                }
                self.open_bus(b, sink, channels)
            }
            Command::SetIncoming { index, stream } => self.set_incoming(row_index(index)?, stream),
            Command::SetOutgoing { index, stream } => self.set_outgoing(row_index(index)?, stream),
            Command::RxPolicy {
                accept_any,
                allowed,
                trust_discovered,
            } => {
                self.policy = PolicySetting {
                    accept_any,
                    manual: allowed,
                    trust_discovered,
                };
                self.refresh_policy();
                Ok(())
            }
            Command::Beacon { on } => {
                self.beacon = on;
                self.service.set_beacon(on);
                Ok(())
            }
            Command::Ping { peer } => {
                self.service.ping(peer);
                Ok(())
            }
            Command::PeerText { peer, text } => self.send_peer_text(peer, &text),
            Command::Ui(layout) => {
                self.ui = layout.sanitized();
                Ok(())
            }
            Command::SaveProfile { name } => {
                profile::save(&self.cfg.config_dir, &name, &self.current_profile())
                    .map_err(|e| ControlError::Profile(e.to_string()))?;
                self.profile = Some(name);
                Ok(())
            }
            Command::LoadProfile { name } => {
                let p = profile::load(&self.cfg.config_dir, &name)
                    .map_err(|e| ControlError::Profile(e.to_string()))?;
                self.apply_profile(p)?;
                self.profile = Some(name);
                Ok(())
            }
            Command::DeleteProfile { name } => {
                profile::delete(&self.cfg.config_dir, &name)
                    .map_err(|e| ControlError::Profile(e.to_string()))?;
                if self.profile.as_deref() == Some(name.as_str()) {
                    self.profile = None;
                }
                Ok(())
            }
        }
    }

    /// A command from a remote machine (VBAN-TEXT). Bad ones are ignored, as VoiceMeeter does.
    fn apply_text(&mut self, command: TextCommand) {
        let cmd = match command {
            TextCommand::StripGain { index, db } => Command::StripGain {
                strip: index,
                gain_db: db,
            },
            TextCommand::StripMute { index, muted } => Command::StripMute {
                strip: index,
                mute: muted,
            },
            TextCommand::StripSolo { index, solo } => Command::StripSolo { strip: index, solo },
            // ? VoiceMeeter's Pan_x runs -0.5..0.5, ours -1..1.
            TextCommand::StripPan { index, pan_x } => Command::StripPan {
                strip: index,
                pan: pan_x * 2.0,
            },
            TextCommand::StripRoute { index, bus, on } => {
                // Keep the send's gain and pre/post setting; only switch it on or off.
                let Some(strip) = self.strips.get(usize::from(index)) else {
                    return;
                };
                let Some(&current) = strip.config.sends.get(usize::from(bus)) else {
                    return;
                };
                Command::Route {
                    strip: index,
                    bus,
                    send: RouteSend {
                        enabled: on,
                        ..current
                    },
                }
            }
            TextCommand::BusGain { index, db } => Command::BusGain {
                bus: index,
                gain_db: db,
            },
            TextCommand::BusMute { index, muted } => Command::BusMute {
                bus: index,
                mute: muted,
            },
        };
        let _ = self.apply(cmd);
    }

    /// Send VBAN-TEXT to a peer. Unicast only (CLAUDE.md law 3).
    fn send_peer_text(&mut self, peer: SocketAddrV4, text: &str) -> ControlResult<()> {
        let ip = *peer.ip();
        if ip.is_unspecified() || ip.is_broadcast() || ip.is_multicast() || peer.port() == 0 {
            return Err(ControlError::Invalid(
                "a command goes to one machine: give a unicast address and port".into(),
            ));
        }
        if text.trim().is_empty() || text.len() > MAX_PEER_TEXT {
            return Err(ControlError::Invalid(format!(
                "a remote command is 1 to {MAX_PEER_TEXT} bytes"
            )));
        }
        if text
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
        {
            return Err(ControlError::Invalid(
                "a remote command is plain text".into(),
            ));
        }
        if self.text_sender.is_none() {
            let sender = TextSender::new(net_vban::service::TEXT_STREAM_NAME)
                .map_err(|e| ControlError::Network(format!("cannot open a command socket: {e}")))?;
            self.text_sender = Some(sender);
        }
        match self.text_sender.as_mut() {
            Some(s) => s
                .send_text(peer, text)
                .map_err(|e| ControlError::Network(format!("cannot send to {peer}: {e}"))),
            None => Err(ControlError::Network("no command socket".into())),
        }
    }
    // !SECTION: Commands

    // SECTION: Profiles
    fn current_profile(&self) -> Profile {
        Profile {
            version: profile::PROFILE_VERSION,
            strips: self.strips.iter().map(|s| s.config).collect(),
            buses: self.buses.iter().map(|b| b.config).collect(),
            network: NetworkProfile {
                accept_any: self.policy.accept_any,
                allowed: self.policy.manual.clone(),
                trust_discovered: self.policy.trust_discovered,
                beacon: self.beacon,
                incoming_waiting: (0..)
                    .zip(&self.incoming)
                    .filter(|(_, r)| r.stream.is_some_and(|s| s.enabled) && r.link.is_none())
                    .map(|(row, _)| row)
                    .collect(),
                incoming: (0..)
                    .zip(&self.incoming)
                    .filter_map(|(row, r)| r.stream.map(|stream| TableRow { row, stream }))
                    .collect(),
                outgoing: (0..)
                    .zip(&self.outgoing)
                    .filter_map(|(row, r)| r.stream.map(|stream| TableRow { row, stream }))
                    .collect(),
            },
            ui: self.ui.clone(),
        }
    }

    /// Replace the whole setup. Endpoints that cannot be opened (a device that is unplugged)
    /// are left `Failed`; the rest of the profile still loads.
    fn apply_profile(&mut self, p: Profile) -> ControlResult<()> {
        let p = p.normalize();
        for r in 0..STREAM_ROWS {
            self.close_incoming(r);
            self.incoming[r].stream = None;
            self.close_outgoing(r);
            self.outgoing[r].stream = None;
        }
        for i in 0..MAX_STRIPS {
            self.close_strip(i);
            self.strips[i].net = None;
        }
        for b in 0..MAX_BUSES {
            self.close_bus(b);
        }
        for (i, config) in p.strips.iter().enumerate() {
            self.strips[i].config = *config;
            self.push_strip_params(i)?;
        }
        for (b, config) in p.buses.iter().enumerate() {
            self.buses[b].config = BusConfig {
                sink: SinkEndpoint::Unassigned,
                ..*config
            };
            self.push_bus_params(b)?;
        }
        self.policy = PolicySetting {
            accept_any: p.network.accept_any,
            manual: p.network.allowed.clone(),
            trust_discovered: p.network.trust_discovered,
        };
        self.refresh_policy();
        self.beacon = p.network.beacon;
        self.service.set_beacon(self.beacon);
        self.ui = p.ui.clone();
        // Open last: the mixer is already configured when the first audio arrives. Network rows
        // go before the strips, so a taken-over strip's own device is never opened.
        for r in &p.network.incoming {
            self.incoming[usize::from(r.row)].stream = Some(r.stream);
        }
        // !! The rows that were running when the profile was saved go first. In plain row order
        // !! a refused row with a lower number would take the strip or sender from the winner.
        // ? `sort_by_key` is stable and `false` sorts before `true`.
        let mut order: Vec<u8> = (0..STREAM_ROWS as u8).collect();
        order.sort_by_key(|r| p.network.incoming_waiting.contains(r));
        for r in order {
            let _ = self.open_incoming(usize::from(r));
        }
        for (i, config) in p.strips.iter().enumerate() {
            if !self.is_taken_over(i) {
                // A row that failed to start does not keep the strip.
                self.strips[i].net = None;
                let _ = self.open_strip(i, config.source, config.channels);
            }
        }
        for (b, config) in p.buses.iter().enumerate() {
            let _ = self.open_bus(b, config.sink, config.channels);
        }
        // Taps after the buses: they take the bus's channel count.
        for r in &p.network.outgoing {
            self.outgoing[usize::from(r.row)].stream = Some(r.stream);
        }
        for r in 0..STREAM_ROWS {
            let _ = self.open_outgoing(r);
        }
        Ok(())
    }
    // !SECTION: Profiles

    // SECTION: Probe rig
    /// Borrow a free strip and bus, attach rings to them and route one to the other.
    fn setup_probe_rig(&mut self) -> ControlResult<ProbeRig> {
        if self.strips.iter().any(|s| s.config.solo) {
            return Err(ControlError::Invalid(
                "a strip is soloed, which would mute the probe; clear solo first".into(),
            ));
        }
        let strip = (0..MAX_STRIPS)
            .rev()
            .find(|&i| {
                let s = &self.strips[i];
                matches!(s.link, StripLink::None)
                    && s.net.is_none()
                    && s.config.source == SourceEndpoint::Unassigned
                    && !s.config.sends.iter().any(|x| x.enabled)
                    && !self.incoming.iter().any(|r| {
                        r.stream
                            .is_some_and(|s| s.enabled && usize::from(s.strip) == i)
                    })
            })
            .ok_or_else(|| ControlError::Invalid("no free strip for the probe".into()))?;
        let bus = (0..MAX_BUSES)
            .rev()
            .find(|&b| {
                matches!(self.buses[b].link, BusLink::None)
                    && self.buses[b].config.sink == SinkEndpoint::Unassigned
                    && !self.strips.iter().any(|s| s.config.sends[b].enabled)
                    // ? An outgoing row would send the probe's clicks over the network.
                    && !self.outgoing.iter().any(|r| {
                        r.stream
                            .is_some_and(|s| s.enabled && usize::from(s.bus) == b)
                    })
            })
            .ok_or_else(|| ControlError::Invalid("no free bus for the probe".into()))?;
        let input = self.ports.acquire_input().ok_or(ControlError::NoFreePort)?;
        let Some(output) = self.ports.acquire_output() else {
            self.ports.release_input(input);
            return Err(ControlError::NoFreePort);
        };
        let rig = ProbeRig {
            strip,
            bus,
            input: Some(input),
            output: Some(output),
            target_ms: self.cfg.device_target_ms,
        };
        match self.wire_probe_rig(&rig) {
            Ok(()) => Ok(rig),
            Err(e) => {
                self.teardown_probe_rig(rig);
                Err(e)
            }
        }
    }

    fn wire_probe_rig(&mut self, rig: &ProbeRig) -> ControlResult<()> {
        let (strip, bus) = (StripId(rig.strip as u8), BusId(rig.bus as u8));
        let (Some(input), Some(output)) = (&rig.input, &rig.output) else {
            return Err(ControlError::Invalid("probe rig has no ports".into()));
        };
        let (in_slot, out_slot) = (input.slot(), output.slot());
        // Known-neutral settings, whatever the user had on these unused channels.
        self.send(EngineCommand::SetStripGain {
            strip,
            gain_db: 0.0,
        })?;
        self.send(EngineCommand::SetStripPan { strip, pan: 0.0 })?;
        self.send(EngineCommand::SetStripDepth { strip, depth: 0.0 })?;
        self.send(EngineCommand::SetStripFx {
            strip,
            fx: Intellipan::NEUTRAL,
        })?;
        self.send(EngineCommand::SetStripMute { strip, mute: false })?;
        self.send(EngineCommand::SetStripSolo { strip, solo: false })?;
        self.send(EngineCommand::SetStripMode {
            strip,
            mode: ChannelMode::Stereo,
        })?;
        self.send_strip_dsp(strip, &StripDsp::default(), None)?;
        self.send(EngineCommand::SetBusGain { bus, gain_db: 0.0 })?;
        self.send(EngineCommand::SetBusMute { bus, mute: false })?;
        self.send(EngineCommand::SetBusMode {
            bus,
            mode: ChannelMode::Stereo,
        })?;
        self.send_bus_eq(bus, &default_eq(), None)?;
        self.send(EngineCommand::AttachBusOutput {
            bus,
            slot: out_slot,
            channels: 2,
        })?;
        self.attach_strip(strip, in_slot, 2, rig.target_ms)?;
        self.send(EngineCommand::SetRouteSend {
            strip,
            bus,
            send: RouteSend {
                enabled: true,
                gain_db: 0.0,
                pre_fader: false,
            },
        })
    }

    /// Undo `wire_probe_rig` and put the unused strip and bus back as the config says.
    fn teardown_probe_rig(&mut self, mut rig: ProbeRig) {
        let (strip, bus) = (StripId(rig.strip as u8), BusId(rig.bus as u8));
        let _ = self.send(EngineCommand::SetRouteSend {
            strip,
            bus,
            send: RouteSend::default(),
        });
        // ? The lock is free while the clicks run, so the strip or bus may have been given
        // ? something real meanwhile. Its attach replaced the probe's, so leave it alone.
        let s = &self.strips[rig.strip];
        if s.net.is_none() && matches!(s.link, StripLink::None) {
            self.detach_strip_input(strip);
        }
        if matches!(self.buses[rig.bus].link, BusLink::None) {
            let _ = self.send(EngineCommand::DetachBusOutput { bus });
            // The mixer keeps the probe's width until something else is attached.
            self.buses[rig.bus].engine_channels = 2;
            self.refresh_bus_width(rig.bus);
        }
        let _ = self.push_strip_params(rig.strip);
        let _ = self.push_bus_params(rig.bus);
        if let Some(p) = rig.input.take() {
            self.ports.release_input(p);
        }
        if let Some(p) = rig.output.take() {
            self.ports.release_output(p);
        }
    }
    // !SECTION: Probe rig
}

/// The borrowed strip, bus and rings of one click-loop run.
struct ProbeRig {
    strip: usize,
    bus: usize,
    input: Option<InputPort>,
    output: Option<OutputPort>,
    target_ms: f32,
}

// SECTION: LocalControl
/// The in-process `ControlApi`. Dropping it stops the background thread and closes every
/// device, stream and socket.
pub struct LocalControl {
    shared: Arc<Shared>,
    stop: Arc<AtomicBool>,
    housekeeper: Option<JoinHandle<()>>,
}

impl LocalControl {
    /// Take over the engine's handles, open the receive socket and start housekeeping.
    pub fn new(
        handles: EngineHandles,
        backend: Box<dyn AudioBackend>,
        cfg: DaemonConfig,
    ) -> ControlResult<Self> {
        let EngineHandles {
            commands,
            mut ports,
            telemetry,
            stats,
        } = handles;
        let analyzer = Analyzer::new(ports.acquire_analyzer());

        let (service, handler) = Service::new(Identity::new(&cfg.name));
        let policy = RxPolicy::default();
        let rx = RxSocket::bind(
            SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, cfg.rx_port),
            policy.clone(),
            Some(Box::new(handler)),
        )
        .map_err(|e| ControlError::Network(format!("cannot open UDP port {}: {e}", cfg.rx_port)))?;
        let rx_port = rx.local_addr().port();

        let (discovery, discovery_state) = if cfg.discovery {
            start_discovery(&cfg.name, rx_port)
        } else {
            (None, DiscoveryState::Off)
        };

        let name = cfg.name.clone();
        let backend_name = backend.name();
        let capabilities = backend.capabilities();
        let inner = Inner {
            cfg,
            commands,
            ports,
            backend,
            telemetry: Arc::clone(&telemetry),
            strips: (0..MAX_STRIPS)
                .map(|i| StripSlot {
                    config: default_strip(i),
                    link: StripLink::None,
                    state: LinkState::Idle,
                    net: None,
                })
                .collect(),
            buses: (0..MAX_BUSES)
                .map(|b| BusSlot {
                    config: default_bus(b),
                    link: BusLink::None,
                    state: LinkState::Idle,
                    engine_channels: 2,
                    recorder: None,
                    record_error: None,
                })
                .collect(),
            incoming: (0..STREAM_ROWS)
                .map(|_| IncomingRow {
                    stream: None,
                    link: None,
                    state: LinkState::Idle,
                })
                .collect(),
            outgoing: (0..STREAM_ROWS)
                .map(|_| OutgoingRow {
                    stream: None,
                    link: None,
                    state: LinkState::Idle,
                })
                .collect(),
            rx,
            service,
            text_sender: None,
            discovery,
            discovery_state,
            policy: PolicySetting {
                accept_any: false,
                manual: Vec::new(),
                trust_discovered: false,
            },
            applied_policy: policy,
            beacon: false,
            ui: UiLayout::default(),
            profile: None,
            probe_running: false,
            last_discovery_poll: Instant::now(),
        };
        let shared = Arc::new(Shared {
            inner: Mutex::new(inner),
            analyzer: Mutex::new(analyzer),
            telemetry,
            stats,
            rx_port,
            name,
            backend_name,
            capabilities,
        });

        let stop = Arc::new(AtomicBool::new(false));
        let housekeeper = {
            // ? A `Weak` pointer: the thread must not keep the control alive after the owner
            // ? dropped it, or `Drop` (which joins this thread) could never finish.
            let weak = Arc::downgrade(&shared);
            let stop = Arc::clone(&stop);
            std::thread::Builder::new()
                .name("control-housekeeping".into())
                .spawn(move || housekeeping(&weak, &stop))
                .map_err(|e| ControlError::Backend(format!("cannot start a thread: {e}")))?
        };
        Ok(Self {
            shared,
            stop,
            housekeeper: Some(housekeeper),
        })
    }

    /// The UDP port the VBAN receive socket is bound to.
    pub fn rx_port(&self) -> u16 {
        self.shared.rx_port
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        lock(&self.shared.inner)
    }
}

impl Drop for LocalControl {
    fn drop(&mut self) {
        self.stop.store(true, Relaxed);
        if let Some(t) = self.housekeeper.take() {
            let _ = t.join();
        }
        // Closing every endpoint returns the rings; the rest goes with `Shared`.
        let mut inner = lock(&self.shared.inner);
        // !! Outgoing rows before the recorders are stopped: closing a tap re-checks the
        // !! recorder of its bus and would start a new file otherwise.
        for r in 0..STREAM_ROWS {
            inner.close_incoming(r);
            inner.close_outgoing(r);
        }
        for i in 0..MAX_STRIPS {
            inner.close_strip(i);
        }
        for b in 0..MAX_BUSES {
            // Finalize any recording (headers, last block) before the rings go away.
            inner.stop_recorder(b);
            inner.close_bus(b);
        }
    }
}

fn start_discovery(name: &str, rx_port: u16) -> (Option<Discovery>, DiscoveryState) {
    let mut discovery = match Discovery::new() {
        Ok(d) => d,
        Err(e) => return (None, DiscoveryState::Failed(e.to_string())),
    };
    let mut advert = Advert::new(name);
    advert.vban_port = rx_port;
    if let Err(e) = discovery.announce(&advert) {
        return (None, DiscoveryState::Failed(e.to_string()));
    }
    if let Err(e) = discovery.start_browse() {
        return (None, DiscoveryState::Failed(e.to_string()));
    }
    (Some(discovery), DiscoveryState::Running)
}

/// Applies commands that arrive over VBAN-TEXT and keeps the receive policy in step with
/// discovery.
fn housekeeping(shared: &std::sync::Weak<Shared>, stop: &AtomicBool) {
    while !stop.load(Relaxed) {
        std::thread::sleep(HOUSEKEEPING_TICK);
        let Some(shared) = shared.upgrade() else {
            return;
        };
        let mut inner = lock(&shared.inner);
        while let Some(event) = inner.service.try_recv_command() {
            inner.apply_text(event.command);
        }
        inner.tune_lan_targets();
        if inner.last_discovery_poll.elapsed() >= DISCOVERY_EVERY {
            inner.last_discovery_poll = Instant::now();
            inner.poll_discovery();
        }
        // ? Release `inner` first: the analyzer lock is always taken before it.
        drop(inner);
        stop_idle_analyzer(&shared);
    }
}

/// Stop the mixer feeding the analyzer once nobody asks for the spectrum any more.
fn stop_idle_analyzer(shared: &Shared) {
    let mut analyzer = lock(&shared.analyzer);
    if analyzer.source != AnalyzerSource::Off && analyzer.last_asked.elapsed() > IDLE_OFF {
        let off = EngineCommand::SetAnalyzer {
            source: AnalyzerSource::Off,
        };
        if lock(&shared.inner).send(off).is_ok() {
            analyzer.source = AnalyzerSource::Off;
        }
    }
}
// !SECTION: LocalControl

// SECTION: ControlApi
fn levels(m: &audio_types::MeterAtomics) -> MeterLevels {
    MeterLevels {
        peak_db: core::array::from_fn(|c| load_f32(&m.peak_db[c])),
        rms_db: core::array::from_fn(|c| load_f32(&m.rms_db[c])),
        // ? Read and clear in one step: the mixer only ever sets it.
        clipping: m.clipping.swap(false, Relaxed),
    }
}

fn ms(d: Duration) -> f32 {
    d.as_secs_f32() * 1000.0
}

fn stream_facts(c: &StreamCounters) -> StreamFacts {
    StreamFacts {
        sample_rate: c.sample_rate.load(Relaxed),
        channels: c.channels.load(Relaxed) as u16,
        format: c.format.load(Relaxed) as u8,
        frames_per_packet: c.frames_per_packet.load(Relaxed),
        lost: c.lost.load(Relaxed),
        late: c.late.load(Relaxed),
        wrong_rate: c.wrong_rate.load(Relaxed),
        unsupported: c.unsupported.load(Relaxed),
        bad_payload: c.bad_payload.load(Relaxed),
    }
}

fn tx_state(tx: &TxStream) -> TxState {
    let s = tx.stats();
    TxState {
        packets: s.packets.load(Relaxed),
        bytes: s.bytes.load(Relaxed),
        send_errors: s.send_errors.load(Relaxed),
        dropped_frames: u32::try_from(s.dropped_frames.load(Relaxed)).unwrap_or(u32::MAX),
        max_tick_gap_us: s.max_tick_gap_us.load(Relaxed),
    }
}

impl ControlApi for LocalControl {
    fn command(&self, cmd: Command) -> ControlResult<()> {
        self.lock().apply(cmd)
    }

    fn snapshot(&self) -> ControlResult<StateSnapshot> {
        let g = self.lock();
        let strips = g
            .strips
            .iter()
            .map(|s| StripState {
                config: s.config,
                link: match s.net {
                    Some(r) => g.incoming[usize::from(r)].state.clone(),
                    None => s.state.clone(),
                },
                stream: match &s.link {
                    StripLink::Device(stream) => Some(stream.stats()),
                    StripLink::None => None,
                },
                network_in: s.net,
            })
            .collect();
        let incoming = g
            .incoming
            .iter()
            .map(|r| IncomingState {
                stream: r.stream,
                link: r.state.clone(),
                facts: r
                    .link
                    .as_ref()
                    .map(|l| stream_facts(&l.tuner.counters))
                    .unwrap_or_default(),
            })
            .collect();
        let outgoing = g
            .outgoing
            .iter()
            .map(|r| OutgoingState {
                stream: r.stream,
                link: r.state.clone(),
                tx: r.link.as_ref().map(|l| tx_state(&l.tx)),
            })
            .collect();
        let buses = g
            .buses
            .iter()
            .map(|b| BusState {
                config: b.config,
                link: b.state.clone(),
                stream: match &b.link {
                    BusLink::Device(stream) => Some(stream.stats()),
                    BusLink::None => None,
                },
                recording: b.recorder.as_ref().map(Recorder::state),
                record_error: b.record_error.clone(),
            })
            .collect();
        let peers = g
            .service
            .peers()
            .into_iter()
            .map(|p| PeerState {
                addr: p.addr,
                device_name: p.info.device_name.clone(),
                application: p.info.application.clone(),
                host_name: p.info.host_name.clone(),
                is_lan_router: p.info.is_lan_router(),
                rtt_ms: p.rtt.map(ms),
                age_ms: u32::try_from(p.age.as_millis()).unwrap_or(u32::MAX),
            })
            .collect();
        let discovered = g
            .discovery
            .as_ref()
            .map(|d| {
                d.devices()
                    .iter()
                    .map(|dev| DiscoveredState {
                        name: dev.info.name.clone(),
                        os: dev.info.os.clone(),
                        version: dev.info.version.clone(),
                        opus: dev.info.opus,
                        vban_addr: dev.vban_addr(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        let seen_senders =
            g.rx.stats()
                .seen_senders()
                .into_iter()
                .map(|s| SeenSenderState {
                    ip: s.ip.octets(),
                    stream_name: s.name.as_str().to_owned(),
                    channels: s.channels,
                    sample_rate: s.sample_rate,
                    format: s.format,
                    packets: s.packets,
                })
                .collect();
        Ok(StateSnapshot {
            protocol: PROTOCOL_VERSION,
            name: self.shared.name.clone(),
            backend: self.shared.backend_name.to_owned(),
            capabilities: self.shared.capabilities,
            rx_port: self.shared.rx_port,
            strips,
            buses,
            incoming,
            outgoing,
            policy: PolicyState {
                accept_any: g.policy.accept_any,
                allowed: g.policy.manual.clone(),
                trust_discovered: g.policy.trust_discovered,
                effective: g
                    .applied_policy
                    .allowed
                    .iter()
                    .map(|ip| ip.octets())
                    .collect(),
            },
            beacon: g.beacon,
            peers,
            discovery: g.discovery_state.clone(),
            discovered,
            seen_senders,
            profile: g.profile.clone(),
            profiles: profile::list(&g.cfg.config_dir),
            ui: g.ui.clone(),
        })
    }

    fn meters(&self) -> ControlResult<MeterSnapshot> {
        // Atomics only: no lock, so a long probe or a slow device open never freezes the meters.
        let t = &self.shared.telemetry;
        let s = &self.shared.stats;
        Ok(MeterSnapshot {
            strips: t.strips.iter().map(levels).collect(),
            buses: t.buses.iter().map(levels).collect(),
            lan_rx: t
                .lan_rx
                .iter()
                .map(|l| LanRxLevels {
                    buffer_ms: load_f32(&l.buffer_ms),
                    target_ms: load_f32(&l.target_ms),
                    drift_ppm: load_f32(&l.drift_ppm),
                    packets_lost: l.packets_lost.load(Relaxed),
                    packets_late: l.packets_late.load(Relaxed),
                    underruns: l.underruns.load(Relaxed),
                    last_packet_ms_ago: l.last_packet_ms_ago.load(Relaxed),
                })
                .collect(),
            any_audio_active: t.any_audio_active.load(Relaxed),
            engine: EngineStatus {
                rt_load_permille: t.rt_load_permille.load(Relaxed),
                rt_overruns: t.rt_overruns.load(Relaxed),
                input_underruns: s.input_underruns.load(Relaxed),
                input_overruns: s.input_overruns.load(Relaxed),
                output_overruns: s.output_overruns.load(Relaxed),
                recorder_overruns: s.recorder_overruns.load(Relaxed),
                rejected_commands: s.rejected_commands.load(Relaxed),
            },
        })
    }

    fn spectrum(&self, source: AnalyzerSource) -> ControlResult<Spectrum> {
        match source {
            AnalyzerSource::Off => {}
            AnalyzerSource::Strip(s) => {
                strip_index(s.0)?;
            }
            AnalyzerSource::Bus(b) => {
                bus_index(b.0)?;
            }
        }
        let mut analyzer = lock(&self.shared.analyzer);
        analyzer.last_asked = Instant::now();
        if analyzer.source != source {
            self.lock().send(EngineCommand::SetAnalyzer { source })?;
            analyzer.source = source;
            analyzer.flush();
        }
        let off = source == AnalyzerSource::Off;
        let bins_db = if off {
            vec![FLOOR_DB; SPECTRUM_BINS]
        } else {
            analyzer.read()
        };
        let gains = &self.shared.telemetry.analyzer_gain_db;
        Ok(Spectrum {
            source,
            bins_db,
            band_gain_db: core::array::from_fn(|k| if off { 0.0 } else { load_f32(&gains[k]) }),
        })
    }

    fn devices(&self) -> ControlResult<Vec<DeviceInfo>> {
        Ok(self.lock().backend.devices())
    }

    fn apps(&self) -> ControlResult<Vec<AppInfo>> {
        Ok(self.lock().backend.apps())
    }

    fn probe(&self, request: ProbeRequest) -> ControlResult<ProbeReport> {
        if request.pings > MAX_PINGS || request.clicks > MAX_CLICKS {
            return Err(ControlError::Invalid(format!(
                "at most {MAX_PINGS} pings and {MAX_CLICKS} clicks"
            )));
        }
        {
            let mut g = self.lock();
            if g.probe_running {
                return Err(ControlError::Busy("a probe is already running".into()));
            }
            g.probe_running = true;
        }
        let _reset = ProbeFlag(&self.shared);

        let mut report = ProbeReport::default();
        if let Some(peer) = request.peer {
            report.rtt = Some(self.probe_rtt(peer, request.pings));
            if report.rtt.as_ref().is_some_and(|r| r.received == 0) {
                report.notes.push(format!(
                    "{peer} did not answer any ping (not running, or its firewall drops UDP {})",
                    peer.port()
                ));
            }
        }
        if request.click_loop {
            match self.probe_click_loop(usize::from(request.clicks.max(1))) {
                Ok(c) => {
                    if c.clicks_found == 0 {
                        report.notes.push(
                            "no click came out: nothing is running the mixer (no master clock)"
                                .into(),
                        );
                    }
                    report.click_loop = Some(c);
                }
                Err(e) => report.notes.push(format!("click-loop skipped: {e}")),
            }
        }
        Ok(report)
    }
}

/// Clears `probe_running` however the probe ends.
struct ProbeFlag<'a>(&'a Arc<Shared>);

impl Drop for ProbeFlag<'_> {
    fn drop(&mut self) {
        lock(&self.0.inner).probe_running = false;
    }
}

impl LocalControl {
    /// Ping `peer` `pings` times, one per `PING_SPACING`, and collect the round trips.
    fn probe_rtt(&self, peer: SocketAddrV4, pings: u8) -> crate::types::RttReport {
        let mut samples = Vec::new();
        for _ in 0..pings {
            let started = Instant::now();
            let replies_before = {
                let g = self.lock();
                let before = g.service.stats().replies_rx.load(Relaxed);
                g.service.ping(peer);
                before
            };
            let answered = loop {
                std::thread::sleep(Duration::from_millis(2));
                let g = self.lock();
                if g.service.stats().replies_rx.load(Relaxed) != replies_before {
                    break g
                        .service
                        .peers()
                        .into_iter()
                        .find(|p| p.addr.ip() == peer.ip())
                        .and_then(|p| p.rtt);
                }
                if started.elapsed() > PING_SPACING {
                    break None;
                }
            };
            if let Some(rtt) = answered {
                samples.push(ms(rtt));
            }
            if let Some(rest) = PING_SPACING.checked_sub(started.elapsed()) {
                std::thread::sleep(rest);
            }
        }
        probe::rtt_report(u32::from(pings), samples)
    }

    fn probe_click_loop(&self, clicks: usize) -> ControlResult<crate::types::ClickLoopReport> {
        let mut rig = self.lock().setup_probe_rig()?;
        let (Some(mut input), Some(mut output)) = (rig.input.take(), rig.output.take()) else {
            return Err(ControlError::Invalid("probe rig has no ports".into()));
        };
        let target_ms = rig.target_ms;
        // The lock is not held while the clicks run, so meters and other requests stay live.
        let run = probe::run_click_loop(&mut input, &mut output, clicks);
        rig.input = Some(input);
        rig.output = Some(output);
        self.lock().teardown_probe_rig(rig);

        if run.stalled {
            return Err(ControlError::Backend(
                "the input ring is full: nothing is running the mixer".into(),
            ));
        }
        Ok(probe::click_report(&run, target_ms))
    }
}
// !SECTION: ControlApi

#[cfg(test)]
mod tests {
    use super::*;
    use audio_types::{LanRxConfig, NetworkBufferPreset};
    use std::sync::atomic::Ordering;

    fn tuner(adaptive: bool, preset: NetworkBufferPreset) -> (LanTuner, Arc<StreamCounters>) {
        let counters = Arc::new(StreamCounters::default());
        counters
            .target_ms
            .store(f32::from(preset.target_ms()).to_bits(), Ordering::Relaxed);
        let cfg = LanRxConfig {
            buffer: preset,
            adaptive,
            ..LanRxConfig::default()
        };
        (LanTuner::new(&cfg, Arc::clone(&counters)), counters)
    }

    #[test]
    fn a_fixed_stream_never_gets_an_adaptive_override() {
        let (mut t, _c) = tuner(false, NetworkBufferPreset::Fast);
        for underruns in [0, 1, 5, 9] {
            assert!(t.poll(underruns).override_ms.is_none());
        }
    }

    #[test]
    fn repeated_underruns_raise_the_target_of_an_adaptive_stream() {
        let (mut t, _c) = tuner(true, NetworkBufferPreset::Fast);
        assert!(t.poll(0).override_ms.is_none());
        assert!(t.poll(1).override_ms.is_none(), "one underrun is tolerated");
        let raised = t
            .poll(2)
            .override_ms
            .expect("a second underrun inside a minute raises");
        assert!(raised > 12.0 && raised <= ADAPTIVE_MAX_MS, "{raised}");
    }

    #[test]
    fn the_engine_hears_about_every_change_of_the_streams_own_target() {
        let (mut t, c) = tuner(false, NetworkBufferPreset::Optimal);
        assert!(t.poll(0).engine_ms.is_none(), "nothing moved yet");
        // The receive thread learned a 256-frame packet: two of them is 10.67 ms.
        c.target_ms.store(10.667f32.to_bits(), Ordering::Relaxed);
        assert_eq!(t.poll(0).engine_ms, Some(10.667));
        assert!(t.poll(0).engine_ms.is_none(), "told once, not every tick");
        // A target that has not been published yet (0) is not sent.
        c.target_ms.store(0, Ordering::Relaxed);
        assert!(t.poll(0).engine_ms.is_none());
    }
}
