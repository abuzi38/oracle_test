//! Standalone read-only observer. It owns no wallet and submits no transactions.
use anyhow::{Context, Result, bail};
use oracle_job_indexer::{
    chain::{CaptureRace, Source},
    config::Config,
    engine,
    protocol::Recognizer,
    store::Store,
};
use oracle_node::chain::rpc::{DirectRpc, Rpc};
use serde_json::json;
use std::{
    fs::{File, OpenOptions},
    os::fd::AsRawFd,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

static STOP: AtomicBool = AtomicBool::new(false);

/// A selected-chain change during capture is routine. Report it only if the
/// observer cannot complete any capture for a sustained period.
#[derive(Default)]
struct CaptureRaceState {
    first: Option<Instant>,
    last_warning: Option<Instant>,
    count: usize,
}

impl CaptureRaceState {
    fn record(&mut self, now: Instant) -> Option<usize> {
        let first = *self.first.get_or_insert(now);
        self.count = self.count.saturating_add(1);
        if now.duration_since(first) >= Duration::from_secs(30)
            && self
                .last_warning
                .is_none_or(|last| now.duration_since(last) >= Duration::from_secs(30))
        {
            self.last_warning = Some(now);
            Some(self.count)
        } else {
            None
        }
    }

    fn clear(&mut self) {
        *self = Self::default();
    }
}

extern "C" fn stop(_: libc::c_int) {
    STOP.store(true, Ordering::Relaxed);
}

fn main() {
    if let Err(error) = run() {
        eprintln!("oracle-job-indexer: {error:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let mut config_path = PathBuf::from("config.json");
    let mut command = "run";
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--config" => {
                config_path = PathBuf::from(args.next().context("--config needs a file")?)
            }
            "run" => command = "run",
            "once" => command = "once",
            "list" => command = "list",
            "status" => command = "status",
            "check" => command = "check",
            "compact" => command = "compact",
            "--help" | "-h" => {
                println!(
                    "Usage: oracle-job-indexer [--config FILE] [run|once|list|status|check|compact]\n\nrun      Observe accepted mainnet transactions continuously.\nonce     Capture one bounded batch and print status.\nlist     Print active jobs as JSON from the local database.\nstatus   Print saved cursor and job count.\ncheck    Check RPC synchronization without changing the database.\ncompact  Reclaim SQLite space while the observer is stopped."
                );
                return Ok(());
            }
            "--version" => {
                println!("{}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            _ => bail!("unknown argument {arg}; see --help"),
        }
    }
    let config = Config::load(&config_path)?;
    if command == "list" || command == "status" {
        anyhow::ensure!(config.database.exists(), "database does not exist");
        let store = Store::open(&config.database)?;
        let value = if command == "list" {
            json!(store.current_jobs()?)
        } else {
            json!({"cursor":store.cursor()?, "active_jobs":store.current_jobs()?.len()})
        };
        println!("{}", serde_json::to_string_pretty(&value)?);
        return Ok(());
    }
    if command == "compact" {
        anyhow::ensure!(config.database.exists(), "database does not exist");
        let _lock = lock_database(&config.database)?;
        let mut store = Store::open(&config.database)?;
        store.compact_offline()?;
        println!("{}", json!({"cursor":store.cursor()?, "compacted":true}));
        return Ok(());
    }
    let rpc: Arc<dyn Rpc> = Arc::new(DirectRpc::new(&config.rpc_endpoint)?);
    let mut source = Source::new(rpc.clone());
    if command == "check" {
        println!(
            "{}",
            json!({"network":"kaspa-mainnet", "selected_tip":source.tip()?})
        );
        return Ok(());
    }
    if let Some(parent) = config.database.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let _lock = lock_database(&config.database)?;
    let mut store = Store::open(&config.database)?;
    let recognizer = Recognizer::new()?;
    unsafe {
        libc::signal(libc::SIGINT, stop as *const () as libc::sighandler_t);
        libc::signal(libc::SIGTERM, stop as *const () as libc::sighandler_t);
    }
    let mut consecutive_races = 0;
    let mut race_state = CaptureRaceState::default();
    loop {
        if STOP.load(Ordering::Relaxed) {
            break;
        }
        let observed = rpc.chain_event_cursor();
        let result = capture(&mut source, &mut store, &recognizer);
        match result {
            Ok((anchors, changes, more)) => {
                consecutive_races = 0;
                race_state.clear();
                if command == "once" {
                    println!(
                        "{}",
                        json!({"cursor":store.cursor()?,"anchors":anchors,"changes":changes,"more":more,"active_jobs":store.current_jobs()?.len()})
                    );
                    break;
                }
                if anchors > 0 {
                    continue;
                }
                if let Some(cursor) = observed {
                    rpc.wait_for_chain_change(cursor, Duration::from_millis(config.poll_ms));
                } else {
                    thread::sleep(Duration::from_millis(config.poll_ms));
                }
            }
            Err(error) => {
                if command == "once" {
                    return Err(error);
                }
                if error.downcast_ref::<CaptureRace>().is_some() {
                    if let Some(count) = race_state.record(Instant::now()) {
                        eprintln!(
                            "selected chain changed during {count} consecutive captures over at least 30s; cursor retained"
                        );
                    }
                } else {
                    race_state.clear();
                    eprintln!("capture deferred; cursor retained: {error:#}");
                }
                let delay = retry_delay(&error, config.poll_ms, &mut consecutive_races);
                if !delay.is_zero() {
                    thread::sleep(delay);
                }
            }
        }
    }
    Ok(())
}

fn retry_delay(error: &anyhow::Error, poll_ms: u64, consecutive_races: &mut usize) -> Duration {
    if error.downcast_ref::<CaptureRace>().is_some() {
        *consecutive_races = consecutive_races.saturating_add(1);
        if *consecutive_races <= 3 {
            Duration::ZERO
        } else {
            Duration::from_millis(100)
        }
    } else {
        *consecutive_races = 0;
        Duration::from_millis(poll_ms.clamp(100, 1000))
    }
}

fn capture(
    source: &mut Source,
    store: &mut Store,
    recognizer: &Recognizer,
) -> Result<(usize, usize, bool)> {
    if store.cursor()?.is_none() {
        let tip = source.tip()?;
        store.initialize(&tip)?;
        eprintln!("Observation starts at selected tip {tip}");
    }
    let cursor = store.cursor()?.context("capture cursor missing")?;
    let batch = source.poll(&cursor)?;
    store.rewind(&batch.removed, &batch.ancestor)?;
    let mut changes = 0;
    for anchor in &batch.anchors {
        changes += engine::apply_anchor(store, recognizer, anchor)?;
    }
    Ok((batch.anchors.len(), changes, batch.more))
}

fn lock_database(path: &Path) -> Result<File> {
    let lock_path = path.with_extension("sqlite3.lock");
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lock_path)?;
    let result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    anyhow::ensure!(result == 0, "another capture process owns this database");
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;
    use oracle_job_indexer::chain::CaptureRace;

    #[test]
    fn expected_branch_races_warn_only_after_continuous_stall() {
        let start = std::time::Instant::now();
        let mut races = CaptureRaceState::default();
        assert_eq!(races.record(start), None);
        assert_eq!(races.record(start + Duration::from_secs(29)), None);
        assert_eq!(races.record(start + Duration::from_secs(30)), Some(3));
        assert_eq!(races.record(start + Duration::from_secs(40)), None);
        assert_eq!(races.record(start + Duration::from_secs(60)), Some(5));
        races.clear();
        assert_eq!(races.record(start + Duration::from_secs(61)), None);
        assert_eq!(races.record(start + Duration::from_secs(90)), None);
    }

    #[test]
    fn validation_races_retry_immediately_then_back_off_briefly() {
        let race = anyhow::Error::new(CaptureRace::ReplacementBranchChanged);
        let mut consecutive = 0;
        for _ in 0..3 {
            assert_eq!(retry_delay(&race, 1000, &mut consecutive), Duration::ZERO);
        }
        assert_eq!(
            retry_delay(&race, 1000, &mut consecutive),
            Duration::from_millis(100)
        );
        assert_eq!(consecutive, 4);
    }

    #[test]
    fn other_errors_keep_configured_backoff_and_reset_race_count() {
        let race = anyhow::Error::new(CaptureRace::ReplacementBranchChanged);
        let reorganization = anyhow::Error::new(CaptureRace::ReorganizationChanged);
        let other = anyhow::anyhow!("RPC unavailable");
        let mut consecutive = 0;
        assert_eq!(retry_delay(&race, 1000, &mut consecutive), Duration::ZERO);
        assert_eq!(
            retry_delay(&other, 1000, &mut consecutive),
            Duration::from_millis(1000)
        );
        assert_eq!(consecutive, 0);
        assert_eq!(retry_delay(&race, 1000, &mut consecutive), Duration::ZERO);
        assert_eq!(
            retry_delay(&reorganization, 1000, &mut consecutive),
            Duration::ZERO
        );
    }
}
