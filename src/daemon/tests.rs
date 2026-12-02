//! Complete production pipeline with deterministic consensus and HTTPS boundaries.
//! No sockets, real funds, or live transactions are used by these tests.
use super::*;
use crate::protocol;
use crate::{
    chain::{
        contracts::{Contracts, TOKEN_ID, address, spk},
        rpc::Rpc,
    },
    http::{FetchError, Request, Response, Transport},
};
use std::{
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, Instant},
};

fn hash(n: u8) -> String {
    format!("{n:02x}").repeat(32)
}
struct ApiFixture {
    body: Vec<u8>,
    calls: Mutex<Vec<String>>,
}
impl Transport for ApiFixture {
    fn fetch(&self, request: Request, _: Instant) -> std::result::Result<Response, FetchError> {
        assert_eq!(request.method, "GET");
        assert_eq!(request.url.as_str(), "https://api.example.com/price");
        self.calls.lock().unwrap().push(request.url.to_string());
        Ok(Response {
            bytes: self.body.clone(),
            encoding: "identity".into(),
        })
    }
}
struct ConsensusFixture {
    db: PathBuf,
    blocks: BTreeMap<String, Value>,
    initial: Value,
    entries: Vec<Value>,
    job_id: String,
    submissions: Mutex<Vec<Value>>,
    confirmed: Mutex<bool>,
    fail_first: bool,
    submit_attempts: std::sync::atomic::AtomicUsize,
}
impl ConsensusFixture {
    fn result_txid(&self) -> Result<String> {
        let db = rusqlite::Connection::open_with_flags(
            &self.db,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )?;
        let raw: String = db.query_row("SELECT payload FROM reports LIMIT 1", [], |r| r.get(0))?;
        let p: Value = serde_json::from_str(&raw)?;
        Ok(text(&p["txid"])?.into())
    }
    fn live_entries(&self) -> Result<Vec<Value>> {
        let mut entries = self.entries.clone();
        if *self.confirmed.lock().unwrap() {
            let submissions = self.submissions.lock().unwrap();
            if let Some(tx) = submissions.last() {
                entries.retain(|r| {
                    !tx["inputs"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|i| i["previousOutpoint"] == r["outpoint"])
                });
            }
            drop(submissions);
            let submissions = self.submissions.lock().unwrap();
            if let Some(tx) = submissions.last() {
                let txid = self.result_txid()?;
                for (i, o) in tx["outputs"]
                    .as_array()
                    .context("outputs missing")?
                    .iter()
                    .enumerate()
                {
                    entries.push(json!({"outpoint":{"transactionId":txid,"index":i},"utxoEntry":{"amount":o["amount"],"scriptPublicKey":o["scriptPublicKey"],"covenantId":o["covenant"]["covenantId"],"isCoinbase":false,"blockDaaScore":"100"}}));
                }
            }
        }
        Ok(entries)
    }
}
impl Rpc for ConsensusFixture {
    fn call(&self, method: &str, p: &Value) -> Result<Value> {
        Ok(match method {
            "getInfo" => json!({"isSynced":true,"isUtxoIndexed":true}),
            "getBlockDagInfo" => {
                json!({"networkName":"kaspa-mainnet","pastMedianTime":now()*1000,"virtualDaaScore":"100"})
            }
            "getFeeEstimate" => json!({"estimate":{"priorityBucket":{"feerate":1}}}),
            "getBlock" => {
                let h = text(&p["hash"])?;
                if h == hash(6) {
                    let mut b = self.blocks[h].clone();
                    if *self.confirmed.lock().unwrap() {
                        let mut tx = self
                            .submissions
                            .lock()
                            .unwrap()
                            .last()
                            .context("submission missing")?
                            .clone();
                        let id = self.result_txid()?;
                        tx["verboseData"] = json!({"transactionId":id,"hash":id,"computeMass":0,"blockHash":hash(6),"blockTime":now()*1000});
                        b["transactions"] = json!([tx]);
                    }
                    json!({"block":b})
                } else {
                    json!({"block":self.blocks.get(h).context("unknown fixture block")?})
                }
            }
            "getVirtualChainFromBlock" => {
                let start = text(&p["startHash"])?;
                if start == hash(1) {
                    json!({"removedChainBlockHashes":[],"addedChainBlockHashes":[hash(2)],"acceptedTransactionIds":[{"acceptingBlockHash":hash(2),"acceptedTransactionIds":[hash(10)]}]})
                } else if start == hash(3) {
                    self.initial.clone()
                } else if start == hash(5) && *self.confirmed.lock().unwrap() {
                    json!({"removedChainBlockHashes":[],"addedChainBlockHashes":[hash(6)],"acceptedTransactionIds":[{"acceptingBlockHash":hash(6),"acceptedTransactionIds":[self.result_txid()?]}]})
                } else {
                    json!({"removedChainBlockHashes":[],"addedChainBlockHashes":[],"acceptedTransactionIds":[]})
                }
            }
            "getUtxosByAddresses" => {
                let wanted = p["addresses"].as_array().context("address array")?;
                let entries = self
                    .live_entries()?
                    .into_iter()
                    .filter(|row| {
                        let s = &row["utxoEntry"]["scriptPublicKey"];
                        hex::decode(s["scriptPublicKey"].as_str().unwrap_or(""))
                            .ok()
                            .and_then(|b| address(&b).ok())
                            .is_some_and(|a| wanted.iter().any(|v| v == &a))
                    })
                    .collect::<Vec<_>>();
                json!({"entries":entries})
            }
            "submitTransaction" => {
                self.submit_attempts
                    .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let db = rusqlite::Connection::open_with_flags(
                    &self.db,
                    rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
                )?;
                let (status, raw): (String, String) =
                    db.query_row("SELECT status,payload FROM reports LIMIT 1", [], |r| {
                        Ok((r.get(0)?, r.get(1)?))
                    })?;
                assert_eq!(
                    status, "submitted",
                    "outbox must commit submitted before ANY external attempt"
                );
                let frozen: Value = serde_json::from_str(&raw)?;
                assert_eq!(
                    frozen["transaction"], p["transaction"],
                    "network must receive byte-identical frozen transaction"
                );
                // Exercise the production JSON -> official RPC -> consensus
                // adapter before pretending to send anything on the wire.
                let wire = crate::chain::rpc::to_native_transaction(&p["transaction"])
                    .expect("production adapter rejected VM-checked JSON");
                let consensus: kaspa_consensus_core::tx::Transaction = wire
                    .try_into()
                    .expect("official RPC transaction rejected by consensus adapter");
                assert_eq!(
                    consensus.id().to_string(),
                    text(&frozen["txid"])?,
                    "RPC serialization changed the frozen transaction identity"
                );
                let mut submissions = self.submissions.lock().unwrap();
                submissions.push(p["transaction"].clone());
                if self.fail_first && submissions.len() == 1 {
                    anyhow::bail!("fixture ambiguous transport failure after send");
                }
                json!({"transactionId":frozen["txid"]})
            }
            _ => anyhow::bail!("unexpected fixture RPC {method}"),
        })
    }
}
fn header(anchor: u8, parent: u8, stamp: u64, score: u64, transactions: Vec<Value>) -> Value {
    json!({"verboseData":{"hash":hash(anchor),"selectedParentHash":hash(parent),"isChainBlock":true},"header":{"timestamp":stamp,"blueScore":score},"transactions":transactions})
}
fn setup(
    root: &Path,
    fail_first: bool,
) -> Result<(Config, Arc<ConsensusFixture>, Arc<ApiFixture>)> {
    setup_output(root, fail_first, false)
}
fn setup_output(
    root: &Path,
    fail_first: bool,
    json_output: bool,
) -> Result<(Config, Arc<ConsensusFixture>, Arc<ApiFixture>)> {
    let current = now();
    let start = current - 1;
    let wallet_path = root.join("wallet.json");
    let identity = Wallet::new(&wallet_path).init()?;
    let key = text(&identity["node_key"])?;
    let compiler = std::env::var_os("ORACLE_NODE_COMPILER")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/bin/silverc")));
    let contracts = Contracts::new(&compiler);
    let mut manifest = crate::job_builder::make_manifest(
        &json!({"name":"Rust pipeline", "query_at":current,
        "sources":[{"url":"https://api.example.com/price","profile":"get-json/1","select":{"kind":"pointer","path":"/price"},"as":"json","stamp":null,"limit":4096}]}),
        key,
        current,
        &hash(20),
    )?;
    manifest["time"] = json!({"start":start,"end":start+60,"step":60,"window":60,"deadline":60});
    let job_programs = contracts.job_programs(&manifest)?;
    let token =
        crate::chain::contracts::token_program(crate::attested::MIN_STAKE, &hex::decode(key)?, 0)?;
    let registered = Wallet::new(&wallet_path).call("attested-register", json!({"network_id":hex::encode(crate::governance::network_id("kaspa-mainnet")),"node_key":key,"amount_raw":crate::attested::MIN_STAKE.to_string(),
        "token_utxos":[{"amount_raw":crate::attested::MIN_STAKE.to_string(),"outpoint":{"transactionId":hash(70),"index":0},"utxoEntry":{"amount":"100000000","scriptPublicKey":{"version":0,"scriptPublicKey":hex::encode(spk(&token))},"blockDaaScore":"80","isCoinbase":false,"covenantId":TOKEN_ID}}],
        "funding_utxos":[{"outpoint":{"transactionId":hash(71),"index":0},"utxoEntry":{"amount":"1000000000","scriptPublicKey":{"version":0,"scriptPublicKey":format!("20{key}ac")},"blockDaaScore":"80","isCoinbase":false}}],"fee_rate_milli":"1000","max_fee_sompi":"100000000"}))?;
    let mut stake = registered["stake_state"].clone();
    for field in ["gate", "token"] {
        stake[field]["utxoEntry"]["blockDaaScore"] = json!("90");
    }
    let mut outputs = Vec::new();
    for (i, program) in job_programs.iter().enumerate() {
        let mut output = json!({"amount":"100000000","scriptPublicKey":{"version":0,"scriptPublicKey":hex::encode(spk(program))}});
        if i == 2 {
            output["covenant"] = json!({"authorizingInput":0,"covenantId":TOKEN_ID});
        }
        outputs.push(output);
    }
    let owner: [u8; 32] = hex::decode(key)?.try_into().unwrap();
    let payment = crate::governance::PaymentState::new(
        crate::governance::network_id("kaspa-mainnet"),
        hex::decode(protocol::job_hash(&manifest)?)?
            .try_into()
            .unwrap(),
        owner,
        (start + 60) * 1000,
        crate::governance::MAX_BUDGET,
        crate::governance::REWARD,
    )?;
    let arts = crate::governance::artifacts()?;
    let payment_output = arts.builder()?.genesis_output(
        crate::governance::PAYMENT_ACTOR,
        payment.to_state()?,
        payment.value()?,
    )?;
    outputs.push(json!({"amount":payment_output.value.to_string(),"scriptPublicKey":{"version":0,"scriptPublicKey":hex::encode(payment_output.script_public_key.script())}}));
    let raw = json!({"version":1,"inputs":[{"previousOutpoint":{"transactionId":hash(72),"index":0},"signatureScript":"","sequence":"0","sigOpCount":0,"computeBudget":0}],"outputs":outputs,"lockTime":"0","subnetworkId":"00".repeat(20),"gas":"0","payload":hex::encode(protocol::pack_job(&manifest)?),"mass":"0"});
    let mut native: kaspa_consensus_core::tx::Transaction =
        crate::chain::rpc::to_native_transaction(&raw)?.try_into()?;
    argent_runtime::TxBuilder::populate_genesis_covenants(
        &mut native,
        &[kaspa_consensus_core::tx::GenesisCovenantGroup::new(
            0,
            vec![3],
        )],
    )?;
    let id = native.id().to_string();
    let mut tx = crate::wallet::native::rpc(&native);
    tx["verboseData"] = json!({"transactionId":id,"hash":id,"computeMass":0,"blockHash":hash(4),"blockTime":current*1000});
    crate::governance::genesis_head(&manifest, &id, &tx).context("fixture paid head genesis")?;
    let mut entries: Vec<Value> = native.outputs.iter().enumerate().map(|(i,o)|json!({"outpoint":{"transactionId":id,"index":i},"utxoEntry":{"amount":o.value.to_string(),"scriptPublicKey":{"version":0,"scriptPublicKey":hex::encode(o.script_public_key.script())},"covenantId":o.covenant.map(|c|c.covenant_id.to_string()),"isCoinbase":false,"blockDaaScore":"100"}})).collect();
    entries.extend([stake["gate"].clone(), stake["token"].clone()]);
    entries.push(json!({"outpoint":{"transactionId":hash(12),"index":0},"utxoEntry":{"amount":"5000000000","scriptPublicKey":{"version":0,"scriptPublicKey":format!("20{key}ac")},"isCoinbase":false,"blockDaaScore":"80"}}));
    let blocks = BTreeMap::from([
        (hash(2), header(2, 1, (start - 20) * 1000, 1, vec![])),
        (hash(3), header(3, 2, (start - 10) * 1000, 2, vec![])),
        (hash(4), header(4, 3, (start - 5) * 1000, 3, vec![tx])),
        (hash(5), header(5, 4, current * 1000, 4, vec![])),
        (hash(6), header(6, 5, current * 1000 + 1000, 5, vec![])),
    ]);
    let initial = json!({"removedChainBlockHashes":[],"addedChainBlockHashes":[hash(4),hash(5)],"acceptedTransactionIds":[{"acceptingBlockHash":hash(4),"acceptedTransactionIds":[id]},{"acceptingBlockHash":hash(5),"acceptedTransactionIds":[]}]});
    let config = Config::from_value(
        &json!({"network":"kaspa-mainnet","database":root.join("state.sqlite3"),"wallet":wallet_path,"compiler":compiler,"start_block":hash(3),"governance_registration":stake}),
        root,
    )?;
    let rpc = Arc::new(ConsensusFixture {
        db: config.database.clone(),
        blocks,
        initial,
        entries,
        job_id: id,
        submissions: Mutex::new(vec![]),
        confirmed: Mutex::new(false),
        fail_first,
        submit_attempts: std::sync::atomic::AtomicUsize::new(0),
    });
    let api = Arc::new(ApiFixture {
        body: if json_output {
            br#"{"price":1.2300000000000000000000000e-8}"#.to_vec()
        } else {
            br#"{"price":"123.45"}"#.to_vec()
        },
        calls: Mutex::new(vec![]),
    });
    Ok((config, rpc, api))
}
fn daemon(config: Config, rpc: Arc<ConsensusFixture>, api: Arc<ApiFixture>) -> Result<Daemon> {
    let chain = Chain::new(rpc, &config.compiler);
    let mut daemon = Daemon::new(config, chain, false)?;
    daemon.worker = Arc::new(HttpWorker::with_transport(json!({}), api)?);
    if daemon.store.pending_reports()?.is_empty() && daemon.store.submitted_reports()?.is_empty() {
        await_stake_readiness(&daemon)?;
    }
    Ok(daemon)
}
fn await_stake_readiness(node: &Daemon) -> Result<()> {
    node.publication.pulse();
    let end = Instant::now() + Duration::from_secs(5);
    while !node.publication.paid_ready() {
        ensure!(
            Instant::now() < end,
            "canonical stake readiness did not arrive"
        );
        thread::sleep(Duration::from_millis(2));
    }
    Ok(())
}
fn job_id(node: &Daemon) -> String {
    node.store.jobs().unwrap()[0]["job_id"]
        .as_str()
        .unwrap()
        .to_owned()
}
fn collect_and_freeze(daemon: &mut Daemon) -> Result<Value> {
    assert_eq!(daemon.discover(now())?, 1);
    let record = daemon
        .store
        .jobs()?
        .pop()
        .context("discovered job missing")?;
    assert_eq!(record["discovered_anchor"], hash(4));
    assert_eq!(
        record["manifest"]["payment"]["profile"],
        "orakel-paid-job/2"
    );
    let manifest = record["manifest"].clone();
    let collection = daemon.worker.collect(&manifest, 0, None)?;
    let rewards = rewards::Rewards::new(&daemon.config, false)?.context("rewards missing")?;
    let cancellation = Cancellation::default();
    let publication = reconcile::Publication {
        repair_wallet: None,
        store: &daemon.store,
        chain: &daemon.chain,
        broadcast_allowed: true,
        fee_ceiling: daemon.config.max_fee_sompi,
        cancellation: &cancellation,
    };
    rewards.prepare_round(
        &publication,
        &PublicationTask {
            key: (text(&record["job_id"])?.to_owned(), 0),
            record: record.clone(),
            value: collection,
            cancellation: Cancellation::default(),
        },
    )?;
    let report = daemon
        .store
        .get_report(text(&record["job_id"])?, 0)?
        .context("result preparation failed")?;
    assert_eq!(report["status"], "prepared");
    assert_eq!(report["payload"]["vm_checked"], true);
    crate::wallet::operator::validate_prepared(&report["payload"])?;
    Ok(report["payload"].clone())
}
#[test]
fn full_pipeline_discovers_collects_vm_checks_posts_confirms_and_restarts() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (config, rpc, api) = setup(root.path(), false)?;
    let mut node = daemon(config.clone(), rpc.clone(), api.clone())?;
    let prepared = collect_and_freeze(&mut node)?;
    assert_eq!(api.calls.lock().unwrap().len(), 1);
    assert_eq!(node.store.reserved_inputs()?.len(), 3);
    node.publish_pending(now())?;
    assert_eq!(rpc.submissions.lock().unwrap().len(), 1);
    assert_eq!(
        node.store.get_report(&rpc.job_id.clone(), 0)?.unwrap()["status"],
        "submitted"
    );
    *rpc.confirmed.lock().unwrap() = true;
    node.reconcile(now())?;
    assert_eq!(
        node.store.get_report(&rpc.job_id.clone(), 0)?.unwrap()["status"],
        "confirmed"
    );
    node.discover(now())?;
    assert!(
        node.store
            .stake_descriptors()?
            .iter()
            .any(|d| d["birth_daa"] == "90")
    );
    drop(node);
    let restored = daemon(config, rpc.clone(), api)?;
    let report = restored.store.get_report(&rpc.job_id.clone(), 0)?.unwrap();
    assert_eq!(report["status"], "confirmed");
    assert_eq!(report["payload"], prepared);
    assert!(restored.store.reserved_inputs()?.is_empty());
    restored.reconcile(now())?;
    assert_eq!(rpc.submissions.lock().unwrap().len(), 1);
    Ok(())
}
#[test]
fn ambiguous_submission_restart_reuses_exact_signed_transaction_and_reservation() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (config, rpc, api) = setup(root.path(), true)?;
    let mut node = daemon(config.clone(), rpc.clone(), api.clone())?;
    let prepared = collect_and_freeze(&mut node)?;
    assert!(node.publish_pending(now()).is_err());
    assert_eq!(
        node.store.get_report(&rpc.job_id.clone(), 0)?.unwrap()["status"],
        "submitted"
    );
    assert!(node.store.mark_expired(&rpc.job_id.clone(), 0).is_err());
    drop(node);
    let mut restored = daemon(config, rpc.clone(), api.clone())?;
    assert_eq!(restored.store.reserved_inputs()?.len(), 3);
    let point = prepared["inputs"][0].clone();
    assert!(
        restored
            .store
            .save_wallet_transaction(&json!({"txid":hash(90),"inputs":[point]}), "prepared")
            .is_err()
    );
    restored.reconcile(now())?;
    let submissions = rpc.submissions.lock().unwrap();
    assert_eq!(submissions.len(), 2);
    assert_eq!(submissions[0], submissions[1]);
    drop(submissions);
    assert_eq!(
        restored.store.get_report(&rpc.job_id.clone(), 0)?.unwrap()["payload"],
        prepared
    );
    assert_eq!(
        api.calls.lock().unwrap().len(),
        1,
        "ambiguous retry must never recollect or sign a new payload"
    );
    *rpc.confirmed.lock().unwrap() = true;
    restored.reconcile(now())?;
    restored.discover(now())?;
    assert_eq!(
        restored.store.get_report(&rpc.job_id.clone(), 0)?.unwrap()["status"],
        "confirmed"
    );
    Ok(())
}

#[test]
fn observation_mode_never_rebroadcasts_existing_operator_intents() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (config, rpc, _) = setup(root.path(), false)?;
    let chain = Chain::new(rpc.clone(), &config.compiler);
    let mut node = Daemon::new(config, chain, true)?;
    let funding = rpc
        .entries
        .iter()
        .find(|e| e["outpoint"]["transactionId"] == hash(12))
        .unwrap();
    let ordinary = address(&hex::decode(text(
        &funding["utxoEntry"]["scriptPublicKey"]["scriptPublicKey"],
    )?)?)?;
    node.store.save_wallet_transaction(&json!({"txid":hash(90),"inputs":[{"txid":hash(12),"index":0}],"input_utxos":[funding],"input_addresses":[ordinary],"transaction":{"outputs":[{"amount":"1000","scriptPublicKey":funding["utxoEntry"]["scriptPublicKey"]}]}}),"submitted")?;
    node.reconcile(now())?;
    node.tick()?;
    assert_eq!(
        rpc.submit_attempts
            .load(std::sync::atomic::Ordering::SeqCst),
        0,
        "observation must never send existing signed operator intents"
    );
    assert_eq!(
        node.store.wallet_transactions(None)?[0]["status"],
        "submitted"
    );
    assert_eq!(node.store.reserved_inputs()?.len(), 1);
    Ok(())
}

#[test]
fn json_value_full_pipeline_commits_exact_token_vm_checks_and_restarts() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (config, rpc, api) = setup_output(root.path(), false, true)?;
    let mut node = daemon(config.clone(), rpc.clone(), api.clone())?;
    let prepared = collect_and_freeze(&mut node)?;
    assert_eq!(
        prepared["envelope"]["answer"]["values"][0]["value"],
        "1.2300000000000000000000000e-8"
    );
    assert!(
        prepared["envelope"]["answer"]["values"][0]
            .get("raw_response")
            .is_none()
    );
    node.publish_pending(now())?;
    *rpc.confirmed.lock().unwrap() = true;
    node.reconcile(now())?;
    node.discover(now())?;
    drop(node);
    let restored = daemon(config, rpc.clone(), api)?;
    let report = restored.store.get_report(&rpc.job_id.clone(), 0)?.unwrap();
    assert_eq!(report["status"], "confirmed");
    assert_eq!(report["payload"], prepared);
    assert!(restored.store.reserved_inputs()?.is_empty());
    Ok(())
}

#[path = "scheduler_tests.rs"]
mod scheduler_tests;

#[path = "delivery_tests.rs"]
mod delivery_tests;
