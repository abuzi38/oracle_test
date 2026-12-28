//! Exercise acceptance retries against a disposable journal and a deterministic RPC.
use super::*;
use crate::{acceptance::SignerAcceptanceRace, config::LaneLimits};
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixListener,
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    thread,
};

struct Peer {
    scans: AtomicUsize,
    release: Option<Mutex<mpsc::Receiver<()>>>,
}

impl Rpc for Peer {
    fn call(&self, method: &str, request: &Value) -> Result<Value> {
        Ok(match method {
            "getSelectedTipHash" => json!({"selectedTipHash":"aa".repeat(32)}),
            "getInfo" => json!({"isSynced":true,"isUtxoIndexed":true}),
            "getBlockDagInfo" => {
                json!({"networkName":"kaspa-mainnet","virtualDaaScore":"123456789"})
            }
            "getBlock" => json!({"block":{"header":{"daaScore":"123456789"}}}),
            "getVirtualChainFromBlock" if request["includeAcceptedTransactionIds"] == true => {
                let read = self.scans.fetch_add(1, Ordering::SeqCst);
                let mut ids = vec!["22".repeat(32)];
                if let Some(rx) = &self.release
                    && read == 0
                {
                    rx.lock().unwrap().recv_timeout(Duration::from_secs(3))?;
                    ids.clear();
                }
                json!({"removedChainBlockHashes":[], "addedChainBlockHashes":["aa".repeat(32)],
                    "acceptedTransactionIds":[{"acceptingBlockHash":"aa".repeat(32),"acceptedTransactionIds":ids}]})
            }
            "getVirtualChainFromBlock" => {
                json!({"removedChainBlockHashes":[], "addedChainBlockHashes":[]})
            }
            "getVirtualChainFromBlockV2" => {
                json!({"removedChainBlockHashes":[],"addedChainBlockHashes":[],"chainBlockAcceptedTransactions":[]})
            }
            _ => anyhow::bail!("unexpected RPC {method}"),
        })
    }
}

#[test]
fn race_bypasses_pending_pagination() -> Result<()> {
    check(false, false)
}
#[test]
fn race_waits_for_empty_scan_then_rechecks() -> Result<()> {
    check(true, false)
}
#[test]
fn race_waits_for_stale_generation_then_rechecks() -> Result<()> {
    check(true, true)
}

fn check(inflight: bool, stale: bool) -> Result<()> {
    let dir = tempfile::tempdir()?;
    let socket = dir.path().join("mock.sock");
    let listener = UnixListener::bind(&socket)?;
    let server = thread::spawn(move || {
        let (mut client, _) = listener.accept().unwrap();
        let mut line = String::new();
        BufReader::new(&client).read_line(&mut line).unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(&line).unwrap(),
            json!({"operation":"identity"})
        );
        writeln!(client,"{}",json!({"ok":true,"result":{"network":"kaspa-mainnet","public_key_hex":"11".repeat(32),"address":"kaspa:fixture"}})).unwrap();
    });
    let path = dir.path().join("jobs.sqlite");
    let db = rusqlite::Connection::open(&path)?;
    db.execute_batch(
        "CREATE TABLE meta(key TEXT PRIMARY KEY,value TEXT);
      CREATE TABLE jobs(id TEXT PRIMARY KEY,phase INTEGER,value TEXT);
      INSERT INTO meta VALUES('schema_version','1'),('jobs_revision','0');",
    )?;
    db.execute("INSERT INTO meta VALUES('cursor',?1)", ["aa".repeat(32)])?;
    let config = Config {
        indexer_db: path,
        journal_db: dir.path().join("main.sqlite"),
        signer_socket: socket,
        rpc_address: "offline".into(),
        node_key: "11".repeat(32),
        stake_descriptor: Value::Null,
        source_credentials_path: None,
        min_reward_sompi: 100000000,
        max_fee_sompi: 1000000,
        poll_interval_ms: 250,
        lanes: LaneLimits::default(),
    };

    let (release, rx) = mpsc::channel();
    let peer = Arc::new(Peer {
        scans: AtomicUsize::new(0),
        release: inflight.then(|| Mutex::new(rx)),
    });
    let mut worker = Worker::new(config, peer.clone())?;

    server.join().unwrap();

    let mut store = Store::open(&dir.path().join("main.sqlite"))?;
    let head = format!("{}:0", "11".repeat(32));
    let intent = PreparedIntent {
        txid: "22".repeat(32),
        job_id: "66".repeat(32),
        operation: "receipt".into(),
        head_outpoint: head.clone(),
        pre_submit_anchor: "bb".repeat(32),
        node_key: "11".repeat(32),
        admission_previous_pool_sompi: None,
        unsigned_transaction: json!({}),
    };
    assert!(store.reserve_intent(&intent, &[head])?);
    store.mark_send_started(&intent.txid)?;

    if inflight {
        worker.step()?;
        assert!(worker.proofs.inflight() > 0);
        if stale {
            worker.reorg_generation += 1;
        }
    }
    // Keep the regular page past this TXID. Only a priority check can observe it.
    worker.pending_cursor = Some(intent.txid.clone());
    worker
        .completed_submissions
        .push_back((intent.txid.clone(), Err(SignerAcceptanceRace.into())));
    worker.step()?;
    if inflight {
        assert!(store.has_unresolved()?);
        release.send(())?;
    }
    let start = Instant::now();
    while store.has_unresolved()? && start.elapsed() < Duration::from_secs(1) {
        thread::sleep(Duration::from_millis(5));
        worker.pending_cursor = Some(intent.txid.clone());
        worker.step()?;
    }
    assert_eq!(store.confirmed_block(&intent.txid)?, Some("aa".repeat(32)));
    assert_eq!(peer.scans.load(Ordering::SeqCst), 2 + usize::from(inflight));
    assert!(store.mark_send_started(&intent.txid).is_err());
    worker.cancel();
    Ok(())
}
