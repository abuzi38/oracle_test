//! Full executor with a synthetic accepted chain and the real native wallet/VM.
use super::*;
use crate::{
    chain::{
        contracts::{TOKEN_ID, address, spk, token_program},
        rpc::Rpc,
    },
    http::{FetchError, Request, Response, Transport},
};
use argent_runtime::state;
use kaspa_consensus_core::{
    hashing::{
        sighash::{SigHashReusedValuesUnsync, calc_schnorr_signature_hash},
        sighash_type::SIG_HASH_ALL,
    },
    tx::{Transaction, TransactionOutpoint, UtxoEntry},
};
use secp256k1::{Message, SECP256K1};
use std::{
    path::{Path, PathBuf},
    sync::Mutex,
};
fn hash(n: u8) -> String {
    format!("{n:02x}").repeat(32)
}
struct Api(Mutex<usize>);
impl Transport for Api {
    fn fetch(&self, _: Request, _: Instant) -> std::result::Result<Response, FetchError> {
        *self.0.lock().unwrap() += 1;
        Ok(Response {
            bytes: br#"{"price":1.230000000000000000000000000000000000000000000000001e-8}"#
                .to_vec(),
            encoding: "identity".into(),
        })
    }
}
struct Ledger {
    entries: Vec<Value>,
    blocks: BTreeMap<String, Value>,
    order: Vec<String>,
    sent: Vec<Value>,
    ambiguous: bool,
    median: Option<u64>,
}
struct Node {
    db: PathBuf,
    ledger: Mutex<Ledger>,
}
fn proof(point: TransactionOutpoint, u: &UtxoEntry) -> Value {
    crate::wallet::native::fifty::proof(&point, u)
}

impl Node {
    fn accept(&self, tx: &Transaction, daa: u64) -> Result<()> {
        let mut ledger = self.ledger.lock().unwrap();
        ledger.entries.retain(|row| {
            !tx.inputs.iter().any(|i| {
                row["outpoint"]["transactionId"] == i.previous_outpoint.transaction_id.to_string()
                    && row["outpoint"]["index"] == i.previous_outpoint.index
            })
        });
        for (i, o) in tx.outputs.iter().enumerate() {
            ledger.entries.push(proof(
                TransactionOutpoint::new(tx.id(), i as u32),
                &UtxoEntry::new(
                    o.value,
                    o.script_public_key.clone(),
                    daa,
                    false,
                    o.covenant.map(|c| c.covenant_id),
                ),
            ));
        }
        let anchor = format!("{:064x}", 20 + ledger.order.len());
        let previous = ledger.order.last().cloned().unwrap_or(hash(19));
        let mut wire = crate::wallet::native::rpc(tx);
        wire["verboseData"] = json!({"transactionId":tx.id().to_string(),"hash":tx.id().to_string(),"computeMass":0,"blockHash":anchor,"blockTime":now()*1000});
        ledger.blocks.insert(
            anchor.clone(),
            json!({
            "verboseData":{
            "hash":anchor,
            "selectedParentHash":previous,
            "isChainBlock":true
            },
            "header":{
            "timestamp":now()*1000,
            "blueScore":daa,
            "daaScore":daa
            },
            "transactions":[
            wire
            ]
            }),
        );
        ledger.order.push(anchor);
        Ok(())
    }
    fn accept_last(&self, daa: u64) -> Result<()> {
        let value = self
            .ledger
            .lock()
            .unwrap()
            .sent
            .last()
            .cloned()
            .context("missing submitted transaction")?;
        let tx: Transaction = crate::chain::rpc::to_native_transaction(&value)?.try_into()?;
        self.accept(&tx, daa)
    }
}
impl Rpc for Node {
    fn call(&self, method: &str, p: &Value) -> Result<Value> {
        let mut ledger = self.ledger.lock().unwrap();
        Ok(match method {
            "getInfo" => json!({"isSynced":true,"isUtxoIndexed":true}),
            "getBlockDagInfo" => {
                json!({"networkName":"kaspa-mainnet","pastMedianTime":ledger.median.unwrap_or_else(|| now()*1000),"virtualDaaScore":"2000000"})
            }
            "getBlock" => {
                json!({"block":ledger.blocks.get(text(&p["hash"])?) .context("unknown block")?})
            }
            "getVirtualChainFromBlock" => {
                let start = ledger
                    .order
                    .iter()
                    .position(|a| p["startHash"] == *a)
                    .context("unknown cursor")?;
                let added = &ledger.order[start + 1..];
                json!({
                "removedChainBlockHashes":[

                ],
                "addedChainBlockHashes":added,
                "acceptedTransactionIds":added.iter().map(|a|json!({
                "acceptingBlockHash":a,
                "acceptedTransactionIds":ledger.blocks[
                a
                ][
                "transactions"
                ].as_array().unwrap().iter().map(|tx|tx[
                "verboseData"
                ][
                "transactionId"
                ].clone()).collect::<Vec<_>>()
                })).collect::<Vec<_>>()
                })
            }
            "getUtxosByAddresses" => {
                let wanted = p["addresses"].as_array().context("addresses")?;
                json!({
                "entries":ledger.entries.iter().filter(|row|hex::decode(row[
                "utxoEntry"
                ][
                "scriptPublicKey"
                ][
                "scriptPublicKey"
                ].as_str().unwrap_or("")).ok().and_then(|s|address(&s).ok()).is_some_and(|a|wanted.iter().any(|v|v==&a))).cloned().collect::<Vec<_>>()
                })
            }
            "getMempoolEntry" => {
                return Err(anyhow::Error::new(
                    kaspa_rpc_core::RpcError::TransactionNotFound(
                        text(&p["transactionId"])?.parse()?,
                    ),
                ));
            }
            "getFeeEstimate" => json!({"estimate":{"priorityBucket":{"feerate":1}}}),
            "submitTransaction" => {
                let tx: Transaction =
                    crate::chain::rpc::to_native_transaction(&p["transaction"])?.try_into()?;
                let store = Store::open(&self.db, None)?;
                let row = store
                    .fifty_transactions()?
                    .into_iter()
                    .find(|r| r["txid"] == tx.id().to_string())
                    .context("send without durable intent")?;
                assert_eq!(row["status"], "submitted");
                assert_eq!(row["payload"]["transaction"], p["transaction"]);
                ledger.sent.push(p["transaction"].clone());
                if ledger.ambiguous {
                    ledger.ambiguous = false;
                    anyhow::bail!("fixture timeout after send");
                }
                json!({"transactionId":tx.id().to_string()})
            }
            _ => anyhow::bail!("unexpected RPC {method}"),
        })
    }
}
fn executor(config: &Config, node: Arc<Node>, api: Arc<Api>) -> Result<Executor> {
    let rpc: Arc<dyn Rpc> = SDK_UTXO_FIXTURE.with(|enabled| {
        if enabled.get() {
            Arc::new(SdkUtxos(node.clone())) as Arc<dyn Rpc>
        } else {
            node.clone() as Arc<dyn Rpc>
        }
    });
    Ok(Executor {
        collections: executor::collection::Collections::new(config.workers),
        chain_healthy: Arc::new(AtomicBool::new(true)),
        store: Store::open(&config.database, None)?,
        chain: Chain::new(rpc, &config.compiler),
        config: config.clone(),
        wallet: Wallet::new(&config.wallet),
        identity: WalletState::new(&Wallet::new(&config.wallet))?,
        http: HttpWorker::with_transport(json!({}), api)?,
        token: Cancellation::default(),
        after: None,
        attempting: None,
        pending_after: None,
        cooldown: BTreeMap::new(),
    })
}
fn scan(e: &mut Executor) -> Result<()> {
    let scan = e.chain.scan_events(e.store.get_cursor()?.as_deref())?;
    let updates = e.chain.fifty_updates(&e.store, &scan.events)?;
    let deltas = if SDK_UTXO_FIXTURE.with(|enabled| enabled.get()) {
        WalletState::new(&e.wallet)?.deltas(&e.chain, &e.store, &scan.events)?
    } else {
        json!({"upserts":[],"spent":[],"hints":[],"local_effect":false})
    };
    e.store.apply_scan(&json!({
    "cursor":scan.cursor,
    "fifty_updates":updates,
    "fifty_events":scan.events,
    "accepted_txids":scan.events.iter().map(|e|e[
    "txid"
    ].clone()).collect::<Vec<_>>(),
    "scan_anchors":scan.anchors,
    "scan_anchor_details":scan.details,
    "wallet_upserts":deltas["upserts"],
    "wallet_spent":deltas["spent"],
    "wallet_hints":deltas["hints"],
    "local_effect":deltas["local_effect"],
    "now":now()
    }))
}
fn sign(prepared: crate::fifty::PreparedTransaction, wallet: &Path) -> Result<Transaction> {
    let key = crate::wallet::native::load_key(wallet)?;
    let mut prepared = prepared;
    prepared.prepare_for_signing()?;
    let populated = kaspa_consensus_core::tx::PopulatedTransaction::new(
        &prepared.transaction,
        prepared.entries.clone(),
    );
    let mut signatures = BTreeMap::new();
    for &i in &prepared.signature_slots {
        let digest = calc_schnorr_signature_hash(
            &populated,
            i,
            SIG_HASH_ALL,
            &SigHashReusedValuesUnsync::new(),
        );
        let sig = SECP256K1
            .sign_schnorr_no_aux_rand(&Message::from_digest_slice(&digest.as_bytes())?, &key);
        let mut bytes = sig.as_ref().to_vec();
        bytes.push(1);
        signatures.insert(i, bytes);
    }
    let tx = prepared.complete_signatures(&signatures)?;
    let mut checked = tx.clone();
    argent_runtime::execute_transaction_with_covenants(&mut checked, prepared.entries)?;
    Ok(tx)
}

#[test]
fn accepted_v5_executor_preserves_choice_across_restart_reorg_and_competing_reward() -> Result<()> {
    executor_profile()
}
fn executor_profile() -> Result<()> {
    executor_profile_with(None)
}
type PreparedHook =
    fn(&mut Executor, &Arc<Node>, &Arc<Api>, &crate::fifty::GenesisRequest) -> Result<()>;
fn executor_profile_with(hook: Option<PreparedHook>) -> Result<()> {
    executor_profile_hooks(None, hook)
}
fn prepare_activation(e: &mut Executor) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if e.store.fifty_pending_transactions()?.iter().any(|row| {
            row["status"] == "prepared" && row["payload"]["fifty_activation_request"].is_object()
        }) {
            return Ok(());
        }
        ensure!(
            Instant::now() < deadline,
            "fixture activation preparation stalled"
        );
        e.step()?;
        thread::sleep(Duration::from_millis(1));
    }
}
type BeforeHook = fn(&mut Executor, &Arc<Node>, u64) -> Result<()>;
fn executor_profile_hooks(before: Option<BeforeHook>, hook: Option<PreparedHook>) -> Result<()> {
    executor_profile_for("oracle-fifty-atomic/2", None, before, hook)
}
fn executor_profile_v3_hooks(before: Option<BeforeHook>, hook: Option<PreparedHook>) -> Result<()> {
    executor_profile_for("oracle-fifty-atomic/3", None, before, hook)
}
fn executor_profile_v3_query(query: u64, before: BeforeHook) -> Result<()> {
    executor_profile_for("oracle-fifty-atomic/3", Some(query), Some(before), None)
}
fn executor_profile_for(
    profile: &str,
    query: Option<u64>,
    before: Option<BeforeHook>,
    hook: Option<PreparedHook>,
) -> Result<()> {
    let registration = "stake-v5-register";
    let tmp = tempfile::tempdir()?;
    let wallet = Wallet::new(&tmp.path().join("wallet.json"));
    let identity = wallet.init()?;
    let key = text(&identity["node_key"])?;
    let token = token_program(crate::stake_v5::TIER_ATOMS, &hex::decode(key)?, 0)?;
    let registered = wallet.call(
        registration,
        json!({
        "network_id":hex::encode(crate::governance::network_id("kaspa-mainnet")),
        "node_key":key,
        "amount_raw":crate::stake_v5::TIER_ATOMS.to_string(),
        "token_utxos":[
        {
        "amount_raw":crate::stake_v5::TIER_ATOMS.to_string(),
        "outpoint":{
        "transactionId":hash(70),
        "index":0
        },
        "utxoEntry":{
        "amount":"100000000",
        "scriptPublicKey":{
        "version":0,
        "scriptPublicKey":hex::encode(spk(&token))
        },
        "blockDaaScore":"80",
        "isCoinbase":false,
        "covenantId":TOKEN_ID
        }
        }
        ],
        "funding_utxos":[
        {
        "outpoint":{
        "transactionId":hash(71),
        "index":0
        },
        "utxoEntry":{
        "amount":"1000000000",
        "scriptPublicKey":{
        "version":0,
        "scriptPublicKey":format!("20{key}ac")
        },
        "blockDaaScore":"80",
        "isCoinbase":false
        }
        }
        ],
        "fee_rate_milli":"1000",
        "max_fee_sompi":"100000000"
        }),
    )?;
    let mut stake = registered["stake_state"].clone();
    for name in ["gate", "token"] {
        stake[name]["utxoEntry"]["blockDaaScore"] = json!("100");
    }
    let config = Config::from_value(
        &json!({"database":"state.sqlite3","wallet":"wallet.json","governance_registration":stake,"max_fee_sompi":50_000_000}),
        tmp.path(),
    )?;
    let genesis_entries = vec![stake["gate"].clone(), stake["token"].clone()];
    let node = Arc::new(Node {
        db: config.database.clone(),
        ledger: Mutex::new(Ledger {
            entries: genesis_entries,
            blocks: BTreeMap::from([(
                hash(19),
                json!({
                "verboseData":{
                "hash":hash(19),
                "selectedParentHash":hash(18),
                "isChainBlock":true
                },
                "header":{
                "timestamp":now()*1000,
                "blueScore":999999,
                "daaScore":999999
                },
                "transactions":[

                ]
                }),
            )]),
            order: vec![hash(19)],
            sent: vec![],
            ambiguous: false,
            median: None,
        }),
    });
    let adapter = if profile == "oracle-fifty-atomic/3" {
        crate::fifty_v3::embedded()?
    } else {
        crate::fifty_v2::embedded()?
    };
    let query_at = query.unwrap_or_else(|| now() - 60);
    let mut manifest = crate::fifty_manifest::make_manifest(
        &json!({
        "name":"Runtime price",
        "query_at":query_at,
        "sources":[
        {
        "url":"https://api.example.com/price",
        "profile":"get-json/1",
        "select":{
        "kind":"pointer",
        "path":"/price"
        },
        "as":"json",
        "stamp":null,
        "limit":4096
        }
        ]
        }),
        key,
        &hash(21),
    )?;
    manifest["profile"] = json!(profile);
    let ts = state! {amount:crate::fifty::PLEDGE_ATOMS,owner:hex::decode(key)?,owner_scheme:0u8,borrow_scheme:0u8,borrow_guard:vec![0u8;32],extension_commitment:vec![0u8;32]};
    let token = ChainCell {
        actor: TOKEN_ACTOR.into(),
        state: ts.clone(),
        outpoint: TransactionOutpoint::new(hash(72).parse()?, 0),
        utxo: adapter.builder()?.covenant_utxo(
            TOKEN_ACTOR,
            ts,
            crate::fifty::KAS,
            100,
            false,
            Some(TOKEN_ID.parse()?),
        )?,
    };
    let funding = FundingInput {
        outpoint: TransactionOutpoint::new(hash(73).parse()?, 0),
        utxo: UtxoEntry::new(
            400 * crate::fifty::KAS,
            crate::wallet::native::p2pk(&hex::decode(key)?),
            100,
            false,
            None,
        ),
        change_script: crate::wallet::native::p2pk(&hex::decode(key)?),
        fee: 25_000_000,
    };
    let g = crate::fifty::GenesisRequest {
        network: crate::governance::network_id("kaspa-mainnet"),
        manifest: crate::protocol::canonical(&manifest)?,
        query_at: query_at as i64 * 1000,
        wallet_owner: hex::decode(key)?.try_into().unwrap(),
        caller_id: [0; 32],
        source_count: 1,
        token,
        funding,
    };
    let genesis = sign(adapter.prepare_genesis(&g)?, &wallet.path)?;
    node.accept(&genesis, 1_000_000)?;
    let api = Arc::new(Api(Mutex::new(0)));
    let mut e = executor(&config, node.clone(), api.clone())?;
    e.store.set_cursor(&hash(19))?;
    scan(&mut e)?;
    let id = e.store.fifty_jobs()?[0]["job_id"]
        .as_str()
        .unwrap()
        .to_owned();
    if let Some(before) = before {
        return before(&mut e, &node, query_at * 1000);
    }
    prepare_activation(&mut e).context("activation preparation")?;
    assert_eq!(e.store.fifty_transactions()?[0]["status"], "prepared");
    assert!(node.ledger.lock().unwrap().sent.is_empty());
    if let Some(hook) = hook {
        return hook(&mut e, &node, &api, &g);
    }
    let original_activation = e.store.fifty_transactions()?[0]["payload"]["transaction"].clone();
    let activation_reservations = e.store.reserved_inputs()?;
    let genesis_points: Vec<_> = (0..3)
        .map(|index| json!({"transactionId":genesis.id().to_string(),"index":index}))
        .collect();
    for row in &mut node.ledger.lock().unwrap().entries {
        if genesis_points.contains(&row["outpoint"]) {
            row["utxoEntry"]["blockDaaScore"] = json!("1000010");
        }
    }
    e.step()
        .context("activation first-birth repair and durable send")?;
    let repaired_activation = node.ledger.lock().unwrap().sent.last().unwrap().clone();
    assert_ne!(repaired_activation, original_activation);
    assert_eq!(e.store.reserved_inputs()?, activation_reservations);
    e.store.prune_expired(now() as i64)?;
    for row in &mut node.ledger.lock().unwrap().entries {
        if genesis_points.contains(&row["outpoint"]) {
            row["utxoEntry"]["blockDaaScore"] = json!("1000000");
        }
    }
    e.cooldown.clear(); // Advance the retry interval after changing consensus input proofs.
    e.step()
        .context("activation exact original DAA restoration")?;
    assert_eq!(
        node.ledger.lock().unwrap().sent.last().unwrap(),
        &original_activation
    );
    assert_eq!(e.store.reserved_inputs()?, activation_reservations);
    for row in &mut node.ledger.lock().unwrap().entries {
        if genesis_points.contains(&row["outpoint"]) {
            row["utxoEntry"]["blockDaaScore"] = json!("1000010");
        }
    }
    e.cooldown.clear(); // Advance the retry interval after changing consensus input proofs.
    e.step()
        .context("activation exact repaired DAA restoration")?;
    assert_eq!(
        node.ledger.lock().unwrap().sent.last().unwrap(),
        &repaired_activation
    );
    node.accept_last(1_000_011)?;
    if SDK_UTXO_FIXTURE.with(|enabled| enabled.get()) {
        // A balance/RPC refresh may cache accepted ordinary change before the
        // scanner reaches its accepting block. Preserve that real SDK shape so
        // the next production delta must reconcile null against its own hint.
        let accepted: Transaction =
            crate::chain::rpc::to_native_transaction(&repaired_activation)?.try_into()?;
        let response = e.chain.rpc.call(
            "getUtxosByAddresses",
            &json!({"addresses":[e.identity.address]}),
        )?;
        let mut cached = Vec::new();
        for row in response["entries"].as_array().context("SDK change rows")? {
            if row["outpoint"]["transactionId"] == accepted.id().to_string() {
                assert_eq!(row["utxoEntry"].get("covenantId"), Some(&Value::Null));
                let mut cell = row.clone();
                cell["asset"] = "kas".into();
                cached.push(cell);
            }
        }
        ensure!(
            !cached.is_empty(),
            "activation must create own ordinary change"
        );
        e.store.import_wallet_cells(&cached)?;
    }
    scan(&mut e)?;
    e.step().context("parallel collection dispatch")?;
    let deadline = Instant::now() + Duration::from_secs(5);
    while e.store.fifty_observation(&id, key)?.is_none() {
        ensure!(Instant::now() < deadline, "collection fixture timed out");
        thread::sleep(Duration::from_millis(5));
        e.flush_collections()?;
    }
    if !e
        .store
        .fifty_pending_transactions()?
        .iter()
        .any(|row| row["payload"]["fifty_receipt_request"].is_object())
    {
        e.step()
            .context("receipt preparation from frozen collection")?;
    }
    assert_eq!(*api.0.lock().unwrap(), 1);
    let choice = e.store.fifty_observation(&id, key)?.unwrap();
    drop(e);
    let mut e = executor(&config, node.clone(), api.clone())?;
    node.ledger.lock().unwrap().ambiguous = true;
    e.step()
        .context("ambiguous receipt remains deferred and reserved")?;
    let frozen = node.ledger.lock().unwrap().sent.last().unwrap().clone();
    drop(e);
    let mut e = executor(&config, node.clone(), api.clone())?;
    e.step().context("unknown receipt resend after restart")?;
    assert_eq!(node.ledger.lock().unwrap().sent.last().unwrap(), &frozen);
    assert_eq!(*api.0.lock().unwrap(), 1);
    // A reorganization reaccepts the still-uninitialized stake at another DAA.
    // The receipt must change its born state, while every financial input stays.
    let reservations = e.store.reserved_inputs()?;
    let birth_points = [
        stake["gate"]["outpoint"].clone(),
        stake["token"]["outpoint"].clone(),
    ];
    for row in &mut node.ledger.lock().unwrap().entries {
        if birth_points.contains(&row["outpoint"]) {
            row["utxoEntry"]["blockDaaScore"] = json!("101");
        }
    }
    e.cooldown.clear(); // Advance the retry interval after changing consensus input proofs.
    e.step().context("first-birth receipt repair")?;
    let repaired = node.ledger.lock().unwrap().sent.last().unwrap().clone();
    assert_ne!(repaired, frozen);
    assert_eq!(e.store.reserved_inputs()?, reservations);
    assert_eq!(e.store.fifty_observation(&id, key)?.unwrap(), choice);
    assert_eq!(*api.0.lock().unwrap(), 1);
    // Force the archived original out of the ordinary wallet table; the repair
    // archive must still revive its exact signatures when its DAA returns.
    e.store.prune_expired(now() as i64)?;
    for row in &mut node.ledger.lock().unwrap().entries {
        if birth_points.contains(&row["outpoint"]) {
            row["utxoEntry"]["blockDaaScore"] = json!("100");
        }
    }
    e.cooldown.clear(); // Advance the retry interval after changing consensus input proofs.
    e.step()
        .context("first-birth receipt old-DAA restoration")?;
    assert_eq!(node.ledger.lock().unwrap().sent.last().unwrap(), &frozen);
    assert_eq!(e.store.reserved_inputs()?, reservations);
    assert_eq!(*api.0.lock().unwrap(), 1);
    let archived: i64 = rusqlite::Connection::open(&config.database)?.query_row(
        "SELECT count(*) FROM fifty_variants",
        [],
        |r| r.get(0),
    )?;
    assert_eq!(
        archived, 4,
        "both activation and receipt signed variants remain archived"
    );
    node.accept_last(1_000_002)?;
    scan(&mut e)?;
    e.step().context("admission preparation")?;
    let old = e
        .store
        .fifty_transactions()?
        .into_iter()
        .find(|r| r["status"] == "prepared")
        .unwrap();
    // A different real node wins the mutable head before our signed admission.
    let other = Wallet::new(&tmp.path().join("other-wallet.json"));
    let other_identity = other.init()?;
    let other_key = text(&other_identity["node_key"])?;
    let other_token = token_program(crate::stake_v5::TIER_ATOMS, &hex::decode(other_key)?, 0)?;
    let other_registered = other.call(
        registration,
        json!({
        "network_id":hex::encode(crate::governance::network_id("kaspa-mainnet")),
        "node_key":other_key,
        "amount_raw":crate::stake_v5::TIER_ATOMS.to_string(),
        "token_utxos":[
        {
        "amount_raw":crate::stake_v5::TIER_ATOMS.to_string(),
        "outpoint":{
        "transactionId":hash(80),
        "index":0
        },
        "utxoEntry":{
        "amount":"100000000",
        "scriptPublicKey":{
        "version":0,
        "scriptPublicKey":hex::encode(spk(&other_token))
        },
        "blockDaaScore":"80",
        "isCoinbase":false,
        "covenantId":TOKEN_ID
        }
        }
        ],
        "funding_utxos":[
        {
        "outpoint":{
        "transactionId":hash(81),
        "index":0
        },
        "utxoEntry":{
        "amount":"1000000000",
        "scriptPublicKey":{
        "version":0,
        "scriptPublicKey":format!("20{other_key}ac")
        },
        "blockDaaScore":"80",
        "isCoinbase":false
        }
        }
        ],
        "fee_rate_milli":"1000",
        "max_fee_sompi":"100000000"
        }),
    )?;
    let mut other_stake = other_registered["stake_state"].clone();
    for name in ["gate", "token"] {
        other_stake[name]["utxoEntry"]["blockDaaScore"] = json!("100");
    }
    node.ledger
        .lock()
        .unwrap()
        .entries
        .extend([other_stake["gate"].clone(), other_stake["token"].clone()]);
    let state = crate::stake_v5::builder::stake_from_descriptor(&other_stake)?;
    let artifacts = crate::stake_v5::artifacts()?;
    let (other_state, other_token_state, other_origin) = (
        state.to_state()?,
        crate::stake_v5::builder::locked_token_state(&artifacts.builder()?, &state)?,
        state.origin_author.native()?,
    );
    let (point, entry) = crate::wallet::native::entry(&other_stake["gate"])
        .map_err(|e| anyhow::anyhow!(e.to_string()))?;
    let other_gate = ChainCell {
        actor: STAKE.into(),
        state: other_state,
        outpoint: point,
        utxo: entry,
    };
    let (point, entry) = crate::wallet::native::entry(&other_stake["token"])
        .map_err(|e| anyhow::anyhow!(e.to_string()))?;
    let other_tokens = ChainCell {
        actor: TOKEN_ACTOR.into(),
        state: other_token_state,
        outpoint: point,
        utxo: entry,
    };
    let other_script = crate::wallet::native::p2pk(&hex::decode(other_key)?);
    let other_funding = FundingInput {
        outpoint: TransactionOutpoint::new(hash(82).parse()?, 0),
        utxo: UtxoEntry::new(
            200 * crate::fifty::KAS,
            other_script.clone(),
            100,
            false,
            None,
        ),
        change_script: other_script.clone(),
        fee: 1_000_000,
    };
    node.ledger
        .lock()
        .unwrap()
        .entries
        .push(proof(other_funding.outpoint, &other_funding.utxo));
    let head: ChainCell =
        serde_json::from_value(e.store.fifty_job(&id)?.unwrap()["record"]["job"].clone())?;
    let other_value = crate::fifty::parse_decimal("99")?;
    let rr = ReceiptRequest {
        job: head.clone(),
        job_origin: g.funding.outpoint,
        stake: other_gate,
        token: other_tokens,
        stake_origin: other_origin,
        value: other_value,
        funding: other_funding,
    };
    let receipt = other.call(
        "fifty-receipt",
        json!({"receipt":rr,"node_key":other_key,"max_fee_sompi":"25000000"}),
    )?;
    let receipt_tx: Transaction =
        crate::chain::rpc::to_native_transaction(&receipt["transaction"])?.try_into()?;
    node.accept(&receipt_tx, 1_000_003)?;
    scan(&mut e)?;
    let mut other_cells: Vec<_> =
        serde_json::from_value::<Vec<(u32, String, crate::fifty::State)>>(
            receipt["next_states"].clone(),
        )?
        .into_iter()
        .map(|(i, a, s)| ChainCell::from_tx(&receipt_tx, i, 1_000_003, a, s))
        .collect::<Result<_>>()?;
    let other_gate = other_cells.remove(0);
    let other_tokens = other_cells.remove(0);
    let other_receipt = other_cells.remove(0);
    let funding_output = &receipt_tx.outputs[3];
    let other_funding = FundingInput {
        outpoint: TransactionOutpoint::new(receipt_tx.id(), 3),
        utxo: UtxoEntry::new(
            funding_output.value,
            other_script.clone(),
            1_000_003,
            false,
            None,
        ),
        change_script: other_script,
        fee: 1_000_000,
    };
    let ar = AdmissionRequest {
        job: head,
        stake: other_gate,
        token: other_tokens,
        receipt: other_receipt,
        job_origin: g.funding.outpoint,
        stake_origin: other_origin,
        value: other_value,
        funding: other_funding,
        current_daa: 2_000_000,
    };
    let admission = other.call(
        "fifty-admit",
        json!({"admission":ar,"node_key":other_key,"max_fee_sompi":config.max_fee_sompi.to_string()}),
    )?;
    let admission_tx: Transaction =
        crate::chain::rpc::to_native_transaction(&admission["transaction"])?.try_into()?;
    node.accept(&admission_tx, 1_000_004)?;
    scan(&mut e)?;
    assert_eq!(
        e.store
            .wallet_transactions(None)?
            .into_iter()
            .find(|r| r["txid"] == old["txid"])
            .unwrap()["status"],
        "expired"
    );
    e.step()
        .context("same-choice admission rebuild after accepted competitor")?;
    assert_eq!(*api.0.lock().unwrap(), 1);
    assert_eq!(e.store.fifty_observation(&id, key)?.unwrap(), choice);
    let rebuilt = e
        .store
        .fifty_transactions()?
        .into_iter()
        .find(|r| r["status"] == "prepared")
        .unwrap();
    assert_ne!(old["txid"], rebuilt["txid"]);
    e.step().context("admission durable send")?;
    node.accept_last(1_000_005)?;
    scan(&mut e)?;
    let head: ChainCell =
        serde_json::from_value(e.store.fifty_job(&id)?.unwrap()["record"]["job"].clone())?;
    let view = adapter.validate_job(&head)?;
    assert_eq!(view.count, 2);
    assert_eq!(
        view.median,
        crate::fifty::parse_decimal(text(&choice["selected_value"])?)?
    );
    assert_eq!(
        rebuilt["payload"]["transaction"]["outputs"][4]["amount"],
        "200000000"
    );
    assert_eq!(head.utxo.amount, 97 * crate::fifty::KAS);
    e.step()?;
    assert_eq!(*api.0.lock().unwrap(), 1);
    assert!(e.store.reserved_inputs()?.is_empty());
    let receipt_balance =
        crate::wallet::receipts::balance(&e.chain, &e.store, &e.wallet, &e.config)?;
    assert_eq!(
        receipt_balance["receipt_count"], 1,
        "the accepted answer proof remains explicitly reclaimable after reward"
    );
    assert_eq!(receipt_balance["receipt_carrier_sompi"], "50000000");
    Ok(())
}

#[path = "fifty_runtime_tests.rs"]
mod runtime_tests;

#[path = "fifty_collection_tests.rs"]
mod collection_tests;

#[path = "fifty_close_tests.rs"]
mod close_tests;

// Only the new differential test selects this independently serialized wire
// shape. Existing native fixtures retain their original responses unchanged.
thread_local! {
    static SDK_UTXO_FIXTURE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
static SDK_NONE_UTXOS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static SDK_SOME_UTXOS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
struct SdkUtxos(Arc<Node>);
impl Rpc for SdkUtxos {
    fn call(&self, method: &str, request: &Value) -> Result<Value> {
        let response = self.0.call(method, request)?;
        if method != "getUtxosByAddresses" {
            return Ok(response);
        }
        let entries = response["entries"]
            .as_array()
            .context("SDK fixture entries missing")?;
        let mut wire = Vec::new();
        for entry in entries {
            let (point, native) = crate::wallet::native::entry(entry)
                .map_err(|error| anyhow::anyhow!(error.to_string()))?;
            let has_covenant = native.covenant_id.is_some();
            // Construct the pinned SDK type rather than copying the builder's
            // proof JSON. Option::None therefore really passes through serde.
            let row = kaspa_rpc_core::RpcUtxosByAddressesEntry {
                address: None,
                outpoint: point.into(),
                utxo_entry: kaspa_rpc_core::RpcUtxoEntry::from(native),
            };
            let encoded = serde_json::to_value(row)?;
            if has_covenant {
                assert!(encoded["utxoEntry"]["covenantId"].is_string());
                SDK_SOME_UTXOS.fetch_add(1, Ordering::SeqCst);
            } else {
                assert_eq!(encoded["utxoEntry"].get("covenantId"), Some(&Value::Null));
                SDK_NONE_UTXOS.fetch_add(1, Ordering::SeqCst);
            }
            wire.push(encoded);
        }
        let mut response = json!({"entries":wire});
        crate::chain::rpc::normalize_sdk_fixture(&mut response)?;
        Ok(response)
    }
}

#[test]
fn sdk_null_wire_executor_lifecycle() -> Result<()> {
    struct ResetWireFixture;
    impl Drop for ResetWireFixture {
        fn drop(&mut self) {
            SDK_UTXO_FIXTURE.with(|enabled| enabled.set(false));
        }
    }
    SDK_UTXO_FIXTURE.with(|enabled| assert!(!enabled.replace(true)));
    let _reset = ResetWireFixture;
    SDK_NONE_UTXOS.store(0, Ordering::SeqCst);
    SDK_SOME_UTXOS.store(0, Ordering::SeqCst);
    // Real native covenant VM, mature stake, activation, one frozen API draw,
    // receipt, restart/DAA repair, competing admission and accepted median/reward.
    // The synthetic accepted chain never broadcasts to a network.
    executor_profile()?;
    assert!(SDK_NONE_UTXOS.load(Ordering::SeqCst) > 0);
    assert!(SDK_SOME_UTXOS.load(Ordering::SeqCst) > 0);
    Ok(())
}

#[path = "fifty_retry_tests.rs"]
mod retry_tests;

#[path = "fifty_flow_tests.rs"]
mod flow_tests;

#[path = "fifty_scheduler_progress_tests.rs"]
mod scheduler_progress_tests;

#[path = "fifty_server_clock_tests.rs"]
mod server_clock_tests;
