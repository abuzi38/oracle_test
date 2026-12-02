//! Independent atomic-profile executor. The accepted scanner owns head changes;
//! this worker owns API collection, signer requests, durable intents and sends.
use super::*;
use crate::fifty::{
    ActivationRequest, AdmissionRequest, ChainCell, FundingInput, ReceiptRequest, STAKE,
    TOKEN_ACTOR,
};
use argent_runtime::ArtifactValue;
use kaspa_consensus_core::tx::TransactionOutpoint;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    mpsc,
};
pub(super) struct FiftyWorker {
    sender: mpsc::SyncSender<()>,
    pending: Arc<AtomicBool>,
    cancellation: Cancellation,
    handle: Option<JoinHandle<()>>,
}
impl FiftyWorker {
    pub fn new(config: &Config, chain: &Chain, observe: bool) -> Result<Self> {
        let (sender, receiver) = mpsc::sync_channel(1);
        let cancellation = Cancellation::default();
        let token = cancellation.clone();
        let pending = Arc::new(AtomicBool::new(false));
        let running = pending.clone();
        let handle = if observe
            || !config.wallet.is_file()
            || config.fifty.as_ref().is_some_and(|v| v["enabled"] == false)
        {
            None
        } else {
            let config = config.clone();
            let chain =
                Chain::with_limits(chain.rpc.clone(), &config.compiler, config.scan.clone())?;
            Some(
                thread::Builder::new()
                    .name("oracle-fifty".into())
                    .spawn(move || {
                        let worker = (|| -> Result<Executor> {
                            Ok(Executor {
                                store: Store::open(&config.database, config.storage.clone())?,
                                rewards: rewards::Rewards::new(&config, false)?
                                    .context("Fifty wallet unavailable")?,
                                wallet: Wallet::new(&config.wallet),
                                identity: WalletState::new(&Wallet::new(&config.wallet))?,
                                http: HttpWorker::with_limits(
                                    config.credentials.clone(),
                                    config.http.clone(),
                                )?,
                                config,
                                chain,
                                token: token.clone(),
                                after: None,
                                cooldown: BTreeMap::new(),
                            })
                        })();
                        let Ok(mut worker) = worker else {
                            crate::logging::event("fifty_executor_initialization_failed");
                            return;
                        };
                        while !token.is_cancelled() {
                            match receiver.recv_timeout(Duration::from_millis(100)) {
                                Ok(()) => {}
                                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                                Err(_) => break,
                            }
                            if token.is_cancelled() {
                                break;
                            }
                            if let Err(error) = worker.step() {
                                // Error strings can include API bodies or sensitive input hints.
                                // Expose only a stable operation label in unattended logs.
                                let _ = error;
                                crate::logging::event("fifty_executor_deferred");
                            }
                            running.store(false, Ordering::Release);
                        }
                    })?,
            )
        };
        Ok(Self {
            sender,
            pending,
            cancellation,
            handle,
        })
    }
    pub fn pulse(&self) {
        if self.handle.is_some()
            && !self.pending.swap(true, Ordering::AcqRel)
            && self.sender.try_send(()).is_err()
        {
            self.pending.store(false, Ordering::Release);
        }
    }
    pub fn idle(&self) -> bool {
        !self.pending.load(Ordering::Acquire)
    }
    pub fn cancel(&self) {
        self.cancellation.cancel();
    }
    pub fn join_if_finished(&mut self) -> bool {
        if self.handle.as_ref().is_some_and(|h| h.is_finished())
            && let Some(h) = self.handle.take()
        {
            let _ = h.join();
        }
        self.handle.is_none()
    }
}
impl Drop for FiftyWorker {
    fn drop(&mut self) {
        self.cancel();
    }
}
struct Executor {
    store: Store,
    chain: Chain,
    config: Config,
    wallet: Wallet,
    identity: WalletState,
    rewards: rewards::Rewards,
    http: HttpWorker,
    token: Cancellation,
    after: Option<String>,
    cooldown: BTreeMap<String, Instant>,
}
impl Executor {
    fn step(&mut self) -> Result<()> {
        self.cooldown.retain(|_, until| *until > Instant::now());
        let result = self.advance();
        if result.is_err()
            && let Some(id) = &self.after
        {
            self.cooldown.insert(
                id.clone(),
                Instant::now() + Duration::from_secs(self.config.poll_seconds.clamp(5, 60)),
            );
        }
        result
    }
    fn advance(&mut self) -> Result<()> {
        self.chain.state()?;
        // Retry frozen bytes before spending any further stake/funding cells.
        for row in self.store.fifty_transactions()? {
            if self.token.is_cancelled() {
                return Ok(());
            }
            if row["status"] != "prepared" && row["status"] != "submitted" {
                continue;
            }
            let payload = &row["payload"];
            let id = text(&row["txid"])?;
            ensure!(
                uint(&payload["fee_sompi"])? <= self.config.max_fee_sompi,
                "Fifty frozen fee exceeds current operator ceiling"
            );
            if row["job_id"]
                .as_str()
                .and_then(|id| self.store.fifty_job(id).ok().flatten())
                .is_none_or(|j| j["status"] == "unknown" || j["anchor"].is_null())
            {
                continue;
            }
            // Confirmation is set only by accepted-chain ingestion, never solely
            // by mempool presence or an unrelated live output.
            let mut current = row.clone();
            if row["status"] == "prepared" {
                self.store.mark_wallet_transaction(id, "submitted")?;
                current["status"] = json!("submitted");
            }
            if !self.chain.is_in_mempool(payload).unwrap_or(false) {
                let current = self.prepare_fifty_retry(&current)?;
                let payload = &current["payload"];
                crate::wallet::operator::validate_prepared(payload)?;
                crate::wallet::operator::validate_inputs(&self.chain, payload)?;
                ensure!(!self.token.is_cancelled(), "Fifty shutdown requested");
                self.chain.submit(payload)?;
            }
        }
        let mut jobs = self.store.fifty_jobs()?;
        if let Some(after) = &self.after {
            let at = jobs
                .iter()
                .position(|r| r["job_id"].as_str().is_some_and(|id| id > after.as_str()))
                .unwrap_or(0);
            jobs.rotate_left(at);
        }
        for row in jobs {
            if self.token.is_cancelled() {
                return Ok(());
            }
            if row["status"] != "ready" || self.cooldown.contains_key(text(&row["job_id"])?) {
                continue;
            }
            self.after = Some(text(&row["job_id"])?.to_owned());
            let record = &row["record"];
            let manifest = &record["manifest"];
            if now() < uint(&manifest["query_at"])? {
                continue;
            }
            let job: ChainCell = serde_json::from_value(record["job"].clone())?;
            let adapter = crate::fifty::adapter_for_cell(&job)?;
            let view = adapter.validate_job(&job)?;
            if view.phase == 0 {
                // Permissionless activation still uses only this wallet's fee input.
                // Optional caller authority requires its own separate setup flow.
                if job.state.get("authorityKind") != Some(&ArtifactValue::Int(0)) {
                    continue;
                }
                if self
                    .store
                    .fifty_transactions()?
                    .iter()
                    .any(|r| r["status"] == "prepared" || r["status"] == "submitted")
                {
                    return Ok(());
                }
                let Some(live_job) = self.chain.live_fifty_cell(&job)? else {
                    continue;
                };
                let (gate, _, _) = self.stake(&job)?;
                let stored_birth = match gate.state.get("birthDaa") {
                    Some(ArtifactValue::Bytes(v)) if v.len() == 8 => {
                        u64::from_le_bytes(v.as_slice().try_into()?)
                    }
                    _ => 0,
                };
                let birth = if stored_birth == 0 {
                    gate.utxo.block_daa_score
                } else {
                    stored_birth
                };
                let daa = uint(&self.chain.state()?["virtualDaaScore"])?;
                if birth == 0
                    || birth >= live_job.utxo.block_daa_score
                    || daa
                        <= birth
                            .checked_add(crate::fifty::WAIT + 1)
                            .context("Fifty maturity overflow")?
                {
                    continue;
                }
                let pledge: ChainCell = serde_json::from_value(record["pledge"].clone())?;
                let token: ChainCell = serde_json::from_value(record["token"].clone())?;
                let Some(pledge) = self.chain.live_fifty_cell(&pledge)? else {
                    continue;
                };
                let Some(token) = self.chain.live_fifty_cell(&token)? else {
                    continue;
                };
                let (funding, extra_funding) = self.funding(0)?;
                let activation = ActivationRequest {
                    job: live_job,
                    pledge,
                    token,
                    job_origin: serde_json::from_value(record["job_origin"].clone())?,
                    consumer: None,
                    manifest: crate::protocol::canonical(manifest)?,
                    funding,
                };
                self.ensure_current(&row)?;
                let rate = rewards::recommended_fee_milli(
                    &self.chain.rpc.call("getFeeEstimate", &json!({}))?,
                )?;
                let mut prepared=self.wallet.call("fifty-activate",json!({"activation":activation,"fifty_extra_funding":extra_funding,"node_key":self.identity.node_key,"max_fee_sompi":self.config.max_fee_sompi.to_string(),"fee_rate_milli":rate.to_string()}))?;
                crate::wallet::operator::attach_input_proofs(&mut prepared, &json!({}))?;
                crate::wallet::operator::validate_prepared(&prepared)?;
                crate::wallet::operator::validate_inputs(&self.chain, &prepared)?;
                self.store.prepare_fifty_activation(
                    text(&row["job_id"])?,
                    &self.identity.node_key,
                    &record["job"]["outpoint"],
                    &prepared,
                )?;
                return Ok(());
            }
            if view.phase != 1
                || view
                    .records
                    .iter()
                    .any(|r| hex::encode(&r[..32]) == self.identity.node_key)
            {
                continue;
            }
            let Some(job) = self.chain.live_fifty_cell(&job)? else {
                continue;
            };
            // Unconfirmed receipt/admission owns the stake; there is one bounded
            // operation per pulse and no recollection while an outcome is unknown.
            if self
                .store
                .fifty_transactions()?
                .iter()
                .any(|r| r["status"] == "prepared" || r["status"] == "submitted")
            {
                return Ok(());
            }
            let id = text(&row["job_id"])?;
            let (stake, token, origin) = self.stake(&job)?;
            let birth = match stake.state.get("birthDaa") {
                Some(ArtifactValue::Bytes(v)) if v.len() == 8 => {
                    u64::from_le_bytes(v.as_slice().try_into()?)
                }
                _ => 0,
            };
            let actual_birth = if birth == 0 {
                stake.utxo.block_daa_score
            } else {
                birth
            };
            let daa = uint(&self.chain.state()?["virtualDaaScore"])?;
            if actual_birth == 0
                || actual_birth >= view.birth_daa
                || daa
                    <= actual_birth
                        .checked_add(crate::fifty::WAIT + 1)
                        .context("Fifty maturity overflow")?
            {
                continue;
            }
            let observation =
                if let Some(value) = self.store.fifty_observation(id, &self.identity.node_key)? {
                    value
                } else {
                    let collected = self
                        .http
                        .collect_fifty(manifest, Some(now()), &self.token)?;
                    self.store
                        .save_fifty_observation(id, &self.identity.node_key, &collected)?
                };
            let value = crate::fifty::parse_decimal(text(&observation["selected_value"])?)?;
            let receipt = self.receipt(&job, &value)?;
            let (funding, extra_funding) = self.funding(if receipt.is_none() {
                crate::fifty::KAS / 2
            } else {
                0
            })?;
            let mut request = json!({"node_key":self.identity.node_key,"max_fee_sompi":self.config.max_fee_sompi.to_string(),"fifty_extra_funding":extra_funding});
            let operation;
            if let Some(receipt) = receipt {
                let admission = AdmissionRequest {
                    job: job.clone(),
                    stake,
                    token,
                    receipt,
                    job_origin: serde_json::from_value(record["job_origin"].clone())?,
                    stake_origin: origin,
                    value,
                    funding,
                    current_daa: daa,
                };
                request["admission"] = serde_json::to_value(admission)?;
                operation = "fifty-admit";
            } else {
                let receipt = ReceiptRequest {
                    job: job.clone(),
                    job_origin: serde_json::from_value(record["job_origin"].clone())?,
                    stake,
                    token,
                    stake_origin: origin,
                    value,
                    funding,
                };
                request["receipt"] = serde_json::to_value(receipt)?;
                operation = "fifty-receipt";
            }
            ensure!(!self.token.is_cancelled(), "Fifty shutdown requested");
            self.ensure_current(&row)?;
            request["fee_rate_milli"] = json!(
                rewards::recommended_fee_milli(
                    &self.chain.rpc.call("getFeeEstimate", &json!({}))?
                )?
                .to_string()
            );
            let mut prepared = self.wallet.call(operation, request)?;
            crate::wallet::operator::attach_input_proofs(&mut prepared, &json!({}))?;
            crate::wallet::operator::validate_prepared(&prepared)?;
            crate::wallet::operator::validate_inputs(&self.chain, &prepared)?;
            if operation == "fifty-admit" {
                self.store.prepare_fifty_admission(
                    id,
                    &self.identity.node_key,
                    &serde_json::to_value(job.outpoint)?,
                    &prepared,
                )?;
            } else {
                self.store.prepare_fifty_receipt(
                    id,
                    &self.identity.node_key,
                    &record["job"]["outpoint"],
                    &prepared,
                )?;
            }
            // Sending happens on the following pulse, after the immutable commit.
            return Ok(());
        }
        Ok(())
    }
    /// Rebuild only an activation or first-birth receipt against the identical
    /// exclusive inputs. All variants stay archived; no APIs or new funding.
    fn prepare_fifty_retry(&self, row: &Value) -> Result<Value> {
        let frozen = &row["payload"];
        let fresh = reconcile::refresh_report_inputs(&self.chain, frozen)?;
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
                let (point, entry) = crate::wallet::native::entry(&proofs[index])
                    .map_err(|e| anyhow::anyhow!(e.to_string()))?;
                ensure!(
                    point == cell.outpoint,
                    "fifty_repair_activation_input_changed"
                );
                cell.utxo = entry;
            }
            let (point, entry) = crate::wallet::native::entry(&proofs[3])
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
                crate::wallet::native::entry(&proofs[index])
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
            receipt.job = self
                .chain
                .live_fifty_cell(&current)?
                .context("fifty_repair_job_not_live")?;
            ("fifty-receipt", json!({"receipt":receipt}))
        };
        let offset = if operation == "fifty-activate" { 4 } else { 3 };
        for (index, input) in extra_funding.iter_mut().enumerate() {
            let (point, entry) =
                crate::wallet::native::entry(&fresh["input_utxos"][offset + index])
                    .map_err(|e| anyhow::anyhow!(e.to_string()))?;
            ensure!(
                point == input.outpoint,
                "fifty_repair_extra_funding_changed"
            );
            input.utxo = entry;
        }
        request["fifty_extra_funding"] = serde_json::to_value(extra_funding)?;
        request["node_key"] = json!(self.identity.node_key);
        request["max_fee_sompi"] = json!(self.config.max_fee_sompi.to_string());
        request["fee_rate_milli"] = frozen["fee_rate_milli"].clone();
        if !frozen["minimum_relay_fee_rate_milli"].is_null() {
            request["minimum_relay_fee_rate_milli"] =
                frozen["minimum_relay_fee_rate_milli"].clone();
        }
        ensure!(!self.token.is_cancelled(), "Fifty shutdown requested");
        let mut rebuilt = self.wallet.call(operation, request)?;
        crate::wallet::operator::attach_input_proofs(&mut rebuilt, &json!({}))?;
        crate::wallet::operator::validate_prepared(&rebuilt)?;
        crate::wallet::operator::validate_inputs(&self.chain, &rebuilt)?;
        ensure!(
            uint(&rebuilt["fee_sompi"])? <= self.config.max_fee_sompi,
            "Fifty repair fee exceeds current ceiling"
        );
        self.store.repair_fifty_attempt(row, &rebuilt)?;
        self.store
            .fifty_transactions()?
            .into_iter()
            .find(|r| r["txid"] == rebuilt["txid"])
            .context("fifty_repair_commit_missing")
    }
    fn ensure_current(&self, original: &Value) -> Result<()> {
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
    fn stake(&self, job: &ChainCell) -> Result<(ChainCell, ChainCell, TransactionOutpoint)> {
        if crate::fifty_v2::embedded()?.validate_job(job).is_ok() {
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
            return Ok((stake, token, state.origin_author.native()?));
        }
        let descriptor = self
            .rewards
            .current_stake(&self.chain, &self.store)?
            .context("no canonical wallet stake")?;
        let state = crate::attested::builder::stake_from_descriptor(&descriptor)?;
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
        let artifacts = crate::attested::artifacts()?;
        let builder = artifacts.builder()?;
        let token = ChainCell {
            actor: TOKEN_ACTOR.into(),
            state: crate::attested::builder::locked_token_state(&builder, &state)?,
            outpoint,
            utxo,
        };
        let origin = state.origin_author.native()?;
        Ok((stake, token, origin))
    }
    fn receipt(&self, job: &ChainCell, value: &[u8; 41]) -> Result<Option<ChainCell>> {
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
    fn funding(&self, carrier: u64) -> Result<(FundingInput, Vec<FundingInput>)> {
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
#[cfg(test)]
use crate::fifty::FiftyAdapter;
#[cfg(test)]
#[path = "fifty_tests.rs"]
mod tests;
