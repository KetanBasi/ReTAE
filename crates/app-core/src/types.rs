//! Everything that crosses the `ControlApi` boundary. All of it is plain serde data, so the
//! same types serve an in-process UI and the IPC protocol.

pub use crate::recorder::{RecordFormat, RecordingState};
use crate::ui_state::UiLayout;
use audio_types::{
    AnalyzerSource, BusConfig, ChannelMode, EQ_BANDS, EqBand, Intellipan, LanRxConfig, LanTxConfig,
    MAX_LAN_STREAMS, MAX_TX_STREAMS, RouteSend, SinkEndpoint, SourceEndpoint, StripConfig,
    StripDsp, TONE_BANDS, VbanDataType,
};
pub use net_vban::stream::FORMAT_OPUS;
use platform_io::{Capabilities, StreamStats};
use serde::{Deserialize, Serialize};
use std::net::SocketAddrV4;

/// Bumped whenever a message changes shape. The IPC handshake refuses a mismatch.
pub const PROTOCOL_VERSION: u32 = 9;

// SECTION: Network stream tables
/// Rows in each of the two stream tables (incoming and outgoing).
pub const STREAM_ROWS: usize = 16;
// ? A row of each table needs one receive slot or one tap ring, so the tables must not be longer
// ? than either. Checked at compile time.
const _: () = assert!(STREAM_ROWS <= MAX_LAN_STREAMS && STREAM_ROWS <= MAX_TX_STREAMS);

/// One row of the incoming table. While it is enabled and running it **takes over** the input of
/// `strip`; the strip's own `source` is kept and comes back when the row is off or cleared.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IncomingStream {
    pub enabled: bool,
    /// `source_ipv4` must name the sender: `0.0.0.0` is refused.
    pub config: LanRxConfig,
    pub strip: u8,
    /// Channels of the strip while this row feeds it (1..=8).
    pub channels: u8,
}

/// One row of the outgoing table: a tap on `bus`, independent of the bus's device output.
/// Several rows may use one bus. The tap carries the bus's `channels`; `config.channels` is what
/// goes on the wire.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutgoingStream {
    pub enabled: bool,
    pub bus: u8,
    pub config: LanTxConfig,
}

/// What a running incoming stream has seen on the wire.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamFacts {
    /// 0 until a packet arrives.
    pub sample_rate: u32,
    /// 0 until a packet was decoded; `format` and `frames_per_packet` mean nothing before that.
    pub channels: u16,
    /// A `VbanDataType` byte or [`FORMAT_OPUS`]; see [`format_name`].
    pub format: u8,
    pub frames_per_packet: u32,
    pub lost: u32,
    pub late: u32,
    /// Packets refused because they are not 48 kHz (`sample_rate` says what they are).
    pub wrong_rate: u32,
    pub unsupported: u32,
    pub bad_payload: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct IncomingState {
    /// `None` = an empty row.
    pub stream: Option<IncomingStream>,
    /// `Idle` for an empty or disabled row.
    pub link: LinkState,
    /// All zero while the row is not running.
    pub facts: StreamFacts,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OutgoingState {
    /// `None` = an empty row.
    pub stream: Option<OutgoingStream>,
    /// `Idle` for an empty or disabled row.
    pub link: LinkState,
    /// While the row is running.
    pub tx: Option<TxState>,
}

/// A short name for a wire data format code (`StreamFacts::format`, `SeenSenderState::format`).
pub fn format_name(format: u8) -> &'static str {
    if format == FORMAT_OPUS {
        return "Opus";
    }
    match VbanDataType::from_byte(format) {
        VbanDataType::Byte8 => "Int8",
        VbanDataType::Int16 => "Int16",
        VbanDataType::Int24 => "Int24",
        VbanDataType::Int32 => "Int32",
        VbanDataType::Float32 => "Float32",
        VbanDataType::Float64 => "Float64",
        VbanDataType::Bits12 => "12-bit",
        VbanDataType::Bits10 => "10-bit",
    }
}
// !SECTION: Network stream tables

// SECTION: Spectrum
/// Log-spaced bins of a [`Spectrum`], 20 Hz to 20 kHz (see `crate::spectrum` for their edges).
pub const SPECTRUM_BINS: usize = 96;

/// What `ControlApi::spectrum` returns.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Spectrum {
    /// The channel this is about.
    pub source: AnalyzerSource,
    /// `SPECTRUM_BINS` levels in dBFS (a full-scale sine reads about 0), never below
    /// `crate::spectrum::FLOOR_DB`.
    pub bins_db: Vec<f32>,
    /// The gain each EQ slot of that channel applies right now (static plus dynamic part).
    pub band_gain_db: [f32; EQ_BANDS],
}
// !SECTION: Spectrum

// SECTION: Errors
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ControlError {
    /// The request itself is wrong (index out of range, NaN, bad name...).
    Invalid(String),
    /// The audio backend refused (no such device, busy, bad channel count).
    Backend(String),
    /// A socket could not be opened or a stream could not be started.
    Network(String),
    /// Every ring of the pool is in use.
    NoFreePort,
    /// A probe is already running.
    Busy(String),
    Profile(String),
    /// The daemon cannot be reached (IPC client only).
    Disconnected(String),
    /// The other side spoke a different protocol version or sent garbage.
    Protocol(String),
}

impl core::fmt::Display for ControlError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Invalid(m) => write!(f, "invalid request: {m}"),
            Self::Backend(m) => write!(f, "audio backend: {m}"),
            Self::Network(m) => write!(f, "network: {m}"),
            Self::NoFreePort => f.write_str("all audio ports are in use"),
            Self::Busy(m) => write!(f, "busy: {m}"),
            Self::Profile(m) => write!(f, "profile: {m}"),
            Self::Disconnected(m) => write!(f, "not connected to the daemon: {m}"),
            Self::Protocol(m) => write!(f, "protocol error: {m}"),
        }
    }
}

impl std::error::Error for ControlError {}
// !SECTION: Errors

// SECTION: Commands
/// Everything a UI or the CLI can ask the daemon to do. Strips and buses are numbered from 0.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Command {
    StripGain {
        strip: u8,
        gain_db: f32,
    },
    StripPan {
        strip: u8,
        pan: f32,
    },
    /// Distance in the position pad: 0 = near / front (no effect), 1 = far.
    StripDepth {
        strip: u8,
        depth: f32,
    },
    /// The Voice and Modulation IntelliPan panels (see `audio_types::Intellipan`).
    StripFx {
        strip: u8,
        fx: Intellipan,
    },
    StripMute {
        strip: u8,
        mute: bool,
    },
    StripSolo {
        strip: u8,
        solo: bool,
    },
    /// The Mono button of a strip: stereo, mono, or left and right swapped.
    StripMode {
        strip: u8,
        mode: ChannelMode,
    },
    StripLabel {
        strip: u8,
        label: String,
    },
    StripDsp {
        strip: u8,
        dsp: StripDsp,
    },
    /// Open `source` into the strip. `Unassigned` closes whatever is open. `LanIn` is refused:
    /// network inputs are rows of the incoming table (`SetIncoming`). While such a row feeds the
    /// strip, the new source is only remembered and opens when the row goes off.
    StripSource {
        strip: u8,
        source: SourceEndpoint,
        channels: u8,
    },
    Route {
        strip: u8,
        bus: u8,
        send: RouteSend,
    },
    BusGain {
        bus: u8,
        gain_db: f32,
    },
    BusMute {
        bus: u8,
        mute: bool,
    },
    /// The Mono button of a bus.
    BusMode {
        bus: u8,
        mode: ChannelMode,
    },
    BusLabel {
        bus: u8,
        label: String,
    },
    /// The bus equaliser: the 12 bands, and the Bass/Mid/Treble knobs that replace them while
    /// they are audible (see `audio_types::effective_eq`).
    BusEq {
        bus: u8,
        eq: [EqBand; EQ_BANDS],
        tone: [EqBand; TONE_BANDS],
    },
    /// The master switch of a bus equaliser (a strip's travels inside `StripDsp::eq_on`). Off
    /// keeps every band and knob; they play again when it is switched on.
    BusEqOn {
        bus: u8,
        on: bool,
    },
    /// Put strip `strip` back to a fresh one: label, fader, pan, position, mute, solo, DSP and
    /// sends. Refused while it has a source or a network row, or while it is strip 1.
    ResetStrip {
        strip: u8,
    },
    /// Put bus `bus` back to a fresh one. Refused while it has a sink or a network row, while a
    /// strip still sends to it, or while it is bus 1.
    ResetBus {
        bus: u8,
    },
    BusRecord {
        bus: u8,
        enabled: bool,
    },
    /// Open `sink` for the bus. `Unassigned` closes whatever is open. `LanOut` is refused:
    /// network outputs are rows of the outgoing table (`SetOutgoing`). A new channel count also
    /// restarts the bus's outgoing taps.
    BusSink {
        bus: u8,
        sink: SinkEndpoint,
        channels: u8,
    },
    /// Replace row `index` (0..`STREAM_ROWS`) of the incoming table; `None` clears it. A row
    /// that cannot start is kept with `LinkState::Failed`, and the command reports why.
    SetIncoming {
        index: u8,
        stream: Option<IncomingStream>,
    },
    /// Replace row `index` (0..`STREAM_ROWS`) of the outgoing table; `None` clears it.
    SetOutgoing {
        index: u8,
        stream: Option<OutgoingStream>,
    },
    /// Who may send audio to a LAN input that does not name a source IP.
    RxPolicy {
        accept_any: bool,
        allowed: Vec<[u8; 4]>,
        /// Also allow every machine mDNS discovery finds.
        trust_discovered: bool,
    },
    /// The 2 s VBAN-SERVICE beacon ("find devices" screen open).
    Beacon {
        on: bool,
    },
    Ping {
        peer: SocketAddrV4,
    },
    /// Send VBAN-TEXT to `peer` (a VoiceMeeter on another PC, or another ReTAE), e.g.
    /// `Strip[0].Gain=-6; Bus[1].Mute=1`. The text is passed as typed, so a VoiceMeeter peer
    /// understands its whole command language, not only what this router accepts (N7).
    PeerText {
        peer: SocketAddrV4,
        text: String,
    },
    Ui(UiLayout),
    SaveProfile {
        name: String,
    },
    LoadProfile {
        name: String,
    },
    DeleteProfile {
        name: String,
    },
}
// !SECTION: Commands

// SECTION: State
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum LinkState {
    /// Nothing to open, or closed.
    Idle,
    Running,
    /// The last attempt to open it failed; the text says why.
    Failed(String),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TxState {
    pub packets: u64,
    pub bytes: u64,
    pub send_errors: u32,
    pub dropped_frames: u32,
    /// Longest gap between two wakes of the sender thread, microseconds.
    pub max_tick_gap_us: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StripState {
    /// `config.source` is the strip's own source, also while a network row has taken over.
    pub config: StripConfig,
    /// The state of whatever feeds the strip now (its own source, or the network row).
    pub link: LinkState,
    /// Device streams only.
    pub stream: Option<StreamStats>,
    /// The row of the incoming table that feeds this strip, if one does.
    pub network_in: Option<u8>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BusState {
    pub config: BusConfig,
    pub link: LinkState,
    pub stream: Option<StreamStats>,
    /// The file being written while `config.record` is on.
    pub recording: Option<RecordingState>,
    /// Why the last attempt to start a recording failed (folder not writable, no free ring).
    pub record_error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PolicyState {
    pub accept_any: bool,
    /// The list set by the user.
    pub allowed: Vec<[u8; 4]>,
    pub trust_discovered: bool,
    /// What the socket actually uses now (user list plus discovered machines).
    pub effective: Vec<[u8; 4]>,
}

/// A machine that answered a VBAN-SERVICE ping (VoiceMeeter or us).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PeerState {
    pub addr: SocketAddrV4,
    pub device_name: String,
    pub application: String,
    pub host_name: String,
    pub is_lan_router: bool,
    pub rtt_ms: Option<f32>,
    pub age_ms: u32,
}

/// A machine found by mDNS.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DiscoveredState {
    pub name: String,
    pub os: String,
    pub version: String,
    pub opus: bool,
    /// Where to send audio.
    pub vban_addr: Option<SocketAddrV4>,
}

/// A sender whose audio no strip accepted ("incoming, not assigned").
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SeenSenderState {
    pub ip: [u8; 4],
    pub stream_name: String,
    pub channels: u16,
    pub sample_rate: u32,
    /// A `VbanDataType` byte or [`FORMAT_OPUS`]; see [`format_name`].
    pub format: u8,
    pub packets: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum DiscoveryState {
    Off,
    Running,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StateSnapshot {
    pub protocol: u32,
    /// Instance name shown to other machines.
    pub name: String,
    pub backend: String,
    pub capabilities: Capabilities,
    /// The UDP port the VBAN receive socket is bound to.
    pub rx_port: u16,
    pub strips: Vec<StripState>,
    pub buses: Vec<BusState>,
    /// The incoming stream table: always `STREAM_ROWS` entries, indexed by row.
    pub incoming: Vec<IncomingState>,
    /// The outgoing stream table: always `STREAM_ROWS` entries, indexed by row.
    pub outgoing: Vec<OutgoingState>,
    pub policy: PolicyState,
    pub beacon: bool,
    pub peers: Vec<PeerState>,
    pub discovery: DiscoveryState,
    pub discovered: Vec<DiscoveredState>,
    pub seen_senders: Vec<SeenSenderState>,
    /// The profile last saved or loaded.
    pub profile: Option<String>,
    pub profiles: Vec<String>,
    pub ui: UiLayout,
}

impl StateSnapshot {
    /// May strip `i` be deleted (hidden and reset)? Not strip 1, which keeps the expert panel
    /// with at least one route, and not while it has a device or a network stream.
    pub fn strip_deletable(&self, i: usize) -> bool {
        self.strip_delete_blocker(i).is_none()
    }

    /// Why strip `i` cannot be deleted, in words for a tooltip; None when it can.
    pub fn strip_delete_blocker(&self, i: usize) -> Option<&'static str> {
        let Some(s) = self.strips.get(i) else {
            return Some("There is no such strip");
        };
        if i == 0 {
            return Some("Strip 1 always stays, so the mixer keeps at least one input");
        }
        let fed = self
            .incoming
            .iter()
            .any(|r| r.stream.is_some_and(|x| usize::from(x.strip) == i));
        if s.config.source != SourceEndpoint::Unassigned {
            Some("Pick \"— no source —\" for this strip first")
        } else if s.network_in.is_some() || fed {
            Some("A network stream feeds this strip; remove it in the Network view first")
        } else {
            None
        }
    }

    /// May bus `b` be deleted? Not bus 1, and not while it has a device, a network stream, or a
    /// strip sending into it.
    pub fn bus_deletable(&self, b: usize) -> bool {
        self.bus_delete_blocker(b).is_none()
    }

    /// Why bus `b` cannot be deleted; None when it can.
    pub fn bus_delete_blocker(&self, b: usize) -> Option<&'static str> {
        let Some(x) = self.buses.get(b) else {
            return Some("There is no such bus");
        };
        if b == 0 {
            return Some("Bus A1 always stays, so the mixer keeps at least one output");
        }
        let sent = self
            .outgoing
            .iter()
            .any(|r| r.stream.is_some_and(|x| usize::from(x.bus) == b));
        let routed = self
            .strips
            .iter()
            .any(|s| s.config.sends.get(b).is_some_and(|send| send.enabled));
        if x.config.sink != SinkEndpoint::Unassigned {
            Some("Pick \"— no output —\" for this bus first")
        } else if sent {
            Some("A network stream sends this bus; remove it in the Network view first")
        } else if routed {
            Some("A strip still routes into this bus; switch that route off first")
        } else {
            None
        }
    }
}
// !SECTION: State

// SECTION: Meters
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct MeterLevels {
    pub peak_db: [f32; 8],
    pub rms_db: [f32; 8],
    pub clipping: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct LanRxLevels {
    pub buffer_ms: f32,
    pub target_ms: f32,
    pub drift_ppm: f32,
    pub packets_lost: u32,
    pub packets_late: u32,
    pub underruns: u32,
    /// `u32::MAX` = nothing received yet.
    pub last_packet_ms_ago: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngineStatus {
    pub rt_load_permille: u32,
    pub rt_overruns: u32,
    pub input_underruns: u32,
    pub input_overruns: u32,
    pub output_overruns: u32,
    pub recorder_overruns: u32,
    pub rejected_commands: u32,
}

/// What the UI polls at about 30 Hz. Cheap: it only reads atomics.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MeterSnapshot {
    pub strips: Vec<MeterLevels>,
    pub buses: Vec<MeterLevels>,
    /// Indexed by strip.
    pub lan_rx: Vec<LanRxLevels>,
    pub any_audio_active: bool,
    pub engine: EngineStatus,
}
// !SECTION: Meters

// SECTION: Probe
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProbeRequest {
    /// Ping this peer (a router or VoiceMeeter) and report the round trip.
    pub peer: Option<SocketAddrV4>,
    /// Number of pings. Peers answer one per 250 ms, so 8 pings take about 2.5 s.
    pub pings: u8,
    /// Push clicks through this machine's own mixer and time them.
    pub click_loop: bool,
    pub clicks: u8,
}

impl Default for ProbeRequest {
    fn default() -> Self {
        Self {
            peer: None,
            pings: 8,
            click_loop: true,
            clicks: 10,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RttReport {
    pub sent: u32,
    pub received: u32,
    pub min_ms: f32,
    pub p50_ms: f32,
    pub p99_ms: f32,
    pub max_ms: f32,
    /// Mean absolute difference between consecutive round trips.
    pub jitter_ms: f32,
    /// Every measured round trip, in order, for the histogram.
    pub samples_ms: Vec<f32>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClickLoopReport {
    pub clicks_sent: u32,
    pub clicks_found: u32,
    /// What the configured pipeline should give: the strip's FIFO target (jitter-buffer
    /// depth). On a quiet development host the measured median lands within about a
    /// millisecond of it; the gate is one block either side.
    pub expected_ms: f32,
    pub min_ms: f32,
    pub p50_ms: f32,
    pub max_ms: f32,
    pub block_ms: f32,
    /// `|p50 - expected| <= one block`.
    pub within_one_block: bool,
    /// Time the sending thread itself woke late while the test ran. A large value means the
    /// host was too busy for the numbers to mean much.
    pub host_noise_ms: f32,
    /// Which stages the number covers (and which it does not).
    pub scope: String,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ProbeReport {
    pub rtt: Option<RttReport>,
    pub click_loop: Option<ClickLoopReport>,
    pub notes: Vec<String>,
}
// !SECTION: Probe

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_wire_type_survives_postcard() {
        let cmd = Command::StripSource {
            strip: 3,
            source: SourceEndpoint::HardwareInput {
                device_id: audio_types::FixedStr::from_str_trunc("mock-in-1"),
            },
            channels: 2,
        };
        let bytes = postcard::to_stdvec(&cmd).unwrap();
        assert_eq!(postcard::from_bytes::<Command>(&bytes).unwrap(), cmd);

        let probe = ProbeReport {
            rtt: Some(RttReport {
                sent: 3,
                received: 2,
                min_ms: 0.1,
                p50_ms: 0.2,
                p99_ms: 0.3,
                max_ms: 0.3,
                jitter_ms: 0.05,
                samples_ms: vec![0.1, 0.3],
            }),
            click_loop: None,
            notes: vec!["x".into()],
        };
        let bytes = postcard::to_stdvec(&probe).unwrap();
        assert_eq!(postcard::from_bytes::<ProbeReport>(&bytes).unwrap(), probe);

        let err = ControlError::Backend("no such device: x".into());
        let bytes = postcard::to_stdvec(&err).unwrap();
        assert_eq!(postcard::from_bytes::<ControlError>(&bytes).unwrap(), err);
    }

    fn round_trip<T>(v: &T)
    where
        T: Serialize + for<'de> Deserialize<'de> + PartialEq + core::fmt::Debug,
    {
        let bytes = postcard::to_stdvec(v).unwrap();
        assert_eq!(&postcard::from_bytes::<T>(&bytes).unwrap(), v);
    }

    #[test]
    fn the_stream_table_messages_survive_postcard() {
        let incoming = IncomingStream {
            enabled: true,
            config: LanRxConfig {
                source_ipv4: [192, 168, 1, 4],
                stream_name: audio_types::FixedStr::from_str_trunc("Stream1"),
                ..LanRxConfig::default()
            },
            strip: 3,
            channels: 2,
        };
        let outgoing = OutgoingStream {
            enabled: false,
            bus: 5,
            config: LanTxConfig {
                peer_ipv4: [10, 0, 0, 7],
                duplicate: true,
                ..LanTxConfig::default()
            },
        };
        for stream in [Some(incoming), None] {
            round_trip(&Command::SetIncoming { index: 15, stream });
        }
        for stream in [Some(outgoing), None] {
            round_trip(&Command::SetOutgoing { index: 0, stream });
        }
        round_trip(&IncomingState {
            stream: Some(incoming),
            link: LinkState::Failed("no".into()),
            facts: StreamFacts {
                sample_rate: 48_000,
                channels: 2,
                format: FORMAT_OPUS,
                frames_per_packet: 128,
                lost: 1,
                late: 2,
                wrong_rate: 3,
                unsupported: 4,
                bad_payload: 5,
            },
        });
        round_trip(&OutgoingState {
            stream: Some(outgoing),
            link: LinkState::Running,
            tx: Some(TxState {
                packets: 9,
                ..TxState::default()
            }),
        });
        round_trip(&Command::StripDepth {
            strip: 1,
            depth: 0.5,
        });
        round_trip(&Command::StripFx {
            strip: 2,
            fx: Intellipan {
                bright: -0.5,
                echo: 0.25,
                mod_rate: 0.5,
                mod_depth: 1.0,
                mod_bass: 2.0,
                mod_bass_hz: 250.0,
            },
        });
        // The 12-band EQ messages, which use their own serde for the array.
        let mut dsp = StripDsp::default();
        dsp.eq[11].enabled = true;
        dsp.eq[11].range_db = -6.0;
        round_trip(&Command::StripDsp { strip: 0, dsp });
        round_trip(&Command::BusEq {
            bus: 2,
            eq: dsp.eq,
            tone: dsp.tone,
        });
        round_trip(&Command::ResetStrip { strip: 3 });
        round_trip(&Command::ResetBus { bus: 4 });
        round_trip(&Spectrum {
            source: AnalyzerSource::Bus(audio_types::BusId(2)),
            bins_db: vec![-3.0; SPECTRUM_BINS],
            band_gain_db: [1.5; EQ_BANDS],
        });
    }

    #[test]
    fn every_data_format_has_a_name() {
        assert_eq!(format_name(VbanDataType::Int16 as u8), "Int16");
        assert_eq!(format_name(VbanDataType::Float32 as u8), "Float32");
        assert_eq!(format_name(FORMAT_OPUS), "Opus");
    }
}
