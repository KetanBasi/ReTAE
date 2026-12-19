//! What the UI knows about the daemon, and the rules for keeping it current.
//!
//! The UI never owns audio state. It holds the newest `StateSnapshot` / `MeterSnapshot` the daemon
//! sent and replaces them wholesale. The one thing it does locally is *optimistic* application of
//! a command, so a dragged fader follows the mouse instead of waiting for a round trip.

use crate::link::{Job, Link, Reply};
use app_core::types::{
    BusState, Command, MeterLevels, MeterSnapshot, Spectrum, StateSnapshot, StripState,
};
use audio_types::{AnalyzerSource, EQ_BANDS, FixedStr, MAX_BUSES, MAX_CHANNELS, MAX_STRIPS};
use platform_io::{AppInfo, DeviceInfo};

/// Snapshots are pulled at least this often (seconds); peers, RTT and link states change slowly.
pub const SNAPSHOT_EVERY_S: f64 = 0.5;
/// After a command, the next snapshot is allowed this soon, so a burst of drag events costs one.
pub const SNAPSHOT_AFTER_COMMAND_S: f64 = 0.1;
/// Meters are pulled at most this often (seconds): 30 Hz.
pub const METERS_EVERY_S: f64 = 1.0 / 30.0;
/// The spectrum is pulled at most this often (seconds): 30 Hz, and only while it is on screen.
pub const SPECTRUM_EVERY_S: f64 = 1.0 / 30.0;
/// How fast the drawn spectrum falls after the sound has gone, so it does not flicker.
pub const SPECTRUM_FALL_DB_PER_S: f32 = 36.0;
/// The spectrum's peak trace stays this long, then falls this fast.
pub const PEAK_HOLD_S: f32 = 0.8;
pub const PEAK_FALL_DB_PER_S: f32 = 18.0;
/// Eco graphics ask for the spectrum less often (seconds): 12 Hz.
pub const SPECTRUM_EVERY_ECO_S: f64 = 1.0 / 12.0;
/// How long a message in the status line stays.
pub const NOTICE_S: f64 = 6.0;

#[derive(Clone, Debug, PartialEq)]
pub enum Conn {
    /// Nothing answered yet.
    Connecting,
    Up,
    Down(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Notice {
    pub text: String,
    pub until_s: f64,
}

// SECTION: Optimistic application
/// Apply `cmd` to a snapshot the way the daemon will. Only the commands whose result is certain
/// are applied; opening a device or a socket (`StripSource`, `BusSink`, profiles...) is left to the
/// next snapshot because it can fail.
// ? Also used by the test daemon, so the fake and the UI cannot drift apart.
pub fn apply_command(s: &mut StateSnapshot, cmd: &Command) {
    // ? Plain functions, not closures: a closure cannot say "the result borrows from my argument".
    fn strip(s: &mut StateSnapshot, i: u8) -> Option<&mut StripState> {
        s.strips.get_mut(usize::from(i))
    }
    fn bus(s: &mut StateSnapshot, i: u8) -> Option<&mut BusState> {
        s.buses.get_mut(usize::from(i))
    }
    match cmd {
        // ? Only when the daemon will accept it (the same rule), so a refused reset is not shown.
        Command::ResetStrip { strip: i } => {
            if s.strip_deletable(usize::from(*i)) {
                if let Some(x) = strip(s, *i) {
                    x.config = app_core::profile::default_strip(usize::from(*i));
                }
            }
        }
        Command::ResetBus { bus: b } => {
            if s.bus_deletable(usize::from(*b)) {
                if let Some(x) = bus(s, *b) {
                    x.config = app_core::profile::default_bus(usize::from(*b));
                    x.recording = None;
                }
            }
        }
        Command::StripGain { strip: i, gain_db } => {
            if let Some(x) = strip(s, *i) {
                x.config.gain_db = *gain_db;
            }
        }
        Command::StripPan { strip: i, pan } => {
            if let Some(x) = strip(s, *i) {
                x.config.pan = *pan;
            }
        }
        Command::StripDepth { strip: i, depth } => {
            if let Some(x) = strip(s, *i) {
                x.config.depth = *depth;
            }
        }
        Command::StripFx { strip: i, fx } => {
            if let Some(x) = strip(s, *i) {
                x.config.fx = *fx;
            }
        }
        Command::StripMute { strip: i, mute } => {
            if let Some(x) = strip(s, *i) {
                x.config.mute = *mute;
            }
        }
        Command::StripSolo { strip: i, solo } => {
            if let Some(x) = strip(s, *i) {
                x.config.solo = *solo;
            }
        }
        Command::StripMode { strip: i, mode } => {
            if let Some(x) = strip(s, *i) {
                x.config.mode = *mode;
            }
        }
        Command::BusMode { bus: b, mode } => {
            if let Some(x) = bus(s, *b) {
                x.config.mode = *mode;
            }
        }
        Command::StripLabel { strip: i, label } => {
            if let Some(x) = strip(s, *i) {
                x.config.label = FixedStr::from_str_trunc(label);
            }
        }
        Command::StripDsp { strip: i, dsp } => {
            if let Some(x) = strip(s, *i) {
                x.config.dsp = *dsp;
            }
        }
        Command::Route {
            strip: i,
            bus: b,
            send,
        } => {
            if let Some(x) = strip(s, *i) {
                if let Some(slot) = x.config.sends.get_mut(usize::from(*b)) {
                    *slot = *send;
                }
            }
        }
        Command::BusGain { bus: b, gain_db } => {
            if let Some(x) = bus(s, *b) {
                x.config.gain_db = *gain_db;
            }
        }
        Command::BusMute { bus: b, mute } => {
            if let Some(x) = bus(s, *b) {
                x.config.mute = *mute;
            }
        }
        Command::BusLabel { bus: b, label } => {
            if let Some(x) = bus(s, *b) {
                x.config.label = FixedStr::from_str_trunc(label);
            }
        }
        Command::BusEq { bus: b, eq, tone } => {
            if let Some(x) = bus(s, *b) {
                x.config.eq = *eq;
                x.config.tone = *tone;
            }
        }
        Command::BusEqOn { bus: b, on } => {
            if let Some(x) = bus(s, *b) {
                x.config.eq_on = *on;
            }
        }
        Command::BusRecord { bus: b, enabled } => {
            if let Some(x) = bus(s, *b) {
                x.config.record = *enabled;
            }
        }
        // ? Only the row's *settings*: the daemon keeps them even when it cannot start the row.
        // ? Whether it runs (`link`) is still the daemon's answer. Without this, a second edit made
        // ? before the next snapshot would be built on the old row and undo the first one.
        Command::SetIncoming { index, stream } => {
            let storable = stream.is_none_or(|x| {
                usize::from(x.strip) < MAX_STRIPS
                    && (1..=MAX_CHANNELS).contains(&usize::from(x.channels))
            });
            if let Some(row) = s.incoming.get_mut(usize::from(*index)) {
                if storable {
                    row.stream = *stream;
                }
            }
        }
        Command::SetOutgoing { index, stream } => {
            let storable = stream.is_none_or(|x| usize::from(x.bus) < MAX_BUSES);
            if let Some(row) = s.outgoing.get_mut(usize::from(*index)) {
                if storable {
                    row.stream = *stream;
                }
            }
        }
        Command::Beacon { on } => s.beacon = *on,
        Command::Ui(layout) => s.ui = layout.clone().sanitized(),
        Command::StripSource { .. }
        | Command::BusSink { .. }
        | Command::RxPolicy { .. }
        | Command::Ping { .. }
        | Command::PeerText { .. }
        | Command::SaveProfile { .. }
        | Command::LoadProfile { .. }
        | Command::DeleteProfile { .. } => {}
    }
}
// !SECTION: Optimistic application

// SECTION: Peak hold
/// Per-channel peak markers that stay for a moment, then fall, and the clip lights.
#[derive(Clone, Debug, Default)]
pub struct PeakHold {
    /// `[channel] = (dB, time it was set)`
    held: Vec<[(f32, f64); 8]>,
    /// When each clip light goes out.
    clip_until: Vec<f64>,
    now_s: f64,
}

impl PeakHold {
    pub const HOLD_S: f64 = 1.5;
    pub const FALL_DB_PER_S: f32 = 24.0;
    pub const FLOOR_DB: f32 = -120.0;
    /// A clip light stays on this long after the last clipped reading.
    // ? The daemon clears its clip flag as soon as it is read, so one 30 Hz reading would only
    // ? flash for 33 ms. The UI has to remember it.
    pub const CLIP_S: f64 = 2.0;

    /// Whether the clip light of entry `index` is on, as of the newest readings.
    pub fn clipped(&self, index: usize) -> bool {
        self.clip_until.get(index).is_some_and(|&t| t > self.now_s)
    }

    pub fn update(&mut self, now_s: f64, levels: &[MeterLevels]) {
        self.now_s = now_s;
        self.clip_until.resize(levels.len(), f64::NEG_INFINITY);
        for (until, lv) in self.clip_until.iter_mut().zip(levels) {
            if lv.clipping {
                *until = now_s + Self::CLIP_S;
            }
        }
        self.held.resize(levels.len(), [(Self::FLOOR_DB, now_s); 8]);
        for (held, lv) in self.held.iter_mut().zip(levels) {
            for (h, &peak) in held.iter_mut().zip(&lv.peak_db) {
                let age = now_s - h.1;
                let current = if age <= Self::HOLD_S {
                    h.0
                } else {
                    (h.0 - Self::FALL_DB_PER_S * (age - Self::HOLD_S) as f32).max(Self::FLOOR_DB)
                };
                if peak >= current {
                    *h = (peak, now_s);
                } else if age > Self::HOLD_S {
                    // ? Store the fallen value, restarting the clock at "now minus the hold", so
                    // ? the next call continues the fall instead of restarting it.
                    *h = (current, now_s - Self::HOLD_S);
                }
            }
        }
    }

    /// The marker to draw for `channel` of entry `index`, in dB.
    pub fn db(&self, index: usize, channel: usize) -> Option<f32> {
        self.held
            .get(index)
            .and_then(|c| c.get(channel))
            .map(|&(db, _)| db)
            .filter(|&db| db > Self::FLOOR_DB)
    }
}
// !SECTION: Peak hold

// SECTION: Spectrum
/// What the equaliser graph draws behind its curves.
#[derive(Clone, Debug, PartialEq)]
pub struct SpectrumView {
    pub source: AnalyzerSource,
    /// Levels in dBFS, with the fall smoothed.
    pub bins_db: Vec<f32>,
    /// The highest recent level of each bin: held for a moment, then falling slowly.
    pub peaks_db: Vec<f32>,
    /// Seconds since each peak was set.
    peak_age_s: Vec<f32>,
    /// The gain each EQ slot applies right now.
    pub band_gain_db: [f32; EQ_BANDS],
    at_s: f64,
}

impl SpectrumView {
    /// A new reading: rises show at once, falls are limited.
    fn next(previous: Option<&Self>, s: Spectrum, now_s: f64) -> Self {
        let mut bins_db = s.bins_db;
        let mut peaks_db = bins_db.clone();
        let mut peak_age_s = vec![0.0; bins_db.len()];
        if let Some(p) = previous.filter(|p| p.bins_db.len() == bins_db.len()) {
            let dt = (now_s - p.at_s).max(0.0) as f32;
            let fall = SPECTRUM_FALL_DB_PER_S * dt;
            for (new, old) in bins_db.iter_mut().zip(&p.bins_db) {
                *new = new.max(old - fall);
            }
            for i in 0..bins_db.len() {
                if bins_db[i] >= p.peaks_db[i] {
                    // A new peak.
                    (peaks_db[i], peak_age_s[i]) = (bins_db[i], 0.0);
                } else {
                    let age = p.peak_age_s[i] + dt;
                    let held = age < PEAK_HOLD_S;
                    peak_age_s[i] = age;
                    peaks_db[i] = if held {
                        p.peaks_db[i]
                    } else {
                        (p.peaks_db[i] - PEAK_FALL_DB_PER_S * dt).max(bins_db[i])
                    };
                }
            }
        }
        Self {
            source: s.source,
            bins_db,
            peaks_db,
            peak_age_s,
            band_gain_db: s.band_gain_db,
            at_s: now_s,
        }
    }
}
// !SECTION: Spectrum

pub struct Model {
    link: Link,
    pub conn: Conn,
    pub snapshot: Option<StateSnapshot>,
    pub meters: Option<MeterSnapshot>,
    pub devices: Vec<DeviceInfo>,
    pub apps: Vec<AppInfo>,
    pub notice: Option<Notice>,
    pub strip_hold: PeakHold,
    pub bus_hold: PeakHold,
    /// The spectrum of the channel on screen, if the equaliser is.
    pub spectrum: Option<SpectrumView>,
    spectrum_wanted: Option<AnalyzerSource>,
    spectrum_in_flight: bool,
    last_spectrum_s: f64,
    /// How often the spectrum is asked for while it is on screen.
    spectrum_every_s: f64,
    /// Count of commands sent on this connection. A snapshot requested before a command and
    /// delivered after it is *older* than the optimistic state, and is dropped.
    generation: u64,
    meters_in_flight: bool,
    snapshot_in_flight: bool,
    snapshot_due: bool,
    last_snapshot_s: f64,
    last_meters_s: f64,
}

impl Model {
    pub fn new(link: Link) -> Self {
        Self {
            link,
            conn: Conn::Connecting,
            snapshot: None,
            meters: None,
            devices: Vec::new(),
            apps: Vec::new(),
            notice: None,
            strip_hold: PeakHold::default(),
            bus_hold: PeakHold::default(),
            spectrum: None,
            spectrum_wanted: None,
            spectrum_in_flight: false,
            last_spectrum_s: f64::NEG_INFINITY,
            spectrum_every_s: SPECTRUM_EVERY_S,
            generation: 0,
            meters_in_flight: false,
            snapshot_in_flight: false,
            snapshot_due: false,
            last_snapshot_s: f64::NEG_INFINITY,
            last_meters_s: f64::NEG_INFINITY,
        }
    }

    /// Called once per frame: take in what arrived, then ask for what is due.
    pub fn pump(&mut self, now_s: f64) {
        for reply in self.link.drain() {
            self.apply(reply, now_s);
        }
        // ? About 30 Hz is plenty for meters (ControlApi::meters says so), even when the window
        // ? draws at 60 fps; the extra frames just redraw the same levels.
        if !self.meters_in_flight && now_s - self.last_meters_s >= METERS_EVERY_S {
            self.meters_in_flight = true;
            self.last_meters_s = now_s;
            self.link.send(Job::Meters);
        }
        let age = now_s - self.last_snapshot_s;
        let due = age >= SNAPSHOT_EVERY_S || (self.snapshot_due && age >= SNAPSHOT_AFTER_COMMAND_S);
        if due && !self.snapshot_in_flight {
            self.snapshot_in_flight = true;
            self.snapshot_due = false;
            self.last_snapshot_s = now_s;
            self.link.send(Job::Snapshot {
                generation: self.generation,
            });
        }
        if self.notice.as_ref().is_some_and(|n| now_s >= n.until_s) {
            self.notice = None;
        }
    }

    /// Eco graphics read the spectrum at 12 Hz instead of 30 Hz: the graph is simpler, and every
    /// reading costs a round trip to the daemon.
    pub fn set_spectrum_eco(&mut self, eco: bool) {
        self.spectrum_every_s = if eco {
            SPECTRUM_EVERY_ECO_S
        } else {
            SPECTRUM_EVERY_S
        };
    }

    /// Called after each frame with the channel whose spectrum is on screen (`None` when the
    /// equaliser is closed, covered or the window minimized), and asks for it when it is due.
    // ? Polling happens only from frames the governor already wanted: it never asks for one.
    // ? The daemon switches its analyzer off by itself when the requests stop.
    pub fn poll_spectrum(&mut self, wanted: Option<AnalyzerSource>, now_s: f64) {
        if wanted != self.spectrum_wanted {
            self.spectrum_wanted = wanted;
            self.spectrum = None;
            self.last_spectrum_s = f64::NEG_INFINITY;
        }
        let Some(source) = wanted else {
            return;
        };
        let early = now_s - self.last_spectrum_s < self.spectrum_every_s;
        if early || self.spectrum_in_flight || !matches!(self.conn, Conn::Up) {
            return;
        }
        self.spectrum_in_flight = true;
        self.last_spectrum_s = now_s;
        self.link.send(Job::Spectrum(source));
    }

    fn apply(&mut self, reply: Reply, now_s: f64) {
        match reply {
            Reply::Connected => {
                self.conn = Conn::Up;
                self.generation = 0;
                self.snapshot_in_flight = false;
            }
            Reply::Disconnected(why) => {
                self.conn = Conn::Down(why);
                self.meters_in_flight = false;
                self.snapshot_in_flight = false;
                self.spectrum_in_flight = false;
                self.spectrum = None;
            }
            Reply::Spectrum(s) => {
                self.spectrum_in_flight = false;
                // A late answer for a channel that is no longer shown is dropped.
                if self.spectrum_wanted == Some(s.source) {
                    self.spectrum = Some(SpectrumView::next(self.spectrum.as_ref(), *s, now_s));
                }
            }
            Reply::NoSpectrum => self.spectrum_in_flight = false,
            Reply::Snapshot {
                generation,
                snapshot,
            } => {
                self.snapshot_in_flight = false;
                if generation >= self.generation {
                    self.conn = Conn::Up;
                    self.snapshot = Some(*snapshot);
                }
            }
            Reply::Meters(m) => {
                self.meters_in_flight = false;
                self.conn = Conn::Up;
                self.strip_hold.update(now_s, &m.strips);
                self.bus_hold.update(now_s, &m.buses);
                self.meters = Some(*m);
            }
            Reply::Devices(d) => self.devices = d,
            Reply::Apps(a) => self.apps = a,
            Reply::Refused(e) => {
                self.say(format!("refused: {e}"), now_s);
                // ? The optimistic copy may now be wrong; fetch the truth.
                self.snapshot_due = true;
            }
        }
    }

    /// Send a command. Returns false (and says why in the status line) if there is no daemon.
    pub fn command(&mut self, cmd: Command, now_s: f64) -> bool {
        if !matches!(self.conn, Conn::Up) {
            self.say("not connected to the daemon".into(), now_s);
            return false;
        }
        if let Some(s) = &mut self.snapshot {
            apply_command(s, &cmd);
        }
        self.generation += 1;
        self.snapshot_due = true;
        self.link.send(Job::Command(cmd));
        true
    }

    /// Re-read the device and app lists (when a source picker opens).
    pub fn refresh_lists(&mut self) {
        self.link.send(Job::Devices);
        self.link.send(Job::Apps);
    }

    pub fn say(&mut self, text: String, now_s: f64) {
        self.notice = Some(Notice {
            text,
            until_s: now_s + NOTICE_S,
        });
    }

    pub fn any_audio_active(&self) -> bool {
        self.meters.as_ref().is_some_and(|m| m.any_audio_active)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::link::Session;
    use crate::testing::FakeDaemon;
    use std::sync::Arc;
    use std::time::Duration;

    fn model(fake: &Arc<FakeDaemon>) -> Model {
        let f = Arc::clone(fake);
        Model::new(Link::inline(Session::new(
            Box::new(move || f.connect()),
            Duration::ZERO,
        )))
    }

    fn settle(m: &mut Model, mut now: f64) -> f64 {
        for _ in 0..6 {
            m.pump(now);
            now += 0.2;
        }
        now
    }

    #[test]
    fn connects_and_fills_in_the_picture() {
        let fake = FakeDaemon::new();
        let mut m = model(&fake);
        assert_eq!(m.conn, Conn::Connecting);
        settle(&mut m, 0.0);
        assert_eq!(m.conn, Conn::Up);
        assert_eq!(m.snapshot.as_ref().unwrap().strips.len(), 16);
        assert!(m.meters.is_some());
        assert!(!m.devices.is_empty());
    }

    #[test]
    fn a_command_shows_at_once_and_reaches_the_daemon() {
        let fake = FakeDaemon::new();
        let mut m = model(&fake);
        let now = settle(&mut m, 0.0);
        assert!(m.command(
            Command::StripGain {
                strip: 2,
                gain_db: -6.0
            },
            now
        ));
        // Visible before any round trip.
        assert_eq!(m.snapshot.as_ref().unwrap().strips[2].config.gain_db, -6.0);
        assert_eq!(fake.commands().len(), 1);
        settle(&mut m, now);
        assert_eq!(m.snapshot.as_ref().unwrap().strips[2].config.gain_db, -6.0);
    }

    #[test]
    fn an_old_snapshot_does_not_undo_a_newer_command() {
        let fake = FakeDaemon::new();
        let mut m = model(&fake);
        let now = settle(&mut m, 0.0);
        // A snapshot reply from before the command arrives after it.
        m.apply(
            Reply::Snapshot {
                generation: 0,
                snapshot: Box::new(fake.snapshot_now()),
            },
            now,
        );
        m.command(
            Command::StripMute {
                strip: 0,
                mute: true,
            },
            now,
        );
        let stale = fake.snapshot_now_with(|s| s.strips[0].config.mute = false);
        m.apply(
            Reply::Snapshot {
                generation: 0,
                snapshot: Box::new(stale),
            },
            now,
        );
        assert!(m.snapshot.as_ref().unwrap().strips[0].config.mute);
    }

    #[test]
    fn a_refused_command_is_reported_and_the_truth_comes_back() {
        let fake = FakeDaemon::new();
        let mut m = model(&fake);
        let now = settle(&mut m, 0.0);
        fake.refuse_commands("no such strip");
        m.command(
            Command::StripMute {
                strip: 0,
                mute: true,
            },
            now,
        );
        settle(&mut m, now);
        assert!(m.notice.as_ref().unwrap().text.contains("no such strip"));
        assert!(
            !m.snapshot.as_ref().unwrap().strips[0].config.mute,
            "the optimistic change was undone by the next snapshot"
        );
    }

    #[test]
    fn without_a_daemon_commands_are_refused_politely() {
        let fake = FakeDaemon::new();
        fake.set_down(true);
        let mut m = model(&fake);
        let now = settle(&mut m, 0.0);
        assert!(matches!(m.conn, Conn::Down(_)));
        assert!(!m.command(Command::Beacon { on: true }, now));
        assert!(m.notice.is_some());
        assert!(fake.commands().is_empty());
        // The daemon appears: the model finds it by itself.
        fake.set_down(false);
        settle(&mut m, now);
        assert_eq!(m.conn, Conn::Up);
    }

    #[test]
    fn notices_expire() {
        let fake = FakeDaemon::new();
        let mut m = model(&fake);
        m.say("hello".into(), 10.0);
        m.pump(10.5);
        assert!(m.notice.is_some());
        m.pump(10.0 + NOTICE_S + 0.1);
        assert!(m.notice.is_none());
    }

    #[test]
    fn peak_hold_holds_then_falls_and_a_new_peak_wins() {
        let lv = |db: f32| MeterLevels {
            peak_db: [db; 8],
            rms_db: [db; 8],
            clipping: false,
        };
        let mut h = PeakHold::default();
        h.update(0.0, &[lv(-6.0)]);
        h.update(0.1, &[lv(-40.0)]);
        assert_eq!(h.db(0, 0), Some(-6.0), "held");
        h.update(PeakHold::HOLD_S + 0.5, &[lv(-90.0)]);
        let fallen = h.db(0, 0).unwrap();
        assert!(fallen < -6.0 && fallen > -40.0, "falling: {fallen}");
        h.update(3.0, &[lv(-3.0)]);
        assert_eq!(h.db(0, 0), Some(-3.0));
        // Silence for a long time reaches the floor and the marker disappears.
        h.update(10.0, &[lv(-120.0)]);
        h.update(20.0, &[lv(-120.0)]);
        assert_eq!(h.db(0, 0), None);
    }

    #[test]
    fn the_clip_light_stays_for_a_while_then_goes_out() {
        let lv = |clipping: bool| MeterLevels {
            peak_db: [-3.0; 8],
            rms_db: [-9.0; 8],
            clipping,
        };
        let mut h = PeakHold::default();
        h.update(0.0, &[lv(false), lv(true)]);
        assert!(!h.clipped(0) && h.clipped(1));
        h.update(1.5, &[lv(false), lv(false)]);
        assert!(h.clipped(1), "still lit after the flag was cleared");
        h.update(PeakHold::CLIP_S + 0.1, &[lv(false), lv(false)]);
        assert!(!h.clipped(1));
        assert!(!h.clipped(99));
    }

    #[test]
    fn the_spectrum_is_polled_at_most_30_times_a_second_and_only_while_wanted() {
        use audio_types::{BusId, StripId};
        let fake = FakeDaemon::new();
        let mut m = model(&fake);
        let mut now = settle(&mut m, 0.0);
        m.poll_spectrum(None, now);
        assert!(fake.spectrum_requests().is_empty());

        // One second of 60 fps frames.
        let strip = AnalyzerSource::Strip(StripId(2));
        for _ in 0..60 {
            now += 1.0 / 60.0;
            m.pump(now);
            m.poll_spectrum(Some(strip), now);
        }
        let asked = fake.spectrum_requests().len();
        assert!((15..=30).contains(&asked), "{asked}");
        assert_eq!(m.spectrum.as_ref().map(|s| s.source), Some(strip));

        // Another channel: the old picture is not shown for it.
        let bus = AnalyzerSource::Bus(BusId(0));
        m.poll_spectrum(Some(bus), now);
        assert!(m.spectrum.is_none());
        m.pump(now);
        assert_eq!(m.spectrum.as_ref().map(|s| s.source), Some(bus));

        // Closed: nothing more is asked.
        let before = fake.spectrum_requests().len();
        for _ in 0..10 {
            now += 0.1;
            m.pump(now);
            m.poll_spectrum(None, now);
        }
        assert_eq!(fake.spectrum_requests().len(), before);
        assert!(m.spectrum.is_none());
    }

    #[test]
    fn the_spectrum_rises_at_once_and_falls_gently() {
        let reading = |db: f32| Spectrum {
            source: AnalyzerSource::Off,
            bins_db: vec![db; 3],
            band_gain_db: [0.0; EQ_BANDS],
        };
        let loud = SpectrumView::next(None, reading(-10.0), 1.0);
        assert_eq!(loud.bins_db[0], -10.0);
        let quiet = SpectrumView::next(Some(&loud), reading(-90.0), 1.5);
        assert_eq!(quiet.bins_db[0], -10.0 - SPECTRUM_FALL_DB_PER_S * 0.5);
        let again = SpectrumView::next(Some(&quiet), reading(-6.0), 1.6);
        assert_eq!(again.bins_db[0], -6.0);
    }

    #[test]
    fn optimistic_apply_covers_the_simple_commands() {
        let fake = FakeDaemon::new();
        let mut s = fake.snapshot_now();
        apply_command(
            &mut s,
            &Command::Route {
                strip: 1,
                bus: 3,
                send: audio_types::RouteSend {
                    enabled: true,
                    gain_db: -3.0,
                    pre_fader: true,
                },
            },
        );
        assert!(s.strips[1].config.sends[3].enabled);
        apply_command(
            &mut s,
            &Command::BusLabel {
                bus: 0,
                label: "Speakers".into(),
            },
        );
        assert_eq!(s.buses[0].config.label.as_str(), "Speakers");
        // Out of range is ignored, never a panic.
        apply_command(
            &mut s,
            &Command::StripMute {
                strip: 200,
                mute: true,
            },
        );
    }
}
