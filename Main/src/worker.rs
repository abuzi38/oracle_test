//! Contract-specific checks used before recording an admission as earned.
use crate::{
    chain::ChainVerifier,
    config::Config,
    indexer::IndexerReader,
    recovery::find_accepted,
    signer_ipc::{SignerClient, SignerResponse},
    sources,
    stake::{discover_receipt, discover_stake, prepared_inputs, select_funding},
    store::{AcceptedProof, PreparedIntent, Store},
};
use anyhow::Context;
use anyhow::{Result, ensure};
use argent_runtime::ArtifactValue;
use oracle_node::fifty::REWARD;
use oracle_node::{
    chain::rpc::Rpc,
    fifty::{self, ActivationRequest, AdmissionRequest, ReceiptRequest},
    http::{Cancellation, HttpWorker},
};
use serde_json::Value;
use serde_json::json;
use std::{
    collections::BTreeSet,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Progress {
    Idle,
    CatchingUp,
    Frozen(String),
    Submitted(String),
    Reconciled(String),
    Unresolved(String),
}

pub struct Worker {
    config: Config,
    indexer: IndexerReader,
    store: Store,
    rpc: Arc<dyn Rpc>,
    chain: ChainVerifier,
    signer: SignerClient,
    http: HttpWorker,
    cancel: Cancellation,
}

impl Worker {
    pub fn new(config: Config, rpc: Arc<dyn Rpc>) -> Result<Self> {
        let indexer = IndexerReader::open(&config.indexer_db)?;
        let store = Store::open(&config.journal_db)?;
        let chain = ChainVerifier::new(Arc::clone(&rpc));
        let signer = SignerClient::new(
            config.signer_socket.clone(),
            Duration::from_secs(130),
            4 * 1024 * 1024,
        )?;
        signer.identity(&config.node_key)?;
        let credentials = if let Some(path) = &config.source_credentials_path {
            let bytes = std::fs::read(path)?;
            ensure!(
                bytes.len() <= 64 * 1024,
                "source credentials exceed size limit"
            );
            serde_json::from_slice(&bytes)?
        } else {
            Value::Null
        };
        let http = HttpWorker::new(credentials)?;
        Ok(Self {
            config,
            indexer,
            store,
            rpc,
            chain,
            signer,
            http,
            cancel: Cancellation::default(),
        })
    }

    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    pub fn status(&self) -> Result<Value> {
        Ok(json!({
            "pending":self.store.pending()?.len(),
            "confirmed":self.store.confirmed()?.len(),
            "earned_reward_sompi":self.store.earned_reward_sompi()?.to_string(),
        }))
    }

    /// Resolve stored IDs first. A sent intent with no acceptance remains reserved.
    pub fn reconcile_pending(&mut self) -> Result<Progress> {
        if let Some(cursor) = self.store.reorg_cursor()? {
            let mut cursor = cursor;
            let mut caught_up = false;
            for _ in 0..32 {
                let page = self.chain.selected_chain_page(&cursor)?;
                if page.cursor != cursor {
                    self.store.apply_reorg(&page.removed, &page.cursor)?;
                    cursor = page.cursor;
                }
                if cursor == page.tip {
                    caught_up = true;
                    break;
                }
            }
            if !caught_up {
                return Ok(Progress::CatchingUp);
            }
        } else {
            for confirmed in self.store.confirmed()? {
                let current = find_accepted(
                    self.rpc.as_ref(),
                    &confirmed.intent.pre_submit_anchor,
                    &confirmed.intent.txid,
                )?;
                if current.as_ref().map(|proof| &proof.accepting_block)
                    != Some(&confirmed.proof.accepting_block)
                {
                    self.store.rollback_confirmation(
                        &confirmed.intent.txid,
                        &confirmed.proof.accepting_block,
                    )?;
                }
            }
            let tip = self.rpc.call("getSelectedTipHash", &json!({}))?["selectedTipHash"]
                .as_str()
                .context("selected tip missing")?
                .to_owned();
            self.chain.cursor_health(&tip)?;
            self.store.set_reorg_cursor(&tip)?;
        }
        let current_daa =
            decimal(&self.rpc.call("getBlockDagInfo", &json!({}))?["virtualDaaScore"])?;
        let finality = kaspa_consensus_core::config::params::MAINNET_PARAMS.finality_depth();
        self.store
            .prune_resolved_before(current_daa.saturating_sub(finality))?;
        let mut unresolved = None;
        let mut reconciled = None;
        for pending in self.store.pending()? {
            if pending.status == "prepared" {
                self.store.cancel_prepared(&pending.intent.txid)?;
                continue;
            }
            let lookup = match find_accepted(
                self.rpc.as_ref(),
                &pending.intent.pre_submit_anchor,
                &pending.intent.txid,
            ) {
                Ok(lookup) => lookup,
                Err(error) if transient_acceptance_scan(&error) => {
                    eprintln!(
                        "{}",
                        json!({
                            "event":"oracle_main_pending_scan_error",
                            "txid":pending.intent.txid,
                            "error":error.to_string(),
                        })
                    );
                    unresolved.get_or_insert(pending.intent.txid);
                    continue;
                }
                Err(error) => return Err(error),
            };
            let Some(proof) = lookup else {
                unresolved.get_or_insert(pending.intent.txid);
                continue;
            };
            self.store.confirm(
                &pending.intent.txid,
                &AcceptedProof {
                    accepting_block: proof.accepting_block,
                    acceptance_daa_score: proof.acceptance_daa_score,
                    reward_sompi: if pending.intent.operation == "admit" {
                        fifty::REWARD
                    } else {
                        0
                    },
                },
            )?;
            reconciled.get_or_insert(pending.intent.txid);
        }
        if let Some(txid) = reconciled {
            Ok(Progress::Reconciled(txid))
        } else {
            Ok(unresolved.map_or(Progress::Idle, Progress::Unresolved))
        }
    }

    /// Process at most one financial action per turn to bound wallet exposure.
    pub fn step(&mut self) -> Result<Progress> {
        let reconciled = self.reconcile_pending()?;
        if !matches!(reconciled, Progress::Idle | Progress::Unresolved(_)) {
            return Ok(reconciled);
        }
        // An uncertain send still owns its inputs and must be reconciled on
        // every turn. It does not prevent work on another job with disjoint
        // inputs. Never prepare a second transaction for that same job.
        let pending_jobs: BTreeSet<String> = self
            .store
            .pending()?
            .into_iter()
            .map(|pending| pending.intent.job_id)
            .collect();
        let snapshot = self.indexer.snapshot()?;
        self.chain.cursor_health(&snapshot.cursor)?;
        let state = self.rpc.call("getBlockDagInfo", &json!({}))?;
        let daa = decimal(&state["virtualDaaScore"])?;
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        let open_ids: BTreeSet<String> = snapshot.jobs.iter().map(|job| job.id.clone()).collect();
        self.store.note_open_jobs(
            &open_ids,
            daa,
            kaspa_consensus_core::config::params::MAINNET_PARAMS.finality_depth(),
        )?;
        for record in snapshot.jobs {
            if self.cancel.is_cancelled() {
                break;
            }
            if pending_jobs.contains(&record.id) {
                continue;
            }
            let live = match self.chain.refresh_job(&record) {
                Ok(live) => live,
                Err(_) => continue,
            };
            let adapter = match fifty::adapter_for_cell(&live.job) {
                Ok(adapter) => adapter,
                Err(error) => {
                    report_job_error(&record.id, &error);
                    continue;
                }
            };
            let view = match adapter.validate_job(&live.job) {
                Ok(view) => view,
                Err(error) => {
                    report_job_error(&record.id, &error);
                    continue;
                }
            };
            let job_birth_daa = if record.phase == 0 {
                live.job.utxo.block_daa_score
            } else {
                view.birth_daa
            };
            if job_birth_daa == 0 {
                report_job_error(&record.id, &"job birth DAA missing");
                continue;
            }
            let Some(query_at) = record.manifest["query_at"].as_u64() else {
                report_job_error(&record.id, &"job query time missing");
                continue;
            };
            if now < query_at {
                continue;
            }
            if !adapter.uses_server_clock() {
                let median = decimal(&state["pastMedianTime"])?;
                let Some(query_at_ms) = query_at.checked_mul(1000) else {
                    report_job_error(&record.id, &"job query time overflow");
                    continue;
                };
                if median <= query_at_ms {
                    continue;
                }
            }
            let frozen = match self.store.frozen(&record.id, &self.config.node_key)? {
                Some(value) => value,
                None => {
                    let collected =
                        match sources::collect(&record.manifest, now, &self.http, &self.cancel) {
                            Ok(collected) => collected,
                            Err(error) => {
                                report_job_error(&record.id, &error);
                                continue;
                            }
                        };
                    self.store
                        .freeze(&record.id, &self.config.node_key, &collected.as_value())?;
                    return Ok(Progress::Frozen(record.id));
                }
            };
            let manifest_hash = match oracle_node::fifty_manifest::hash(&record.manifest) {
                Ok(hash) => hash,
                Err(error) => {
                    report_job_error(&record.id, &error);
                    continue;
                }
            };
            if frozen.manifest_hash != manifest_hash {
                report_job_error(&record.id, &"frozen answer manifest differs");
                continue;
            }
            let stake = match discover_stake(
                self.rpc.as_ref(),
                &self.config.stake_descriptor,
                &self.config.node_key,
                job_birth_daa,
                daa,
            ) {
                Ok(stake) => stake,
                Err(_) => continue,
            };
            let value = match fifty::parse_decimal(&frozen.selected_value) {
                Ok(value) => value,
                Err(error) => {
                    report_job_error(&record.id, &error);
                    continue;
                }
            };
            let receipt = if record.phase == 1 {
                discover_receipt(
                    self.rpc.as_ref(),
                    &live.job,
                    &stake,
                    &self.config.node_key,
                    &value,
                )?
            } else {
                None
            };
            let already_answered = view.records.iter().any(|entry| {
                entry.len() >= 32 && hex::encode(&entry[..32]) == self.config.node_key
            });
            let decision = match choose_action(&Eligibility {
                phase: record.phase,
                answer_count: view.count,
                already_answered,
                stake_atoms: stake.amount_atoms as i64,
                stake_birth_daa: stake.birth_daa,
                job_birth_daa,
                current_daa: daa,
                has_matching_receipt: receipt.is_some(),
            }) {
                Ok(decision) => decision,
                Err(error) => {
                    report_job_error(&record.id, &error);
                    continue;
                }
            };
            let Some(action) = decision else { continue };
            if action == Action::Activate
                && live.job.state.get("authorityKind") != Some(&ArtifactValue::Int(0))
            {
                continue;
            }
            let carrier = if action == Action::Receipt {
                fifty::KAS / 2
            } else {
                0
            };
            let fee_estimate = self.rpc.call("getFeeEstimate", &json!({}))?;
            let fee_rate = recommended_fee_milli(&fee_estimate)?;
            let initial_fee = 1_000_000u64.min(self.config.max_fee_sompi);
            let funding = select_funding(
                self.rpc.as_ref(),
                &self.config.node_key,
                carrier,
                initial_fee,
                self.config.max_fee_sompi,
                64,
                &self.store.reserved_outpoints()?,
            )?;
            let mut intent = json!({
                "node_key":self.config.node_key,
                "max_fee_sompi":self.config.max_fee_sompi.to_string(),
                "fee_rate_milli":fee_rate.to_string(),
                "fifty_extra_funding":funding.extra,
            });
            let (operation, action_name) = match action {
                Action::Activate => {
                    let Some(pledge) = live.pledge else {
                        report_job_error(&record.id, &"activation pledge missing");
                        continue;
                    };
                    let Some(token) = live.token else {
                        report_job_error(&record.id, &"activation token missing");
                        continue;
                    };
                    let manifest = match oracle_node::protocol::canonical(&record.manifest) {
                        Ok(manifest) => manifest,
                        Err(error) => {
                            report_job_error(&record.id, &error);
                            continue;
                        }
                    };
                    intent["activation"] = serde_json::to_value(ActivationRequest {
                        job: live.job.clone(),
                        pledge,
                        token,
                        job_origin: record.origin,
                        consumer: None,
                        manifest,
                        funding: funding.primary,
                    })?;
                    ("fifty-activate", "activate")
                }
                Action::Receipt => {
                    intent["receipt"] = serde_json::to_value(ReceiptRequest {
                        job: live.job.clone(),
                        job_origin: record.origin,
                        stake: stake.gate,
                        token: stake.token,
                        stake_origin: stake.stake_origin,
                        value,
                        funding: funding.primary,
                    })?;
                    ("fifty-receipt", "receipt")
                }
                Action::Admit => {
                    let Some(receipt) = receipt else {
                        report_job_error(&record.id, &"admission receipt missing");
                        continue;
                    };
                    intent["admission"] = serde_json::to_value(AdmissionRequest {
                        job: live.job.clone(),
                        job_origin: record.origin,
                        stake: stake.gate,
                        token: stake.token,
                        stake_origin: stake.stake_origin,
                        receipt,
                        value,
                        funding: funding.primary,
                        current_daa: daa,
                    })?;
                    ("fifty-admit", "admit")
                }
            };
            intent["operation"] = json!(operation);
            let preview =
                match oracle_node::signer_bridge::preview_oracle(&intent, &self.config.node_key) {
                    Ok(preview) => preview,
                    Err(error) => {
                        report_job_error(&record.id, &error);
                        continue;
                    }
                };
            if preview["profile"] != record.manifest["profile"] {
                report_job_error(&record.id, &"prepared Oracle profile differs from job");
                continue;
            }
            let Some(txid) = preview["txid"].as_str() else {
                report_job_error(&record.id, &"preview transaction ID missing");
                continue;
            };
            let txid = txid.to_owned();
            if action == Action::Admit {
                let successor = match decimal(&preview["transaction"]["outputs"][2]["amount"]) {
                    Ok(successor) => successor,
                    Err(error) => {
                        report_job_error(&record.id, &error);
                        continue;
                    }
                };
                if let Err(error) = validate_admission_reward(
                    &preview["transaction"],
                    &self.config.node_key,
                    live.job.utxo.amount,
                    successor,
                ) {
                    report_job_error(&record.id, &error);
                    continue;
                }
            }
            let inputs = match prepared_inputs(&preview) {
                Ok(inputs) => inputs,
                Err(error) => {
                    report_job_error(&record.id, &error);
                    continue;
                }
            };
            self.chain
                .validate_before_submit(&snapshot.cursor, &inputs)?;
            let anchor = self.chain.cursor_health(&snapshot.cursor)?.tip;
            let input_ids: Vec<String> = inputs
                .iter()
                .map(|input| format!("{}:{}", input.outpoint.transaction_id, input.outpoint.index))
                .collect();
            let durable = PreparedIntent {
                txid: txid.clone(),
                job_id: record.id.clone(),
                operation: action_name.into(),
                head_outpoint: format!(
                    "{}:{}",
                    live.job.outpoint.transaction_id, live.job.outpoint.index
                ),
                pre_submit_anchor: anchor.clone(),
                node_key: self.config.node_key.clone(),
                admission_previous_pool_sompi: if action == Action::Admit {
                    Some(live.job.utxo.amount)
                } else {
                    None
                },
                unsigned_transaction: preview["transaction"].clone(),
            };
            if !self.store.reserve_intent(&durable, &input_ids)? {
                continue;
            }
            self.chain
                .validate_before_submit(&snapshot.cursor, &inputs)?;
            self.store.mark_send_started(&txid)?;
            let request = json!({
                "operation":"submit_oracle", "action":action_name,
                "profile":preview["profile"], "intent":intent,
                "prepared":{
                    "transaction":preview["transaction"],
                    "input_utxos":preview["input_utxos"],
                    "fee_sompi":preview["fee_sompi"],
                    "mass":preview["mass"],
                    "signature_slots":preview["signature_slots"],
                    "txid":preview["txid"],
                }
            });
            match self.signer.submit_oracle(&request, &txid)? {
                SignerResponse::Accepted(proof) => {
                    ensure!(
                        proof.fee_sompi <= self.config.max_fee_sompi,
                        "Signer fee exceeds Main ceiling"
                    );
                    let accepted = find_accepted(self.rpc.as_ref(), &anchor, &txid)?
                        .context("Signer acceptance is not on current selected chain")?;
                    ensure!(
                        proof.accepting_block == accepted.accepting_block,
                        "Signer acceptance anchor changed"
                    );
                    self.store.confirm(
                        &txid,
                        &AcceptedProof {
                            accepting_block: accepted.accepting_block,
                            acceptance_daa_score: accepted.acceptance_daa_score,
                            reward_sompi: if action == Action::Admit {
                                fifty::REWARD
                            } else {
                                0
                            },
                        },
                    )?;
                    return Ok(Progress::Submitted(txid));
                }
                SignerResponse::Failed { code, message } => {
                    anyhow::bail!("Signer {code}: {message}")
                }
            }
        }
        Ok(Progress::Idle)
    }
}

fn report_job_error(job_id: &str, error: &dyn std::fmt::Display) {
    eprintln!(
        "{}",
        json!({"event":"oracle_main_job_error","job_id":job_id,"error":error.to_string()})
    );
}

fn transient_acceptance_scan(error: &anyhow::Error) -> bool {
    matches!(
        error.to_string().as_str(),
        "accepted chain scan did not reach selected tip"
            | "accepted chain scan did not advance"
            | "accepted chain scan exceeded batch budget"
            | "acceptance branch changed during verification"
    )
}

fn decimal(value: &Value) -> Result<u64> {
    value
        .as_str()
        .and_then(|v| v.parse().ok())
        .or_else(|| value.as_u64())
        .context("unsigned integer missing")
}

fn recommended_fee_milli(estimate: &Value) -> Result<u64> {
    use num_traits::ToPrimitive;
    let raw = &estimate["estimate"]["priorityBucket"]["feerate"];
    ensure!(raw.is_string() || raw.is_number(), "fee estimate missing");
    let rate = oracle_node::protocol::decimal(raw.as_str().unwrap_or(&raw.to_string()))?;
    ensure!(
        rate > num_rational::BigRational::from_integer(0.into()),
        "invalid fee rate"
    );
    (rate * num_rational::BigRational::from_integer(1000.into()))
        .ceil()
        .to_integer()
        .to_u64()
        .context("fee rate overflow")
}

/// Contract eligibility inputs derived from the current authenticated job and stake.
#[derive(Clone, Debug)]
pub struct Eligibility {
    pub phase: u8,
    pub answer_count: usize,
    pub already_answered: bool,
    pub stake_atoms: i64,
    pub stake_birth_daa: u64,
    pub job_birth_daa: u64,
    pub current_daa: u64,
    pub has_matching_receipt: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Action {
    Activate,
    Receipt,
    Admit,
}

pub fn choose_action(state: &Eligibility) -> Result<Option<Action>> {
    ensure!(state.phase <= 4, "invalid job phase");
    if state.phase >= 2
        || state.answer_count >= 50
        || state.already_answered
        || state.stake_atoms < oracle_node::fifty::STAKE_ATOMS
        || state.stake_birth_daa == 0
        || state.stake_birth_daa >= state.job_birth_daa
        || state.current_daa
            <= state
                .stake_birth_daa
                .checked_add(oracle_node::fifty::WAIT + 1)
                .ok_or_else(|| anyhow::anyhow!("stake maturity overflow"))?
    {
        return Ok(None);
    }
    Ok(Some(match (state.phase, state.has_matching_receipt) {
        (0, false) => Action::Activate,
        (1, false) => Action::Receipt,
        (1, true) => Action::Admit,
        _ => anyhow::bail!("receipt cannot precede activation"),
    }))
}

/// Verify the fixed reward output and the matching decrease of the job pool.
pub fn validate_admission_reward(
    transaction: &Value,
    node_key: &str,
    previous_pool: u64,
    next_pool: u64,
) -> Result<()> {
    ensure!(
        node_key.len() == 64 && node_key.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "invalid node key"
    );
    ensure!(
        previous_pool.checked_sub(next_pool) == Some(REWARD),
        "job pool did not decrease by the exact reward"
    );
    let outputs = transaction["outputs"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("admission outputs missing"))?;
    ensure!(outputs.len() >= 5, "admission reward output missing");
    ensure!(
        outputs[2]["amount"].as_str() == Some(&next_pool.to_string()),
        "admission pool output differs"
    );
    ensure!(
        outputs[4]["amount"].as_str() == Some(&REWARD.to_string()),
        "admission reward amount differs"
    );
    let recipient = &outputs[4]["scriptPublicKey"];
    ensure!(
        recipient["version"].as_u64() == Some(0),
        "reward script version differs"
    );
    ensure!(
        recipient["scriptPublicKey"].as_str()
            == Some(&format!("20{}ac", node_key.to_ascii_lowercase())),
        "admission reward recipient differs"
    );
    Ok(())
}
