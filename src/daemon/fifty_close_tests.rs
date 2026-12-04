//! Accepted closure cancels new financial work at the final RPC boundaries.
use super::*;

#[path = "five_fix_runtime_tests.rs"]
mod five_fix_runtime_tests;

#[path = "five_fix_submission_tests.rs"]
mod five_fix_submission_tests;

pub(super) fn close_transaction(e: &Executor, node: &Node) -> Result<Transaction> {
    let row = e
        .store
        .fifty_jobs()?
        .into_iter()
        .find(|r| r["status"] == "ready")
        .context("open fixture job missing")?;
    let r = &row["record"];
    // The external owner funds closure independently of the worker's reserved
    // fee coin. Production funding and reservation rules remain untouched.
    let script = crate::wallet::native::p2pk(&hex::decode(&e.identity.node_key)?);
    let funding = FundingInput {
        outpoint: TransactionOutpoint::new(hash(240).parse()?, 0),
        utxo: UtxoEntry::new(2 * crate::fifty::KAS, script.clone(), 100, false, None),
        change_script: script,
        fee: 25_000_000,
    };
    node.ledger
        .lock()
        .unwrap()
        .entries
        .push(proof(funding.outpoint, &funding.utxo));
    let extra = vec![];
    sign(
        crate::fifty_v2::embedded()?.prepare_finalize_funded(
            &crate::fifty::FinalizeRequest {
                job: serde_json::from_value(r["job"].clone())?,
                pledge: serde_json::from_value(r["pledge"].clone())?,
                token: serde_json::from_value(r["token"].clone())?,
                job_origin: serde_json::from_value(r["job_origin"].clone())?,
                consumer: None,
                funding,
            },
            &extra,
        )?,
        &e.wallet.path,
    )
}

pub(super) fn accept_close(node: &Arc<Node>, config: &Config, close: &Transaction) -> Result<()> {
    node.accept(close, 1_000_020)?;
    let store = Store::open(&config.database, None)?;
    let mut chain = Chain::new(node.clone(), &config.compiler);
    let scan = chain.scan_events(store.get_cursor()?.as_deref())?;
    let updates = chain.fifty_updates(&store, &scan.events)?;
    store.apply_scan(&json!({"cursor":scan.cursor,"fifty_updates":updates,
        "fifty_events":scan.events,"accepted_txids":scan.events.iter().map(|e|e["txid"].clone()).collect::<Vec<_>>(),
        "scan_anchors":scan.anchors,"scan_anchor_details":scan.details,"now":now()}))
}

fn collect(e: &mut Executor, node: &Node) -> Result<String> {
    e.step()?;
    node.accept_last(1_000_011)?;
    scan(e)?;
    let id = e.store.fifty_jobs()?[0]["job_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let deadline = Instant::now() + Duration::from_secs(5);
    while e
        .store
        .fifty_observation(&id, &e.identity.node_key)?
        .is_none()
    {
        ensure!(Instant::now() < deadline, "fixture observation missing");
        thread::sleep(Duration::from_millis(5));
        e.flush_collections()?;
    }
    Ok(id)
}

struct CloseAtRpc {
    node: Arc<Node>,
    config: Config,
    close: Transaction,
    method: &'static str,
    remaining: Mutex<usize>,
}
impl Rpc for CloseAtRpc {
    fn call(&self, method: &str, request: &Value) -> Result<Value> {
        let response = self.node.call(method, request)?;
        let mut remaining = self.remaining.lock().unwrap();
        if method == self.method && *remaining > 0 {
            *remaining -= 1;
            if *remaining == 0 {
                // Return the valid response captured immediately BEFORE closure.
                // Only the final accepted-state recheck can notice this race.
                accept_close(&self.node, &self.config, &self.close)?;
            }
        }
        Ok(response)
    }
}

#[test]
fn accepted_close_stops_prepared_activation_without_sending_or_erasing_its_bytes() -> Result<()> {
    executor_profile_with(Some(|e, node, api, _| {
        let frozen = e.store.fifty_pending_transactions()?[0].clone();
        let id = text(&frozen["job_id"])?;
        accept_close(node, &e.config, &close_transaction(e, node)?)?;
        assert_eq!(e.store.fifty_job_execution_state(id)?, "closed");
        assert!(e.store.fifty_job(id)?.is_none());
        assert!(e.store.fifty_pending_transactions()?.is_empty());
        e.retry_pending(&frozen)?;
        e.step()?;
        let retained = e
            .store
            .fifty_transactions()?
            .into_iter()
            .find(|r| r["txid"] == frozen["txid"])
            .unwrap();
        assert_eq!(retained["payload"], frozen["payload"]);
        assert_eq!(retained["status"], "expired");
        assert!(node.ledger.lock().unwrap().sent.is_empty());
        assert_eq!(*api.0.lock().unwrap(), 1);
        Ok(())
    }))
}

#[test]
fn closure_during_fee_lookup_prevents_the_next_signer_call() -> Result<()> {
    executor_profile_with(Some(|e, node, api, _| {
        let id = collect(e, node)?;
        let close = close_transaction(e, node)?;
        let before = e.store.fifty_transactions()?;
        let sent = node.ledger.lock().unwrap().sent.len();
        e.chain.rpc = Arc::new(CloseAtRpc {
            node: node.clone(),
            config: e.config.clone(),
            close,
            method: "getFeeEstimate",
            remaining: Mutex::new(1),
        });
        // Any actual signer invocation would fail. The final state gate must
        // stop normally before touching this deliberately absent wallet.
        e.wallet = Wallet::new(&e.config.wallet.with_file_name("must-not-be-opened.json"));
        e.step()?;
        assert_eq!(e.store.fifty_job_execution_state(&id)?, "closed");
        assert_eq!(e.store.fifty_transactions()?, before);
        assert_eq!(node.ledger.lock().unwrap().sent.len(), sent);
        assert!(e.cooldown.is_empty());
        assert_eq!(*api.0.lock().unwrap(), 1);
        Ok(())
    }))
}

#[test]
fn closure_after_last_utxo_response_expires_the_provably_unsent_intent() -> Result<()> {
    executor_profile_with(Some(|e, node, api, _| {
        let id = collect(e, node)?;
        e.step()?;
        let frozen = e.store.fifty_pending_transactions()?[0].clone();
        let reserved = e.store.reserved_inputs()?;
        let close = close_transaction(e, node)?;
        let sent = node.ledger.lock().unwrap().sent.len();
        e.chain.rpc = Arc::new(CloseAtRpc {
            node: node.clone(),
            config: e.config.clone(),
            close,
            method: "getUtxosByAddresses",
            remaining: Mutex::new(2),
        });
        let stopped = e.retry_pending(&frozen).unwrap_err();
        assert!(stopped.to_string().contains("job is no longer ready"));
        assert_eq!(e.store.fifty_job_execution_state(&id)?, "closed");
        assert_eq!(node.ledger.lock().unwrap().sent.len(), sent);
        let retained = e
            .store
            .fifty_transactions()?
            .into_iter()
            .find(|r| r["txid"] == frozen["txid"])
            .unwrap();
        assert_eq!(retained["payload"], frozen["payload"]);
        assert_eq!(retained["status"], "expired");
        assert!(
            reserved
                .iter()
                .all(|p| !e.store.reserved_inputs().unwrap().contains(p))
        );
        e.retry_pending(&retained)?;
        assert_eq!(node.ledger.lock().unwrap().sent.len(), sent);
        assert_eq!(*api.0.lock().unwrap(), 1);
        Ok(())
    }))
}

#[test]
fn expired_intent_and_stale_prepared_page_never_enter_retry_rpc() -> Result<()> {
    struct NoRetryRpc;
    impl Rpc for NoRetryRpc {
        fn call(&self, _: &str, _: &Value) -> Result<Value> {
            anyhow::bail!("expired intent must not enter any retry RPC")
        }
    }
    executor_profile_with(Some(|e, node, _api, _| {
        let captured = e.store.fifty_pending_transactions()?[0].clone();
        let id = text(&captured["job_id"])?;
        assert_eq!(e.store.fifty_job_execution_state(id)?, "ready");
        assert_eq!(e.store.stop_fifty_job(id)?, 1);
        let durable = e.store.fifty_transactions()?[0].clone();
        assert_eq!(durable["status"], "expired");
        e.chain.rpc = Arc::new(NoRetryRpc);
        e.retry_pending(&durable)?;
        e.retry_pending(&captured)?;
        assert!(node.ledger.lock().unwrap().sent.is_empty());
        assert_eq!(e.store.fifty_transactions()?[0], durable);
        Ok(())
    }))
}

#[test]
fn accepted_close_preserves_a_truly_submitted_receipt_without_resending() -> Result<()> {
    executor_profile_with(Some(|e, node, api, _| {
        let id = collect(e, node)?;
        e.step()?; // Prepare the receipt.
        e.step()?; // Actually submit it to the synthetic RPC.
        let submitted = e.store.fifty_pending_transactions()?[0].clone();
        assert_eq!(submitted["status"], "submitted");
        let reserved = e.store.reserved_inputs()?;
        let sent = node.ledger.lock().unwrap().sent.len();
        assert!(sent >= 2); // Activation and receipt have crossed the RPC boundary.
        accept_close(node, &e.config, &close_transaction(e, node)?)?;
        assert_eq!(e.store.fifty_job_execution_state(&id)?, "closed");
        e.retry_pending(&submitted)?;
        e.step()?;
        let retained = e
            .store
            .wallet_transaction(text(&submitted["txid"])?)?
            .unwrap();
        assert_eq!(retained["status"], "submitted");
        assert_eq!(retained["payload"], submitted["payload"]);
        assert_eq!(e.store.reserved_inputs()?, reserved);
        assert_eq!(node.ledger.lock().unwrap().sent.len(), sent);
        assert_eq!(*api.0.lock().unwrap(), 1);
        Ok(())
    }))
}

#[test]
fn never_submitted_repair_stays_prepared_and_closure_releases_its_reservations() -> Result<()> {
    executor_profile_with(Some(|e, node, _api, _g| {
        let original = e.store.fifty_pending_transactions()?[0].clone();
        let activation: ActivationRequest =
            serde_json::from_value(original["payload"]["fifty_activation_request"].clone())?;
        let genesis_id = activation.job.outpoint.transaction_id.to_string();
        for entry in &mut node.ledger.lock().unwrap().entries {
            if entry["outpoint"]["transactionId"] == genesis_id {
                entry["utxoEntry"]["blockDaaScore"] = json!("1000010");
            }
        }
        let repaired = e.prepare_fifty_retry(&original)?;
        assert_ne!(repaired["txid"], original["txid"]);
        assert_eq!(repaired["status"], "prepared");
        assert!(node.ledger.lock().unwrap().sent.is_empty());
        let reserved = e.store.reserved_inputs()?;
        assert!(!reserved.is_empty());
        accept_close(node, &e.config, &close_transaction(e, node)?)?;
        let retained = e
            .store
            .wallet_transaction(text(&repaired["txid"])?)?
            .unwrap();
        assert_eq!(retained["status"], "expired");
        assert!(
            reserved
                .iter()
                .all(|p| !e.store.reserved_inputs().unwrap().contains(p))
        );
        e.retry_pending(&repaired)?;
        assert!(node.ledger.lock().unwrap().sent.is_empty());
        Ok(())
    }))
}
