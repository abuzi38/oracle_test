use super::DeliveryContext;
use crate::delivery::diagnostics::*;
use crate::{
    delivery::input_refresh,
    operations::config::{text, uint},
    transactions::fifty::{ActivationRequest, ChainCell, FundingInput, ReceiptRequest},
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
impl DeliveryContext<'_> {
    /// Rebuild only an activation or first-birth receipt against the identical
    /// exclusive inputs. All variants stay archived; no APIs or new funding.
    pub(crate) fn prepare_fifty_retry_observed(
        &self,
        row: &Value,
        observer: &dyn DeliveryObserver,
    ) -> Result<Value> {
        let mut observation = Advisory::for_row(observer, row);
        let result = self.prepare_fifty_retry_once(row, &mut observation);
        if let Err(error) = &result {
            observation.failed(error);
        }
        result
    }
    pub(super) fn prepare_fifty_retry_once(
        &self,
        row: &Value,
        observation: &mut Advisory<'_>,
    ) -> Result<Value> {
        let job_id = text(&row["job_id"])?;
        self.ensure_job_active(job_id)?;
        let frozen = &row["payload"];
        observation.enter(Phase::RefreshInputs);
        let fresh = input_refresh::refresh_report_inputs(self.chain, frozen)?;
        self.ensure_job_active(job_id)?;
        if fresh["input_utxos"] == frozen["input_utxos"] {
            return Ok(row.clone());
        }
        if crate::wallet::operator::validate_prepared(&fresh).is_ok() {
            self.store.refresh_fifty_observation(row, &fresh)?;
            let mut updated = row.clone();
            updated["payload"] = fresh;
            return Ok(updated);
        }
        let mut extra_funding: Vec<FundingInput> = if frozen["fifty_extra_funding"].is_null() {
            vec![]
        } else {
            serde_json::from_value(frozen["fifty_extra_funding"].clone())?
        };
        let (operation, mut request) = if !frozen["fifty_activation_request"].is_null() {
            let mut activation: ActivationRequest =
                serde_json::from_value(frozen["fifty_activation_request"].clone())?;
            ensure!(
                activation.consumer.is_none(),
                "fifty_repair_wallet_activation_only"
            );
            let proofs = fresh["input_utxos"]
                .as_array()
                .context("fifty_repair_proofs_missing")?;
            ensure!(
                proofs.len() == 4 + extra_funding.len(),
                "fifty_repair_activation_exact_funding_required"
            );
            for (index, cell) in [
                &mut activation.job,
                &mut activation.pledge,
                &mut activation.token,
            ]
            .into_iter()
            .enumerate()
            {
                let (point, entry) = crate::transactions::native::entry(&proofs[index])
                    .map_err(|e| anyhow::anyhow!(e.to_string()))?;
                ensure!(
                    point == cell.outpoint,
                    "fifty_repair_activation_input_changed"
                );
                cell.utxo = entry;
            }
            let (point, entry) = crate::transactions::native::entry(&proofs[3])
                .map_err(|e| anyhow::anyhow!(e.to_string()))?;
            ensure!(
                point == activation.funding.outpoint,
                "fifty_repair_activation_funding_changed"
            );
            activation.funding.utxo = entry;
            ("fifty-activate", json!({"activation":activation}))
        } else {
            ensure!(
                frozen["fifty_origin"]["gate_birth_daa"] == 0,
                "fifty_repair_noninitial_vm_failure"
            );
            let mut receipt: ReceiptRequest =
                serde_json::from_value(frozen["fifty_receipt_request"].clone())
                    .context("fifty_repair_request_missing")?;
            let proofs = fresh["input_utxos"]
                .as_array()
                .context("fifty_repair_proofs_missing")?;
            ensure!(
                proofs.len() == 3 + extra_funding.len(),
                "fifty_repair_exact_funding_required"
            );
            let parse = |index: usize| {
                crate::transactions::native::entry(&proofs[index])
                    .map_err(|e| anyhow::anyhow!(e.to_string()))
            };
            let (point, entry) = parse(0)?;
            ensure!(
                point == receipt.stake.outpoint,
                "fifty_repair_stake_changed"
            );
            receipt.stake.utxo = entry;
            let (point, entry) = parse(1)?;
            ensure!(
                point == receipt.token.outpoint,
                "fifty_repair_token_changed"
            );
            receipt.token.utxo = entry;
            let (point, entry) = parse(2)?;
            ensure!(
                point == receipt.funding.outpoint,
                "fifty_repair_funding_changed"
            );
            receipt.funding.utxo = entry;
            ensure!(
                receipt.stake.utxo.block_daa_score > 0
                    && receipt.stake.utxo.block_daa_score == receipt.token.utxo.block_daa_score,
                "fifty_repair_birth_pair_differs"
            );
            let job = self
                .store
                .fifty_job(text(&row["job_id"])?)?
                .context("fifty_repair_job_missing")?;
            ensure!(
                job["status"] == "ready" && !job["anchor"].is_null(),
                "fifty_repair_job_quarantined"
            );
            let current: ChainCell = serde_json::from_value(job["record"]["job"].clone())?;
            ensure!(
                current.id()? == receipt.job.id()?,
                "fifty_repair_job_identity_changed"
            );
            observation.enter(Phase::ReadLiveJob);
            receipt.job = self
                .chain
                .live_fifty_cell(&current)?
                .context("fifty_repair_job_not_live")?;
            ("fifty-receipt", json!({"receipt":receipt}))
        };
        let offset = if operation == "fifty-activate" { 4 } else { 3 };
        for (index, input) in extra_funding.iter_mut().enumerate() {
            let (point, entry) =
                crate::transactions::native::entry(&fresh["input_utxos"][offset + index])
                    .map_err(|e| anyhow::anyhow!(e.to_string()))?;
            ensure!(
                point == input.outpoint,
                "fifty_repair_extra_funding_changed"
            );
            input.utxo = entry;
        }
        request["fifty_extra_funding"] = serde_json::to_value(extra_funding)?;
        request["node_key"] = json!(self.policy.node_key);
        request["max_fee_sompi"] = json!(self.policy.max_fee_sompi.to_string());
        request["fee_rate_milli"] = frozen["fee_rate_milli"].clone();
        if !frozen["minimum_relay_fee_rate_milli"].is_null() {
            request["minimum_relay_fee_rate_milli"] =
                frozen["minimum_relay_fee_rate_milli"].clone();
        }
        ensure!(!self.token.is_cancelled(), "Fifty shutdown requested");
        self.ensure_job_active(job_id)?;
        observation.enter(Phase::SignVariant);
        let mut rebuilt = self.wallet.call(operation, request)?;
        crate::wallet::operator::attach_input_proofs(&mut rebuilt, &json!({}))?;
        crate::wallet::operator::validate_prepared(&rebuilt)?;
        observation.enter(Phase::ValidateInputs);
        crate::wallet::operator::validate_inputs(self.chain, &rebuilt)?;
        ensure!(
            uint(&rebuilt["fee_sompi"])? <= self.policy.max_fee_sompi,
            "Fifty repair fee exceeds current ceiling"
        );
        self.ensure_job_active(job_id)?;
        observation.enter(Phase::CommitIntent);
        self.store.repair_fifty_attempt(row, &rebuilt)?;
        observation.tx(&rebuilt);
        observation.durable(DurableMilestone::PreparedVariant);
        let mut durable = self
            .store
            .wallet_transaction(text(&rebuilt["txid"])?)?
            .context("fifty_repair_commit_missing")?;
        durable["job_id"] = row["job_id"].clone();
        Ok(durable)
    }
}
