//! Historical immutable journals and generic mempool proof integrity.
use oracle_node::storage::Store;
use serde_json::{Value, json};
fn h(n: u8) -> String {
    hex::encode([n; 32])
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
fn legacy_reports_are_not_rebroadcast_and_remain_reserved() -> anyhow::Result<()> {
    use oracle_node::{
        chain::{Chain, rpc::Rpc},
        config::Config,
        daemon::Daemon,
    };
    use std::sync::Arc;
    struct NoRpc;
    impl Rpc for NoRpc {
        fn call(&self, _: &str, _: &Value) -> anyhow::Result<Value> {
            anyhow::bail!("legacy recovery must not reach network")
        }
    }
    let root = tempfile::tempdir()?;
    let path = root.path().join("attested-v4.sqlite3");
    let signed = json!({"txid":h(3),"inputs":[{"txid":h(4),"index":0}],"envelope":{"stake":{"protocol":4}},"transaction":{"payload":"historical"}});
    {
        let s = Store::open(&path, None)?;
        s.save_wallet_transaction(&signed, "submitted")?;
    }
    let config = Config::from_value(&json!({"database":path}), root.path())?;
    let daemon = Daemon::new(
        config.clone(),
        Chain::new(Arc::new(NoRpc), &config.compiler),
        true,
    )?;
    daemon.reconcile(0)?;
    assert_eq!(
        daemon.store.wallet_transactions(None)?[0]["payload"],
        signed
    );
    assert!(daemon.store.reserved_inputs()?.contains(&(h(4), 0)));
    assert_eq!(daemon.store.prune_expired(u32::MAX.into())?, 0);
    assert_eq!(
        daemon.store.wallet_transactions(None)?[0]["payload"],
        signed
    );
    Ok(())
}
