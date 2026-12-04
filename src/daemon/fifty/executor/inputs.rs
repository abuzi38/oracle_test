use super::*;
#[derive(Debug)]
pub(super) struct ScanHealthPaused;
impl std::fmt::Display for ScanHealthPaused {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("accepted chain scan is not healthy; financial work deferred")
    }
}
impl std::error::Error for ScanHealthPaused {}
#[derive(Debug)]
pub(super) struct JobStopped;
impl std::fmt::Display for JobStopped {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("accepted job is no longer ready; financial work stopped")
    }
}
impl std::error::Error for JobStopped {}
impl Executor {
    pub(in crate::daemon::fifty) fn ensure_job_active(&self, id: &str) -> Result<()> {
        if self.token.is_cancelled() || self.store.fifty_job_execution_state(id)? != "ready" {
            return Err(JobStopped.into());
        }
        self.ensure_chain_healthy()
    }
    pub(super) fn ensure_chain_healthy(&self) -> Result<()> {
        if !self.chain_healthy.load(Ordering::Acquire) {
            return Err(ScanHealthPaused.into());
        }
        Ok(())
    }
    pub(super) fn ensure_current(&self, original: &Value) -> Result<()> {
        self.ensure_job_active(text(&original["job_id"])?)?;
        let current = self
            .store
            .fifty_job(text(&original["job_id"])?)?
            .context("Fifty job origin disappeared")?;
        ensure!(
            current["status"] == "ready"
                && current["anchor"] == original["anchor"]
                && current["record"] == original["record"],
            "Fifty accepted head changed during collection; retry frozen observation"
        );
        Ok(())
    }
    pub(super) fn stake(
        &self,
        job: &ChainCell,
    ) -> Result<(ChainCell, ChainCell, TransactionOutpoint)> {
        crate::fifty::adapter_for_cell(job)?.validate_job(job)?;
        let mut rows = crate::wallet::stake::live_v5_stakes(
            &self.chain,
            &self.config,
            &self.store,
            &self.identity.node_key,
        )?;
        ensure!(
            rows.len() == 1,
            "exactly one canonical V5 stake required for automatic Fifty2 execution"
        );
        let descriptor = rows.remove(0);
        let state = crate::stake_v5::builder::stake_from_descriptor(&descriptor)?;
        ensure!(
            state.amount_atoms >= crate::stake_v5::TIER_ATOMS,
            "V5 stake has no full voting tier"
        );
        let (outpoint, utxo) = crate::wallet::native::entry(&descriptor["gate"])
            .map_err(|e| anyhow::anyhow!(e.to_string()))?;
        let stake = ChainCell {
            actor: STAKE.into(),
            state: state.to_state()?,
            outpoint,
            utxo,
        };
        let (outpoint, utxo) = crate::wallet::native::entry(&descriptor["token"])
            .map_err(|e| anyhow::anyhow!(e.to_string()))?;
        let artifacts = crate::stake_v5::artifacts()?;
        let token = ChainCell {
            actor: TOKEN_ACTOR.into(),
            state: crate::stake_v5::builder::locked_token_state(&artifacts.builder()?, &state)?,
            outpoint,
            utxo,
        };
        Ok((stake, token, state.origin_author.native()?))
    }
    pub(super) fn receipt(&self, job: &ChainCell, value: &[u8; 41]) -> Result<Option<ChainCell>> {
        use sha2::{Digest, Sha256};
        let network = crate::governance::network_id(&self.config.network);
        let key: [u8; 32] = hex::decode(&self.identity.node_key)?
            .try_into()
            .map_err(|_| anyhow::anyhow!("node key width"))?;
        let hash = Sha256::digest(crate::fifty::answer_payload(
            &network,
            &job.id()?.as_bytes(),
            &key,
            value,
        ))
        .to_vec();
        for archived in self.store.fifty_cells()? {
            let cell: ChainCell = serde_json::from_value(archived)?;
            if cell.actor == STAKE
                && cell.state.get("receipt") == Some(&ArtifactValue::Bool(true))
                && cell.state.get("nodeKey") == Some(&ArtifactValue::Bytes(key.to_vec()))
                && cell.state.get("jobId")
                    == Some(&ArtifactValue::Bytes(job.id()?.as_bytes().to_vec()))
                && cell.state.get("answerHash") == Some(&ArtifactValue::Bytes(hash.clone()))
                && let Some(live) = self.chain.live_fifty_cell(&cell)?
            {
                return Ok(Some(live));
            }
        }
        Ok(None)
    }
    pub(super) fn funding(&self, carrier: u64) -> Result<(FundingInput, Vec<FundingInput>)> {
        let occupied = self.store.reserved_inputs()?;
        let mut cells = self.identity.current(&self.chain, &self.store, &occupied)?;
        cells.sort_by_key(|r| std::cmp::Reverse(uint(&r["utxoEntry"]["amount"]).unwrap_or(0)));
        let fee = self
            .config
            .fifty
            .as_ref()
            .and_then(|v| v.get("fee_sompi"))
            .map(uint)
            .transpose()?
            .unwrap_or(1_000_000.min(self.config.max_fee_sompi));
        ensure!(
            fee > 0 && fee <= self.config.max_fee_sompi,
            "Fifty fee exceeds operator ceiling"
        );
        let target = carrier
            .checked_add(self.config.max_fee_sompi)
            .context("funding target overflow")?;
        let minimum = carrier
            .checked_add(fee)
            .context("funding minimum overflow")?;
        let mut selected = vec![];
        let mut total = 0u64;
        for row in cells {
            if row["asset"] != "kas" {
                continue;
            }
            let (outpoint, utxo) =
                crate::wallet::native::entry(&row).map_err(|e| anyhow::anyhow!(e.to_string()))?;
            if utxo.covenant_id.is_some()
                || utxo.is_coinbase
                || utxo.amount == 0
                || utxo.script_public_key
                    != crate::wallet::native::p2pk(&hex::decode(&self.identity.node_key)?)
            {
                continue;
            }
            total = total
                .checked_add(utxo.amount)
                .context("funding total overflow")?;
            selected.push(FundingInput {
                outpoint,
                change_script: utxo.script_public_key.clone(),
                utxo,
                fee: 0,
            });
            if total > target || selected.len() >= self.config.max_funding_inputs {
                break;
            }
        }
        ensure!(
            total > minimum && !selected.is_empty(),
            "insufficient unreserved ordinary KAS funding for measured fee and actual carrier"
        );
        let mut primary = selected.remove(0);
        primary.fee = fee;
        Ok((primary, selected))
    }
}
