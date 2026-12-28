//! Exercise the real worker with a private identity socket and an in-memory RPC peer.
use anyhow::Result;
use oracle_main::{
    config::{Config, LaneLimits},
    store::{PreparedIntent, Store},
    worker::Worker,
};
use oracle_node::chain::rpc::Rpc;
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixListener,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

#[derive(Debug, Clone, Copy)]
enum Initial {
    Empty,
    Error,
    Shallow,
}

struct Fixture {
    initial: Initial,
    first_scan: Mutex<Option<Instant>>,
    reads: Mutex<usize>,
}
impl Rpc for Fixture {
    fn call(&self, method: &str, request: &Value) -> Result<Value> {
        Ok(match method {
            "getSelectedTipHash" => json!({"selectedTipHash":"aa".repeat(32)}),
            "getInfo" => json!({"isSynced":true,"isUtxoIndexed":true}),
            "getBlockDagInfo" => {
                json!({"networkName":"kaspa-mainnet","virtualDaaScore":"123456789"})
            }
            "getVirtualChainFromBlock" => {
                json!({"removedChainBlockHashes":[], "addedChainBlockHashes":[],"acceptedTransactionIds":[]})
            }
            "getBlock" => {
                let score = if matches!(self.initial, Initial::Shallow) {
                    1010
                } else {
                    1011
                };
                json!({"block":{"header":{"blueScore":score}}})
            }
            "getVirtualChainFromBlockV2" if request["minConfirmationCount"] == 10 => {
                let first = *self
                    .first_scan
                    .lock()
                    .unwrap()
                    .get_or_insert_with(Instant::now);
                if first.elapsed() < Duration::from_millis(500) {
                    match self.initial {
                        Initial::Error => anyhow::bail!("fixture transient"),
                        Initial::Empty => {
                            return Ok(
                                json!({"removedChainBlockHashes":[],"addedChainBlockHashes":[],"chainBlockAcceptedTransactions":[]}),
                            );
                        }
                        Initial::Shallow => {}
                    }
                }
                *self.reads.lock().unwrap() += 1;
                json!({"removedChainBlockHashes":[],"addedChainBlockHashes":["cc".repeat(32)],
                      "chainBlockAcceptedTransactions":[{"chainBlockHeader":{"hash":"cc".repeat(32),"blueScore":1000},
                      "acceptedTransactions":[{"verboseData":{"transactionId":"33".repeat(32)},
                      "inputs":[{"previousOutpoint":{"transactionId":"11".repeat(32),"index":0}}],"outputs":[]}]}]})
            }
            _ => anyhow::bail!("unexpected RPC {method}"),
        })
    }
}

#[test]
fn retry_after_empty_scan() -> Result<()> {
    run_case(Initial::Empty)
}
#[test]
fn retry_after_transient_scan_error() -> Result<()> {
    run_case(Initial::Error)
}
#[test]
fn depth_ten_keeps_attempt_pending() -> Result<()> {
    run_case(Initial::Shallow)
}

fn run_case(initial: Initial) -> Result<()> {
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
    let peer = Arc::new(Fixture {
        initial,
        first_scan: Mutex::new(None),
        reads: Mutex::new(0),
    });
    let mut worker = Worker::new(config, peer.clone())?;
    server.join().unwrap();

    let mut store = Store::open(&dir.path().join("main.sqlite"))?;
    let head = format!("{}:0", "11".repeat(32));
    let intent = PreparedIntent {
        txid: "22".repeat(32),
        job_id: "66".repeat(32),
        operation: "admit".into(),
        head_outpoint: head.clone(),
        pre_submit_anchor: "aa".repeat(32),
        node_key: "11".repeat(32),
        admission_previous_pool_sompi: Some(10100000000),
        unsigned_transaction: json!({}),
    };
    assert!(store.reserve_intent(&intent, &[head])?);
    store.mark_send_started(&intent.txid)?;
    let start = Instant::now();
    let mut changed = false;
    let limit = Duration::from_millis(2500);
    loop {
        let first = *peer.first_scan.lock().unwrap();
        if let Some(first) = first {
            if !changed && first.elapsed() >= Duration::from_millis(500) {
                db.execute("UPDATE meta SET value='1' WHERE key='jobs_revision'", [])?;
                changed = true;
            }
            if first.elapsed() >= limit {
                break;
            }
        }
        assert!(
            start.elapsed() < Duration::from_secs(8),
            "missing initial scan"
        );
        worker.step()?;
        if !store.has_unresolved()? {
            break;
        }
        thread::sleep(Duration::from_millis(250));
    }
    let elapsed = peer
        .first_scan
        .lock()
        .unwrap()
        .expect("initial scan")
        .elapsed();
    let reads = *peer.reads.lock().unwrap();
    worker.cancel();
    println!("{initial:?} elapsed={elapsed:?} page reads={reads}");
    assert!(changed);
    let entries = store.pending_detail(&intent.job_id)?;
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].txid, intent.txid);
    if matches!(initial, Initial::Shallow) {
        assert!(store.has_unresolved()?);
        assert!(!entries[0].selected_conflict_observed);
    } else {
        assert!(elapsed < limit, "{initial:?} still waiting at {elapsed:?}");
        assert!(!store.has_unresolved()?);
        assert!(entries[0].selected_conflict_observed);
    }
    assert!(reads >= 2);
    Ok(())
}
