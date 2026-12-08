//! Fixed-size sampled context and explicit owner-produced progress evidence.
use crate::delivery::diagnostics::{
    DeliveryObservation, DurableMilestone, NextAction, Operation, Phase, ProtocolGate, Reason,
    TerminalDisposition, WaitEvidence, WorkRef,
};
use std::time::Instant;

#[derive(Clone, Copy)]
pub(crate) enum LaneId {
    Scanner,
    Executor,
    Collection,
}
#[derive(Clone, Copy)]
pub(super) struct Watch {
    pub(super) work: WorkRef,
    pub(super) due_since: Instant,
    pub(super) phase: Phase,
    pub(super) phase_since: Instant,
    pub(super) reason: Option<Reason>,
    pub(super) next: Option<NextAction>,
    pub(super) wait: WaitEvidence,
    pub(super) retry_at: Option<Instant>,
    pub(super) published: Instant,
    pub(super) valid_context: bool,
    pub(super) unavailable_phase: Option<Phase>,
    pub(super) generation: u64,
    last_milestone: Option<(
        Option<crate::delivery::diagnostics::PublicId>,
        DurableMilestone,
    )>,
}
#[derive(Clone, Copy)]
pub(super) struct Resolution {
    pub(super) work: WorkRef,
    pub(super) disposition: TerminalDisposition,
    pub(super) sequence: u64,
}
#[derive(Default)]
pub(crate) struct Diagnostics {
    watch: Option<Watch>,
    resolution: Option<Resolution>,
    sequence: u64,
    generation: u64,
    lanes: [Option<Instant>; 3],
}
#[derive(Clone, Copy)]
pub(crate) struct Snapshot {
    pub(super) watch: Option<Watch>,
    pub(super) resolution: Option<Resolution>,
    pub(super) executor_alive: Option<bool>,
    pub(super) lanes: [Option<Instant>; 3],
}
pub(crate) struct SnapshotRead(Option<Snapshot>);
impl SnapshotRead {
    pub(crate) fn unavailable() -> Self {
        Self(None)
    }
    pub(crate) fn is_unavailable(&self) -> bool {
        self.0.is_none()
    }
    pub(super) fn available(self) -> Option<Snapshot> {
        self.0
    }
}
impl From<Snapshot> for SnapshotRead {
    fn from(snapshot: Snapshot) -> Self {
        Self(Some(snapshot))
    }
}
pub(super) fn same_subject(left: WorkRef, right: WorkRef) -> bool {
    left.job == right.job
        && (left.operation == right.operation
            || left.operation == Operation::Unknown
            || right.operation == Operation::Unknown)
}
impl Diagnostics {
    fn enter(&mut self, work: WorkRef, phase: Phase, now: Instant) -> Option<&mut Watch> {
        let reuse = self
            .watch
            .is_some_and(|watch| same_subject(watch.work, work));
        if !reuse {
            self.watch = Some(Watch {
                work,
                due_since: now,
                phase,
                phase_since: now,
                reason: None,
                next: None,
                wait: WaitEvidence::Due,
                retry_at: None,
                published: now,
                valid_context: true,
                unavailable_phase: None,
                generation: self.generation,
                last_milestone: None,
            });
        }
        let watch = self.watch.as_mut()?;
        if watch.phase != phase {
            watch.phase_since = now;
        }
        watch.work = work;
        watch.phase = phase;
        watch.published = now;
        watch.valid_context = true;
        watch.unavailable_phase = None;
        Some(watch)
    }
    pub(crate) fn apply(&mut self, observation: DeliveryObservation, now: Instant) {
        self.sequence = self.sequence.saturating_add(1);
        match observation {
            DeliveryObservation::Enter { work, phase } => {
                self.enter(work, phase, now);
            }
            DeliveryObservation::Defer {
                work,
                phase,
                reason,
                next,
                protocol_wait,
                retry_at,
            } => {
                let Some(watch) = self.enter(work, phase, now) else {
                    return;
                };
                watch.reason = Some(reason);
                watch.next = Some(next);
                // A normal retry cannot revoke an already evidenced protocol
                // wait. Only the matching owner's GateDue can do that.
                if !matches!(protocol_wait, WaitEvidence::Due) {
                    watch.wait = protocol_wait;
                }
                watch.retry_at = retry_at;
            }
            DeliveryObservation::GateDue { work, gate } => {
                if let Some(watch) = &mut self.watch {
                    let matching = matches!(
                        (watch.wait, gate),
                        (
                            WaitEvidence::ProfileClock { .. },
                            ProtocolGate::ProfileClock
                        ) | (
                            WaitEvidence::NativeFinality { .. },
                            ProtocolGate::NativeFinality
                        )
                    );
                    if same_subject(watch.work, work) && matching {
                        watch.wait = WaitEvidence::Due;
                        watch.due_since = now;
                        watch.reason = None;
                        watch.next = None;
                        watch.published = now;
                    }
                }
            }
            DeliveryObservation::Durable { work, milestone } => {
                let marker = (work.tx, milestone);
                let changed = self.watch.is_none_or(|watch| {
                    !same_subject(watch.work, work) || watch.last_milestone != Some(marker)
                });
                if changed {
                    self.generation = self.generation.saturating_add(1);
                }
                let generation = self.generation;
                let Some(watch) = self.enter(work, Phase::CommitIntent, now) else {
                    return;
                };
                if changed {
                    watch.last_milestone = Some(marker);
                    watch.generation = generation;
                    watch.due_since = now;
                    watch.reason = None;
                    watch.next = None;
                    watch.retry_at = None;
                    watch.wait = WaitEvidence::Due;
                }
            }
            DeliveryObservation::Resolved { work, disposition } => {
                if work.tx.is_some() && self.watch.is_some_and(|watch| watch.work == work) {
                    self.resolution = Some(Resolution {
                        work,
                        disposition,
                        sequence: self.sequence,
                    });
                    self.watch = None;
                }
            }
            DeliveryObservation::ContextUnavailable { phase } => {
                if let Some(watch) = &mut self.watch {
                    watch.valid_context = false;
                    watch.unavailable_phase = Some(phase);
                }
            }
        }
    }
    pub(crate) fn serviced(&mut self, lane: LaneId, now: Instant) {
        let index = match lane {
            LaneId::Scanner => 0,
            LaneId::Executor => 1,
            LaneId::Collection => 2,
        };
        self.lanes[index] = Some(now);
    }
    pub(crate) fn sampled_work(&self) -> Option<WorkRef> {
        self.watch.map(|watch| watch.work)
    }
    pub(crate) fn snapshot(&self, executor_alive: Option<bool>) -> Snapshot {
        Snapshot {
            watch: self.watch,
            resolution: self.resolution,
            executor_alive,
            lanes: self.lanes,
        }
    }
}
