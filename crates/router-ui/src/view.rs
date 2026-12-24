//! What every view draws from and writes to.
//!
//! A frame reads the newest snapshot (immutable) and *collects* what the user did into `Out`.
//! `app.rs` sends the collected commands after drawing. That keeps the borrow rules simple (the
//! views never hold the model mutably) and means one frame can never send half of a gesture.

use app_core::types::{
    Command, LanRxLevels, MeterLevels, MeterSnapshot, StateSnapshot, StripState,
};
use app_core::ui_state::{GraphicsSettings, LayoutMode, UiLayout};
use audio_types::{MAX_BUSES, MAX_STRIPS, NetworkBufferPreset, SinkEndpoint, SourceEndpoint};
use platform_io::{AppInfo, DeviceInfo};

use crate::eq_view::EqUi;
use crate::model::{PeakHold, SpectrumView};

/// Strip column width.
pub const STRIP_W: f32 = 150.0;
/// Collapsed pillar width: wide enough for the words "Mute" and "Solo".
pub const PILLAR_W: f32 = 42.0;
/// Below this window width the narrow layout applies (§9.7).
pub const NARROW_BELOW: f32 = 600.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Strip(u8),
    Bus(u8),
}

/// UI-only state that is not worth keeping in the daemon: which drawer is open, how many
/// strips are shown. (Collapsed/expanded and the layout *are* kept there, in `UiLayout`.)
#[derive(Clone, Debug)]
pub struct ViewState {
    pub strips_shown: usize,
    pub buses_shown: usize,
    /// A column that was just added by "+": the console scrolls to it once it is drawn.
    pub scroll_to: Option<Target>,
    /// Set once the first snapshot sized the two counts above.
    pub sized: bool,
    /// Narrow layout: a strip is a pillar unless it is in this list (§9.7).
    pub narrow_open_strip: [bool; MAX_STRIPS],
    pub narrow_open_bus: [bool; MAX_BUSES],
    pub drawer: Option<Target>,
    /// A drawer that was just opened: the console scrolls it into view once it is drawn.
    pub reveal_drawer: Option<Target>,
    /// The slides of the Strips view: folding, the drawer, deleting.
    pub motion: crate::console_motion::ConsoleMotion,
    /// The full EQ view is open on this strip or bus; it replaces the layout until closed.
    pub eq_open: Option<Target>,
    /// Which band is selected in it.
    pub eq: EqUi,
    /// The Network view's tables show all their rows, not only the first ones.
    pub net_all_in: bool,
    pub net_all_out: bool,
    pub simple: SimpleState,
    /// Text box of the profile menu.
    pub profile_name: String,
    /// The Patchbay Cards view: card springs, the wire being pulled, the selected wire.
    pub patch: crate::patchbay::PatchState,
}

/// What is picked in the two Simple-mode cards. Indices into lists that are rebuilt every frame,
/// so a pick is clamped when the list gets shorter.
#[derive(Clone, Debug)]
pub struct SimpleState {
    pub send_source: usize,
    pub send_target: usize,
    pub send_ip: String,
    pub recv_stream: usize,
    pub recv_output: usize,
    pub recv_buffer: NetworkBufferPreset,
}

impl Default for SimpleState {
    fn default() -> Self {
        Self {
            send_source: 0,
            send_target: 0,
            send_ip: String::new(),
            recv_stream: 0,
            recv_output: 0,
            recv_buffer: NetworkBufferPreset::Fast,
        }
    }
}

impl Default for ViewState {
    fn default() -> Self {
        Self {
            strips_shown: 4,
            buses_shown: 3,
            scroll_to: None,
            sized: false,
            narrow_open_strip: [false; MAX_STRIPS],
            narrow_open_bus: [false; MAX_BUSES],
            drawer: None,
            reveal_drawer: None,
            motion: crate::console_motion::ConsoleMotion::default(),
            eq_open: None,
            eq: EqUi::default(),
            net_all_in: false,
            net_all_out: false,
            simple: SimpleState::default(),
            profile_name: String::new(),
            patch: crate::patchbay::PatchState::default(),
        }
    }
}

impl ViewState {
    /// Show every strip and bus that is doing something, plus a few spare.
    pub fn size_to(&mut self, snap: &StateSnapshot) {
        let (strips, buses) = in_use(snap);
        self.strips_shown = strips.clamp(4, MAX_STRIPS);
        self.buses_shown = buses.clamp(3, MAX_BUSES);
        self.sized = true;
    }

    /// Never hide something that started working after the window opened (a stream row pointed at
    /// strip 7 in the Network view must be visible on the console). Only grows.
    pub fn reveal(&mut self, snap: &StateSnapshot) {
        let (strips, buses) = in_use(snap);
        self.strips_shown = self.strips_shown.max(strips.min(MAX_STRIPS));
        self.buses_shown = self.buses_shown.max(buses.min(MAX_BUSES));
    }
}

/// How many strips and buses must be shown so that nothing in use is off the screen: one past the
/// last strip with a source or an incoming stream row, and the last bus with an output or an
/// outgoing stream row.
fn in_use(snap: &StateSnapshot) -> (usize, usize) {
    let strips = snap
        .strips
        .iter()
        .rposition(|s| s.config.source != SourceEndpoint::Unassigned || s.network_in.is_some())
        .map_or(0, |i| i + 1);
    let strips = snap
        .incoming
        .iter()
        .filter_map(|r| r.stream)
        .map(|s| usize::from(s.strip) + 1)
        .fold(strips, usize::max);
    let buses = snap
        .buses
        .iter()
        .rposition(|b| b.config.sink != SinkEndpoint::Unassigned)
        .map_or(0, |i| i + 1);
    let buses = snap
        .outgoing
        .iter()
        .filter_map(|r| r.stream)
        .map(|s| usize::from(s.bus) + 1)
        .fold(buses, usize::max);
    (strips, buses)
}

/// What the frame wants to happen.
#[derive(Debug, Default)]
pub struct Out {
    pub commands: Vec<Command>,
    pub refresh_lists: bool,
    /// Short messages for the status line ("not an IPv4 address").
    pub notices: Vec<String>,
    /// A working copy of the layout, made the first time a view changes it.
    layout: Option<UiLayout>,
}

/// Everything `Out` collected, ready to be acted on.
#[derive(Debug, Default)]
pub struct Finished {
    pub commands: Vec<Command>,
    pub refresh_lists: bool,
    pub notices: Vec<String>,
}

impl Out {
    pub fn send(&mut self, cmd: Command) {
        self.commands.push(cmd);
    }

    pub fn say(&mut self, text: impl Into<String>) {
        self.notices.push(text.into());
    }

    /// Edit the layout: the closure sees a copy that becomes one `Command::Ui` at the end.
    pub fn edit_layout(&mut self, snap: &StateSnapshot, f: impl FnOnce(&mut UiLayout)) {
        f(self.layout.get_or_insert_with(|| snap.ui.clone()));
    }

    /// The commands to send, with the layout change (if any) last.
    pub fn finish(mut self) -> Finished {
        if let Some(l) = self.layout.take() {
            self.commands.push(Command::Ui(l));
        }
        Finished {
            commands: self.commands,
            refresh_lists: self.refresh_lists,
            notices: self.notices,
        }
    }
}

pub struct Ctx<'a> {
    pub snap: &'a StateSnapshot,
    pub meters: Option<&'a MeterSnapshot>,
    pub devices: &'a [DeviceInfo],
    pub apps: &'a [AppInfo],
    pub strip_hold: &'a PeakHold,
    pub bus_hold: &'a PeakHold,
    /// Present only while the equaliser view is on screen.
    pub spectrum: Option<&'a SpectrumView>,
    pub view: &'a mut ViewState,
    pub out: &'a mut Out,
    pub narrow: bool,
    pub gfx: GraphicsSettings,
}

impl Ctx<'_> {
    pub fn strip_levels(&self, i: usize) -> Option<&MeterLevels> {
        self.meters.and_then(|m| m.strips.get(i))
    }

    pub fn bus_levels(&self, i: usize) -> Option<&MeterLevels> {
        self.meters.and_then(|m| m.buses.get(i))
    }

    pub fn lan_rx(&self, strip: usize) -> Option<&LanRxLevels> {
        self.meters.and_then(|m| m.lan_rx.get(strip))
    }

    pub fn strip(&self, i: u8) -> Option<&StripState> {
        self.snap.strips.get(usize::from(i))
    }

    /// Touch-sized controls on narrow windows.
    pub fn grab(&self) -> f32 {
        if self.narrow { 44.0 } else { 22.0 }
    }

    pub fn peak_hold_on(&self) -> bool {
        self.gfx.meter_peak_hold
    }

    pub fn strip_collapsed(&self, i: usize) -> bool {
        if self.narrow {
            !self.view.narrow_open_strip[i]
        } else {
            self.snap.ui.strips[i].collapsed_in_strips
        }
    }

    pub fn bus_collapsed(&self, i: usize) -> bool {
        if self.narrow {
            !self.view.narrow_open_bus[i]
        } else {
            self.snap.ui.buses[i].collapsed_in_strips
        }
    }

    pub fn toggle_strip_collapsed(&mut self, i: usize) {
        if self.narrow {
            self.view.narrow_open_strip[i] = !self.view.narrow_open_strip[i];
        } else {
            let on = !self.snap.ui.strips[i].collapsed_in_strips;
            self.out
                .edit_layout(self.snap, |l| l.strips[i].collapsed_in_strips = on);
        }
    }

    pub fn toggle_bus_collapsed(&mut self, i: usize) {
        if self.narrow {
            self.view.narrow_open_bus[i] = !self.view.narrow_open_bus[i];
        } else {
            let on = !self.snap.ui.buses[i].collapsed_in_strips;
            self.out
                .edit_layout(self.snap, |l| l.buses[i].collapsed_in_strips = on);
        }
    }

    // SECTION: Adding and deleting columns
    // ? "Deleting" a strip or bus hides it and resets it to factory settings; "+" brings the
    // ? lowest hidden one back, or opens a new one at the end. Only a column with nothing
    // ? attached can be hidden (`StateSnapshot::strip_deletable`), so a hidden column that gets
    // ? something attached (a stream row pointed at it, say) shows itself again.
    pub fn strip_hidden(&self, i: usize) -> bool {
        self.snap.ui.strips[i].hidden && self.snap.strip_deletable(i)
    }

    pub fn bus_hidden(&self, i: usize) -> bool {
        self.snap.ui.buses[i].hidden && self.snap.bus_deletable(i)
    }

    /// The strips on the screen, in order.
    pub fn visible_strips(&self) -> Vec<usize> {
        (0..self.view.strips_shown)
            .filter(|&i| !self.strip_hidden(i))
            .collect()
    }

    pub fn visible_buses(&self) -> Vec<usize> {
        (0..self.view.buses_shown)
            .filter(|&i| !self.bus_hidden(i))
            .collect()
    }

    pub fn can_add_strip(&self) -> bool {
        self.view.strips_shown < MAX_STRIPS || self.view.strips_shown > self.visible_strips().len()
    }

    pub fn can_add_bus(&self) -> bool {
        self.view.buses_shown < MAX_BUSES || self.view.buses_shown > self.visible_buses().len()
    }

    /// Bring back the lowest hidden strip, or open the next one. The console scrolls to it.
    pub fn add_strip(&mut self) {
        let shown = self.view.strips_shown;
        let i = (0..shown).find(|&i| self.strip_hidden(i)).or_else(|| {
            (shown < MAX_STRIPS).then(|| {
                self.view.strips_shown += 1;
                shown
            })
        });
        let Some(i) = i else { return };
        if self.snap.ui.strips[i].hidden {
            self.out
                .edit_layout(self.snap, |l| l.strips[i].hidden = false);
        }
        self.view.scroll_to = Some(Target::Strip(i as u8));
        self.view.motion.enter(Target::Strip(i as u8));
    }

    pub fn add_bus(&mut self) {
        let shown = self.view.buses_shown;
        let i = (0..shown).find(|&i| self.bus_hidden(i)).or_else(|| {
            (shown < MAX_BUSES).then(|| {
                self.view.buses_shown += 1;
                shown
            })
        });
        let Some(i) = i else { return };
        if self.snap.ui.buses[i].hidden {
            self.out
                .edit_layout(self.snap, |l| l.buses[i].hidden = false);
        }
        self.view.scroll_to = Some(Target::Bus(i as u8));
        self.view.motion.enter(Target::Bus(i as u8));
    }

    /// Reset strip `i` to a fresh one and hide it. Does nothing unless it may be deleted.
    pub fn delete_strip(&mut self, i: usize) {
        if !self.snap.strip_deletable(i) {
            return;
        }
        self.out.send(Command::ResetStrip { strip: i as u8 });
        self.out.edit_layout(self.snap, |l| {
            l.strips[i] = app_core::ui_state::ChannelViewState {
                hidden: true,
                ..Default::default()
            };
        });
        self.view.narrow_open_strip[i] = false;
        let me = Some(Target::Strip(i as u8));
        if self.view.drawer == me {
            self.view.drawer = None;
        }
        if self.view.eq_open == me {
            self.view.eq_open = None;
        }
    }

    pub fn delete_bus(&mut self, i: usize) {
        if !self.snap.bus_deletable(i) {
            return;
        }
        self.out.send(Command::ResetBus { bus: i as u8 });
        self.out.edit_layout(self.snap, |l| {
            l.buses[i] = app_core::ui_state::ChannelViewState {
                hidden: true,
                ..Default::default()
            };
        });
        self.view.narrow_open_bus[i] = false;
        let me = Some(Target::Bus(i as u8));
        if self.view.drawer == me {
            self.view.drawer = None;
        }
        if self.view.eq_open == me {
            self.view.eq_open = None;
        }
    }
    // !SECTION: Adding and deleting columns

    /// Is every strip and bus on the screen folded into a pillar?
    pub fn all_folded(&self) -> bool {
        self.visible_strips()
            .into_iter()
            .all(|i| self.strip_collapsed(i))
            && self
                .visible_buses()
                .into_iter()
                .all(|i| self.bus_collapsed(i))
    }

    /// Fold (or unfold) every strip and bus at once.
    pub fn set_all_folded(&mut self, folded: bool) {
        if self.narrow {
            self.view.narrow_open_strip = [!folded; MAX_STRIPS];
            self.view.narrow_open_bus = [!folded; MAX_BUSES];
        } else {
            self.out.edit_layout(self.snap, |l| {
                for c in l.strips.iter_mut().chain(l.buses.iter_mut()) {
                    c.collapsed_in_strips = folded;
                }
            });
        }
    }

    pub fn toggle_drawer(&mut self, t: Target) {
        self.view.drawer = if self.view.drawer == Some(t) {
            None
        } else {
            Some(t)
        };
        self.view.reveal_drawer = self.view.drawer;
    }

    /// Switch to the full EQ view of a strip or bus.
    pub fn open_eq(&mut self, t: Target) {
        self.view.eq_open = Some(t);
    }

    /// Switch to the Network view.
    pub fn open_network(&mut self) {
        self.view.eq_open = None;
        self.view.drawer = None;
        self.out
            .edit_layout(self.snap, |l| l.layout = LayoutMode::Network);
    }
}

// SECTION: Names
/// "A1", "A2"...: every bus is an "A" bus, numbered by position, and never renamed when a device
/// is attached or removed.
// ? VoiceMeeter's "B" buses are its built-in virtual devices, which cannot take a device. The
// ? letter B is kept free for the virtual devices we may add one day (TODO.md), so a bus never
// ? changes its name behind the user's back.
pub fn bus_name(_snap: &StateSnapshot, bus: usize) -> String {
    format!("A{}", bus + 1)
}

/// "A2 Chat" for a list of buses; only "A2" while the bus still has its default name.
pub fn bus_title(snap: &StateSnapshot, bus: usize) -> String {
    let short = bus_name(snap, bus);
    let label = snap.buses.get(bus).map_or("", |b| b.config.label.as_str());
    if label.is_empty() || label == short || label == format!("Bus {}", bus + 1) {
        short
    } else {
        format!("{short} {label}")
    }
}

/// "3 Desk mic" for a list of strips; "Strip 3" while it still has its default name.
pub fn strip_title(snap: &StateSnapshot, strip: usize) -> String {
    let label = snap
        .strips
        .get(strip)
        .map_or("", |s| s.config.label.as_str());
    let plain = format!("Strip {}", strip + 1);
    if label.is_empty() || label == plain {
        plain
    } else {
        format!("{} {label}", strip + 1)
    }
}

/// "192.168.1.20", or nothing for the unset address.
pub fn ip_text(ip: [u8; 4]) -> String {
    if ip == [0, 0, 0, 0] {
        String::new()
    } else {
        std::net::Ipv4Addr::from(ip).to_string()
    }
}

/// "A1 Speakers: USB Headset", for tooltips on anything that sends to a bus.
pub fn bus_hint(snap: &StateSnapshot, devices: &[DeviceInfo], bus: usize) -> String {
    let Some(b) = snap.buses.get(bus) else {
        return String::new();
    };
    let mut text = bus_name(snap, bus);
    let label = b.config.label.as_str();
    if !label.is_empty() && label != text {
        text = format!("{text} {label}");
    }
    let device = match b.config.sink {
        SinkEndpoint::Unassigned => "no output device".to_owned(),
        ref sink => describe_sink(sink, devices),
    };
    let streams = outgoing_names(snap, bus);
    if streams.is_empty() {
        format!("{text}: {device}")
    } else {
        format!("{text}: {device}, network stream {}", streams.join(", "))
    }
}

/// The stream that feeds a strip instead of its own source, if one does.
pub fn network_name(snap: &StateSnapshot, strip: usize) -> Option<String> {
    let row = usize::from(snap.strips.get(strip)?.network_in?);
    let stream = snap.incoming.get(row)?.stream?;
    Some(stream.config.stream_name.as_str().to_owned())
}

/// Names of the enabled streams that send a bus over the network.
pub fn outgoing_names(snap: &StateSnapshot, bus: usize) -> Vec<String> {
    snap.outgoing
        .iter()
        .filter_map(|r| r.stream)
        .filter(|s| s.enabled && usize::from(s.bus) == bus)
        .map(|s| s.config.stream_name.as_str().to_owned())
        .collect()
}

pub fn describe_source(src: &SourceEndpoint, devices: &[DeviceInfo]) -> String {
    let dev = |id: &str| {
        devices
            .iter()
            .find(|d| d.id == id)
            .map_or_else(|| id.to_owned(), |d| d.name.clone())
    };
    match src {
        SourceEndpoint::Unassigned => "— no source —".into(),
        SourceEndpoint::HardwareInput { device_id } => dev(device_id.as_str()),
        SourceEndpoint::DeviceLoopback { device_id } => {
            format!("Loopback: {}", dev(device_id.as_str()))
        }
        SourceEndpoint::ProcessLoopback { exe_name, mode, .. } => {
            use audio_types::ProcessLoopbackMode::{ExcludeTree, IncludeTree};
            match mode {
                IncludeTree => format!("App: {}", exe_name.as_str()),
                ExcludeTree => format!("All but {}", exe_name.as_str()),
            }
        }
        SourceEndpoint::VirtualInput { index } => {
            format!("Virtual input {}", u32::from(*index) + 1)
        }
        SourceEndpoint::AndroidMic { .. } => "Phone microphone".into(),
        SourceEndpoint::AndroidPlaybackCapture { .. } => "Phone app audio".into(),
        SourceEndpoint::LanIn(c) => {
            let ip = c.source_ipv4;
            if ip == [0, 0, 0, 0] {
                format!("LAN: {}", c.stream_name.as_str())
            } else {
                format!(
                    "LAN: {} @ {}.{}.{}.{}",
                    c.stream_name.as_str(),
                    ip[0],
                    ip[1],
                    ip[2],
                    ip[3]
                )
            }
        }
    }
}

pub fn describe_sink(sink: &SinkEndpoint, devices: &[DeviceInfo]) -> String {
    match sink {
        SinkEndpoint::Unassigned => "— no output —".into(),
        SinkEndpoint::HardwareOutput { device_id } => devices
            .iter()
            .find(|d| d.id == device_id.as_str())
            .map_or_else(|| device_id.as_str().to_owned(), |d| d.name.clone()),
        SinkEndpoint::VirtualMic { index } => format!("Virtual mic {}", u32::from(*index) + 1),
        SinkEndpoint::LanOut(c) => {
            let ip = c.peer_ipv4;
            format!("LAN > {}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3])
        }
    }
}

pub fn preset_name(p: NetworkBufferPreset) -> String {
    match p {
        NetworkBufferPreset::Optimal => "Optimal (6 ms)".into(),
        NetworkBufferPreset::Fast => "Fast (12 ms)".into(),
        NetworkBufferPreset::Medium => "Medium (24 ms)".into(),
        NetworkBufferPreset::Slow => "Slow (48 ms)".into(),
        NetworkBufferPreset::VerySlow => "Very slow (96 ms)".into(),
        NetworkBufferPreset::Custom { target_ms } => format!("Custom ({target_ms} ms)"),
    }
}

/// The preset without its milliseconds, for a narrow table cell.
pub fn preset_word(p: NetworkBufferPreset) -> &'static str {
    match p {
        NetworkBufferPreset::Optimal => "Optimal",
        NetworkBufferPreset::Fast => "Fast",
        NetworkBufferPreset::Medium => "Medium",
        NetworkBufferPreset::Slow => "Slow",
        NetworkBufferPreset::VerySlow => "Very slow",
        NetworkBufferPreset::Custom { .. } => "Custom",
    }
}

pub const PRESETS: [NetworkBufferPreset; 5] = [
    NetworkBufferPreset::Optimal,
    NetworkBufferPreset::Fast,
    NetworkBufferPreset::Medium,
    NetworkBufferPreset::Slow,
    NetworkBufferPreset::VerySlow,
];

/// Parse "192.168.1.20" into four bytes.
pub fn parse_ipv4(text: &str) -> Option<[u8; 4]> {
    text.trim()
        .parse::<std::net::Ipv4Addr>()
        .ok()
        .map(|a| a.octets())
}
// !SECTION: Names

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::sample_snapshot;
    use audio_types::FixedStr;

    #[test]
    fn every_bus_is_an_a_bus_whatever_is_attached() {
        let mut s = sample_snapshot();
        let before: Vec<String> = (0..MAX_BUSES).map(|b| bus_name(&s, b)).collect();
        assert_eq!(before[0], "A1");
        assert_eq!(before[15], "A16");
        s.buses[1].config.sink = SinkEndpoint::HardwareOutput {
            device_id: FixedStr::from_str_trunc("x"),
        };
        s.buses[2].config.sink = SinkEndpoint::VirtualMic { index: 0 };
        let after: Vec<String> = (0..MAX_BUSES).map(|b| bus_name(&s, b)).collect();
        assert_eq!(before, after, "attaching a device must not rename a bus");
        assert!(after.iter().all(|n| n.starts_with('A')));
    }

    #[test]
    fn the_view_shows_used_slots_plus_spares() {
        let mut v = ViewState::default();
        let mut s = sample_snapshot();
        v.size_to(&s);
        assert_eq!((v.strips_shown, v.buses_shown), (4, 3));
        s.strips[6].config.source = SourceEndpoint::VirtualInput { index: 0 };
        s.buses[4].config.sink = SinkEndpoint::VirtualMic { index: 0 };
        v.size_to(&s);
        assert_eq!((v.strips_shown, v.buses_shown), (7, 5));
    }

    #[test]
    fn stream_rows_count_as_use_of_their_strip_and_bus() {
        let mut v = ViewState::default();
        let mut s = sample_snapshot();
        let mut incoming = crate::network::blank_incoming(&s, 0);
        incoming.strip = 6;
        s.incoming[0].stream = Some(incoming);
        let mut outgoing = crate::network::blank_outgoing(0);
        outgoing.bus = 5;
        s.outgoing[2].stream = Some(outgoing);
        v.size_to(&s);
        assert_eq!((v.strips_shown, v.buses_shown), (7, 6));

        // A row added after the window opened is revealed, and nothing is ever hidden again.
        incoming.strip = 7;
        s.incoming[1].stream = Some(incoming);
        v.reveal(&s);
        assert_eq!((v.strips_shown, v.buses_shown), (8, 6));
        v.reveal(&sample_snapshot());
        assert_eq!((v.strips_shown, v.buses_shown), (8, 6));
    }

    #[test]
    fn titles_drop_default_names() {
        let mut s = sample_snapshot();
        s.buses[1].config.label = audio_types::FixedStr::from_str_trunc("Bus 2");
        assert_eq!(bus_title(&s, 1), "A2");
        s.buses[1].config.label = audio_types::FixedStr::from_str_trunc("Chat");
        assert_eq!(bus_title(&s, 1), "A2 Chat");
        s.strips[2].config.label = audio_types::FixedStr::from_str_trunc("Strip 3");
        assert_eq!(strip_title(&s, 2), "Strip 3");
        s.strips[2].config.label = audio_types::FixedStr::from_str_trunc("Desk");
        assert_eq!(strip_title(&s, 2), "3 Desk");
        assert_eq!(ip_text([0, 0, 0, 0]), "");
        assert_eq!(ip_text([10, 0, 0, 7]), "10.0.0.7");
    }

    #[test]
    fn layout_edits_become_one_command() {
        let s = sample_snapshot();
        let mut out = Out::default();
        out.edit_layout(&s, |l| l.strips[0].collapsed_in_strips = true);
        out.edit_layout(&s, |l| l.buses[1].collapsed_in_strips = true);
        let done = out.finish();
        assert_eq!(done.commands.len(), 1);
        match &done.commands[0] {
            Command::Ui(l) => {
                assert!(l.strips[0].collapsed_in_strips && l.buses[1].collapsed_in_strips)
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn ipv4_parsing_is_strict() {
        assert_eq!(parse_ipv4(" 192.168.1.20 "), Some([192, 168, 1, 20]));
        assert_eq!(parse_ipv4("192.168.1"), None);
        assert_eq!(parse_ipv4("300.1.1.1"), None);
        assert_eq!(parse_ipv4(""), None);
    }
}
