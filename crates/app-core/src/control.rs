//! The one interface every UI talks to (CLAUDE.md law 5: UIs are thin views over this).
//!
//! `LocalControl` implements it in-process; `RemoteControl` implements it over IPC. A UI
//! cannot tell which one it holds.

use crate::types::{
    Command, ControlError, MeterSnapshot, ProbeReport, ProbeRequest, Spectrum, StateSnapshot,
};
use audio_types::AnalyzerSource;
use platform_io::{AppInfo, DeviceInfo};

pub type ControlResult<T> = Result<T, ControlError>;

pub trait ControlApi: Send + Sync {
    /// Apply one change. The state it leaves behind is visible in the next `snapshot`.
    fn command(&self, cmd: Command) -> ControlResult<()>;

    /// Everything that is not a meter. Always complete: a UI replaces its copy.
    fn snapshot(&self) -> ControlResult<StateSnapshot>;

    /// Levels and live counters. Meant to be polled at about 30 Hz. Reading a clip flag
    /// clears it, so `clipping` means "clipped since the previous `meters` call".
    fn meters(&self) -> ControlResult<MeterSnapshot>;

    /// The spectrum of one channel after its EQ, and the gain of each EQ band right now.
    /// Selects the (single) analyzer, so poll it, at most about 30 Hz; it switches itself off
    /// when nobody has asked for about a second. The first answers after a change of source are
    /// still filling up. `AnalyzerSource::Off` switches it off at once.
    fn spectrum(&self, source: AnalyzerSource) -> ControlResult<Spectrum>;

    fn devices(&self) -> ControlResult<Vec<DeviceInfo>>;

    fn apps(&self) -> ControlResult<Vec<AppInfo>>;

    /// Measure the pipeline (takes seconds).
    fn probe(&self, request: ProbeRequest) -> ControlResult<ProbeReport>;
}
