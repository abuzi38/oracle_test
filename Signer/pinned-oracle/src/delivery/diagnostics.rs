//! Fixed public context for advisory observations; never financial authority.
use std::time::Instant;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct PublicId([u8; 32]);
impl PublicId {
    // Advisory decoding never introduces a financial Result path.
    pub(crate) fn parse(text: &str) -> Option<Self> {
        if text.len() != 64
            || !text
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return None;
        }
        let mut bytes = [0; 32];
        hex::decode_to_slice(text, &mut bytes).ok()?;
        Some(Self(bytes))
    }
    pub(crate) fn bytes(self) -> [u8; 32] {
        self.0
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Operation {
    Activation,
    Admission,
    Receipt,
    Unknown,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct WorkRef {
    pub(crate) job: PublicId,
    pub(crate) tx: Option<PublicId>,
    pub(crate) operation: Operation,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Phase {
    CheckLocal,
    CheckFinality,
    CheckMempool,
    RefreshInputs,
    ReadLiveJob,
    SignVariant,
    SignFresh,
    ValidateInputs,
    CommitIntent,
    Submit,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reason {
    RetryScheduled,
    ClockNotDue,
    TransactionNotFinal,
    ScanUnhealthy,
    JobStopped,
    UnsupportedHistory,
    MempoolObserved,
    SubmissionUnknown,
    InputReconciliation,
    FeeCeilingExceeded,
    UnclassifiedFailure,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum NextAction {
    RetryAfter,
    AwaitProfileClock,
    AwaitChainEvidence,
    RestoreScan,
    ReconcileRetainedInputs,
    ReviewFeePolicy,
    InspectRedactedError,
    NoNewSpend,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum WaitEvidence {
    Due,
    // Construct only after the actual financial owner returned NOT due. These
    // scalars explain that decision; telemetry never authorizes eligibility.
    ProfileClock { query_at_ms: u64 },
    NativeFinality { lock_time: u64 },
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum DurableMilestone {
    Prepared,
    PreparedVariant,
    SubmissionStarted,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProtocolGate {
    ProfileClock,
    NativeFinality,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum TerminalDisposition {
    Confirmed,
    StoppedUnsent,
}
#[derive(Clone, Copy)]
pub(crate) enum DeliveryObservation {
    Enter {
        work: WorkRef,
        phase: Phase,
    },
    Defer {
        work: WorkRef,
        phase: Phase,
        reason: Reason,
        next: NextAction,
        protocol_wait: WaitEvidence,
        retry_at: Option<Instant>,
    },
    Durable {
        work: WorkRef,
        milestone: DurableMilestone,
    },
    ContextUnavailable {
        phase: Phase,
    },
    Resolved {
        work: WorkRef,
        disposition: TerminalDisposition,
    },
    GateDue {
        work: WorkRef,
        gate: ProtocolGate,
    },
}
pub(crate) trait DeliveryObserver {
    fn observe(&self, event: DeliveryObservation);
}
/// Stack-only context. Invalid public data cannot fail a financial operation.
pub(crate) struct Advisory<'a> {
    observer: &'a dyn DeliveryObserver,
    work: Option<WorkRef>,
    phase: Phase,
}
impl<'a> Advisory<'a> {
    pub(crate) fn for_job(
        observer: &'a dyn DeliveryObserver,
        job: &str,
        operation: Operation,
    ) -> Self {
        Self {
            observer,
            work: PublicId::parse(job).map(|job| WorkRef {
                job,
                tx: None,
                operation,
            }),
            phase: Phase::CheckLocal,
        }
    }
    pub(crate) fn for_row(observer: &'a dyn DeliveryObserver, row: &serde_json::Value) -> Self {
        let payload = &row["payload"];
        let operation = match (
            payload["fifty_activation_request"].is_object(),
            payload["fifty_receipt_request"].is_object(),
        ) {
            (true, false) => Operation::Activation,
            (false, true) => Operation::Receipt,
            _ => Operation::Unknown,
        };
        let work = row["job_id"]
            .as_str()
            .and_then(PublicId::parse)
            .and_then(|job| {
                row["txid"]
                    .as_str()
                    .and_then(PublicId::parse)
                    .map(|tx| WorkRef {
                        job,
                        tx: Some(tx),
                        operation,
                    })
            });
        Self {
            observer,
            work,
            phase: Phase::CheckLocal,
        }
    }
    pub(crate) fn tx(&mut self, payload: &serde_json::Value) {
        let tx = payload["txid"].as_str().and_then(PublicId::parse);
        self.work = self.work.zip(tx).map(|(mut work, tx)| {
            work.tx = Some(tx);
            work
        });
    }
    pub(crate) fn enter(&mut self, phase: Phase) {
        self.phase = phase;
        self.observer.observe(match self.work {
            Some(work) => DeliveryObservation::Enter { work, phase },
            None => DeliveryObservation::ContextUnavailable { phase },
        });
    }
    pub(crate) fn defer(
        &self,
        reason: Reason,
        next: NextAction,
        protocol_wait: WaitEvidence,
        retry_at: Option<Instant>,
    ) {
        self.observer.observe(match self.work {
            Some(work) => DeliveryObservation::Defer {
                work,
                phase: self.phase,
                reason,
                next,
                protocol_wait,
                retry_at,
            },
            None => DeliveryObservation::ContextUnavailable { phase: self.phase },
        });
    }
    pub(crate) fn durable(&self, milestone: DurableMilestone) {
        if let Some(work) = self.work {
            self.observer
                .observe(DeliveryObservation::Durable { work, milestone });
        }
    }
    pub(crate) fn gate_due(&self, gate: ProtocolGate) {
        if let Some(work) = self.work {
            self.observer
                .observe(DeliveryObservation::GateDue { work, gate });
        }
    }
    pub(crate) fn failed(&self, error: &anyhow::Error) {
        let (reason, next) = if error.is::<crate::jobs::readiness::JobStopped>() {
            (Reason::JobStopped, NextAction::NoNewSpend)
        } else if error.is::<crate::jobs::readiness::ScanHealthPaused>() {
            (Reason::ScanUnhealthy, NextAction::RestoreScan)
        } else if error.is::<crate::wallet::FeeCeilingExceeded>() {
            (Reason::FeeCeilingExceeded, NextAction::ReviewFeePolicy)
        } else if self.phase == Phase::Submit {
            (
                Reason::SubmissionUnknown,
                NextAction::ReconcileRetainedInputs,
            )
        } else if matches!(self.phase, Phase::RefreshInputs | Phase::ValidateInputs)
            && self.work.is_some_and(|work| work.tx.is_some())
        {
            (
                Reason::InputReconciliation,
                NextAction::ReconcileRetainedInputs,
            )
        } else {
            (
                Reason::UnclassifiedFailure,
                NextAction::InspectRedactedError,
            )
        };
        self.defer(reason, next, WaitEvidence::Due, None);
    }
}
