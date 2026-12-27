//! Bounded polling loop and process shutdown.
use crate::{
    config::Config,
    store::Store,
    worker::{Progress, Worker},
};
use anyhow::Result;
use oracle_node::chain::rpc;
use serde_json::json;
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

pub fn run(config: Config) -> Result<()> {
    let stop = Arc::new(AtomicBool::new(false));
    let signal = Arc::clone(&stop);
    ctrlc::set_handler(move || signal.store(true, Ordering::SeqCst))?;
    // V2 accepted-transaction pages can exceed the generic 8 MiB RPC default.
    // Proof workers remain bounded by the shared RPC lane limit.
    let rpc = rpc::shared_with_response_limit(&config.rpc_address, 32 * 1024 * 1024)?;
    // A long historical chain query can occupy the per-connection handler
    // for the same RPC that verifies new receipts. Keep one stream for audits.
    let audit = rpc::shared_with_response_limit(&config.rpc_address, 32 * 1024 * 1024)?;
    let mut worker = Worker::with_audit_rpc(config.clone(), rpc.clone(), audit)?;
    let chain_wake = crate::chain_wake::ChainWake::new(rpc.clone())?;
    let index_wake = crate::index_wake::IndexWake::new(&config.indexer_db)?;
    let mut off_chain_since = None;
    while !stop.load(Ordering::SeqCst) {
        let observed = rpc.chain_event_cursor();
        let outcome = worker.step();
        let catching_up = matches!(outcome, Ok(Progress::IndexerCatchingUp));
        let made_progress = match outcome {
            Ok(Progress::IndexerCatchingUp) => {
                if off_chain_warning_due(
                    &mut off_chain_since,
                    Instant::now(),
                    Duration::from_secs(30),
                ) {
                    eprintln!(
                        "{}",
                        json!({"event":"oracle_main_indexer_catching_up","threshold_seconds":30})
                    );
                }
                false
            }
            Ok(Progress::Idle | Progress::Unresolved(_) | Progress::CatchingUp) => {
                off_chain_since = None;
                false
            }
            Ok(progress) => {
                off_chain_since = None;
                eprintln!(
                    "{}",
                    json!({"event":"oracle_main_progress","progress":format!("{progress:?}")})
                );
                true
            }
            Err(error) => {
                off_chain_since = None;
                eprintln!(
                    "{}",
                    json!({"event":"oracle_main_error","error":error.to_string()})
                );
                false
            }
        };
        if !made_progress {
            let pending = matches!(worker.has_unresolved(), Ok(true));
            if pending || catching_up {
                index_wake.arm(worker.last_index_version(), catching_up);
            }
            if pending {
                chain_wake.arm(observed);
            }
            wait_or_stop(
                &stop,
                Duration::from_millis(config.poll_interval_ms.min(250)),
            );
            if pending || catching_up {
                index_wake.arm(None, false);
            }
        }
    }
    worker.cancel();
    Ok(())
}

fn off_chain_warning_due(since: &mut Option<Instant>, now: Instant, threshold: Duration) -> bool {
    match since {
        Some(start) if now.duration_since(*start) >= threshold => {
            *start = now;
            true
        }
        Some(_) => false,
        None => {
            *since = Some(now);
            false
        }
    }
}

pub fn status(journal: &Path) -> Result<serde_json::Value> {
    let store = Store::open(journal)?;
    Ok(json!({
        "pending":store.pending()?.len(),
        "confirmed":store.confirmed()?.len(),
        "earned_reward_sompi":store.earned_reward_sompi()?.to_string(),
    }))
}

thread_local! {
    static READY: Arc<AtomicBool> = Arc::new(AtomicBool::new(false));
}

/// A separate readiness bit survives unrelated park calls on the dispatch thread.
pub(crate) struct Dispatcher {
    owner: thread::Thread,
    ready: Arc<AtomicBool>,
}

impl Dispatcher {
    pub(crate) fn current() -> Self {
        Self {
            owner: thread::current(),
            ready: READY.with(Arc::clone),
        }
    }

    pub(crate) fn notify(&self) {
        if !self.ready.swap(true, Ordering::Release) {
            self.owner.unpark();
        }
    }
}

pub fn wait_or_stop(stop: &AtomicBool, duration: Duration) {
    let start = Instant::now();
    READY.with(|ready| {
        while !stop.load(Ordering::SeqCst) && !ready.swap(false, Ordering::Acquire) {
            let remaining = duration.saturating_sub(start.elapsed());
            if remaining.is_zero() {
                break;
            }
            // Preserve shutdown responsiveness and ignore stale or spurious tokens.
            thread::park_timeout(remaining.min(Duration::from_millis(100)));
        }
    });
}

#[cfg(test)]
mod liveness_tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn idle_wake_survives_consumed_token_and_coalesces() {
        let stop = AtomicBool::new(false);
        let mut lane = crate::scheduler::Lane::new_notifying(1);
        assert!(lane.start("job".into(), || 1));
        // Simulate unrelated blocking code consuming the thread's park token.
        thread::park_timeout(Duration::from_millis(250));
        assert_eq!(lane.poll(), vec![("job".into(), 1)]);
        let start = Instant::now();
        wait_or_stop(&stop, Duration::from_millis(250));
        assert!(start.elapsed() < Duration::from_millis(200));
        let mut collection = crate::scheduler::Lane::new(1);
        assert!(collection.start("api".into(), || 2));
        thread::current().unpark();
        let start = Instant::now();
        wait_or_stop(&stop, Duration::from_millis(40));
        assert!(start.elapsed() >= Duration::from_millis(35));
        assert_eq!(collection.poll(), vec![("api".into(), 2)]);

        let notify = Dispatcher::current();
        notify.notify();
        notify.notify();
        wait_or_stop(&stop, Duration::from_millis(250));
        assert!(!READY.with(|ready| ready.load(Ordering::Acquire)));
    }

    #[test]
    fn off_chain_warning_is_delayed_and_rate_limited() {
        let start = Instant::now();
        let mut since = None;
        let threshold = Duration::from_secs(30);
        assert!(!off_chain_warning_due(&mut since, start, threshold));
        assert!(!off_chain_warning_due(
            &mut since,
            start + Duration::from_secs(29),
            threshold
        ));
        assert!(off_chain_warning_due(
            &mut since,
            start + threshold,
            threshold
        ));
        assert!(!off_chain_warning_due(
            &mut since,
            start + Duration::from_secs(31),
            threshold
        ));
        assert!(off_chain_warning_due(
            &mut since,
            start + Duration::from_secs(60),
            threshold
        ));
        since = None;
        assert!(!off_chain_warning_due(
            &mut since,
            start + Duration::from_secs(61),
            threshold
        ));
    }

    #[test]
    fn reorg_commit_during_step_wakes_before_idle_fallback() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("jobs.sqlite3");
        let writer = rusqlite::Connection::open(&path)?;
        writer.execute_batch(
            "PRAGMA journal_mode=WAL;
            CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT);
            INSERT INTO meta VALUES('schema_version','1'),('jobs_revision','1');",
        )?;
        writer.execute("INSERT INTO meta VALUES('cursor',?1)", ["aa".repeat(32)])?;
        let mut db = crate::indexer::IndexerReader::open(&path)?;
        let wake = crate::index_wake::IndexWake::new(&path)?;
        let observed = db.version()?;
        // Simulate a replacement cursor committed during live validation.
        writer.execute(
            "UPDATE meta SET value=?1 WHERE key='cursor'",
            ["bb".repeat(32)],
        )?;
        assert_eq!(observed.revision, db.version()?.revision);
        let before = Instant::now();
        wake.arm(Some(&observed), true);
        wait_or_stop(&AtomicBool::new(false), Duration::from_millis(250));
        eprintln!("commit to wake {} us", before.elapsed().as_micros());
        assert!(before.elapsed() < Duration::from_millis(180));
        Ok(())
    }
}
