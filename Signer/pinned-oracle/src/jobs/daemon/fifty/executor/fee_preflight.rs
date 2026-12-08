//! Authenticate fresh public observations before committing a signed intent.
use super::*;

impl Executor {
    /// Recover a frozen activation before its worker outbox commit. A coherent
    /// genesis DAA change can require the existing same-input signed variant.
    /// Archive the original valid transaction first; never archive fresh proofs
    /// under a transaction that fails their covenant validation.
    pub(super) fn refresh_activation_inputs(&self, prepared: &mut Value) -> Result<bool> {
        ensure!(
            uint(&prepared["fee_sompi"])? <= self.config.max_fee_sompi,
            "Fifty frozen fee exceeds current operator ceiling"
        );
        let fresh = input_refresh::refresh_report_inputs(&self.chain, prepared)?;
        if fresh["input_utxos"] != prepared["input_utxos"]
            && crate::wallet::operator::validate_prepared(&fresh).is_err()
        {
            let activation: ActivationRequest =
                serde_json::from_value(prepared["fifty_activation_request"].clone())?;
            ensure!(
                activation.consumer.is_none(),
                "fifty_repair_wallet_activation_only"
            );
            let proofs = fresh["input_utxos"]
                .as_array()
                .context("fifty_repair_proofs_missing")?;
            let extra: Vec<FundingInput> = if prepared["fifty_extra_funding"].is_null() {
                vec![]
            } else {
                serde_json::from_value(prepared["fifty_extra_funding"].clone())?
            };
            ensure!(
                proofs.len() == 4 + extra.len(),
                "fifty_repair_activation_exact_funding_required"
            );
            let birth = uint(&proofs[0]["utxoEntry"]["blockDaaScore"])?;
            ensure!(
                birth > 0
                    && birth != activation.job.utxo.block_daa_score
                    && birth == uint(&proofs[1]["utxoEntry"]["blockDaaScore"])?
                    && birth == uint(&proofs[2]["utxoEntry"]["blockDaaScore"])?,
                "fifty_repair_activation_birth_differs"
            );
            return Ok(true);
        }
        *prepared = fresh;
        Ok(false)
    }

    pub(super) fn refresh_prepared_inputs(&self, prepared: &mut Value) -> Result<()> {
        // The signer can return its frozen response after consensus changes an
        // input's DAA observation. Reuse its exact signatures and transaction:
        // this helper proves every financial input still live and unchanged,
        // and permits only public blockDaaScore observations to be refreshed.
        let fresh = input_refresh::refresh_report_inputs(&self.chain, prepared)?;
        if fresh["input_utxos"] != prepared["input_utxos"] {
            // DAA can affect covenant execution. Refreshing a proof never
            // authorizes ignoring its effects on stake birth or VM rules.
            crate::wallet::operator::validate_prepared(&fresh)?;
        }
        *prepared = fresh;
        Ok(())
    }
}
