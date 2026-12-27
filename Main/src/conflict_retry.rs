//! Scheduling hints only. Neither a timer nor a changed tip releases an intent.
use std::time::{Duration, Instant};

pub(crate) struct Retry {
    job: String,
    head: String,
    scan_head: Option<String>,
    due: Instant,
    attempts: u8,
    empty_at: Option<String>,
}

impl Retry {
    /// Record the projection at dispatch, only after the pool accepts the scan.
    pub(crate) fn scan_started(&mut self) {
        self.scan_head = Some(self.head.clone());
    }

    /// A new projection only requests another proof. It never authorizes a send.
    pub(crate) fn hint(&mut self, now: Instant, job: &str, head: &str) -> bool {
        if self.job != job || self.head == head {
            return false;
        }
        self.head = head.to_owned();
        self.due = now;
        self.attempts = 0;
        true
    }
    pub(crate) fn new(job: &str, head: &str) -> Self {
        Self {
            job: job.to_owned(),
            head: head.to_owned(),
            scan_head: None,
            due: Instant::now(),
            attempts: 0,
            empty_at: None,
        }
    }

    pub(crate) fn defer(&mut self, now: Instant, empty_at: Option<&str>, own: bool) {
        let scan_head = self.scan_head.take();
        // An older empty scan cannot consume a successor hint received in flight.
        // Leave the hint due for one paced check. Errors keep their usual delay.
        if !own && empty_at.is_some() && scan_head.is_some_and(|head| head != self.head) {
            return;
        }
        self.attempts = self.attempts.saturating_add(1);
        let delay = if own {
            // Own acceptance is handled independently by the pending proof lane.
            5000
        } else if empty_at.is_some() {
            match self.attempts {
                1 => 100,
                2 => 200,
                3..=8 => 400,
                9 => 1000,
                10 => 2000,
                _ => 5000,
            }
        } else {
            // A real RPC failure must not turn every new tip into another error.
            match self.attempts {
                1 => 500,
                2 => 1000,
                3 => 2000,
                _ => 5000,
            }
        };
        self.empty_at = empty_at.map(str::to_owned);
        self.due = now + Duration::from_millis(delay);
    }

    pub(crate) fn ready(&self, now: Instant, tip: &str) -> bool {
        now >= self.due
            || (self.attempts <= 8 && self.empty_at.as_deref().is_some_and(|t| t != tip))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn successor_shortens_a_stalled_retry_only_once() {
        let now = Instant::now();
        let mut r = Retry::new("j", "h0");
        for _ in 0..15 {
            r.defer(now, Some("a"), false);
        }
        assert!(!r.hint(now, "other", "h1"));
        assert!(!r.hint(now, "j", "h0"));
        assert!(!r.ready(now, "a"));
        assert!(r.hint(now, "j", "h1"));
        assert!(r.ready(now, "a"));
        r.defer(now, Some("a"), false);
        assert!(!r.hint(now, "j", "h1"));
        assert!(!r.ready(now, "a"));
        assert!(r.hint(now, "j", "h2"));
    }
    #[test]
    fn older_empty_scan_preserves_latest_successor_for_one_follow_up() {
        let start = Instant::now();
        let mut r = Retry::new("j", "h0");
        r.defer(start, Some("a"), false);
        assert!(r.ready(start, "b"));
        r.scan_started();
        assert!(r.hint(start, "j", "h1"));
        assert!(r.hint(start, "j", "h2"));
        let done = start + Duration::from_millis(30);
        r.defer(done, Some("b"), false);
        assert!(
            r.ready(done, "b"),
            "an older empty result delayed the new head"
        );
        assert!(!r.hint(done, "j", "h2"));

        // The next scan already includes the hint. A repeated empty result
        // must resume the normal delay even if the same head is seen again.
        r.scan_started();
        assert!(!r.hint(done, "j", "h2"));
        r.defer(done, Some("b"), false);
        assert!(!r.ready(done + Duration::from_millis(99), "b"));
        assert!(r.ready(done + Duration::from_millis(100), "b"));
    }

    #[test]
    fn mid_scan_hint_preserves_rpc_and_own_acceptance_delays() {
        let now = Instant::now();
        for (own, delay) in [(false, 500), (true, 5000)] {
            let mut r = Retry::new("j", "h0");
            r.scan_started();
            assert!(r.hint(now, "j", "h1"));
            r.defer(now, None, own);
            assert!(!r.ready(now + Duration::from_millis(delay - 1), "different"));
            assert!(r.ready(now + Duration::from_millis(delay), "different"));
        }
    }

    #[test]
    fn early_tip_is_a_hint_only_after_empty_reads() {
        let now = Instant::now();
        let mut r = Retry::new("j", "h");
        r.defer(now, Some("a"), false);
        assert!(!r.ready(now, "a"));
        assert!(r.ready(now, "b"));
        assert!(r.ready(now + Duration::from_millis(100), "a"));
        r.defer(now, None, false);
        assert!(!r.ready(now, "b"));
        r.defer(now, None, true);
        assert!(!r.ready(now + Duration::from_secs(4), "b"));
    }
    #[test]
    fn backoff_is_bounded_even_if_the_tip_keeps_changing() {
        let mut r = Retry::new("j", "h");
        let now = Instant::now();
        for _ in 0..300 {
            r.defer(now, Some("a"), false);
        }
        assert!(!r.ready(now + Duration::from_secs(4), "b"));
        assert!(r.ready(now + Duration::from_secs(5), "b"));
    }
}
