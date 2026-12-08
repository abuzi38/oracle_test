//! Complete fixed ASCII events fit below the rolling logger's truncation bound.
use super::state::{Resolution, Watch};
use crate::delivery::diagnostics::{NextAction, Operation, Phase, Reason, TerminalDisposition};
use serde_json::json;
use std::time::Instant;

#[derive(Clone, Copy)]
pub(super) enum EventKind {
    Observation,
    WaitExceeded,
    Progress,
    SampleReplaced,
    Resolved,
}
pub(crate) struct DiagnosticEvent {
    kind: EventKind,
    watch: Watch,
    age: Option<u64>,
    phase_age: Option<u64>,
    retry_after: Option<u64>,
    stale: bool,
    warning_active: bool,
    executor_alive: Option<bool>,
    service_ages: [Option<u64>; 3],
    disposition: Option<TerminalDisposition>,
}
impl DiagnosticEvent {
    pub(super) fn observed(
        kind: EventKind,
        watch: Watch,
        now: Instant,
        stale: bool,
        alive: Option<bool>,
        warning_active: bool,
        service_ages: [Option<u64>; 3],
    ) -> Self {
        Self {
            kind,
            watch,
            age: Some(now.saturating_duration_since(watch.due_since).as_secs()),
            phase_age: Some(now.saturating_duration_since(watch.phase_since).as_secs()),
            retry_after: watch
                .retry_at
                .map(|until| until.saturating_duration_since(now).as_secs()),
            stale,
            warning_active,
            executor_alive: alive,
            service_ages,
            disposition: None,
        }
    }
    pub(super) fn resolved(mut watch: Watch, resolution: Resolution, compatible: bool) -> Self {
        watch.work = resolution.work;
        Self {
            kind: if compatible {
                EventKind::Resolved
            } else {
                EventKind::SampleReplaced
            },
            watch,
            age: None,
            phase_age: None,
            retry_after: None,
            stale: false,
            warning_active: false,
            executor_alive: None,
            service_ages: [None; 3],
            disposition: Some(resolution.disposition),
        }
    }
    pub(crate) fn render(&self) -> String {
        let event = match self.kind {
            EventKind::Observation => "financial_observation",
            EventKind::WaitExceeded => "financial_wait_exceeded",
            EventKind::Progress => "financial_progress",
            EventKind::SampleReplaced => "financial_sample_replaced",
            EventKind::Resolved => "financial_resolved",
        };
        let reason = match self.kind {
            EventKind::Resolved => "terminal_disposition_observed",
            EventKind::Progress => "durable_lifecycle_progress",
            _ => self
                .watch
                .reason
                .map(reason)
                .unwrap_or("no_new_progress_observed"),
        };
        let action = if self.disposition.is_some() {
            "no_new_spend"
        } else {
            self.watch
                .next
                .map(next)
                .unwrap_or("inspect_redacted_error")
        };
        let value = json!({
            "event":event,
            "job_id":hex::encode(self.watch.work.job.bytes()),
            "txid":self.watch.work.tx.map(|id|hex::encode(id.bytes())),
            "operation":operation(self.watch.work.operation),
            "phase":phase(self.watch.phase),
            "phase_age_seconds":self.phase_age,
            "budget_basis":super::monitor::budget_basis(self.watch.phase),
            "unavailable_context_phase":self.watch.unavailable_phase.map(phase),
            "reason":reason,
            "next_action":action,
            "no_progress_seconds":self.age,
            "retry_after_seconds":self.retry_after,
            "context_stale":self.stale,
            "warning_active":self.warning_active,
            "executor_alive":self.executor_alive,
            "scanner_service_age_seconds":self.service_ages[0],
            "executor_service_age_seconds":self.service_ages[1],
            "collection_service_age_seconds":self.service_ages[2],
            "coverage":"sampled",
            "accepted_progress_age":"unknown",
            "disposition":self.disposition.map(|value|match value {
                TerminalDisposition::Confirmed=>"confirmed",
                TerminalDisposition::StoppedUnsent=>"stopped_unsent",
            }),
        });
        // Values are fixed enums, IDs and scalars. Keep the defensive fallback
        // complete too; never let the generic logger chop structured JSON.
        match serde_json::to_string(&value) {
            Ok(line) if line.is_ascii() && line.len() <= 900 => line,
            _ => "{\"event\":\"diagnostics_unavailable\",\"coverage\":\"sampled\"}".to_owned(),
        }
    }
}
fn operation(value: Operation) -> &'static str {
    match value {
        Operation::Activation => "activation",
        Operation::Admission => "admission",
        Operation::Receipt => "receipt",
        Operation::Unknown => "unknown",
    }
}
fn phase(value: Phase) -> &'static str {
    match value {
        Phase::CheckLocal => "check_local",
        Phase::CheckFinality => "check_finality",
        Phase::CheckMempool => "check_mempool",
        Phase::RefreshInputs => "refresh_inputs",
        Phase::ReadLiveJob => "read_live_job",
        Phase::SignVariant => "sign_variant",
        Phase::SignFresh => "sign_fresh",
        Phase::ValidateInputs => "validate_inputs",
        Phase::CommitIntent => "commit_intent",
        Phase::Submit => "submit",
    }
}
fn reason(value: Reason) -> &'static str {
    match value {
        Reason::RetryScheduled => "retry_scheduled",
        Reason::ClockNotDue => "clock_not_due",
        Reason::TransactionNotFinal => "transaction_not_final",
        Reason::ScanUnhealthy => "scan_unhealthy",
        Reason::JobStopped => "job_stopped",
        Reason::UnsupportedHistory => "unsupported_history",
        Reason::MempoolObserved => "mempool_observed",
        Reason::SubmissionUnknown => "submission_unknown",
        Reason::InputReconciliation => "input_reconciliation",
        Reason::FeeCeilingExceeded => "fee_ceiling_exceeded",
        Reason::UnclassifiedFailure => "unclassified_failure",
    }
}
fn next(value: NextAction) -> &'static str {
    match value {
        NextAction::RetryAfter => "retry_after",
        NextAction::AwaitProfileClock => "await_profile_clock",
        NextAction::AwaitChainEvidence => "await_chain_evidence",
        NextAction::RestoreScan => "restore_scan",
        NextAction::ReconcileRetainedInputs => "reconcile_retained_inputs",
        NextAction::ReviewFeePolicy => "review_fee_policy",
        NextAction::InspectRedactedError => "inspect_redacted_error",
        NextAction::NoNewSpend => "no_new_spend",
    }
}
