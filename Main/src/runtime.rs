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
    time::Duration,
};

pub fn run(config: Config) -> Result<()> {
    let stop = Arc::new(AtomicBool::new(false));
    let signal = Arc::clone(&stop);
    ctrlc::set_handler(move || signal.store(true, Ordering::SeqCst))?;
    // V2 accepted-transaction pages can exceed the generic 8 MiB RPC default.
    // Proof workers remain bounded by the shared RPC lane limit.
    let rpc = rpc::shared_with_response_limit(&config.rpc_address, 32 * 1024 * 1024)?;
    let mut worker = Worker::new(config.clone(), rpc)?;
    while !stop.load(Ordering::SeqCst) {
        let made_progress = match worker.step() {
            Ok(Progress::Idle | Progress::Unresolved(_)) => false,
            Ok(progress) => {
                eprintln!(
                    "{}",
                    json!({"event":"oracle_main_progress","progress":format!("{progress:?}")})
                );
                true
            }
            Err(error) => {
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
