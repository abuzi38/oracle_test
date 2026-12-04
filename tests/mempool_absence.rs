use anyhow::{Result, bail};
use oracle_node::chain::{Chain, rpc::Rpc};
use serde_json::{Value, json};
use std::{path::Path, sync::Arc};

struct Missing(bool);
impl Rpc for Missing {
    fn call(&self, method: &str, request: &Value) -> Result<Value> {
        assert_eq!(method, "getMempoolEntry");
        if self.0 {
            return Err(kaspa_rpc_core::RpcError::TransactionNotFound(
                request["transactionId"].as_str().unwrap().parse()?,
            )
            .into());
        }
        bail!("transport interrupted")
    }
}

#[test]
fn explicit_absence_is_false_but_transport_failure_remains_error() {
    let prepared = json!({"txid":"11".repeat(32)});
    let chain = Chain::new(Arc::new(Missing(true)), Path::new("unused"));
    assert!(
        !chain
            .is_in_mempool(&prepared)
            .expect("ordinary mempool absence")
    );
    let chain = Chain::new(Arc::new(Missing(false)), Path::new("unused"));
    assert!(
        chain
            .is_in_mempool(&prepared)
            .unwrap_err()
            .to_string()
            .contains("transport interrupted")
    );
}
