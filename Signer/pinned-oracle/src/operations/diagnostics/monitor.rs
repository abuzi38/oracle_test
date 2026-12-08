//! Monotonic sampled wait monitoring, independent of freshness and retry activity.
use super::render::EventKind;
use super::state::{Watch, same_subject};
use super::{DiagnosticEvent, SnapshotRead};
use crate::delivery::diagnostics::{NextAction, Phase, Reason, WaitEvidence, WorkRef};
use std::time::{Duration, Instant};

const HEARTBEAT: Duration = Duration::from_secs(60);
pub(crate) struct DiagnosticPolicy {
    retry_seconds: u64,
}
impl DiagnosticPolicy {
    pub(crate) fn from_poll_seconds(seconds: u64) -> Self {
        Self {
            retry_seconds: seconds.clamp(5, 60),
        }
    }
    fn warning_after(&self, phase: Phase) -> Duration {
        // These are advisory observation budgets, never execution deadlines.
        // Finality includes multiple RPCs; local/input phases can do more work
        // than one bounded RPC, so only heartbeat-derived advice is available.
        let external = match phase {
            Phase::SignFresh | Phase::SignVariant => 60u64,
            Phase::CheckMempool | Phase::Submit => 30,
            _ => return HEARTBEAT.saturating_mul(2),
        };
        Duration::from_secs(
            external
                .saturating_add(self.retry_seconds)
                .saturating_add(60)
                .max(120),
        )
    }
}
pub(super) fn budget_basis(phase: Phase) -> &'static str {
    match phase {
        Phase::SignFresh | Phase::SignVariant => "signer_ipc_write_read",
        Phase::CheckMempool | Phase::Submit => "single_rpc",
        _ => "heartbeat_advisory_unknown",
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
struct Fingerprint {
    work: WorkRef,
    phase: Phase,
    unavailable_phase: Option<Phase>,
    reason: Option<Reason>,
    next: Option<NextAction>,
    waiting: bool,
    warned: bool,
    stale: bool,
}
#[derive(Default)]
pub(crate) struct WaitMonitor {
    last: Option<Watch>,
    warned: bool,
    fingerprint: Option<Fingerprint>,
    last_warning: Option<Instant>,
    seen_resolution: u64,
    executor_alive: Option<bool>,
    services: [Option<Instant>; 3],
}
impl WaitMonitor {
    pub(crate) fn observe(
        &mut self,
        read: SnapshotRead,
        now: Instant,
        policy: &DiagnosticPolicy,
    ) -> Option<DiagnosticEvent> {
        let unavailable = read.is_unavailable();
        let mut replaced = false;
        let mut progressed = false;
        if let Some(snapshot) = read.available() {
            self.executor_alive = snapshot.executor_alive;
            self.services = snapshot.lanes;
            if let Some(resolution) = snapshot.resolution
                && resolution.sequence > self.seen_resolution
            {
                self.seen_resolution = resolution.sequence;
                // The producer matched its exact current sample. A newer active
                // watch always wins over a retained older terminal marker.
                if snapshot.watch.is_none()
                    && let Some(previous) = self.last
                {
                    let compatible = same_subject(previous.work, resolution.work);
                    self.last = None;
                    self.warned = false;
                    self.fingerprint = None;
                    self.last_warning = None;
                    return Some(DiagnosticEvent::resolved(previous, resolution, compatible));
                }
            }
            if let Some(watch) = snapshot.watch {
                if let Some(previous) = self.last {
                    if !same_subject(previous.work, watch.work) {
                        replaced = true;
                        self.warned = false;
                    } else if watch.generation > previous.generation {
                        progressed = true;
                        self.warned = false;
                    } else if watch.due_since > previous.due_since {
                        // Only an actual matching protocol gate or a newly
                        // observed post-resolution epoch can move this origin.
                        // Neither is a fabricated financial commit/recovery.
                        self.warned = false;
                    }
                }
                self.last = Some(watch);
            }
        }
        let watch = self.last?;
        let was_warned = self.warned;
        let waiting = !matches!(watch.wait, WaitEvidence::Due);
        if waiting {
            // An evidenced protocol gate changes eligibility, not accepted
            // progress. Ordinary cooldown/mempool can never reach this branch.
            self.warned = false;
        } else if now.saturating_duration_since(watch.due_since)
            >= policy.warning_after(watch.phase)
        {
            self.warned = true;
        }
        let stale = unavailable
            || !watch.valid_context
            || now.saturating_duration_since(watch.published) >= HEARTBEAT.saturating_mul(2)
            || self.executor_alive == Some(false);
        let fingerprint = Fingerprint {
            work: watch.work,
            phase: watch.phase,
            unavailable_phase: watch.unavailable_phase,
            reason: watch.reason,
            next: watch.next,
            waiting,
            warned: self.warned,
            stale,
        };
        let changed = self.fingerprint != Some(fingerprint);
        let warning_due = self.warned
            && (!was_warned
                || self
                    .last_warning
                    .is_none_or(|last| now.saturating_duration_since(last) >= HEARTBEAT));
        if !self.warned {
            self.last_warning = None;
        }
        if !changed && !warning_due && !replaced && !progressed {
            return None;
        }
        self.fingerprint = Some(fingerprint);
        if warning_due {
            self.last_warning = Some(now);
        }
        let kind = if replaced {
            EventKind::SampleReplaced
        } else if warning_due {
            EventKind::WaitExceeded
        } else if progressed {
            EventKind::Progress
        } else {
            EventKind::Observation
        };
        Some(DiagnosticEvent::observed(
            kind,
            watch,
            now,
            stale,
            self.executor_alive,
            self.warned,
            self.services
                .map(|value| value.map(|at| now.saturating_duration_since(at).as_secs())),
        ))
    }
}
