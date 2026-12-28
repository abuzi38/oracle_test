//! Exercise the real submission gates without a funded wallet or network.
use super::*;
use crate::config::LaneLimits;
use std::{
    io::{BufRead, BufReader, Write},
    os::unix::net::UnixListener,
    sync::atomic::{AtomicUsize, Ordering},
    thread,
};

struct CursorPeer {
    remove_at: usize,
    reads: AtomicUsize,
    inputs: AtomicUsize,
    entry: Value,
}

impl Rpc for CursorPeer {
    fn call(&self, method: &str, request: &Value) -> Result<Value> {
        Ok(match method {
            "getSelectedTipHash" => json!({"selectedTipHash":"bb".repeat(32)}),
            "getInfo" => json!({"isSynced":true,"isUtxoIndexed":true}),
            "getBlockDagInfo" => {
                json!({"networkName":"kaspa-mainnet","virtualDaaScore":"123456789","pastMedianTime":"1700000000000"})
            }
            "getVirtualChainFromBlock" => {
                assert_eq!(request["startHash"], "aa".repeat(32));
                let n = self.reads.fetch_add(1, Ordering::SeqCst) + 1;
                json!({"removedChainBlockHashes":if n>=self.remove_at {vec!["aa".repeat(32)]} else {vec![]},
                       "addedChainBlockHashes":["bb".repeat(32)]})
            }
            "getUtxosByAddresses" => {
                self.inputs.fetch_add(1, Ordering::SeqCst);
                json!({"entries":[self.entry.clone()]})
            }
            _ => anyhow::bail!("unexpected RPC {method}"),
        })
    }
}

#[test]
fn refresh_before_reservation() -> Result<()> {
    check(2)
}
#[test]
fn refresh_at_anchor() -> Result<()> {
    check(3)
}
#[test]
fn cancel_then_refresh_after_reservation() -> Result<()> {
    check(4)
}

#[test]
fn same_head_is_revalidated_after_a_cursor_replacement() -> Result<()> {
    for stage in 2..=4 {
        check_case(stage, true)?;
    }
    Ok(())
}

fn check(remove_at: usize) -> Result<()> {
    check_case(remove_at, false)
}

fn check_case(remove_at: usize, same_head: bool) -> Result<()> {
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

    let id = "44".repeat(32);
    let point = json!({"transactionId":"55".repeat(32), "index":0});
    let head = format!("{}:0", "55".repeat(32));
    let entry = json!({"outpoint":point,"utxoEntry":{
        "amount":"10000","blockDaaScore":"123","isCoinbase":false,
        "scriptPublicKey":{"version":0,"scriptPublicKey":format!("20{}ac","33".repeat(32))},
        "covenantId":id
    }});
    let inputs = crate::stake::prepared_inputs(&json!({"input_utxos":[entry]}))?;
    let manifest = oracle_node::fifty_manifest::make_manifest(
        &json!({"name":"offline","query_at":1600000000,"sources":[{"url":"https://example.com/data",
            "select":{"kind":"pointer","path":"/value"},"as":"json","stamp":null}]}),
        "79be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798",
        &"33".repeat(32),
    )?;
    let cell = &inputs[0];
    let row = json!({"id":id,"phase":1,"manifest":manifest,"current_outpoint":point,
        "_cell":cell,"_pledge":cell,"_token":cell,"_origin":cell.outpoint});
    db.execute("INSERT INTO jobs VALUES (?1,1,?2)", [&id, &row.to_string()])?;

    let peer = Arc::new(CursorPeer {
        remove_at,
        reads: AtomicUsize::new(0),
        inputs: AtomicUsize::new(0),
        entry,
    });
    let mut worker = Worker::new(config, peer.clone())?;
    server.join().unwrap();
    let txid = "66".repeat(32);
    worker.completed_preparations.push_back((
        id.clone(),
        PreparationResult {
            key: JobKey {
                id: id.clone(),
                head: head.clone(),
                generation: 0,
            },
            phase: 1,
            manifest_hash: oracle_node::fifty_manifest::hash(&manifest)?,
            work: Ok(Some(PreparedWork {
                action: Action::Admit,
                job_id: id.clone(),
                head_outpoint: head.clone(),
                txid: txid.clone(),
                admission_previous_pool_sompi: Some(1000000000),
                intent: json!({}),
                preview: json!({"transaction":{}}),
                inputs,
            })),
        },
    ));
    assert_eq!(worker.step()?, Progress::IndexerCatchingUp);
    assert_eq!(worker.completed_preparations.len(), 1);
    assert_eq!(peer.reads.load(Ordering::SeqCst), remove_at);
    assert_eq!(
        peer.inputs.load(Ordering::SeqCst),
        usize::from(remove_at > 2)
    );
    assert!(!worker.deferred.contains_key(&id));
    assert!(worker.registry.is_empty());
    assert!(!worker.submissions.contains(&txid));
    assert!(!worker.store.has_attempt_for_head(&id, &head)?);
    assert!(worker.store.reserved_outpoints()?.is_empty());
    assert_eq!(worker.last_index_version().unwrap().cursor, "aa".repeat(32));
    if same_head {
        db.execute(
            "UPDATE meta SET value=?1 WHERE key='cursor'",
            ["bb".repeat(32)],
        )?;
        assert_eq!(worker.step()?, Progress::Submitted(txid.clone()));
        assert!(worker.completed_preparations.is_empty());
        assert_eq!(
            peer.inputs.load(Ordering::SeqCst),
            usize::from(remove_at > 2) + 2
        );
        let (job, operation, anchor) = worker.store.pending_identity(&txid)?.unwrap();
        assert_eq!(
            (job, operation, anchor),
            (id, "admit".to_owned(), "bb".repeat(32))
        );
        assert!(worker.store.mark_send_started(&txid).is_err());
        return Ok(());
    }
    db.execute_batch("DELETE FROM jobs; UPDATE meta SET value='1' WHERE key='jobs_revision';")?;
    db.execute(
        "UPDATE meta SET value=?1 WHERE key='cursor'",
        ["bb".repeat(32)],
    )?;
    assert_eq!(worker.step()?, Progress::Idle);
    assert!(worker.completed_preparations.is_empty());
    assert_eq!(worker.last_index_version().unwrap().cursor, "bb".repeat(32));
    db.execute("DELETE FROM meta WHERE key='cursor'", [])?;
    assert!(worker.step().is_err());
    assert!(worker.last_index_version().is_none());
    Ok(())
}
