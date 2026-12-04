//! Explicit sends must obey accepted closure without losing financial reconciliation.
use super::*;

fn receipt(e: &mut Executor, node: &Node) -> Result<(String, Value)> {
    let id = collect(e, node)?;
    e.step()?;
    let frozen = e.store.fifty_pending_transactions()?[0].clone();
    e.store
        .mark_wallet_transaction(text(&frozen["txid"])?, "submitted")?;
    Ok((id, frozen["payload"].clone()))
}
fn submit(e: &Executor, payload: &Value) -> Result<Value> {
    crate::wallet::submission::submit_once(&e.chain, &e.store, payload, e.config.max_fee_sompi)
}
fn assert_stopped(e: &Executor, node: &Node, payload: &Value) -> Result<()> {
    let before = node.ledger.lock().unwrap().sent.len();
    let reserved = e.store.reserved_inputs()?;
    let row = e.store.wallet_transaction(text(&payload["txid"])?)?;
    let delivery = e.store.wallet_delivery(text(&payload["txid"])?)?;
    let error = submit(e, payload).unwrap_err();
    assert!(error.to_string().contains("job is no longer ready"));
    assert_eq!(node.ledger.lock().unwrap().sent.len(), before);
    assert_eq!(e.store.reserved_inputs()?, reserved);
    assert_eq!(e.store.wallet_transaction(text(&payload["txid"])?)?, row);
    assert_eq!(e.store.wallet_delivery(text(&payload["txid"])?)?, delivery);
    Ok(())
}

#[test]
fn manual_receipt_after_accepted_close_never_sends_or_mutates_evidence() -> Result<()> {
    executor_profile_with(Some(|e, node, _, _| {
        let (id, payload) = receipt(e, node)?;
        accept_close(node, &e.config, &close_transaction(e, node)?)?;
        assert_eq!(e.store.fifty_job_execution_state(&id)?, "closed");
        assert_stopped(e, node, &payload)
    }))
}

#[test]
fn manual_receipt_with_unknown_head_waits_without_sending() -> Result<()> {
    executor_profile_with(Some(|e, node, _, _| {
        let (id, payload) = receipt(e, node)?;
        let row = e.store.fifty_job(&id)?.unwrap();
        let anchor = hash(242);
        let origin = &row["record"]["job"]["outpoint"]["transactionId"];
        let transaction = node
            .ledger
            .lock()
            .unwrap()
            .blocks
            .values()
            .filter_map(|block| block["transactions"].as_array())
            .flatten()
            .find(|transaction| transaction["verboseData"]["transactionId"] == *origin)
            .cloned()
            .context("accepted job-origin transaction missing from fixture")?;
        e.store.apply_scan(&json!({
            "cursor":anchor,"now":now(),
            "scan_anchors":[anchor],"accepted_txids":[origin],
            "fifty_events":[{"txid":origin,"accepting_block":anchor,"transaction":transaction}],
            "fifty_updates":[{"job_id":id,"anchor":anchor,"txid":origin,
                "status":"unknown","record":row["record"]}]
        }))?;
        assert_eq!(e.store.fifty_job_execution_state(&id)?, "unknown");
        assert_stopped(e, node, &payload)
    }))
}

#[test]
fn unlinked_receipt_with_missing_job_is_stopped_by_authenticated_payload() -> Result<()> {
    executor_profile_with(Some(|e, node, _, _| {
        let (id, payload) = receipt(e, node)?;
        let store = Store::open(&e.config.database.with_file_name("unlinked.sqlite"), None)?;
        store.save_wallet_transaction(&payload, "submitted")?;
        assert!(
            store
                .fifty_submission_jobs(text(&payload["txid"])?)?
                .is_empty()
        );
        assert_eq!(store.fifty_job_execution_state(&id)?, "missing");
        e.store = store;
        assert_stopped(e, node, &payload)
    }))
}

#[test]
fn manual_receipt_with_ready_job_still_sends() -> Result<()> {
    executor_profile_with(Some(|e, node, _, _| {
        let (id, payload) = receipt(e, node)?;
        assert_eq!(e.store.fifty_job_execution_state(&id)?, "ready");
        let before = node.ledger.lock().unwrap().sent.len();
        assert_eq!(submit(e, &payload)?["sent"], true);
        assert_eq!(node.ledger.lock().unwrap().sent.len(), before + 1);
        Ok(())
    }))
}

struct ManualRpc {
    node: Arc<Node>,
    mempool: Option<Value>,
    sent: Mutex<usize>,
}
impl Rpc for ManualRpc {
    fn call(&self, method: &str, request: &Value) -> Result<Value> {
        if method == "getMempoolEntry"
            && let Some(transaction) = &self.mempool
        {
            return Ok(json!({"mempoolEntry":{"transaction":transaction,"isOrphan":false}}));
        }
        if method == "submitTransaction" {
            *self.sent.lock().unwrap() += 1;
            let tx: Transaction =
                crate::chain::rpc::to_native_transaction(&request["transaction"])?.try_into()?;
            return Ok(json!({"transactionId":tx.id().to_string()}));
        }
        self.node.call(method, request)
    }
}

#[test]
fn closed_receipt_mempool_reconciliation_does_not_resend() -> Result<()> {
    executor_profile_with(Some(|e, node, _, _| {
        let (_, payload) = receipt(e, node)?;
        accept_close(node, &e.config, &close_transaction(e, node)?)?;
        let rpc = Arc::new(ManualRpc {
            node: node.clone(),
            mempool: Some(payload["transaction"].clone()),
            sent: Mutex::new(0),
        });
        e.chain.rpc = rpc.clone();
        let reserved = e.store.reserved_inputs()?;
        let result = submit(e, &payload)?;
        assert_eq!(result["status"], "accepted");
        assert_eq!(result["sent"], false);
        assert_eq!(*rpc.sent.lock().unwrap(), 0);
        assert_eq!(e.store.reserved_inputs()?, reserved);
        Ok(())
    }))
}

#[test]
fn closed_receipt_confirmed_on_chain_reconciles_without_resending() -> Result<()> {
    executor_profile_with(Some(|e, node, _, _| {
        let (_, payload) = receipt(e, node)?;
        accept_close(node, &e.config, &close_transaction(e, node)?)?;
        // A receipt does not spend the Job cell and can confirm after closure.
        let tx: Transaction =
            crate::chain::rpc::to_native_transaction(&payload["transaction"])?.try_into()?;
        node.accept(&tx, 1_000_021)?;
        let before = node.ledger.lock().unwrap().sent.len();
        let result = submit(e, &payload)?;
        assert_eq!(result["status"], "confirmed");
        assert_eq!(result["sent"], false);
        assert_eq!(node.ledger.lock().unwrap().sent.len(), before);
        assert_eq!(
            e.store
                .wallet_transaction(text(&payload["txid"])?)?
                .unwrap()["status"],
            "confirmed"
        );
        Ok(())
    }))
}

#[test]
fn ordinary_transfer_remains_submittable_without_any_job() -> Result<()> {
    executor_profile_with(Some(|e, node, _, _| {
        let script = crate::wallet::native::p2pk(&hex::decode(&e.identity.node_key)?);
        let input = proof(
            TransactionOutpoint::new(hash(241).parse()?, 0),
            &UtxoEntry::new(2 * crate::fifty::KAS, script, 100, false, None),
        );
        node.ledger.lock().unwrap().entries.push(input.clone());
        let request = json!({"node_key":e.identity.node_key,
            "recipient":e.wallet.info()?["address"],"amount_raw":"10000000",
            "funding_utxos":[input],"fee_rate_milli":"100000",
            "max_fee_sompi":e.config.max_fee_sompi.to_string()});
        let mut payload = e.wallet.call("send-kas", request.clone())?;
        crate::wallet::operator::attach_input_proofs(&mut payload, &request)?;
        e.store.save_wallet_transaction(&payload, "prepared")?;
        let rpc = Arc::new(ManualRpc {
            node: node.clone(),
            mempool: None,
            sent: Mutex::new(0),
        });
        e.chain.rpc = rpc.clone();
        assert_eq!(submit(e, &payload)?["sent"], true);
        assert_eq!(*rpc.sent.lock().unwrap(), 1);
        Ok(())
    }))
}

#[test]
fn unlinked_admission_is_identified_from_pinned_output_and_origin() -> Result<()> {
    executor_profile_with(Some(|e, node, _, _| {
        let (id, receipt) = receipt(e, node)?;
        let tx: Transaction =
            crate::chain::rpc::to_native_transaction(&receipt["transaction"])?.try_into()?;
        node.accept(&tx, 1_000_012)?;
        scan(e)?;
        e.step()?;
        let frozen = e.store.fifty_pending_transactions()?[0].clone();
        let payload = &frozen["payload"];
        assert!(payload["fifty_receipt_request"].is_null());
        assert!(payload["fifty_origin"].is_object());
        let store = Store::open(
            &e.config
                .database
                .with_file_name("unlinked-admission.sqlite"),
            None,
        )?;
        store.save_wallet_transaction(payload, "submitted")?;
        assert_eq!(store.fifty_job_execution_state(&id)?, "missing");
        e.store = store;
        assert_stopped(e, node, payload)
    }))
}

#[test]
fn closure_during_manual_input_lookup_is_rechecked_before_send() -> Result<()> {
    executor_profile_with(Some(|e, node, _, _| {
        let (_, payload) = receipt(e, node)?;
        e.chain.rpc = Arc::new(CloseAtRpc {
            node: node.clone(),
            config: e.config.clone(),
            close: close_transaction(e, node)?,
            method: "getUtxosByAddresses",
            remaining: Mutex::new(2),
        });
        assert_stopped(e, node, &payload)
    }))
}
