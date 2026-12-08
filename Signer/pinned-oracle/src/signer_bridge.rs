//! Narrow reuse of pinned wallet builders without the historical signer journal.
use anyhow::{Context, Result};
use secp256k1::Keypair;
use serde_json::Value;
use std::{path::Path, sync::Arc};

pub fn build_admin(request: &Value, key: &Keypair) -> Result<Value> {
    let node_key = hex::encode(key.x_only_public_key().0.serialize());
    let operation = request["operation"]
        .as_str()
        .context("admin operation missing")?;
    let chain = crate::chain::Chain::new(Arc::new(NoRpc), Path::new("/dev/null"));
    crate::wallet::operator::validate_request(&chain, &node_key, operation, request)?;
    let mut prepared = crate::transactions::native::run_with_key(request, key)
        .map_err(|error| anyhow::anyhow!(error.to_string()))?;
    crate::wallet::operator::attach_input_proofs(&mut prepared, request)?;
    crate::transactions::native::verify_prepared(&prepared)
        .map_err(|error| anyhow::anyhow!(error.to_string()))?;
    Ok(prepared)
}

/// Independently reconstruct and validate a typed Fifty action. The caller must
/// compare the returned unsigned transaction with its own frozen transaction.
pub fn build_oracle(request: &Value, key: &Keypair) -> Result<Value> {
    let node_key = hex::encode(key.x_only_public_key().0.serialize());
    let operation = request["operation"]
        .as_str()
        .context("Oracle action missing")?;
    anyhow::ensure!(
        matches!(
            operation,
            "fifty-activate" | "fifty-receipt" | "fifty-admit"
        ),
        "unsupported Oracle action"
    );
    anyhow::ensure!(
        request["node_key"] == node_key,
        "Oracle wallet identity differs"
    );
    let prepared = crate::transactions::native::run_with_key(request, key)
        .map_err(|error| anyhow::anyhow!(error.to_string()))?;
    anyhow::ensure!(
        crate::wallet::operator::fifty_payload_supported(&prepared),
        "pinned Fifty policy rejected prepared transaction"
    );
    crate::wallet::operator::validate_prepared(&prepared)?;
    Ok(prepared)
}

/// Deterministically prepare an Oracle transaction without a private key or RPC.
pub fn preview_oracle(request: &Value, node_key: &str) -> Result<Value> {
    anyhow::ensure!(
        node_key.len() == 64 && node_key.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "canonical Oracle node key required"
    );
    let operation = request["operation"]
        .as_str()
        .context("Oracle action missing")?;
    anyhow::ensure!(
        matches!(
            operation,
            "fifty-activate" | "fifty-receipt" | "fifty-admit"
        ),
        "unsupported Oracle action"
    );
    anyhow::ensure!(request["node_key"] == node_key, "Oracle node key differs");
    crate::transactions::native::fifty::preview(request, node_key)
        .map_err(|error| anyhow::anyhow!(error.to_string()))
}

struct NoRpc;
impl crate::chain::rpc::Rpc for NoRpc {
    fn call(&self, _: &str, _: &Value) -> Result<Value> {
        anyhow::bail!("offline admin request validation cannot use RPC")
    }
}

pub fn validate_live(rpc: Arc<dyn crate::chain::rpc::Rpc>, prepared: &Value) -> Result<()> {
    let chain = crate::chain::Chain::new(rpc, Path::new("/dev/null"));
    crate::wallet::operator::validate_inputs(&chain, prepared)
        .context("admin transaction inputs are no longer live")
}
