//! Scheduling authorization tests use an observed committed view and fake RPC;
//! no wallet, signer, network sockets, or financial transactions are involved.
use super::*;
use crate::chain::{ScanViewChanged, rpc::Rpc};
use std::sync::atomic::AtomicUsize;

fn hash(n: u64) -> String {
    format!("{n:064x}")
}

struct ScanPeer {
    // 0 ordinary; 1 transport error; 2 moving view; 3 reorg detected; 4 recovery.
    mode: AtomicUsize,
    inspect: AtomicBool,
    healthy: Mutex<Option<Arc<AtomicBool>>>,
    inspected: AtomicUsize,
}
impl ScanPeer {
    fn healthy(&self) -> bool {
        self.healthy
            .lock()
            .unwrap()
            .as_ref()
            .unwrap()
            .load(Ordering::Acquire)
    }
}
impl Rpc for ScanPeer {
    fn call(&self, method: &str, _: &Value) -> Result<Value> {
        let mode = self.mode.load(Ordering::Acquire);
        if method == "getInfo" && mode == 4 {
            assert!(
                !self.healthy(),
                "reorganization recovery ran while financial work was authorized"
            );
            self.inspected.fetch_add(1, Ordering::SeqCst);
        }
        if method == "getVirtualChainFromBlock" {
            match mode {
                1 => anyhow::bail!("isolated scan transport failure"),
                2 => {
                    return Err(ScanViewChanged {
                        reason: "isolated moving view",
                    }
                    .into());
                }
                3 => {
                    self.mode.store(4, Ordering::Release);
                    return Err(Reorganization {
                        cursor: hash(1),
                        removed: vec![hash(1)],
                        added: vec![],
                        ancestor: hash(0),
                    }
                    .into());
                }
                4 => {
                    return Ok(
                        json!({"removedChainBlockHashes":[hash(1)],"addedChainBlockHashes":[]}),
                    );
                }
                _ => {}
            }
            if self.inspect.load(Ordering::Acquire) {
                assert!(
                    self.healthy(),
                    "ordinary refresh revoked the last committed healthy view"
                );
                self.inspected.fetch_add(1, Ordering::SeqCst);
            }
        }
        Ok(match method {
            "getInfo" => json!({"isSynced":true,"isUtxoIndexed":true}),
            "getBlockDagInfo" => {
                json!({"networkName":"kaspa-mainnet","pastMedianTime":now()*1000,"virtualDaaScore":2000000})
            }
            "getVirtualChainFromBlock" => {
                json!({"removedChainBlockHashes":[],"addedChainBlockHashes":[],"acceptedTransactionIds":[]})
            }
            "getBlock" => {
                json!({"block":{"verboseData":{"hash":hash(0),"selectedParentHash":hash(2),"isChainBlock":true},"header":{"timestamp":now()*1000,"blueScore":0},"transactions":[]}})
            }
            _ => anyhow::bail!("unexpected isolated scan RPC {method}"),
        })
    }
}
fn setup(root: &std::path::Path) -> Result<(Daemon, Arc<ScanPeer>)> {
    let config = Config::from_value(
        &json!({
            "database":root.join("node.sqlite3"),"wallet":root.join("absent-wallet"),
            "compiler":concat!(env!("CARGO_MANIFEST_DIR"),"/bin/silverc"),"start_block":hash(1),"poll_seconds":30
        }),
        root,
    )?;
    let peer = Arc::new(ScanPeer {
        mode: AtomicUsize::new(0),
        inspect: AtomicBool::new(false),
        healthy: Mutex::new(None),
        inspected: AtomicUsize::new(0),
    });
    let chain = Chain::new(peer.clone(), &config.compiler);
    let mut node = Daemon::new(config, chain, true)?;
    *peer.healthy.lock().unwrap() = Some(node.fifty.chain_healthy.clone());
    assert!(!peer.healthy()); // Startup still requires a successful committed scan.
    node.tick()?;
    assert!(peer.healthy());
    Ok((node, peer))
}

// Catches the control thread toggling financial authorization off for every
// ordinary RPC refresh, which starves queued executor work under frequent scans.
#[test]
fn ordinary_scan_retains_the_last_committed_healthy_view() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (mut node, peer) = setup(root.path())?;
    peer.inspect.store(true, Ordering::Release);
    node.tick()?;
    assert!(peer.inspected.load(Ordering::SeqCst) > 0);
    assert!(peer.healthy());
    Ok(())
}

// Catches direct discover failure retaining financial authorization until a
// later wrapper tick, or a stale moving-view candidate leaving it enabled.
#[test]
fn failed_or_changed_scan_invalidates_health_before_discover_returns() -> Result<()> {
    for mode in [1, 2] {
        let root = tempfile::tempdir()?;
        let (mut node, peer) = setup(root.path())?;
        peer.mode.store(mode, Ordering::Release);
        let result = node.discover(now());
        if mode == 1 {
            assert!(result.is_err());
        } else {
            assert_eq!(result?, 0);
        }
        assert!(
            !peer.healthy(),
            "failed view still authorized financial work"
        );
        assert!(!node.discovery_healthy);
    }
    Ok(())
}

// Catches invalidating only after recovery: even its first read must observe
// paused financial execution. Recovery may fail in this intentionally minimal DB.
#[test]
fn reorganization_pauses_financial_work_before_recovery_reads() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (mut node, peer) = setup(root.path())?;
    peer.mode.store(3, Ordering::Release);
    let _ = node.discover(now());
    assert!(!peer.healthy());
    assert!(peer.inspected.load(Ordering::SeqCst) > 0);
    Ok(())
}
