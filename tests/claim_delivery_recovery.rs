//! Crash recovery must resume automatic claims without broadcasting manual drafts.
use oracle_node::storage::Store;
use serde_json::{Value, json};
fn h(n: u8) -> String {
    hex::encode([n; 32])
}
fn head() -> Value {
    json!({"payment_id":h(1),"job_txid":h(1),"paid_keys":[],"closed":false,"utxo":{"outpoint":{"transactionId":h(1),"index":3}}})
}
fn initialize(s: &Store) -> anyhow::Result<()> {
    s.set_cursor(&h(10))?;
    s.apply_scan(&json!({"cursor":h(11),"scan_anchors":[h(11)],"accepted_txids":[h(1)],"reward_updates":[{"payment_id":h(1),"txid":h(1),"anchor":h(11),"previous":null,"next":head()}]}))?;
    s.enqueue_reward_claim(&h(1), &h(2), &json!({"value":"1.2300"}))?;
    Ok(())
}
fn prepared() -> Value {
    json!({"txid":h(3),"inputs":[{"txid":h(1),"index":3},{"txid":h(4),"index":0}],"transaction":{"payload":"immutable signed bytes"}})
}
#[test]
fn restart_recovers_frozen_claim_before_submitted_marker_but_not_manual_draft() -> anyhow::Result<()>
{
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state.sqlite3");
    let signed = prepared();
    {
        let s = Store::open(&path, None)?;
        initialize(&s)?;
        s.freeze_reward_claim(&h(1), &h(2), &head(), &signed)?;
        s.save_wallet_transaction(
            &json!({"txid":h(5),"inputs":[{"txid":h(6),"index":0}]}),
            "prepared",
        )?;
    }
    let s = Store::open(&path, None)?;
    let rows = s.recoverable_wallet_transactions()?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["payload"], signed);
    assert_eq!(rows[0]["status"], "prepared");
    assert!(s.reserved_inputs()?.contains(&(h(4), 0)));
    s.mark_wallet_transaction(&h(3), "submitted")?;
    // Repeated ambiguous sends never replace the signature or free its inputs.
    for _ in 0..3 {
        assert_eq!(s.recoverable_wallet_transactions()?[0]["payload"], signed);
        assert_eq!(s.reward_claims()?[0]["status"], "frozen");
        assert!(s.reserved_inputs()?.contains(&(h(4), 0)));
    }
    assert!(
        s.freeze_reward_claim(&h(1), &h(2), &head(), &json!({"txid":h(7)}))
            .is_err()
    );
    Ok(())
}
#[test]
fn accepted_competitor_excludes_prepared_crash_attempt_and_requeues_claim() -> anyhow::Result<()> {
    let s = Store::open(std::path::Path::new(":memory:"), None)?;
    initialize(&s)?;
    let signed = prepared();
    s.freeze_reward_claim(&h(1), &h(2), &head(), &signed)?;
    let mut next = head();
    next["paid_keys"] = json!([h(8)]);
    next["utxo"]["outpoint"] = json!({"transactionId":h(9),"index":2});
    s.apply_scan(&json!({"cursor":h(12),"scan_anchors":[h(12)],"accepted_txids":[h(9)],"reward_updates":[{"payment_id":h(1),"txid":h(9),"anchor":h(12),"previous":head(),"next":next}]}))?;
    assert!(s.recoverable_wallet_transactions()?.is_empty());
    assert_eq!(s.reward_claims()?[0]["status"], "pending");
    assert!(!s.reserved_inputs()?.contains(&(h(4), 0)));
    assert_eq!(s.prepared_transaction(&h(3))?, Some(signed));
    Ok(())
}

#[test]
fn mempool_receipt_requires_matching_transaction_and_never_means_confirmed() -> anyhow::Result<()> {
    use oracle_node::chain::{
        Chain,
        rpc::{Rpc, to_native_transaction},
    };
    use std::sync::Arc;
    struct Fixture(Value);
    impl Rpc for Fixture {
        fn call(&self, method: &str, _: &Value) -> anyhow::Result<Value> {
            anyhow::ensure!(method == "getMempoolEntry", "unexpected RPC");
            if self.0.is_null() {
                anyhow::bail!("timeout / unknown disposition");
            }
            Ok(self.0.clone())
        }
    }
    let tx = json!({"version":0,"inputs":[{"previousOutpoint":{"transactionId":h(41),"index":0},"signatureScript":"","sequence":"0","sigOpCount":1,"computeBudget":0}],"outputs":[{"amount":"1000","scriptPublicKey":{"version":0,"scriptPublicKey":format!("20{}ac",h(42))},"covenant":null}],"lockTime":"0","subnetworkId":"00".repeat(20),"gas":"0","payload":"","mass":"0"});
    let native: kaspa_consensus_core::tx::Transaction = to_native_transaction(&tx)?.try_into()?;
    let prepared = json!({"txid":native.id().to_string(),"transaction":tx});
    let compiler = std::path::Path::new("unused");
    let chain = Chain::new(
        Arc::new(Fixture(
            json!({"mempoolEntry":{"transaction":tx,"isOrphan":false}}),
        )),
        compiler,
    );
    assert!(chain.is_in_mempool(&prepared)?);
    // Legacy transaction ids do not commit signature scripts; a matching id
    // alone must not suppress retransmission of our exact frozen transaction.
    let mut altered = tx.clone();
    altered["inputs"][0]["signatureScript"] = json!("01");
    let altered_native: kaspa_consensus_core::tx::Transaction =
        to_native_transaction(&altered)?.try_into()?;
    assert_eq!(altered_native.id(), native.id());
    let altered_chain = Chain::new(
        Arc::new(Fixture(
            json!({"mempoolEntry":{"transaction":altered,"isOrphan":false}}),
        )),
        compiler,
    );
    assert!(altered_chain.is_in_mempool(&prepared).is_err());
    let orphan = Chain::new(
        Arc::new(Fixture(
            json!({"mempoolEntry":{"transaction":tx,"isOrphan":true}}),
        )),
        compiler,
    );
    assert!(!orphan.is_in_mempool(&prepared)?);
    let mismatched = json!({"txid":h(43),"transaction":tx});
    assert!(chain.is_in_mempool(&mismatched).is_err());
    let unknown = Chain::new(Arc::new(Fixture(Value::Null)), compiler);
    assert!(unknown.is_in_mempool(&prepared).is_err());
    let malformed = Chain::new(Arc::new(Fixture(json!({"mempoolEntry":{}}))), compiler);
    assert!(malformed.is_in_mempool(&prepared).is_err());
    Ok(())
}

#[test]
fn daemon_reconcile_durably_resumes_claim_before_first_rpc_and_leaves_manual_draft()
-> anyhow::Result<()> {
    use oracle_node::{
        chain::{Chain, rpc::Rpc},
        config::Config,
        daemon::Daemon,
    };
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    struct UnavailableRpc {
        database: std::path::PathBuf,
        calls: AtomicUsize,
    }
    impl Rpc for UnavailableRpc {
        fn call(&self, method: &str, _: &Value) -> anyhow::Result<Value> {
            anyhow::ensure!(
                method == "getInfo",
                "recovery must first check synchronized chain state"
            );
            // Observe the database independently at the first network boundary.
            let db = rusqlite::Connection::open(&self.database)?;
            let status: String = db.query_row(
                "SELECT status FROM wallet_transactions WHERE txid=?",
                [h(3)],
                |r| r.get(0),
            )?;
            anyhow::ensure!(
                status == "submitted",
                "submitted marker must precede every recovery RPC"
            );
            self.calls.fetch_add(1, Ordering::SeqCst);
            anyhow::bail!("synthetic transport unavailable; disposition remains unknown")
        }
    }
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("state.sqlite3");
    let signed = prepared();
    {
        let s = Store::open(&path, None)?;
        initialize(&s)?;
        s.freeze_reward_claim(&h(1), &h(2), &head(), &signed)?;
        s.save_wallet_transaction(
            &json!({"txid":h(5),"inputs":[{"txid":h(6),"index":0}]}),
            "prepared",
        )?;
    }
    let config = Config::from_value(&json!({"database":path}), dir.path())?;
    let rpc = Arc::new(UnavailableRpc {
        database: path,
        calls: AtomicUsize::new(0),
    });
    let chain = Chain::new(rpc.clone(), &config.compiler);
    let mut daemon = Daemon::new(config, chain, false)?;
    daemon.reconcile(0)?;
    assert_eq!(rpc.calls.load(Ordering::SeqCst), 1);
    let rows = daemon.store.wallet_transactions(None)?;
    assert_eq!(
        rows.iter().find(|r| r["txid"] == h(3)).unwrap()["status"],
        "submitted"
    );
    assert_eq!(
        rows.iter().find(|r| r["txid"] == h(5)).unwrap()["status"],
        "prepared"
    );
    assert_eq!(daemon.store.prepared_transaction(&h(3))?, Some(signed));
    assert!(daemon.store.reserved_inputs()?.contains(&(h(4), 0)));
    assert_eq!(daemon.store.reward_claims()?[0]["status"], "frozen");
    // A second unavailable attempt cannot silently resign or discard reservations.
    daemon.reconcile(1)?;
    assert_eq!(rpc.calls.load(Ordering::SeqCst), 2);
    daemon.shutdown(std::time::Duration::from_secs(1));
    Ok(())
}

#[path = "support/attested_fixture.rs"]
mod attested_fixture;
#[test]
fn real_attested_claim_keeps_gate_token_payment_receipt_and_funding_frozen_across_restart()
-> anyhow::Result<()> {
    let f = attested_fixture::Fixture::new()?;
    let signed = f.claim()?;
    oracle_node::wallet::operator::validate_prepared(&signed)?;
    let path = f.directory.path().join("claim-recovery.sqlite3");
    let payment = f.payment_head["payment_id"].as_str().unwrap();
    let node = &f.key;
    let job = f.payment_head["job_txid"].as_str().unwrap();
    {
        let s = Store::open(&path, None)?;
        s.set_cursor(&h(50))?;
        s.apply_scan(&json!({"cursor":h(51),"scan_anchors":[h(51)],"accepted_txids":[job],"reward_updates":[{"payment_id":payment,"txid":job,"anchor":h(51),"previous":null,"next":f.payment_head}]}))?;
        s.enqueue_reward_claim(payment, node, &f.publication["envelope"])?;
        s.freeze_reward_claim(payment, node, &f.payment_head, &signed)?;
    }
    let s = Store::open(&path, None)?;
    let recovered = s.recoverable_wallet_transactions()?;
    assert_eq!(recovered.len(), 1);
    assert_eq!(recovered[0]["payload"], signed);
    assert_eq!(s.reserved_inputs()?.len(), 5);
    assert_eq!(signed["inputs"][3]["txid"], f.publication["txid"]);
    assert_eq!(signed["inputs"][3]["index"], 2);
    assert_eq!(
        signed["transaction"]["outputs"][4]["amount"],
        oracle_node::attested::RECEIPT_CARRIER.to_string()
    );
    Ok(())
}
