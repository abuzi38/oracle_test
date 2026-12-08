use super::*;
use crate::delivery::diagnostics::*;
pub(super) mod collection;
mod delivery;
mod due_collection;
mod fee_preflight;
mod inputs;
pub(super) struct Executor {
    pub(super) diagnostics: crate::operations::diagnostics::DiagnosticsHandle,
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
    pub(super) fn step(&mut self) -> Result<bool> {
        self.attempting = None;
        self.cooldown.retain(|_, until| *until > Instant::now());
        let pending_keys: Vec<_> = self
            .cooldown
            .keys()
            .filter_map(|key| key.strip_prefix("pending:").map(str::to_owned))
            .collect();
        for id in pending_keys {
            if !self
                .store
                .wallet_transaction(&id)?
                .is_some_and(|row| matches!(row["status"].as_str(), Some("prepared" | "submitted")))
            {
                self.cooldown.remove(&format!("pending:{id}"));
            }
        }
        let result = self.advance();
        if result.as_ref().is_err_and(|error| {
            !error.is::<inputs::ScanHealthPaused>() && !error.is::<inputs::JobStopped>()
        }) && let Some(id) = &self.attempting
        {
            self.cooldown.insert(
                id.clone(),
                Instant::now() + Duration::from_secs(self.config.poll_seconds.clamp(5, 60)),
            );
        } else if result.as_ref().is_err_and(|error| {
            !error.is::<inputs::ScanHealthPaused>() && !error.is::<inputs::JobStopped>()
        }) && self.attempting.is_none()
        {
            // Failures before a job is selected are infrastructure failures.
            // Completion commits still run while chain RPC work is deferred.
            self.cooldown.insert(
                "executor-rpc".into(),
                Instant::now() + Duration::from_secs(self.config.poll_seconds.clamp(5, 60)),
            );
        }
        match result {
            Err(error) if error.is::<inputs::JobStopped>() => Ok(false),
            result => result,
        }
    }
    pub(super) fn next_retry_deadline(&self) -> Option<Instant> {
        self.cooldown.values().copied().min()
    }
    fn advance(&mut self) -> Result<bool> {
        let collection_result = self.flush_collections();
        self.diagnostics.serviced(
            crate::operations::diagnostics::LaneId::Collection,
            Instant::now(),
        );
        collection_result?;
        if !self.chain_healthy.load(Ordering::Acquire) {
            return Ok(false);
        }
        let jobs = self
            .store
            .fifty_ready_jobs(self.after.as_deref(), 64, now())?;
        // Read-only API work uses the committed accepted snapshot. It must not
        // wait behind chain RPC, activation, or a stale financial reservation.
        self.start_due_collections(&jobs)?;
        if self.cooldown.contains_key("executor-rpc") || !self.store.has_executor_work(now())? {
            return Ok(false);
        }
        self.diagnostics
            .observe(DeliveryObservation::ContextUnavailable {
                phase: Phase::CheckLocal,
            });
        let mut progressed = self.store.reconcile_fifty_ancestors()? > 0;
        wallet_reconcile::reconcile(&self.store, &self.chain)?;
        let chain_state = self.chain.state()?;
        let pending = self
            .store
            .fifty_pending_page(self.pending_after.as_deref(), 1)?;
        let (activation_count, stake_pending) = self.store.fifty_pending_summary()?;
        // Retry every durable intent before preparing fresh work. A disconnected
        // job must not prevent unrelated activations using separate inputs.
        for row in &pending {
            self.pending_after = Some(text(&row["txid"])?.to_owned());
            if self.token.is_cancelled() {
                return Ok(progressed);
            }
            match self.retry_pending(row) {
                Ok(changed) => progressed |= changed,
                Err(error) if error.is::<inputs::JobStopped>() => continue,
                Err(error) => crate::logging::event(&format!(
                    "fifty_submission_deferred_inputs_retained {}",
                    crate::logging::discovery_failure(&error)
                )),
            }
        }
        for row in jobs {
            self.attempting = None;
            if self.token.is_cancelled() {
                return Ok(progressed);
            }
            if !crate::fifty_manifest::is_supported(&row["record"]["manifest"]["profile"]) {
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
            let query_at = uint(&manifest["query_at"])?;
            let job: ChainCell = serde_json::from_value(record["job"].clone())?;
            let adapter = crate::fifty::adapter_for_cell(&job)?;
            let view = adapter.validate_job(&job)?;
            validate_job_manifest(&adapter, &job, &view, manifest)?;
            if now() < query_at
                || (!adapter.uses_server_clock()
                    && uint(&chain_state["pastMedianTime"])?
                        <= query_at
                            .checked_mul(1000)
                            .context("Fifty query time overflow")?)
            {
                continue;
            }
            // Frozen API results must be usable before any financial preparation.
            let Some(observation) = self
                .store
                .fifty_observation(text(&row["job_id"])?, &self.identity.node_key)?
            else {
                continue;
            };
            if adapter.uses_server_clock() {
                ensure!(
                    uint(&observation["collected_at"])? >= query_at
                        && uint(&observation["query_at"])? == query_at
                        && observation["manifest_hash"] == crate::fifty_manifest::hash(manifest)?,
                    "Fifty frozen observation precedes query or differs from accepted manifest"
                );
            }
            if view.phase == 0 {
                // Failed sources retire the job without reserving activation funds.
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
                let diagnostics = self.diagnostics.clone();
                let mut observation =
                    Advisory::for_job(&diagnostics, text(&row["job_id"])?, Operation::Activation);
                observation.enter(Phase::ReadLiveJob);
                let mut delegated_repair = false;
                let result = (|| {
                    let pledge: ChainCell = serde_json::from_value(record["pledge"].clone())?;
                    let token: ChainCell = serde_json::from_value(record["token"].clone())?;
                    let Some(pledge) = self.chain.live_fifty_cell(&pledge)? else {
                        return Ok(None);
                    };
                    let Some(token) = self.chain.live_fifty_cell(&token)? else {
                        return Ok(None);
                    };
                    observation.enter(Phase::RefreshInputs);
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
                    observation.enter(Phase::CheckLocal);
                    let rate = rewards::recommended_fee_milli(
                        &self.chain.rpc.call("getFeeEstimate", &json!({}))?,
                    )?;
                    self.ensure_current(&row)?;
                    observation.enter(Phase::SignFresh);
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
                    observation.tx(&prepared);
                    crate::wallet::operator::attach_input_proofs(&mut prepared, &json!({}))?;
                    observation.enter(Phase::RefreshInputs);
                    let repair_birth = self.refresh_activation_inputs(&mut prepared)?;
                    self.ensure_current(&row)?;
                    observation.enter(Phase::CommitIntent);
                    let committed = self.store.prepare_fifty_activation(
                        text(&row["job_id"])?,
                        &self.identity.node_key,
                        &record["job"]["outpoint"],
                        &prepared,
                    )?;
                    if committed {
                        observation.durable(DurableMilestone::Prepared);
                    }
                    if repair_birth {
                        // The original, validated intent and its exact reservations
                        // survive another crash before the existing repair finishes.
                        let mut durable = self
                            .store
                            .wallet_transaction(text(&prepared["txid"])?)?
                            .context("fifty_repair_commit_missing")?;
                        durable["job_id"] = row["job_id"].clone();
                        delegated_repair = true;
                        self.prepare_fifty_retry(&durable)?;
                    }
                    Ok(Some(committed || progressed))
                })();
                if !delegated_repair && let Err(error) = &result {
                    observation.failed(error);
                }
                match result? {
                    Some(progress) => return Ok(progress),
                    None => continue,
                }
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
            if stake_pending {
                continue;
            }
            let diagnostics = self.diagnostics.clone();
            let mut advisory = Advisory::for_job(&diagnostics, id, Operation::Unknown);
            advisory.enter(Phase::RefreshInputs);
            let result = (|| {
                let value = crate::fifty::parse_decimal(text(&observation["selected_value"])?)?;
                let receipt = self.receipt(&job, &value)?;
                advisory = Advisory::for_job(
                    &diagnostics,
                    id,
                    if receipt.is_some() {
                        Operation::Admission
                    } else {
                        Operation::Receipt
                    },
                );
                advisory.enter(Phase::RefreshInputs);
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
                advisory.enter(Phase::CheckLocal);
                request["fee_rate_milli"] = json!(
                    rewards::recommended_fee_milli(
                        &self.chain.rpc.call("getFeeEstimate", &json!({}))?
                    )?
                    .to_string()
                );
                self.ensure_current(&row)?;
                advisory.enter(Phase::SignFresh);
                let mut prepared = self.wallet.call(operation, request)?;
                advisory.tx(&prepared);
                crate::wallet::operator::attach_input_proofs(&mut prepared, &json!({}))?;
                advisory.enter(Phase::RefreshInputs);
                self.refresh_prepared_inputs(&mut prepared)?;
                self.ensure_current(&row)?;
                advisory.enter(Phase::CommitIntent);
                let committed = if operation == "fifty-admit" {
                    self.store.prepare_fifty_admission(
                        id,
                        &self.identity.node_key,
                        &serde_json::to_value(job.outpoint)?,
                        &prepared,
                    )?
                } else {
                    self.store.prepare_fifty_receipt(
                        id,
                        &self.identity.node_key,
                        &record["job"]["outpoint"],
                        &prepared,
                    )?
                };
                // Durable commit is complete. The worker immediately schedules the
                // next turn to broadcast, without waiting for another scan pulse.
                if committed {
                    advisory.durable(DurableMilestone::Prepared);
                }
                Ok(committed || progressed)
            })();
            if let Err(error) = &result {
                advisory.failed(error);
            }
            return result;
        }
        Ok(progressed)
    }
}

// Bind scheduling to the authenticated accepted script and immutable job metadata.
fn validate_job_manifest(
    adapter: &crate::fifty::FiftyAdapter,
    job: &ChainCell,
    view: &crate::fifty::JobView,
    manifest: &Value,
) -> Result<()> {
    adapter.validate_manifest(manifest)?;
    if adapter.uses_server_clock() {
        let millis = uint(&manifest["query_at"])?
            .checked_mul(1000)
            .context("Fifty query time overflow")?;
        ensure!(
            job.state.get("queryAt") == Some(&ArtifactValue::Int(i64::try_from(millis)?))
                && hex::encode(view.manifest_hash) == crate::fifty_manifest::hash(manifest)?,
            "Fifty accepted manifest binding differs"
        );
    }
    Ok(())
}
