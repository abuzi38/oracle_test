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
        let state = json!({
            "counts": status["counts"],
            "discovery_error": status["discovery_error"],
            "discovery_failure": status["discovery_failure"],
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
        let mut summary = status.clone();
        summary["event"] = json!("oracle_status");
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

#[cfg(test)]
#[path = "daemon_log_tests.rs"]
mod tests;
