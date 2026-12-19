//! crates/audio-types/src/lib.rs
//! Zero-allocation data contracts shared by the RT engine, the network engine,
//! the control plane, and every UI (egui desktop, Makepad Android).
//!
//! ? Split of responsibilities:
//! ?   * `*Config` / `*Endpoint` types  -> control plane + persistence (serde, may be large)
//! ?   * `EngineCommand`                -> RT thread only (Copy, small, no device/socket data)
//! ?   * `*Atomics`                     -> RT/net threads -> UI telemetry

use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

pub mod eq;
pub use eq::{
    EQ_BANDS, EqBand, EqKind, TONE_BANDS, default_eq, default_tone, effective_eq, sort_by_freq,
    tone_in_use,
};

// SECTION: Engine-wide constants
pub const MAX_STRIPS: usize = 16;
pub const MAX_BUSES: usize = 16;
pub const MAX_CHANNELS: usize = 8; // * VoiceMeeter buses are 8-channel; stereo is just ch=2
pub const MAX_LAN_STREAMS: usize = 16;
/// Outgoing LAN streams, and with it the number of bus-tap rings in the engine's port pool.
pub const MAX_TX_STREAMS: usize = 16;
pub const ENGINE_SAMPLE_RATE: u32 = 48_000;
pub const ENGINE_BLOCK_FRAMES: usize = 128; // * 2.67 ms @ 48 kHz
// !SECTION: Engine-wide constants

// SECTION: Fixed stack string
/// Stack-allocated UTF-8 string. Never allocates, never frees.
/// ? Serialized as a plain string so TOML/JSON configs stay human-readable.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct FixedStr<const N: usize> {
    bytes: [u8; N],
    len: u8,
}

impl<const N: usize> FixedStr<N> {
    // !! `len` is a u8: compile-time guard against N > 255.
    const CAP_OK: () = assert!(N <= 255, "FixedStr<N> requires N <= 255");
    pub const EMPTY: Self = {
        let () = Self::CAP_OK;
        Self {
            bytes: [0; N],
            len: 0,
        }
    };

    /// Truncates on a UTF-8 char boundary (never produces invalid UTF-8).
    pub fn from_str_trunc(s: &str) -> Self {
        let () = Self::CAP_OK;
        let mut end = s.len().min(N);
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        let mut bytes = [0u8; N];
        bytes[..end].copy_from_slice(&s.as_bytes()[..end]);
        Self {
            bytes,
            len: end as u8,
        }
    }

    /// Parses a NUL-padded wire field (e.g. VBAN stream name). Keeps the valid UTF-8 prefix.
    pub fn from_wire(raw: &[u8]) -> Self {
        let raw = &raw[..raw.len().min(N)];
        let nul = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
        let valid = match core::str::from_utf8(&raw[..nul]) {
            Ok(s) => s,
            Err(e) => core::str::from_utf8(&raw[..e.valid_up_to()]).unwrap_or(""),
        };
        Self::from_str_trunc(valid)
    }

    pub fn as_str(&self) -> &str {
        // ? Invariant: bytes[..len] is always valid UTF-8 (both constructors guarantee it).
        core::str::from_utf8(&self.bytes[..self.len as usize]).unwrap_or("")
    }

    /// NUL-padded copy for the wire.
    pub fn to_wire(&self) -> [u8; N] {
        self.bytes
    }
}

impl<const N: usize> Default for FixedStr<N> {
    fn default() -> Self {
        Self::EMPTY
    }
}

impl<const N: usize> core::fmt::Debug for FixedStr<N> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{:?}", self.as_str())
    }
}

impl<const N: usize> Serialize for FixedStr<N> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

impl<'de, const N: usize> Deserialize<'de> for FixedStr<N> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V<const N: usize>;
        impl<const N: usize> serde::de::Visitor<'_> for V<N> {
            type Value = FixedStr<N>;
            fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                write!(f, "a string of at most {N} bytes")
            }
            // ? visit_str also receives borrowed and owned strings -> works for TOML and JSON.
            fn visit_str<E: serde::de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(FixedStr::from_str_trunc(v))
            }
        }
        d.deserialize_str(V::<N>)
    }
}
// !SECTION: Fixed stack string

// SECTION: VBAN wire protocol (VB-Audio spec)
pub const VBAN_HEADER_SIZE: usize = 28;
pub const VBAN_MAGIC: [u8; 4] = *b"VBAN";
pub const VBAN_MAX_PAYLOAD_BYTES: usize = 1436;
pub const VBAN_MAX_PACKET_BYTES: usize = VBAN_HEADER_SIZE + VBAN_MAX_PAYLOAD_BYTES; // 1464
pub const VBAN_MAX_FRAMES_PER_PACKET: usize = 256;
pub const VBAN_DEFAULT_PORT: u16 = 6980;

/// Index = bits 0..4 of byte 4.
pub const VBAN_SAMPLE_RATES: [u32; 21] = [
    6000, 12000, 24000, 48000, 96000, 192000, 384000, 8000, 16000, 32000, 64000, 128000, 256000,
    512000, 11025, 22050, 44100, 88200, 176400, 352800, 705600,
];

pub fn vban_sr_index(rate: u32) -> Option<u8> {
    VBAN_SAMPLE_RATES
        .iter()
        .position(|&r| r == rate)
        .map(|i| i as u8)
}

/// Bits 5..7 of byte 4.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum VbanSubProtocol {
    Audio = 0x00,
    Serial = 0x20,
    Text = 0x40,    // * VBAN-TEXT: VoiceMeeter remote-control commands
    Service = 0x60, // * PING / discovery
}

impl VbanSubProtocol {
    pub fn from_byte(b: u8) -> Option<Self> {
        match b & 0xE0 {
            0x00 => Some(Self::Audio),
            0x20 => Some(Self::Serial),
            0x40 => Some(Self::Text),
            0x60 => Some(Self::Service),
            _ => None,
        }
    }
}

/// Bits 0..2 of byte 7. ? Gemini's version only had 3 of these 8.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum VbanDataType {
    Byte8 = 0x00,
    #[default]
    Int16 = 0x01,
    Int24 = 0x02,
    Int32 = 0x03,
    Float32 = 0x04,
    Float64 = 0x05,
    Bits12 = 0x06,
    Bits10 = 0x07,
}

impl VbanDataType {
    pub fn from_byte(b: u8) -> Self {
        match b & 0x07 {
            0 => Self::Byte8,
            1 => Self::Int16,
            2 => Self::Int24,
            3 => Self::Int32,
            4 => Self::Float32,
            5 => Self::Float64,
            6 => Self::Bits12,
            _ => Self::Bits10,
        }
    }
    /// `None` for packed 10/12-bit formats (rejected on receive).
    pub const fn bytes_per_sample(self) -> Option<usize> {
        match self {
            Self::Byte8 => Some(1),
            Self::Int16 => Some(2),
            Self::Int24 => Some(3),
            Self::Int32 | Self::Float32 => Some(4),
            Self::Float64 => Some(8),
            Self::Bits12 | Self::Bits10 => None,
        }
    }
}

/// Bits 4..7 of byte 7.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum VbanCodec {
    #[default]
    Pcm = 0x00,
    Vbca = 0x10,
    Vbcv = 0x20,
    /// ? Our Opus rides here, prefixed by `OPUS_USER_TAG` so foreign USER payloads are ignored.
    User = 0xF0,
}

impl VbanCodec {
    pub fn from_byte(b: u8) -> Option<Self> {
        match b & 0xF0 {
            0x00 => Some(Self::Pcm),
            0x10 => Some(Self::Vbca),
            0x20 => Some(Self::Vbcv),
            0xF0 => Some(Self::User),
            _ => None,
        }
    }
}

/// First 2 payload bytes of a `VbanCodec::User` packet that carries our Opus frame.
pub const OPUS_USER_TAG: [u8; 2] = *b"O1";

/// Largest frame count that fits one VBAN packet for a given PCM layout.
/// ? Gemini hard-coded 128/256 frames; 8ch Float32 only fits 44.
pub const fn vban_max_frames(channels: usize, bytes_per_sample: usize) -> usize {
    let by_bytes = VBAN_MAX_PAYLOAD_BYTES / (channels * bytes_per_sample);
    if by_bytes < VBAN_MAX_FRAMES_PER_PACKET {
        by_bytes
    } else {
        VBAN_MAX_FRAMES_PER_PACKET
    }
}

/// Decoded audio header. ? Plain struct + explicit LE (de)serialization instead of
/// `#[repr(packed)]`: no unaligned-reference UB, no endianness assumptions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VbanAudioHeader {
    pub sample_rate: u32,
    pub frames: u16,   // 1..=256
    pub channels: u16, // 1..=256
    pub data_type: VbanDataType,
    pub codec: VbanCodec,
    pub stream_name: FixedStr<16>,
    pub frame_counter: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VbanParseError {
    TooShort,
    BadMagic,
    NotAudio(Option<VbanSubProtocol>),
    BadSampleRate(u8),
    UnknownCodec(u8),
}

impl VbanAudioHeader {
    pub fn encode(&self, out: &mut [u8; VBAN_HEADER_SIZE]) -> Option<()> {
        let sr = vban_sr_index(self.sample_rate)?;
        if !(1..=256).contains(&self.frames) || !(1..=256).contains(&self.channels) {
            return None;
        }
        out[0..4].copy_from_slice(&VBAN_MAGIC);
        out[4] = sr | VbanSubProtocol::Audio as u8;
        out[5] = (self.frames - 1) as u8;
        out[6] = (self.channels - 1) as u8;
        out[7] = self.data_type as u8 | self.codec as u8; // ! bit 3 reserved = 0
        out[8..24].copy_from_slice(&self.stream_name.to_wire());
        out[24..28].copy_from_slice(&self.frame_counter.to_le_bytes());
        Some(())
    }

    pub fn decode(pkt: &[u8]) -> Result<Self, VbanParseError> {
        if pkt.len() < VBAN_HEADER_SIZE {
            return Err(VbanParseError::TooShort);
        }
        if pkt[0..4] != VBAN_MAGIC {
            return Err(VbanParseError::BadMagic);
        }
        let sub = VbanSubProtocol::from_byte(pkt[4]);
        if sub != Some(VbanSubProtocol::Audio) {
            return Err(VbanParseError::NotAudio(sub));
        }
        let sr_idx = pkt[4] & 0x1F;
        let sample_rate = *VBAN_SAMPLE_RATES
            .get(sr_idx as usize)
            .ok_or(VbanParseError::BadSampleRate(sr_idx))?;
        let codec = VbanCodec::from_byte(pkt[7]).ok_or(VbanParseError::UnknownCodec(pkt[7]))?;
        Ok(Self {
            sample_rate,
            frames: pkt[5] as u16 + 1,
            channels: pkt[6] as u16 + 1,
            data_type: VbanDataType::from_byte(pkt[7]),
            codec,
            stream_name: FixedStr::from_wire(&pkt[8..24]),
            frame_counter: u32::from_le_bytes([pkt[24], pkt[25], pkt[26], pkt[27]]),
        })
    }
}
// !SECTION: VBAN wire protocol (VB-Audio spec)

// SECTION: LAN stream configuration (control plane)
/// Receiver-side jitter target. Names mirror VoiceMeeter's "Net Quality".
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum NetworkBufferPreset {
    Optimal, // wired / idle LAN
    #[default]
    Fast, // clean 5 GHz Wi-Fi
    Medium,  // busy Wi-Fi
    Slow,    // congested
    VerySlow, // !! exceeds the 70 ms goal on its own; opt-in only
    Custom {
        target_ms: u16,
    },
}

impl NetworkBufferPreset {
    pub const fn target_ms(self) -> u16 {
        match self {
            Self::Optimal => 6,
            Self::Fast => 12,
            Self::Medium => 24,
            Self::Slow => 48,
            Self::VerySlow => 96,
            Self::Custom { target_ms } => target_ms,
        }
    }
    /// ? A jitter buffer shallower than 2 packets underruns on every packet boundary.
    pub fn effective_target_ms(self, packet_ms: f32) -> f32 {
        (self.target_ms() as f32).max(2.0 * packet_ms)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum OpusFrame {
    Ms2_5, // 120 samples @ 48 kHz
    Ms5,   // 240 samples
    Ms10,  // 480 samples
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum WireCodec {
    /// 100 % VoiceMeeter-compatible.
    Pcm { data_type: VbanDataType },
    /// Our peers only (VBAN USER slot). RESTRICTED_LOWDELAY => PLC only, no in-band FEC.
    Opus { bitrate_kbps: u16, frame: OpusFrame },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LanTxConfig {
    pub peer_ipv4: [u8; 4],
    pub port: u16,
    pub stream_name: FixedStr<16>,
    pub channels: u8,
    pub codec: WireCodec,
    /// 0 = auto (largest frame count <= 128 that fits `vban_max_frames`).
    pub frames_per_packet: u16,
    /// DSCP code point. 46 (EF) default; 48 (CS6) maps to WMM AC_VO on legacy APs.
    pub dscp: u8,
    /// Send every packet a second time, one packet later (PLAN.md §4.2). Costs 2x the
    /// bandwidth and recovers a single lost packet at +1 packet of receiver delay.
    /// ? `#[serde(default)]` keeps profiles written before S3 loadable.
    #[serde(default)]
    pub duplicate: bool,
}

impl Default for LanTxConfig {
    fn default() -> Self {
        Self {
            peer_ipv4: [127, 0, 0, 1],
            port: VBAN_DEFAULT_PORT,
            stream_name: FixedStr::from_str_trunc("Stream1"),
            channels: 2,
            codec: WireCodec::Pcm {
                data_type: VbanDataType::Int16,
            },
            frames_per_packet: 0,
            dscp: 46,
            duplicate: false,
        }
    }
}

/// ? Receive side: ONE socket per port; streams are demuxed by (source IP, stream name).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LanRxConfig {
    /// [0,0,0,0] = accept from any IP.
    pub source_ipv4: [u8; 4],
    pub stream_name: FixedStr<16>,
    pub buffer: NetworkBufferPreset,
    /// Adaptive mode (PLAN §5.2 step 4, NOTES N3): `buffer` is the floor and the target rises
    /// after repeated underruns, then falls back after a clean minute.
    #[serde(default)]
    pub adaptive: bool,
}
// !SECTION: LAN stream configuration (control plane)

// SECTION: Endpoints (control plane only — never sent to the RT thread)
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ProcessLoopbackMode {
    IncludeTree, // capture this app (+ children)
    ExcludeTree, // capture everything EXCEPT this app (e.g. exclude ourselves -> no feedback)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AndroidInputPreset {
    VoicePerformance, // * lowest-latency mic path (API 29+)
    Unprocessed,
    Camcorder,
    VoiceRecognition,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PlaybackCaptureFilter {
    AllMediaAndGames, // USAGE_MEDIA | USAGE_GAME | USAGE_UNKNOWN
    OnlyUid(u32),     // AudioPlaybackCaptureConfiguration.addMatchingUid
    ExcludeUid(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SourceEndpoint {
    Unassigned,
    HardwareInput {
        device_id: FixedStr<128>,
    },
    DeviceLoopback {
        device_id: FixedStr<128>,
    }, // WASAPI loopback / PipeWire monitor
    ProcessLoopback {
        pid: u32,
        exe_name: FixedStr<64>,
        mode: ProcessLoopbackMode,
    },
    VirtualInput {
        index: u8,
    }, // our PipeWire sink / a cable driver on Windows
    AndroidMic {
        preset: AndroidInputPreset,
    },
    AndroidPlaybackCapture {
        filter: PlaybackCaptureFilter,
    },
    LanIn(LanRxConfig),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SinkEndpoint {
    Unassigned,
    HardwareOutput { device_id: FixedStr<128> },
    VirtualMic { index: u8 },
    LanOut(LanTxConfig),
}
// !SECTION: Endpoints (control plane only — never sent to the RT thread)

// SECTION: Mixer parameters
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RouteSend {
    pub enabled: bool,
    pub gain_db: f32,
    pub pre_fader: bool,
}

// ? `EqBand` and its design maths live in the `eq` module (re-exported at the crate root).

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Gate {
    pub enabled: bool,
    pub threshold_db: f32,
    pub attack_ms: f32,
    pub release_ms: f32,
}

impl Default for Gate {
    fn default() -> Self {
        Self {
            enabled: false,
            threshold_db: -50.0,
            attack_ms: 2.0,
            release_ms: 80.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Compressor {
    pub enabled: bool,
    pub threshold_db: f32,
    pub ratio: f32,
    pub attack_ms: f32,
    pub release_ms: f32,
    pub makeup_db: f32,
}

impl Default for Compressor {
    fn default() -> Self {
        Self {
            enabled: false,
            threshold_db: -18.0,
            ratio: 4.0,
            attack_ms: 5.0,
            release_ms: 100.0,
            makeup_db: 0.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct StripDsp {
    pub gate: Gate,
    /// The full 12-band equaliser. Paused (kept as it is) while `tone` is in use.
    #[serde(with = "eq::serde_bands")]
    pub eq: [EqBand; EQ_BANDS],
    pub comp: Compressor,
    /// The Bass, Mid and Treble knobs. While they are audible they replace `eq`.
    #[serde(default = "eq::default_tone")]
    pub tone: [EqBand; TONE_BANDS],
    /// Peak limiter after the fader, in dB; `LIMIT_OFF_DB` (or more) = off.
    #[serde(default = "limit_off")]
    pub limit_db: f32,
    /// Master switch of the equaliser (the 12 bands and the knobs). Off keeps every setting.
    #[serde(default = "eq_on")]
    pub eq_on: bool,
}

/// The equaliser is on unless a profile says otherwise (older profiles have no such field).
pub const fn eq_on() -> bool {
    true
}

/// The limiter is off at and above this setting (the top of the fader scale).
pub const LIMIT_OFF_DB: f32 = 12.0;
/// The lowest limiter setting.
pub const LIMIT_MIN_DB: f32 = -40.0;

fn limit_off() -> f32 {
    LIMIT_OFF_DB
}

// ? Not derived: a derived `Default` would give twelve copies of `EqBand::default()`, but every
// ? slot has its own kind and frequency.
impl Default for StripDsp {
    fn default() -> Self {
        Self {
            gate: Gate::default(),
            eq: default_eq(),
            comp: Compressor::default(),
            tone: default_tone(),
            limit_db: LIMIT_OFF_DB,
            // ? Off in a new setup (saved profiles without the field load as on, see `eq_on`).
            eq_on: false,
        }
    }
}

/// What the Mono button of a strip or bus does to its two channels.
///
/// * `Stereo`: nothing (bit-exact bypass).
/// * `Mono`: both channels carry (L + R) / 2.
/// * `Swap`: left and right trade places.
///
/// The button cycles `Stereo` -> `Mono` -> `Swap` -> `Stereo`. Channels beyond the first two are
/// never touched, and a one-channel strip has nothing to do.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChannelMode {
    #[default]
    Stereo,
    Mono,
    Swap,
}

impl ChannelMode {
    /// The mode one more click on the Mono button gives.
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::Stereo => Self::Mono,
            Self::Mono => Self::Swap,
            Self::Swap => Self::Stereo,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct StripConfig {
    pub label: FixedStr<24>,
    pub source: SourceEndpoint,
    pub channels: u8,
    pub gain_db: f32,
    pub pan: f32,
    /// Distance in the position pad: 0 = near / front (no effect), 1 = far.
    #[serde(default)]
    pub depth: f32,
    /// The Voice ("Color") and Modulation ("Fx") IntelliPan panels.
    #[serde(default)]
    pub fx: Intellipan,
    pub mute: bool,
    pub solo: bool,
    /// The Mono button (see `ChannelMode`).
    #[serde(default)]
    pub mode: ChannelMode,
    pub dsp: StripDsp,
    pub sends: [RouteSend; MAX_BUSES],
}

// SECTION: IntelliPan
/// What the second and third IntelliPan panels set (the first one is `pan` and `depth`).
///
/// * Voice panel ("Color"): `bright` left/right, `echo` up.
/// * Modulation panel ("Fx"): `mod_rate` is the dot's position across the pad and `mod_depth`
///   its height. Like VoiceMeeter's, the dot rests at the bottom middle. Along the bottom edge
///   it is a fixed comb, higher up a chorus, with feedback on the left half and a fast, tiny
///   wobble on the right (the map is `dsp::intellipan::mod_params`).
///
/// Every panel acts all the time: which one is on show is only a view (`ChannelViewState`).
/// Neutral (the rest position of every pad) is a bit-exact bypass in the mixer.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Intellipan {
    /// Tilt of the tone: -1 = darker (Lo), 0 = untouched, +1 = brighter (Hi).
    pub bright: f32,
    /// Amount of echo, 0 = none ..= 1.
    pub echo: f32,
    /// Across the modulation pad: 0 = left edge, 0.5 = middle (rest), 1 = right edge.
    // ? The name is from the first design, where this axis was only the speed. It is kept so
    // ? profiles saved since then still load; in VoiceMeeter's terms it is `fx_x + 0.5`.
    pub mod_rate: f32,
    /// Up the modulation pad: 0 = bottom edge (rest when `mod_rate` is 0.5), 1 = top. VoiceMeeter's
    /// `fx_y`.
    pub mod_depth: f32,
    /// How much of the bass boost on the right half of the Modulation pad is in, as a multiple of
    /// the built-in amount: 1 = as built (the default), 0 = none, up to `MOD_BASS_MAX`.
    // ? The pad moves it back to 1 whenever the dot moves, so it is a per-position fine tune
    // ? (right-click the pad), not a second setting to remember. A profile saved before this
    // ? field existed loads as 1.
    #[serde(default = "mod_bass_default")]
    pub mod_bass: f32,
    /// Where that bass boost ends: the corner (Hz) of the low-pass the boost goes through. Lower
    /// puts the boost, and so the wobble you hear in it, on lower tones. Moves back to
    /// `MOD_BASS_HZ` with the dot, like `mod_bass`.
    #[serde(default = "mod_bass_hz_default")]
    pub mod_bass_hz: f32,
}

/// The largest `Intellipan::mod_bass`.
pub const MOD_BASS_MAX: f32 = 4.0;
/// The range of `Intellipan::mod_bass_hz`, and what it is when nobody tuned it.
pub const MOD_BASS_HZ_MIN: f32 = 60.0;
pub const MOD_BASS_HZ_MAX: f32 = 4_000.0;
pub const MOD_BASS_HZ: f32 = 1_000.0;

pub const fn mod_bass_hz_default() -> f32 {
    MOD_BASS_HZ
}

/// `Intellipan::mod_bass` when nobody tuned it.
pub const fn mod_bass_default() -> f32 {
    1.0
}

impl Default for Intellipan {
    fn default() -> Self {
        Self::NEUTRAL
    }
}

impl Intellipan {
    // ? The across position rests in the middle so the Modulation pad's dot starts at the bottom
    // ? middle, like VoiceMeeter's.
    pub const NEUTRAL: Self = Self {
        bright: 0.0,
        echo: 0.0,
        mod_rate: 0.5,
        mod_depth: 0.0,
        mod_bass: 1.0,
        mod_bass_hz: MOD_BASS_HZ,
    };

    /// Nothing is audible: the mixer skips the whole stage.
    pub fn is_neutral(&self) -> bool {
        // ? Off the middle at the bottom is audible (a fixed comb), so the across position counts.
        self.bright == 0.0 && self.echo == 0.0 && self.mod_depth == 0.0 && self.mod_rate == 0.5
    }

    /// `None` when a value is not a number; otherwise every value clamped into its range.
    pub fn sanitized(&self) -> Option<Self> {
        let ok = |v: f32, lo: f32, hi: f32| v.is_finite().then(|| v.clamp(lo, hi));
        Some(Self {
            bright: ok(self.bright, -1.0, 1.0)?,
            echo: ok(self.echo, 0.0, 1.0)?,
            mod_rate: ok(self.mod_rate, 0.0, 1.0)?,
            mod_depth: ok(self.mod_depth, 0.0, 1.0)?,
            mod_bass: ok(self.mod_bass, 0.0, MOD_BASS_MAX)?,
            mod_bass_hz: ok(self.mod_bass_hz, MOD_BASS_HZ_MIN, MOD_BASS_HZ_MAX)?,
        })
    }
}
// !SECTION: IntelliPan

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct BusConfig {
    pub label: FixedStr<24>,
    pub sink: SinkEndpoint,
    pub channels: u8,
    pub gain_db: f32,
    pub mute: bool,
    #[serde(with = "eq::serde_bands")]
    pub eq: [EqBand; EQ_BANDS],
    /// The Bass, Mid and Treble knobs; while they are audible they replace `eq`.
    #[serde(default = "eq::default_tone")]
    pub tone: [EqBand; TONE_BANDS],
    /// Master switch of the equaliser (see `StripDsp::eq_on`).
    #[serde(default = "eq_on")]
    pub eq_on: bool,
    /// The Mono button (see `ChannelMode`).
    #[serde(default)]
    pub mode: ChannelMode,
    pub record: bool,
}
// ? UI-only state (collapsed/expanded, card order) lives in app-core's UiLayout, not here.
// !SECTION: Mixer parameters

// SECTION: RT commands (control plane -> RT mixer)
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct StripId(pub u8);
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct BusId(pub u8);
/// Index into the engine's PRE-ALLOCATED pool of port ring buffers.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PortSlot(pub u8);

/// Which clock a strip's input ring runs on (PLAN.md §5.1).
/// ? Chosen by the control plane, which knows where the audio comes from: the device that
/// ? clocks the mixer is `Master`; every other device and every LAN stream is `External`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum ClockDomain {
    /// Same clock as the mixer: the ring is read directly (no resampler).
    #[default]
    Master,
    /// Another clock: read through the drift resampler, steering the ring's fill level
    /// to `target_ms`.
    /// ? For a LAN stream use `NetworkBufferPreset::effective_target_ms(packet_ms)`.
    External { target_ms: f32 },
}

/// Which channel the spectrum analyzer listens to (post-EQ, mixed to mono).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AnalyzerSource {
    #[default]
    Off,
    Strip(StripId),
    Bus(BusId),
}

/// !! Must stay `Copy` and small: popping/dropping on the RT thread may never free().
/// ? Device names, sockets, configs never travel here — the control plane opens
/// ? devices on its own thread, wires them to a PortSlot, then sends `Attach*`.
#[derive(Clone, Copy, Debug)]
pub enum EngineCommand {
    SetStripGain {
        strip: StripId,
        gain_db: f32,
    },
    SetStripPan {
        strip: StripId,
        pan: f32,
    },
    SetStripMute {
        strip: StripId,
        mute: bool,
    },
    SetStripSolo {
        strip: StripId,
        solo: bool,
    },
    /// Position-pad distance, 0 (bit-exact bypass) ..= 1 (far: quieter and duller).
    SetStripDepth {
        strip: StripId,
        depth: f32,
    },
    /// The Voice and Modulation IntelliPan panels (16 bytes; all zero = bit-exact bypass).
    SetStripFx {
        strip: StripId,
        fx: Intellipan,
    },
    SetStripGate {
        strip: StripId,
        gate: Gate,
    },
    SetStripComp {
        strip: StripId,
        comp: Compressor,
    },
    /// Peak limiter after the fader (`LIMIT_OFF_DB` or more = off).
    SetStripLimit {
        strip: StripId,
        limit_db: f32,
    },
    /// One EQ slot (`band < EQ_BANDS`). The mixer glides to the new values.
    SetStripEqBand {
        strip: StripId,
        band: u8,
        params: EqBand,
    },
    SetRouteSend {
        strip: StripId,
        bus: BusId,
        send: RouteSend,
    },
    SetBusGain {
        bus: BusId,
        gain_db: f32,
    },
    SetBusMute {
        bus: BusId,
        mute: bool,
    },
    /// The Mono button of a strip.
    SetStripMode {
        strip: StripId,
        mode: ChannelMode,
    },
    /// The Mono button of a bus.
    SetBusMode {
        bus: BusId,
        mode: ChannelMode,
    },
    /// One EQ slot of a bus (`band < EQ_BANDS`).
    SetBusEqBand {
        bus: BusId,
        band: u8,
        params: EqBand,
    },
    SetBusRecord {
        bus: BusId,
        enabled: bool,
    },
    AttachStripInput {
        strip: StripId,
        slot: PortSlot,
        channels: u8,
    },
    DetachStripInput {
        strip: StripId,
    },
    /// Switch a strip between the master clock and an external one. Resets the strip's
    /// resampler and drift controller; takes effect on the next block.
    SetStripClock {
        strip: StripId,
        clock: ClockDomain,
    },
    /// Move the jitter target of a strip that is already on an external clock. Unlike
    /// `SetStripClock` it does not reset the resampler or the learned drift, so a stream keeps
    /// playing while the adaptive mode (N3) follows the network. Ignored on the master clock.
    SetStripTarget {
        strip: StripId,
        target_ms: f32,
    },
    AttachBusOutput {
        bus: BusId,
        slot: PortSlot,
        channels: u8,
    },
    DetachBusOutput {
        bus: BusId,
    },
    /// Copy `bus` into a tap ring as `channels` interleaved channels. Independent of the bus's
    /// device output, and several taps may source one bus. Send it again for the same slot to
    /// move the tap to another bus.
    AttachBusTap {
        bus: BusId,
        slot: PortSlot,
        channels: u8,
    },
    DetachBusTap {
        slot: PortSlot,
    },
    /// Choose what feeds the analyzer ring and the live EQ band gains.
    SetAnalyzer {
        source: AnalyzerSource,
    },
}
// !SECTION: RT commands (control plane -> RT mixer)

// SECTION: Lock-free telemetry (RT/net -> UI)
#[inline]
pub fn store_f32(cell: &AtomicU32, v: f32) {
    cell.store(v.to_bits(), Ordering::Relaxed);
}
#[inline]
pub fn load_f32(cell: &AtomicU32) -> f32 {
    f32::from_bits(cell.load(Ordering::Relaxed))
}

pub struct MeterAtomics {
    pub peak_db: [AtomicU32; MAX_CHANNELS],
    pub rms_db: [AtomicU32; MAX_CHANNELS],
    pub clipping: AtomicBool,
}

impl Default for MeterAtomics {
    fn default() -> Self {
        let floor = (-120.0_f32).to_bits();
        Self {
            peak_db: core::array::from_fn(|_| AtomicU32::new(floor)),
            rms_db: core::array::from_fn(|_| AtomicU32::new(floor)),
            clipping: AtomicBool::new(false),
        }
    }
}

pub struct LanRxAtomics {
    pub buffer_ms: AtomicU32,    // f32: current jitter-buffer depth
    pub target_ms: AtomicU32,    // f32
    pub drift_ppm: AtomicU32,    // f32: resampler correction in ppm
    pub packets_lost: AtomicU32, // frame_counter gaps
    pub packets_late: AtomicU32, // arrived after their play-out slot
    pub underruns: AtomicU32,
    pub last_packet_ms_ago: AtomicU32,
}

impl Default for LanRxAtomics {
    fn default() -> Self {
        Self {
            buffer_ms: AtomicU32::new(0.0_f32.to_bits()),
            target_ms: AtomicU32::new(0.0_f32.to_bits()),
            drift_ppm: AtomicU32::new(0.0_f32.to_bits()),
            packets_lost: AtomicU32::new(0),
            packets_late: AtomicU32::new(0),
            underruns: AtomicU32::new(0),
            last_packet_ms_ago: AtomicU32::new(u32::MAX),
        }
    }
}

/// Shared as `Arc<Telemetry>`.
pub struct Telemetry {
    pub strips: [MeterAtomics; MAX_STRIPS],
    pub buses: [MeterAtomics; MAX_BUSES],
    pub lan_rx: [LanRxAtomics; MAX_LAN_STREAMS],
    pub any_audio_active: AtomicBool,
    pub rt_load_permille: AtomicU32, // mixer time / block time * 1000
    pub rt_overruns: AtomicU32,
    /// f32: the gain each EQ slot of the analyzed channel is applying right now (static gain plus
    /// the dynamic part). 0 for disabled slots, cuts, notches, and while the analyzer is off.
    pub analyzer_gain_db: [AtomicU32; EQ_BANDS],
}

impl Default for Telemetry {
    fn default() -> Self {
        Self {
            strips: core::array::from_fn(|_| MeterAtomics::default()),
            buses: core::array::from_fn(|_| MeterAtomics::default()),
            lan_rx: core::array::from_fn(|_| LanRxAtomics::default()),
            any_audio_active: AtomicBool::new(false),
            rt_load_permille: AtomicU32::new(0),
            rt_overruns: AtomicU32::new(0),
            analyzer_gain_db: core::array::from_fn(|_| AtomicU32::new(0.0_f32.to_bits())),
        }
    }
}
// !SECTION: Lock-free telemetry (RT/net -> UI)

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_copy_send<T: Copy + Send + 'static>() {}

    #[test]
    fn command_is_small_and_copy() {
        assert_copy_send::<EngineCommand>();
        let sz = core::mem::size_of::<EngineCommand>();
        println!("EngineCommand = {sz} bytes");
        assert!(sz <= 128);
    }

    #[test]
    fn intellipan_is_neutral_by_default_and_clamps_what_it_is_given() {
        assert!(Intellipan::default().is_neutral());
        // Off the middle along the bottom is a fixed comb: heard, so not neutral.
        assert!(
            !Intellipan {
                mod_rate: 1.0,
                ..Intellipan::NEUTRAL
            }
            .is_neutral()
        );
        assert!(
            !Intellipan {
                mod_depth: 0.01,
                ..Intellipan::NEUTRAL
            }
            .is_neutral()
        );
        assert!(
            !Intellipan {
                echo: 0.01,
                ..Intellipan::NEUTRAL
            }
            .is_neutral()
        );
        let wild = Intellipan {
            bright: -9.0,
            echo: 4.0,
            mod_rate: -1.0,
            mod_depth: 0.5,
            mod_bass: 9.0,
            mod_bass_hz: 1.0,
        };
        let fixed = wild.sanitized().unwrap();
        assert_eq!((fixed.bright, fixed.echo, fixed.mod_rate), (-1.0, 1.0, 0.0));
        assert_eq!(fixed.mod_depth, 0.5);
        assert_eq!(fixed.mod_bass, MOD_BASS_MAX);
        assert_eq!(fixed.mod_bass_hz, MOD_BASS_HZ_MIN);
        for bad in [f32::NAN, f32::INFINITY] {
            assert!(Intellipan { echo: bad, ..wild }.sanitized().is_none());
            assert!(
                Intellipan {
                    bright: bad,
                    ..wild
                }
                .sanitized()
                .is_none()
            );
        }
    }

    #[test]
    fn analyzer_source_roundtrips_and_defaults_to_off() {
        assert_eq!(AnalyzerSource::default(), AnalyzerSource::Off);
        for source in [
            AnalyzerSource::Off,
            AnalyzerSource::Strip(StripId(3)),
            AnalyzerSource::Bus(BusId(15)),
        ] {
            let p = postcard::to_stdvec(&source).unwrap();
            assert_eq!(postcard::from_bytes::<AnalyzerSource>(&p).unwrap(), source);
            let j = serde_json::to_string(&source).unwrap();
            assert_eq!(serde_json::from_str::<AnalyzerSource>(&j).unwrap(), source);
        }
    }

    #[test]
    fn strip_config_written_before_depth_existed_still_loads() {
        let strip = StripConfig {
            label: FixedStr::from_str_trunc("Mic"),
            source: SourceEndpoint::Unassigned,
            channels: 1,
            gain_db: -4.0,
            pan: 0.25,
            depth: 0.5,
            fx: Intellipan {
                bright: -0.5,
                echo: 0.25,
                mod_rate: 0.75,
                mod_depth: 0.5,
                mod_bass: 1.5,
                mod_bass_hz: 300.0,
            },
            mute: false,
            solo: false,
            mode: ChannelMode::Stereo,
            dsp: StripDsp::default(),
            sends: [RouteSend::default(); MAX_BUSES],
        };
        let t = toml::to_string(&strip).unwrap();
        assert_eq!(toml::from_str::<StripConfig>(&t).unwrap(), strip, "{t}");
        let old: String = t
            .lines()
            .filter(|l| !l.starts_with("depth"))
            .collect::<Vec<_>>()
            .join("\n");
        assert_ne!(old, t);
        let loaded = toml::from_str::<StripConfig>(&old).unwrap();
        assert_eq!(loaded.depth, 0.0);
        assert_eq!(loaded.pan, 0.25);
        let p = postcard::to_stdvec(&strip).unwrap();
        assert_eq!(postcard::from_bytes::<StripConfig>(&p).unwrap(), strip);
    }

    #[test]
    fn clock_domain_roundtrips_and_defaults_to_master() {
        #[derive(Serialize, Deserialize, PartialEq, Debug)]
        struct Cfg {
            clock: ClockDomain,
        }
        assert_eq!(ClockDomain::default(), ClockDomain::Master);
        for clock in [
            ClockDomain::Master,
            ClockDomain::External { target_ms: 12.5 },
        ] {
            let c = Cfg { clock };
            let t = toml::to_string(&c).unwrap();
            assert_eq!(toml::from_str::<Cfg>(&t).unwrap(), c, "{t}");
            let j = serde_json::to_string(&c).unwrap();
            assert_eq!(serde_json::from_str::<Cfg>(&j).unwrap(), c, "{j}");
        }
    }

    #[test]
    fn header_roundtrip() {
        let h = VbanAudioHeader {
            sample_rate: 48_000,
            frames: 128,
            channels: 2,
            data_type: VbanDataType::Int16,
            codec: VbanCodec::Pcm,
            stream_name: FixedStr::from_str_trunc("Stream1"),
            frame_counter: 0xDEAD_BEEF,
        };
        let mut buf = [0u8; VBAN_HEADER_SIZE];
        h.encode(&mut buf).unwrap();
        assert_eq!(&buf[0..4], b"VBAN");
        assert_eq!(buf[4], 3); // 48 kHz index, audio sub-protocol
        assert_eq!(buf[5], 127);
        assert_eq!(buf[7], 0x01);
        assert_eq!(VbanAudioHeader::decode(&buf).unwrap(), h);
    }

    #[test]
    fn rejects_non_audio() {
        let mut buf = [0u8; VBAN_HEADER_SIZE];
        buf[0..4].copy_from_slice(b"VBAN");
        buf[4] = 0x60; // service
        assert_eq!(
            VbanAudioHeader::decode(&buf),
            Err(VbanParseError::NotAudio(Some(VbanSubProtocol::Service)))
        );
    }

    #[test]
    fn packet_capacity() {
        assert_eq!(vban_max_frames(2, 2), 256); // stereo int16
        assert_eq!(vban_max_frames(2, 4), 179); // stereo f32
        assert_eq!(vban_max_frames(8, 2), 89); // 8ch int16 (VoiceMeeter bus)
        assert_eq!(vban_max_frames(8, 4), 44); // 8ch f32
    }

    #[test]
    fn utf8_safe_truncation() {
        assert_eq!(FixedStr::<3>::from_str_trunc("éé").as_str(), "é");
        assert_eq!(FixedStr::<16>::from_wire(b"Mic\0\0garbage").as_str(), "Mic");
    }

    #[test]
    fn config_roundtrips_toml_and_json() {
        #[derive(Serialize, Deserialize, PartialEq, Debug)]
        struct Cfg {
            tx: LanTxConfig,
        }
        let c = Cfg {
            tx: LanTxConfig::default(),
        };
        let t = toml::to_string(&c).unwrap();
        println!("{t}");
        assert_eq!(toml::from_str::<Cfg>(&t).unwrap(), c);
        let j = serde_json::to_string(&c).unwrap();
        assert_eq!(serde_json::from_str::<Cfg>(&j).unwrap(), c);
    }

    #[test]
    fn tx_config_written_before_duplicate_existed_still_loads() {
        #[derive(Serialize, Deserialize, PartialEq, Debug)]
        struct Cfg {
            tx: LanTxConfig,
        }
        let mut c = Cfg {
            tx: LanTxConfig::default(),
        };
        c.tx.duplicate = true;
        let t = toml::to_string(&c).unwrap();
        assert!(t.contains("duplicate = true"), "{t}");
        assert_eq!(toml::from_str::<Cfg>(&t).unwrap(), c);

        // A profile saved by S1/S2 has no `duplicate` key at all.
        let old: String = t
            .lines()
            .filter(|l| !l.contains("duplicate"))
            .collect::<Vec<_>>()
            .join("\n");
        let loaded = toml::from_str::<Cfg>(&old).unwrap();
        assert!(!loaded.tx.duplicate);
        assert_eq!(loaded.tx.dscp, c.tx.dscp);
    }
}
