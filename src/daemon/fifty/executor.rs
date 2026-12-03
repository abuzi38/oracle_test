use super::*;
pub(super) mod collection;
mod inputs;
mod outbox;
mod retry;
pub(super) struct Executor {
    pub(super) collections: collection::Collections,
    pub(super) chain_healthy: Arc<AtomicBool>,
    pub(super) store: Store,
    pub(super) chain: Chain,
    pub(super) config: Config,
    pub(super) wallet: Wallet,
    pub(super) identity: WalletState,
    pub(super) http: HttpWorker,
    pub(super) token: Cancellation,
    pub(super) after: Option<String>,
    pub(super) attempting: Option<String>,
    pub(super) pending_after: Option<String>,
    pub(super) cooldown: BTreeMap<String, Instant>,
}
impl Executor {
    pub(super) fn step(&mut self) -> Result<()> {
        self.attempting = None;
        self.cooldown.retain(|_, until| *until > Instant::now());
        let result = self.advance();
        if result.as_ref().is_err_and(|error| {
            !error.is::<inputs::ScanHealthPaused>() && !error.is::<inputs::JobStopped>()
        }) && let Some(id) = &self.attempting
        {
            self.cooldown.insert(
                id.clone(),
                Instant::now() + Duration::from_secs(self.config.poll_seconds.clamp(5, 60)),
            );
        }
        match result {
            Err(error) if error.is::<inputs::JobStopped>() => Ok(()),
            result => result,
        }
    }
    fn advance(&mut self) -> Result<()> {
        self.flush_collections()?;
        if !self.chain_healthy.load(Ordering::Acquire) {
            return Ok(());
        }
        if !self.store.has_executor_work(now())? {
            return Ok(());
        }
        wallet_reconcile::reconcile(&self.store, &self.chain)?;
        self.chain.state()?;
        let pending = self
            .store
            .fifty_pending_page(self.pending_after.as_deref(), 1)?;
        let (activation_count, stake_pending) = self.store.fifty_pending_summary()?;
        // Retry every durable intent before preparing fresh work. A disconnected
        // job must not prevent unrelated activations using separate inputs.
        for row in &pending {
            self.pending_after = Some(text(&row["txid"])?.to_owned());
            if self.token.is_cancelled() {
                return Ok(());
            }
            if let Err(error) = self.retry_pending(row) {
                if error.is::<inputs::JobStopped>() {
                    continue;
                }
                crate::logging::event(&format!(
                    "fifty_submission_deferred_inputs_retained {}",
                    crate::logging::discovery_failure(&error)
                ));
            }
        }
        let jobs = self
            .store
            .fifty_ready_jobs(self.after.as_deref(), 64, now())?;
        for row in jobs {
            self.attempting = None;
            if self.token.is_cancelled() {
                return Ok(());
            }
            if row["record"]["manifest"]["profile"] != crate::fifty_manifest::PROFILE_V2 {
                continue;
            }
            self.after = Some(text(&row["job_id"])?.to_owned());
            if self
                .store
                .fifty_job_execution_state(text(&row["job_id"])?)?
                != "ready"
            {
                continue;
            }
            if self
                .store
                .fifty_job_rejection(text(&row["job_id"])?, &self.identity.node_key)?
                .is_some()
            {
                continue;
            }
            if self.store.fifty_job_pending(text(&row["job_id"])?)?
                || self.cooldown.contains_key(text(&row["job_id"])?)
            {
                continue;
            }
            self.attempting = Some(text(&row["job_id"])?.to_owned());
            let record = &row["record"];
            let manifest = &record["manifest"];
            if now() < uint(&manifest["query_at"])? {
                continue;
            }
            let job: ChainCell = serde_json::from_value(record["job"].clone())?;
            let adapter = crate::fifty::adapter_for_cell(&job)?;
            let view = adapter.validate_job(&job)?;
            if view.phase == 0 {
                // Keep unresolved activations bounded independently of discovery.
                // The same worker setting controls operator-selected concurrency.
                if activation_count >= self.config.workers {
                    continue;
                }
                // Permissionless activation still uses only this wallet's fee input.
                // Optional caller authority requires its own separate setup flow.
                if job.state.get("authorityKind") != Some(&ArtifactValue::Int(0)) {
                    continue;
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
                self.ensure_current(&row)?;
                let mut prepared = self.wallet.call(
                    "fifty-activate",
                    json!({
                    "activation":activation,
                    "fifty_extra_funding":extra_funding,
                    "node_key":self.identity.node_key,
                    "max_fee_sompi":self.config.max_fee_sompi.to_string(),
                    "fee_rate_milli":rate.to_string()
                    }),
                )?;
                crate::wallet::operator::attach_input_proofs(&mut prepared, &json!({}))?;
                crate::wallet::operator::validate_prepared(&prepared)?;
                crate::wallet::operator::validate_inputs(&self.chain, &prepared)?;
                self.ensure_current(&row)?;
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
            let id = text(&row["job_id"])?;
            let Some(job) = self.chain.live_fifty_cell(&job)? else {
                continue;
            };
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
            let Some(observation) = self.store.fifty_observation(id, &self.identity.node_key)?
            else {
                // Independent jobs can fetch while the shared stake is reserved.
                // Neither these threads nor their completion queue can sign.
                self.ensure_current(&row)?;
                self.collections
                    .start(id, manifest, &self.http, &self.token, || {
                        self.store.fifty_job_execution_state(id)
                    })?;
                continue;
            };
            if stake_pending {
                continue;
            }
            let value = crate::fifty::parse_decimal(text(&observation["selected_value"])?)?;
            let receipt = self.receipt(&job, &value)?;
            let (funding, extra_funding) = self.funding(if receipt.is_none() {
                crate::fifty::KAS / 2
            } else {
                0
            })?;
            let mut request = json!({
            "node_key":self.identity.node_key,
            "max_fee_sompi":self.config.max_fee_sompi.to_string(),
            "fifty_extra_funding":extra_funding
            });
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
            self.ensure_current(&row)?;
            let mut prepared = self.wallet.call(operation, request)?;
            crate::wallet::operator::attach_input_proofs(&mut prepared, &json!({}))?;
            crate::wallet::operator::validate_prepared(&prepared)?;
            crate::wallet::operator::validate_inputs(&self.chain, &prepared)?;
            self.ensure_current(&row)?;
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
}
