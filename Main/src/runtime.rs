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
    let mut worker = Worker::new(config.clone(), rpc)?;
    let mut off_chain_since = None;
    while !stop.load(Ordering::SeqCst) {
        let made_progress = match worker.step() {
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
            wait_or_stop(
                &stop,
                Duration::from_millis(config.poll_interval_ms.min(250)),
            );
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

pub fn wait_or_stop(stop: &AtomicBool, duration: Duration) {
    let mut remaining = duration;
    while !stop.load(Ordering::SeqCst) && !remaining.is_zero() {
        let slice = remaining.min(Duration::from_millis(100));
        thread::sleep(slice);
        remaining = remaining.saturating_sub(slice);
    }
}

#[cfg(test)]
mod liveness_tests {
    use super::*;
    use std::time::Instant;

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
}
