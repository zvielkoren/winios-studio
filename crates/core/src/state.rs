//! Explicit state machines for the VM lifecycle, the iOS device connection chain
//! and the build pipeline.
//!
//! Each state enum (from [`crate::events`]) implements [`StateTransitions`], which
//! exposes its transition table. Two ways to use them:
//!
//! * **In place** on the enum: `phase.transition(VmPhase::Starting)?` validates
//!   and updates a plain `VmPhase` field.
//! * **With history**: [`StateMachine<S>`] (aliases [`VmStateMachine`],
//!   [`DeviceStateMachine`]) keeps the current state plus a bounded,
//!   timestamped history of changes. [`BuildStateMachine`] does the same for a
//!   single build and can produce [`BuildProgress`] events.
//!
//! Invalid transitions fail with [`CoreError::InvalidTransition`] whose `from` /
//! `to` are the serialized (camelCase) state names, e.g.
//! `invalid state transition from notInstalled to running`.
//!
//! Self-transitions (`Running → Running`) are always accepted as no-ops and are
//! not recorded in history: status pollers routinely re-observe the current state.

use std::collections::VecDeque;
use std::fmt;
use std::hash::Hash;
use std::time::Duration;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::error::{CoreError, Result};
use crate::events::{BuildProgress, BuildStage, DeviceConnectionState, VmPhase};

/// Default number of history entries retained by [`StateMachine`].
pub const DEFAULT_HISTORY_LIMIT: usize = 64;

/// A state enum with an explicit transition table.
pub trait StateTransitions:
    Copy + Eq + Hash + fmt::Debug + fmt::Display + Send + Sync + 'static
{
    /// States reachable from `self` in one step (excluding `self`; self
    /// transitions are always accepted as no-ops).
    fn allowed_next(self) -> &'static [Self];

    /// Whether `self → next` is allowed. Self-transitions are always allowed.
    fn can_transition_to(self, next: Self) -> bool {
        self == next || self.allowed_next().contains(&next)
    }

    /// Validate `self → next` without changing anything.
    fn check_transition(self, next: Self) -> Result<()> {
        if self.can_transition_to(next) {
            Ok(())
        } else {
            Err(CoreError::InvalidTransition {
                from: self.to_string(),
                to: next.to_string(),
            })
        }
    }
}

// ---------------------------------------------------------------------------
// VmPhase
// ---------------------------------------------------------------------------

/// VM lifecycle transition table.
///
/// ```text
/// NotInstalled → Downloading → Stopped → Starting → Booting → Running → Stopping → Stopped
/// ```
///
/// plus:
/// * `Downloading → NotInstalled` (download cancelled / image removed),
/// * `Stopped → NotInstalled | Downloading` (image deleted / re-downloaded),
/// * `Starting → Running` (boot detected between two polls),
/// * `Starting | Booting → Stopping` (start aborted by the user),
/// * any state `→ Error`,
/// * `Error → Stopped | Starting | NotInstalled` (recovery).
impl StateTransitions for VmPhase {
    fn allowed_next(self) -> &'static [Self] {
        use VmPhase::*;
        match self {
            NotInstalled => &[Downloading, Error],
            Downloading => &[Stopped, NotInstalled, Error],
            Stopped => &[Starting, NotInstalled, Downloading, Error],
            Starting => &[Booting, Running, Stopping, Error],
            Booting => &[Running, Stopping, Error],
            Running => &[Stopping, Error],
            Stopping => &[Stopped, Error],
            Error => &[Stopped, Starting, NotInstalled],
        }
    }
}

impl VmPhase {
    /// Whether `self → next` is allowed by the VM transition table.
    pub fn can_transition_to(self, next: VmPhase) -> bool {
        StateTransitions::can_transition_to(self, next)
    }

    /// Validate and apply `self → next` in place.
    pub fn transition(&mut self, next: VmPhase) -> Result<()> {
        self.check_transition(next)?;
        *self = next;
        Ok(())
    }

    /// Whether the macOS guest is (being) powered on.
    pub fn is_active(self) -> bool {
        matches!(
            self,
            VmPhase::Starting | VmPhase::Booting | VmPhase::Running | VmPhase::Stopping
        )
    }

    /// Whether the phase is a transient one that will change on its own.
    pub fn is_transient(self) -> bool {
        matches!(
            self,
            VmPhase::Downloading | VmPhase::Starting | VmPhase::Booting | VmPhase::Stopping
        )
    }
}

// ---------------------------------------------------------------------------
// DeviceConnectionState
// ---------------------------------------------------------------------------

/// Device connection transition table.
///
/// The happy path walks the Windows → WSL2 → libimobiledevice chain:
///
/// ```text
/// Disconnected → UsbDetected → AttachedToWsl → Unpaired → Ready
/// ```
///
/// Device state is *observed* by polling, so:
/// * moving **up** the chain may skip steps (usbipd auto-attach and pairing can
///   both complete between two polls),
/// * moving **down** to any lower level is always allowed (cable pulled, WSL
///   detached, trust revoked, lockdownd lost),
/// * any state `→ Error`, and `Error →` any state (recovery is re-observed).
impl StateTransitions for DeviceConnectionState {
    fn allowed_next(self) -> &'static [Self] {
        use DeviceConnectionState::*;
        match self {
            Disconnected => &[UsbDetected, AttachedToWsl, Unpaired, Ready, Error],
            UsbDetected => &[AttachedToWsl, Unpaired, Ready, Disconnected, Error],
            AttachedToWsl => &[Unpaired, Ready, UsbDetected, Disconnected, Error],
            Unpaired => &[Ready, AttachedToWsl, UsbDetected, Disconnected, Error],
            Ready => &[Unpaired, AttachedToWsl, UsbDetected, Disconnected, Error],
            Error => &[Disconnected, UsbDetected, AttachedToWsl, Unpaired, Ready],
        }
    }
}

impl DeviceConnectionState {
    /// Position in the connection chain (`Disconnected = 0` … `Ready = 4`);
    /// `None` for [`DeviceConnectionState::Error`].
    pub fn level(self) -> Option<u8> {
        use DeviceConnectionState::*;
        match self {
            Disconnected => Some(0),
            UsbDetected => Some(1),
            AttachedToWsl => Some(2),
            Unpaired => Some(3),
            Ready => Some(4),
            Error => None,
        }
    }

    /// Whether the device can be used for install / syslog / mirroring.
    pub fn is_ready(self) -> bool {
        self == DeviceConnectionState::Ready
    }

    /// Whether `self → next` is allowed by the device transition table.
    pub fn can_transition_to(self, next: DeviceConnectionState) -> bool {
        StateTransitions::can_transition_to(self, next)
    }

    /// Validate and apply `self → next` in place.
    pub fn transition(&mut self, next: DeviceConnectionState) -> Result<()> {
        self.check_transition(next)?;
        *self = next;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// BuildStage
// ---------------------------------------------------------------------------

/// Build pipeline table, derived from [`BuildStage::can_transition_to`]: forward
/// moves only (skipping allowed), any non-terminal stage may finish, terminal
/// stages are final.
impl StateTransitions for BuildStage {
    fn allowed_next(self) -> &'static [Self] {
        use BuildStage::*;
        const ALL: [BuildStage; 12] = [
            Queued,
            SyncingSources,
            ResolvingDependencies,
            Compiling,
            Linking,
            Archiving,
            Exporting,
            Signing,
            Deploying,
            Completed,
            Failed,
            Cancelled,
        ];
        match self {
            // ORDER index i → every later stage plus the terminals.
            Queued => &ALL[1..],
            SyncingSources => &ALL[2..],
            ResolvingDependencies => &ALL[3..],
            Compiling => &ALL[4..],
            Linking => &ALL[5..],
            Archiving => &ALL[6..],
            Exporting => &ALL[7..],
            Signing => &ALL[8..],
            Deploying => &ALL[9..],
            Completed | Failed | Cancelled => &[],
        }
    }

    fn can_transition_to(self, next: Self) -> bool {
        // Terminal stages never transition, not even to themselves.
        BuildStage::can_transition_to(self, next)
    }
}

impl BuildStage {
    /// Validate and apply `self → next` in place.
    pub fn transition(&mut self, next: BuildStage) -> Result<()> {
        if BuildStage::can_transition_to(*self, next) {
            *self = next;
            Ok(())
        } else {
            Err(CoreError::InvalidTransition {
                from: self.to_string(),
                to: next.to_string(),
            })
        }
    }
}

// ---------------------------------------------------------------------------
// Generic machine with history
// ---------------------------------------------------------------------------

/// One recorded state change.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StateChange<S> {
    /// State before the change (`None` for the initial state).
    pub from: Option<S>,
    /// State after the change.
    pub to: S,
    /// When the change happened.
    pub at: DateTime<Utc>,
}

/// A state plus a bounded, timestamped history of its changes.
///
/// ```
/// use winios_core::{VmPhase, VmStateMachine};
/// let mut vm = VmStateMachine::new(VmPhase::Stopped);
/// vm.transition(VmPhase::Starting).unwrap();
/// assert!(vm.transition(VmPhase::NotInstalled).is_err());
/// assert_eq!(vm.state(), VmPhase::Starting);
/// assert_eq!(vm.history().len(), 2);
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StateMachine<S: StateTransitions> {
    state: S,
    entered_at: DateTime<Utc>,
    history: VecDeque<StateChange<S>>,
    history_limit: usize,
}

/// VM lifecycle machine.
pub type VmStateMachine = StateMachine<VmPhase>;
/// Device connection machine.
pub type DeviceStateMachine = StateMachine<DeviceConnectionState>;

impl<S: StateTransitions> StateMachine<S> {
    /// Machine starting in `initial`, keeping [`DEFAULT_HISTORY_LIMIT`] entries.
    pub fn new(initial: S) -> Self {
        Self::with_history_limit(initial, DEFAULT_HISTORY_LIMIT)
    }

    /// Machine starting in `initial`, keeping at most `limit` (≥ 1) history entries.
    pub fn with_history_limit(initial: S, limit: usize) -> Self {
        let now = Utc::now();
        let mut history = VecDeque::new();
        history.push_back(StateChange {
            from: None,
            to: initial,
            at: now,
        });
        Self {
            state: initial,
            entered_at: now,
            history,
            history_limit: limit.max(1),
        }
    }

    /// Current state.
    pub fn state(&self) -> S {
        self.state
    }

    /// When the current state was entered.
    pub fn entered_at(&self) -> DateTime<Utc> {
        self.entered_at
    }

    /// How long the machine has been in the current state.
    pub fn time_in_state(&self) -> Duration {
        (Utc::now() - self.entered_at).to_std().unwrap_or_default()
    }

    /// Recorded changes, oldest first (bounded by the history limit).
    pub fn history(&self) -> impl ExactSizeIterator<Item = &StateChange<S>> + '_ {
        self.history.iter()
    }

    /// Whether `next` is reachable from the current state.
    pub fn can_transition_to(&self, next: S) -> bool {
        self.state.can_transition_to(next)
    }

    /// Validate and apply a transition. Returns `Ok(true)` if the state changed,
    /// `Ok(false)` for an accepted self-transition, and
    /// [`CoreError::InvalidTransition`] (state unchanged) otherwise.
    pub fn transition(&mut self, next: S) -> Result<bool> {
        self.state.check_transition(next)?;
        if next == self.state {
            return Ok(false);
        }
        self.record(next);
        Ok(true)
    }

    /// Set the state **without** validation, e.g. to reconcile with an observed
    /// external reality (container found running at startup). Still recorded.
    pub fn force(&mut self, next: S) {
        if next != self.state {
            tracing::debug!(from = %self.state, to = %next, "forced state change");
            self.record(next);
        }
    }

    fn record(&mut self, next: S) {
        let now = Utc::now();
        if self.history.len() >= self.history_limit {
            self.history.pop_front();
        }
        self.history.push_back(StateChange {
            from: Some(self.state),
            to: next,
            at: now,
        });
        self.state = next;
        self.entered_at = now;
    }
}

impl<S: StateTransitions + Default> Default for StateMachine<S> {
    fn default() -> Self {
        Self::new(S::default())
    }
}

// ---------------------------------------------------------------------------
// Build machine
// ---------------------------------------------------------------------------

/// Time spent in one build stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StageRecord {
    /// The stage.
    pub stage: BuildStage,
    /// When the stage was entered.
    pub started_at: DateTime<Utc>,
    /// When the stage was left (`None` while current or for terminal stages).
    pub finished_at: Option<DateTime<Utc>>,
}

impl StageRecord {
    /// Duration of the stage, if it has finished.
    pub fn duration(&self) -> Option<Duration> {
        self.finished_at
            .and_then(|end| (end - self.started_at).to_std().ok())
    }
}

/// State machine for a single build, enforcing [`BuildStage::can_transition_to`]
/// and recording every stage with timestamps.
///
/// ```
/// use winios_core::{BuildStage, BuildStateMachine};
/// let mut b = BuildStateMachine::new("build-42");
/// b.advance(BuildStage::Compiling).unwrap();
/// b.advance(BuildStage::Completed).unwrap();
/// assert!(b.is_finished());
/// assert!(b.advance(BuildStage::Queued).is_err());
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BuildStateMachine {
    build_id: String,
    stage: BuildStage,
    stages: Vec<StageRecord>,
}

impl BuildStateMachine {
    /// New build in [`BuildStage::Queued`].
    pub fn new(build_id: impl Into<String>) -> Self {
        Self {
            build_id: build_id.into(),
            stage: BuildStage::Queued,
            stages: vec![StageRecord {
                stage: BuildStage::Queued,
                started_at: Utc::now(),
                finished_at: None,
            }],
        }
    }

    /// Build id.
    pub fn build_id(&self) -> &str {
        &self.build_id
    }

    /// Current stage.
    pub fn stage(&self) -> BuildStage {
        self.stage
    }

    /// Whether the build reached a terminal stage.
    pub fn is_finished(&self) -> bool {
        self.stage.is_terminal()
    }

    /// All stages entered so far, in order.
    pub fn stages(&self) -> &[StageRecord] {
        &self.stages
    }

    /// When the build was queued.
    pub fn started_at(&self) -> DateTime<Utc> {
        self.stages
            .first()
            .map(|s| s.started_at)
            .unwrap_or_else(Utc::now)
    }

    /// Total elapsed time: until the terminal stage was entered, or until now.
    pub fn elapsed(&self) -> Duration {
        let end = if self.is_finished() {
            self.stages
                .last()
                .map(|s| s.started_at)
                .unwrap_or_else(Utc::now)
        } else {
            Utc::now()
        };
        (end - self.started_at()).to_std().unwrap_or_default()
    }

    /// Move to `next`. Re-entering the current non-terminal stage is a no-op
    /// returning `Ok(false)`; a real change returns `Ok(true)`; anything that
    /// violates [`BuildStage::can_transition_to`] returns
    /// [`CoreError::InvalidTransition`] and leaves the machine unchanged.
    pub fn advance(&mut self, next: BuildStage) -> Result<bool> {
        if !self.stage.can_transition_to(next) {
            return Err(CoreError::InvalidTransition {
                from: self.stage.to_string(),
                to: next.to_string(),
            });
        }
        if next == self.stage {
            return Ok(false);
        }
        let now = Utc::now();
        if let Some(last) = self.stages.last_mut() {
            last.finished_at = Some(now);
        }
        self.stages.push(StageRecord {
            stage: next,
            started_at: now,
            finished_at: None,
        });
        self.stage = next;
        Ok(true)
    }

    /// Alias of [`BuildStateMachine::advance`] matching the other machines.
    pub fn transition(&mut self, next: BuildStage) -> Result<bool> {
        self.advance(next)
    }

    /// Finish with [`BuildStage::Failed`] (no-op error if already finished).
    pub fn fail(&mut self) -> Result<bool> {
        self.advance(BuildStage::Failed)
    }

    /// Finish with [`BuildStage::Cancelled`].
    pub fn cancel(&mut self) -> Result<bool> {
        self.advance(BuildStage::Cancelled)
    }

    /// Finish with [`BuildStage::Completed`].
    pub fn complete(&mut self) -> Result<bool> {
        self.advance(BuildStage::Completed)
    }

    /// Duration of a finished stage (the latest occurrence).
    pub fn stage_duration(&self, stage: BuildStage) -> Option<Duration> {
        self.stages
            .iter()
            .rev()
            .find(|s| s.stage == stage)
            .and_then(StageRecord::duration)
    }

    /// A [`BuildProgress`] event for the current stage.
    pub fn progress(&self, message: impl Into<String>) -> BuildProgress {
        BuildProgress::new(self.build_id.clone(), self.stage, message)
    }

    /// Coarse overall completion estimate (`0..=100`) based on the stage's
    /// position in [`BuildStage::ORDER`]; `100` for any terminal stage.
    pub fn overall_percent(&self) -> f32 {
        if self.is_finished() {
            return 100.0;
        }
        let idx = BuildStage::ORDER
            .iter()
            .position(|s| *s == self.stage)
            .unwrap_or(0);
        idx as f32 * 100.0 / BuildStage::ORDER.len() as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vm_happy_path() {
        use VmPhase::*;
        let mut p = NotInstalled;
        for next in [
            Downloading,
            Stopped,
            Starting,
            Booting,
            Running,
            Stopping,
            Stopped,
        ] {
            p.transition(next).unwrap();
        }
        assert_eq!(p, Stopped);
    }

    #[test]
    fn vm_table_exhaustive() {
        use VmPhase::*;
        let allowed: &[(VmPhase, VmPhase)] = &[
            (NotInstalled, Downloading),
            (Downloading, Stopped),
            (Downloading, NotInstalled),
            (Stopped, Starting),
            (Stopped, NotInstalled),
            (Stopped, Downloading),
            (Starting, Booting),
            (Starting, Running),
            (Starting, Stopping),
            (Booting, Running),
            (Booting, Stopping),
            (Running, Stopping),
            (Stopping, Stopped),
            (Error, Stopped),
            (Error, Starting),
            (Error, NotInstalled),
        ];
        for &from in VmPhase::ALL {
            for &to in VmPhase::ALL {
                let expected = from == to || to == Error || allowed.contains(&(from, to));
                assert_eq!(from.can_transition_to(to), expected, "{from} -> {to}");
            }
        }
    }

    #[test]
    fn vm_invalid_transition_error() {
        let mut p = VmPhase::NotInstalled;
        let err = p.transition(VmPhase::Running).unwrap_err();
        assert!(matches!(
            &err,
            CoreError::InvalidTransition { from, to } if from == "notInstalled" && to == "running"
        ));
        assert_eq!(p, VmPhase::NotInstalled);
        assert_eq!(
            err.to_string(),
            "invalid state transition from notInstalled to running"
        );
    }

    #[test]
    fn device_table() {
        use DeviceConnectionState::*;
        for &from in DeviceConnectionState::ALL {
            for &to in DeviceConnectionState::ALL {
                assert!(from.can_transition_to(to), "{from} -> {to}");
            }
        }
        assert_eq!(Ready.level(), Some(4));
        assert_eq!(Error.level(), None);
        let mut s = Disconnected;
        s.transition(UsbDetected).unwrap();
        s.transition(AttachedToWsl).unwrap();
        s.transition(Ready).unwrap();
        assert!(s.is_ready());
    }

    #[test]
    fn build_table_matches_can_transition_to() {
        for &from in BuildStage::ALL {
            for &to in BuildStage::ALL {
                let in_table =
                    (from == to && !from.is_terminal()) || from.allowed_next().contains(&to);
                assert_eq!(
                    in_table,
                    BuildStage::can_transition_to(from, to),
                    "{from} -> {to}"
                );
                assert_eq!(
                    StateTransitions::can_transition_to(from, to),
                    BuildStage::can_transition_to(from, to)
                );
            }
        }
    }

    #[test]
    fn machine_records_history_and_bounds_it() {
        let mut m = DeviceStateMachine::with_history_limit(DeviceConnectionState::Disconnected, 3);
        assert!(m.transition(DeviceConnectionState::UsbDetected).unwrap());
        assert!(!m.transition(DeviceConnectionState::UsbDetected).unwrap());
        m.transition(DeviceConnectionState::AttachedToWsl).unwrap();
        m.transition(DeviceConnectionState::Ready).unwrap();
        let h: Vec<_> = m.history().map(|c| c.to).collect();
        assert_eq!(
            h,
            vec![
                DeviceConnectionState::UsbDetected,
                DeviceConnectionState::AttachedToWsl,
                DeviceConnectionState::Ready
            ]
        );
        assert_eq!(m.state(), DeviceConnectionState::Ready);
    }

    #[test]
    fn machine_rejects_and_force_overrides() {
        let mut vm = VmStateMachine::new(VmPhase::NotInstalled);
        assert!(vm.transition(VmPhase::Running).is_err());
        assert_eq!(vm.history().len(), 1);
        vm.force(VmPhase::Running);
        assert_eq!(vm.state(), VmPhase::Running);
        assert_eq!(vm.history().len(), 2);
        vm.transition(VmPhase::Error).unwrap();
        vm.transition(VmPhase::Starting).unwrap();
        assert!(vm.time_in_state() < Duration::from_secs(5));
    }

    #[test]
    fn build_machine_records_stages() {
        let mut b = BuildStateMachine::new("b1");
        assert_eq!(b.overall_percent(), 0.0);
        assert!(b.advance(BuildStage::SyncingSources).unwrap());
        assert!(!b.advance(BuildStage::SyncingSources).unwrap());
        assert!(b.advance(BuildStage::Compiling).unwrap());
        assert!(b.advance(BuildStage::SyncingSources).is_err());
        assert!(b.overall_percent() > 0.0);
        b.fail().unwrap();
        assert!(b.is_finished());
        assert!(b.cancel().is_err());
        let stages: Vec<_> = b.stages().iter().map(|s| s.stage).collect();
        assert_eq!(
            stages,
            vec![
                BuildStage::Queued,
                BuildStage::SyncingSources,
                BuildStage::Compiling,
                BuildStage::Failed
            ]
        );
        assert!(b.stages()[..3].iter().all(|s| s.finished_at.is_some()));
        assert!(b.stages()[3].finished_at.is_none());
        assert!(b.stage_duration(BuildStage::Compiling).is_some());
        assert_eq!(b.overall_percent(), 100.0);
        let p = b.progress("failed");
        assert_eq!(p.build_id, "b1");
        assert_eq!(p.stage, BuildStage::Failed);

        let json = serde_json::to_value(&b).unwrap();
        assert_eq!(json["buildId"], "b1");
        assert_eq!(json["stages"][0]["stage"], "queued");
        let back: BuildStateMachine = serde_json::from_value(json).unwrap();
        assert_eq!(back, b);
    }
}
