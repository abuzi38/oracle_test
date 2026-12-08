//! Transaction header finality at the pinned Kaspa consensus revision.
use super::Chain;
use crate::config::uint;
use anyhow::{Result, ensure};
use kaspa_consensus_core::{constants::LOCK_TIME_THRESHOLD, tx::Transaction};
use serde_json::Value;

impl Chain {
    /// Check the frozen transaction against a fresh authenticated chain view.
    /// This is a readiness check; input proofs and full consensus validation
    /// remain the responsibility of the existing signer and node validators.
    pub fn transaction_is_finalized(&self, prepared: &Value) -> Result<bool> {
        let state = self.state()?;
        let daa = uint(&state["virtualDaaScore"])?;
        let median = uint(&state["pastMedianTime"])?;
        let transaction: Transaction =
            super::rpc::to_native_transaction(&prepared["transaction"])?.try_into()?;
        // Header finality alone vacuously accepts empty inputs, but they cannot
        // represent a valid prepared transaction and must never authorize send.
        ensure!(
            !transaction.inputs.is_empty(),
            "transaction inputs required"
        );
        Ok(is_finalized(&transaction, daa, median))
    }
}

/// Mirrors a41a333's get_lock_time_type/check_tx_is_finalized, including
/// the zero-lock and all-final-sequence exceptions. Equality is not finality.
pub(super) fn is_finalized(transaction: &Transaction, daa: u64, median: u64) -> bool {
    let context = match transaction.lock_time {
        0 => return true,
        lock if lock < LOCK_TIME_THRESHOLD => daa,
        _ => median,
    };
    transaction.lock_time < context
        || transaction
            .inputs
            .iter()
            .all(|input| input.sequence == u64::MAX)
}
