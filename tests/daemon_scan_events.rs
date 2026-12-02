//! Deterministic accepted-chain catch-up and notification waits; no live sockets.
use anyhow::{Context, Result, bail};
use oracle_node::{
    chain::{Chain, rpc::Rpc},
    config::{Config, now},
    daemon::Daemon,
};
use serde_json::{Value, json};
use std::{
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
fn hash(n: u64) -> String {
    format!("{n:064x}")
}
struct Fixture {
    timestamp_ms: u64,
    tip: Mutex<u64>,
    epoch: Mutex<u64>,
    changed: Condvar,
    notifications: AtomicBool,
    fail: AtomicBool,
}
impl Fixture {
    fn new(tip: u64) -> Arc<Self> {
        Arc::new(Self {
            timestamp_ms: now() * 1000,
            tip: Mutex::new(tip),
            epoch: Mutex::new(0),
            changed: Condvar::new(),
            notifications: AtomicBool::new(true),
            fail: AtomicBool::new(false),
        })
    }
    fn advance(&self, tip: u64) {
        *self.tip.lock().unwrap() = tip;
        if self.notifications.load(Ordering::Acquire) {
            *self.epoch.lock().unwrap() += 1;
            self.changed.notify_all();
        }
    }
}
impl Rpc for Fixture {
    fn call(&self, method: &str, p: &Value) -> Result<Value> {
        if self.fail.load(Ordering::Acquire) {
            bail!("disconnected fixture");
        }
        Ok(match method {
            "getInfo" => json!({"isSynced":true,"isUtxoIndexed":true}),
            "getBlockDagInfo" => json!({"networkName":"kaspa-mainnet","pastMedianTime":now()*1000}),
            "getVirtualChainFromBlock" => {
                let start =
                    u64::from_str_radix(p["startHash"].as_str().context("start missing")?, 16)?;
                let tip = *self.tip.lock().unwrap();
                let added = ((start + 1)..=tip).map(hash).collect::<Vec<_>>();
                json!({"removedChainBlockHashes":[],"addedChainBlockHashes":added,"acceptedTransactionIds":added.iter().map(|h|json!({"acceptingBlockHash":h,"acceptedTransactionIds":[]})).collect::<Vec<_>>()})
            }
            "getBlock" => {
                let id = p["hash"].as_str().context("hash missing")?;
                let n = u64::from_str_radix(id, 16)?;
                json!({"block":{"verboseData":{"hash":id,"selectedParentHash":hash(n-1),"isChainBlock":true},"header":{"timestamp":self.timestamp_ms,"blueScore":n},"transactions":[]}})
            }
            _ => bail!("unexpected fixture RPC: {method}"),
        })
    }
    fn chain_event_cursor(&self) -> Option<u64> {
        self.notifications
            .load(Ordering::Acquire)
            .then(|| *self.epoch.lock().unwrap())
    }
    fn wait_for_chain_change(&self, observed: u64, timeout: Duration) -> bool {
        let current = self.epoch.lock().unwrap();
        let (current, _) = self
            .changed
            .wait_timeout_while(current, timeout, |current| *current == observed)
            .unwrap();
        *current != observed
    }
}
fn daemon(root: &std::path::Path, rpc: Arc<Fixture>) -> Result<Daemon> {
    let config = Config::from_value(
        &json!({"network":"kaspa-mainnet","database":root.join("state.sqlite3"),"wallet":root.join("absent-wallet.json"),"compiler":concat!(env!("CARGO_MANIFEST_DIR"),"/bin/silverc"),"poll_seconds":5,"start_block":hash(1),"scan":{"max_anchors_per_scan":2}}),
        root,
    )?;
    let chain = Chain::with_limits(rpc, &config.compiler, config.scan.clone())?;
    Daemon::new(config, chain, true)
}
#[test]
fn catchup_commits_each_bounded_batch_without_poll_pause_in_observe_mode() -> Result<()> {
    let root = tempfile::tempdir()?;
    let rpc = Fixture::new(7);
    let mut node = daemon(root.path(), rpc)?;
    // A full final batch conservatively asks for one final empty scan.
    for (cursor, more) in [(3, true), (5, true), (7, true), (7, false)] {
        let status = node.tick()?;
        assert_eq!(status["discovery_error"], false);
        assert_eq!(status["discovery_more"], more);
        assert_eq!(
            node.store.get_cursor()?.as_deref(),
            Some(hash(cursor).as_str())
        );
        assert_eq!(
            node.next_scan_delay()?,
            if more {
                Duration::ZERO
            } else {
                Duration::from_secs(5)
            }
        );
    }
    assert!(!root.path().join("absent-wallet.json").exists());
    Ok(())
}
#[test]
fn notification_wakes_tip_and_event_during_scan_window_is_not_lost() -> Result<()> {
    let root = tempfile::tempdir()?;
    let rpc = Fixture::new(2);
    let mut node = daemon(root.path(), rpc.clone())?;
    let observed = rpc.chain_event_cursor();
    node.tick()?;
    let trigger = rpc.clone();
    let producer = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(20));
        trigger.advance(3);
    });
    assert!(node.wait_for_scan_event(observed, Duration::from_secs(5))?);
    producer.join().unwrap();
    // Push is a wake hint, never authority to move the persisted cursor.
    assert_eq!(node.store.get_cursor()?, Some(hash(2)));
    node.tick()?;
    assert_eq!(node.store.get_cursor()?, Some(hash(3)));
    let observed = rpc.chain_event_cursor();
    rpc.advance(4);
    assert!(node.wait_for_scan_event(observed, Duration::ZERO)?);
    node.tick()?;
    assert_eq!(node.store.get_cursor()?, Some(hash(4)));
    Ok(())
}
#[test]
fn disconnect_or_missed_notification_keeps_finite_fallback_and_short_waits() -> Result<()> {
    let root = tempfile::tempdir()?;
    let rpc = Fixture::new(2);
    let mut node = daemon(root.path(), rpc.clone())?;
    node.tick()?;
    let observed = rpc.chain_event_cursor();
    rpc.notifications.store(false, Ordering::Release);
    rpc.advance(3); // Lost event: the regular fallback scan still discovers it.
    let start = Instant::now();
    assert!(!node.wait_for_scan_event(observed, Duration::from_secs(10))?);
    assert!(start.elapsed() >= Duration::from_millis(75));
    assert!(start.elapsed() < Duration::from_secs(1));
    assert_eq!(node.next_scan_delay()?, Duration::from_secs(5));
    assert!(rpc.chain_event_cursor().is_none());
    assert!(!node.wait_for_scan_event(None, Duration::from_millis(5))?);
    node.tick()?;
    assert_eq!(node.store.get_cursor()?, Some(hash(3)));
    Ok(())
}
#[test]
fn failed_catchup_drops_stale_more_hint_and_does_not_spin_on_notifications() -> Result<()> {
    let root = tempfile::tempdir()?;
    let rpc = Fixture::new(7);
    let mut node = daemon(root.path(), rpc.clone())?;
    node.tick()?;
    assert_eq!(node.next_scan_delay()?, Duration::ZERO);
    let observed = rpc.chain_event_cursor();
    rpc.advance(8);
    rpc.fail.store(true, Ordering::Release);
    assert_eq!(node.tick()?["discovery_error"], true);
    assert_eq!(node.next_scan_delay()?, Duration::from_secs(5));
    let start = Instant::now();
    assert!(!node.wait_for_scan_event(observed, Duration::from_millis(20))?);
    assert!(start.elapsed() >= Duration::from_millis(15));
    assert_eq!(node.store.get_cursor()?, Some(hash(3)));
    Ok(())
}
