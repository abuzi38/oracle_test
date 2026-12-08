//! Compact daemon heartbeats; explicit CLI inspection keeps its complete JSON.
use serde_json::{Value, json};
use std::time::{Duration, Instant};

const HEARTBEAT: Duration = Duration::from_secs(60);

#[derive(Default)]
pub(super) struct StatusLog {
    last_emit: Option<Instant>,
    last_state: Option<Value>,
    scans: u64,
    unchanged: u64,
    reorganizations: u64,
    view_changes: u64,
    discovered: u64,
}

impl StatusLog {
    pub(super) fn record(&mut self, status: &Value, now: Instant) -> Option<Value> {
        self.scans = self.scans.saturating_add(1);
        self.discovered = self
            .discovered
            .saturating_add(status["discovered"].as_u64().unwrap_or(0));
        match status["scan_activity"].as_str() {
            Some("unchanged") => self.unchanged = self.unchanged.saturating_add(1),
            Some("reorganization") => self.reorganizations = self.reorganizations.saturating_add(1),
            Some("view_changed") => self.view_changes = self.view_changes.saturating_add(1),
            _ => {}
        }
        // Cursor and idle state can change at block frequency without changing
        // operator-visible work. Include their latest values in the heartbeat.
        let counts = bounded_counts(status);
        let failure = bounded_failure(status);
        let state = json!({
            "counts": counts,
            "discovery_error": status["discovery_error"].as_bool().unwrap_or(true),
            "discovery_failure": failure,
        });
        let elapsed = self
            .last_emit
            .map(|last| now.saturating_duration_since(last))
            .unwrap_or_default();
        if self.last_state.as_ref() == Some(&state)
            && elapsed < HEARTBEAT
            && status["discovery_error"] != true
            && self.discovered == 0
        {
            return None;
        }
        let mut summary = json!({
            "event":"oracle_status",
            "counts":counts,
            "discovery_error":status["discovery_error"].as_bool().unwrap_or(true),
            "discovery_failure":failure,
            "cursor":bounded_cursor(status),
            "scan_activity":bounded_activity(status),
            "fifty_worker_idle":status["fifty_worker_idle"].as_bool(),
        });
        summary["scan_metrics"] = json!({
            "elapsed_ms": elapsed.as_millis() as u64,
            "scans": self.scans,
            "unchanged": self.unchanged,
            "reorganizations": self.reorganizations,
            "view_changes": self.view_changes,
            "discovered": self.discovered,
        });
        self.last_state = Some(state);
        self.last_emit = Some(now);
        self.scans = 0;
        self.unchanged = 0;
        self.reorganizations = 0;
        self.view_changes = 0;
        self.discovered = 0;
        Some(summary)
    }
}

fn bounded_counts(status: &Value) -> Value {
    let mut counts = json!({});
    for key in [
        "jobs",
        "fifty_jobs",
        "reports",
        "wallet_cells",
        "wallet_transactions",
    ] {
        counts[key] = status["counts"][key]
            .as_u64()
            .map_or(Value::Null, |value| json!(value));
    }
    counts
}
fn bounded_failure(status: &Value) -> Value {
    if status["discovery_error"] == false {
        return Value::Null;
    }
    let phase = status["discovery_failure"]["phase"]
        .as_str()
        .unwrap_or("unknown");
    let phase = match phase {
        "readiness" | "accepted_chain" | "job_validation" | "fifty_tracking"
        | "reward_tracking" | "wallet_delta" | "commit" | "reorganization" | "prune"
        | "collections" | "scheduling" => phase,
        _ => "unknown",
    };
    json!({"phase":phase})
}
fn bounded_cursor(status: &Value) -> Value {
    status["cursor"]
        .as_str()
        .filter(|value| {
            value.len() == 64
                && value
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        })
        .map_or(Value::Null, |value| json!(value))
}
fn bounded_activity(status: &Value) -> &'static str {
    match status["scan_activity"].as_str() {
        Some("unchanged") => "unchanged",
        Some("reorganization") => "reorganization",
        Some("view_changed") => "view_changed",
        Some("advance") => "advance",
        Some("failed") => "failed",
        _ => "unknown",
    }
}
