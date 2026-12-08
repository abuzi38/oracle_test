//! Contract-specific checks used before recording an admission as earned.
use crate::{
    chain::ChainVerifier,
    config::Config,
    indexer::IndexerReader,
    recovery::{ChainAcceptance, accepting_block_orphaned, find_accepted_through_cursor},
    signer_ipc::{SignerClient, SignerResponse},
    sources,
    stake::{discover_receipt, discover_stake, prepared_inputs, select_funding},
    store::{AcceptedProof, ConfirmedIntent, PreparedIntent, Store},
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
    collections::{BTreeSet, VecDeque},
    sync::{
        Arc,
        mpsc::{self, Receiver, TryRecvError},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const PENDING_SCAN_INTERVAL: Duration = Duration::from_secs(30);

struct PendingScanResult {
    txid: String,
    anchor: String,
    generation: u64,
    proof: Result<Option<ChainAcceptance>>,
}

struct ScanInFlight {
    txid: String,
    anchor: String,
    generation: u64,
    receiver: Receiver<PendingScanResult>,
}

/// One read-only acceptance lookup at a time; the financial journal stays on the main thread.
struct PendingScanner {
    active: Option<ScanInFlight>,
    next_scan_at: Option<Instant>,
}

struct ConfirmedScanResult {
    txid: String,
    block: String,
    orphaned: Result<bool>,
}

struct ConfirmedScanInFlight {
    txid: String,
    block: String,
    receiver: Receiver<ConfirmedScanResult>,
}

struct ConfirmedScanner {
    queue: VecDeque<(String, String)>,
    active: Option<ConfirmedScanInFlight>,
    next_scan_at: Option<Instant>,
}

impl ConfirmedScanner {
    fn new() -> Self {
        Self {
            queue: VecDeque::new(),
            active: None,
            next_scan_at: None,
        }
    }

    fn start(&mut self, rpc: Arc<dyn Rpc>, now: Instant) -> Result<bool> {
        if self.active.is_some() || self.next_scan_at.is_some_and(|deadline| now < deadline) {
            return Ok(false);
        }
        let Some((txid, block)) = self.queue.pop_front() else {
            return Ok(false);
        };
        let (sender, receiver) = mpsc::sync_channel(1);
        let scan_txid = txid.clone();
        let scan_block = block.clone();
        if let Err(error) = std::thread::Builder::new()
            .name("oracle-confirmed-scan".into())
            .spawn(move || {
                let orphaned = accepting_block_orphaned(rpc.as_ref(), &scan_block);
                let _ = sender.send(ConfirmedScanResult {
                    txid: scan_txid,
                    block: scan_block,
                    orphaned,
                });
            })
        {
            self.queue.push_front((txid, block));
            return Err(error.into());
        }
        self.active = Some(ConfirmedScanInFlight {
            txid,
            block,
            receiver,
        });
        Ok(true)
    }

    fn poll(&mut self) -> Option<ConfirmedScanResult> {
        let active = self.active.as_ref()?;
        match active.receiver.try_recv() {
            Ok(result) => {
                self.active = None;
                self.next_scan_at = Some(Instant::now() + PENDING_SCAN_INTERVAL);
                Some(result)
            }
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                let active = self.active.take()?;
                self.next_scan_at = Some(Instant::now() + PENDING_SCAN_INTERVAL);
                Some(ConfirmedScanResult {
                    txid: active.txid,
                    block: active.block,
                    orphaned: Err(anyhow::anyhow!(
                        "background orphan scan ended without a result"
                    )),
                })
            }
        }
    }
}

fn confirmed_compaction_ready(scanner: &ConfirmedScanner) -> bool {
    scanner.queue.is_empty() && scanner.active.is_none()
}

fn pending_result_current(result: &PendingScanResult, generation: u64) -> bool {
    result.generation == generation
}

impl PendingScanner {
    fn new() -> Self {
        Self {
            active: None,
            next_scan_at: None,
        }
    }

    fn start(
        &mut self,
        rpc: Arc<dyn Rpc>,
        txid: String,
        anchor: String,
        cursor: String,
        now: Instant,
        generation: u64,
    ) -> Result<bool> {
        if self.active.is_some() || self.next_scan_at.is_some_and(|deadline| now < deadline) {
            return Ok(false);
        }
        let (sender, receiver) = mpsc::sync_channel(1);
        let scan_txid = txid.clone();
        let scan_anchor = anchor.clone();
        std::thread::Builder::new()
            .name("oracle-pending-scan".into())
            .spawn(move || {
                let proof =
                    find_accepted_through_cursor(rpc.as_ref(), &scan_anchor, &scan_txid, &cursor);
                let _ = sender.send(PendingScanResult {
                    txid: scan_txid,
                    anchor: scan_anchor,
                    generation,
                    proof,
                });
            })?;
        self.active = Some(ScanInFlight {
            txid,
            anchor,
            generation,
            receiver,
        });
        self.next_scan_at = Some(now + PENDING_SCAN_INTERVAL);
        Ok(true)
    }

    fn poll(&mut self) -> Option<PendingScanResult> {
        let active = self.active.as_ref()?;
        match active.receiver.try_recv() {
            Ok(result) => {
                self.active = None;
                Some(result)
            }
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => {
                let active = self.active.take()?;
                Some(PendingScanResult {
                    txid: active.txid,
                    anchor: active.anchor,
                    generation: active.generation,
                    proof: Err(anyhow::anyhow!(
                        "background acceptance scan ended without a result"
                    )),
                })
            }
        }
    }
}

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
    pending_scanner: PendingScanner,
    confirmed_scanner: ConfirmedScanner,
    last_scanned_txid: Option<String>,
    reorg_generation: u64,
}

impl Worker {
    pub fn new(config: Config, rpc: Arc<dyn Rpc>) -> Result<Self> {
        let indexer = IndexerReader::open(&config.indexer_db)?;
        let store = Store::open(&config.journal_db)?;
        let mut confirmed_scanner = ConfirmedScanner::new();
        confirmed_scanner.queue.extend(
            store
                .confirmed()?
                .into_iter()
                .map(|confirmed| (confirmed.intent.txid, confirmed.proof.accepting_block)),
        );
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
            pending_scanner: PendingScanner::new(),
            confirmed_scanner,
            last_scanned_txid: None,
            reorg_generation: 0,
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
        let durable_cursor = if let Some(cursor) = self.store.reorg_cursor()? {
            let mut cursor = cursor;
            let mut caught_up = false;
            for _ in 0..32 {
                let page = self.chain.selected_chain_page(&cursor)?;
                if page.cursor != cursor {
                    self.store.apply_reorg(&page.removed, &page.cursor)?;
                    if !page.removed.is_empty() {
                        self.reorg_generation = self
                            .reorg_generation
                            .checked_add(1)
                            .context("reorg generation exhausted")?;
                    }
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
            cursor
        } else {
            let tip = self.rpc.call("getSelectedTipHash", &json!({}))?["selectedTipHash"]
                .as_str()
                .context("selected tip missing")?
                .to_owned();
            self.chain.cursor_health(&tip)?;
            self.store.set_reorg_cursor(&tip)?;
            tip
        };
        if let Some(result) = self.confirmed_scanner.poll() {
            let current = confirmation_still_current(&self.store.confirmed()?, &result);
            if current {
                match result.orphaned {
                    Ok(true) => self
                        .store
                        .rollback_confirmation(&result.txid, &result.block)?,
                    Ok(false) => {}
                    Err(error) => {
                        eprintln!(
                            "{}",
                            json!({
                                "event":"oracle_main_confirmed_scan_error",
                                "txid":result.txid,
                                "error":error.to_string(),
                            })
                        );
                        self.confirmed_scanner
                            .queue
                            .push_back((result.txid, result.block));
                    }
                }
            }
        }
        if self.pending_scanner.active.is_none() {
            self.confirmed_scanner
                .start(Arc::clone(&self.rpc), Instant::now())?;
        }
        let current_daa =
            decimal(&self.rpc.call("getBlockDagInfo", &json!({}))?["virtualDaaScore"])?;
        let finality = kaspa_consensus_core::config::params::MAINNET_PARAMS.finality_depth();
        // A confirmed reward must remain reversible until its startup orphan
        // proof has completed. Errors stay queued, so compaction remains off.
        if confirmed_compaction_ready(&self.confirmed_scanner) {
            self.store
                .prune_resolved_before(current_daa.saturating_sub(finality))?;
        }
        let pending = self.store.pending()?;
        let mut unresolved = None;
        let mut sent = Vec::new();
        for pending in &pending {
            if pending.status == "prepared" {
                self.store.cancel_prepared(&pending.intent.txid)?;
                continue;
            }
            unresolved.get_or_insert_with(|| pending.intent.txid.clone());
            sent.push(pending);
        }
        if let Some(result) = self.pending_scanner.poll() {
            if pending_result_current(&result, self.reorg_generation) {
                if let Some(current) = sent.iter().find(|pending| {
                    pending.intent.txid == result.txid
                        && pending.intent.pre_submit_anchor == result.anchor
                }) {
                    let lookup = pending_lookup_or_unresolved(&result.txid, result.proof);
                    if let Some(proof) = lookup {
                        let accepting_block = proof.accepting_block.clone();
                        self.store.confirm(
                            &result.txid,
                            &AcceptedProof {
                                accepting_block: proof.accepting_block,
                                acceptance_daa_score: proof.acceptance_daa_score,
                                reward_sompi: if current.intent.operation == "admit" {
                                    fifty::REWARD
                                } else {
                                    0
                                },
                            },
                        )?;
                        self.confirmed_scanner
                            .queue
                            .push_back((result.txid.clone(), accepting_block));
                        return Ok(Progress::Reconciled(result.txid));
                    }
                }
            }
        }
        if !sent.is_empty() && self.confirmed_scanner.active.is_none() {
            let next = self
                .last_scanned_txid
                .as_ref()
                .and_then(|last| sent.iter().position(|pending| &pending.intent.txid == last))
                .map_or(0, |position| (position + 1) % sent.len());
            let intent = &sent[next].intent;
            if self.pending_scanner.start(
                Arc::clone(&self.rpc),
                intent.txid.clone(),
                intent.pre_submit_anchor.clone(),
                durable_cursor,
                Instant::now(),
                self.reorg_generation,
            )? {
                self.last_scanned_txid = Some(intent.txid.clone());
            }
        }
        Ok(unresolved.map_or(Progress::Idle, Progress::Unresolved))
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
            // The one-shot Signer call has completed. Keep this durable
            // send_started intent reserved until the background DAG scan
            // independently confirms it on the Main thread.
            return accepted_signer_reply(
                self.signer.submit_oracle(&request, &txid)?,
                &txid,
                self.config.max_fee_sompi,
            );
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

fn accepted_signer_reply(
    reply: SignerResponse,
    txid: &str,
    max_fee_sompi: u64,
) -> Result<Progress> {
    match reply {
        SignerResponse::Accepted(proof) => {
            ensure!(
                proof.fee_sompi <= max_fee_sompi,
                "Signer fee exceeds Main ceiling"
            );
            ensure!(proof.txid == txid, "Signer transaction ID differs");
            Ok(Progress::Submitted(txid.to_owned()))
        }
        SignerResponse::Failed { code, message } => {
            anyhow::bail!("Signer {code}: {message}")
        }
    }
}

fn transient_acceptance_scan(error: &anyhow::Error) -> bool {
    matches!(
        error.to_string().as_str(),
        "accepted chain scan did not reach selected tip"
            | "accepted chain scan did not advance"
            | "accepted chain scan exceeded batch budget"
            | "accepted chain scan timed out"
            | "acceptance branch changed during verification"
            | "acceptance cursor not on sampled selected chain"
            | "acceptance cursor was removed"
            | "accepted chain scan did not reach acceptance cursor"
    )
}

fn pending_lookup_or_unresolved(
    txid: &str,
    proof: Result<Option<ChainAcceptance>>,
) -> Option<ChainAcceptance> {
    match proof {
        Ok(lookup) => lookup,
        Err(error) => {
            eprintln!(
                "{}",
                json!({
                    "event":"oracle_main_pending_scan_error",
                    "txid":txid,
                    "error":error.to_string(),
                    "known_transient":transient_acceptance_scan(&error),
                })
            );
            None
        }
    }
}

fn confirmation_still_current(confirmed: &[ConfirmedIntent], result: &ConfirmedScanResult) -> bool {
    confirmed.iter().any(|current| {
        current.intent.txid == result.txid && current.proof.accepting_block == result.block
    })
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

#[cfg(test)]
mod pending_scan_tests {
    use super::*;
    use std::sync::Barrier;

    #[test]
    fn accepted_signer_reply_returns_without_chain_lookup() {
        let txid = "cc".repeat(32);
        let reply = SignerResponse::Accepted(crate::signer_ipc::AcceptedProof {
            txid: txid.clone(),
            accepting_block: "bb".repeat(32),
            fee_sompi: 10,
        });
        assert_eq!(
            accepted_signer_reply(reply, &txid, 10).unwrap(),
            Progress::Submitted(txid)
        );
    }

    #[test]
    fn stale_confirmed_scan_result_cannot_rollback_current_confirmation() {
        let txid = "cc".repeat(32);
        let current_block = "bb".repeat(32);
        let confirmed = vec![ConfirmedIntent {
            intent: PreparedIntent {
                txid: txid.clone(),
                job_id: "job".into(),
                operation: "activate".into(),
                head_outpoint: "head:0".into(),
                pre_submit_anchor: "aa".repeat(32),
                node_key: "dd".repeat(32),
                admission_previous_pool_sompi: None,
                unsigned_transaction: Value::Null,
            },
            proof: AcceptedProof {
                accepting_block: current_block.clone(),
                acceptance_daa_score: 7,
                reward_sompi: 0,
            },
        }];
        let mut result = ConfirmedScanResult {
            txid,
            block: current_block,
            orphaned: Ok(true),
        };
        assert!(confirmation_still_current(&confirmed, &result));
        result.block = "ee".repeat(32);
        assert!(!confirmation_still_current(&confirmed, &result));
    }

    struct SlowOrphan {
        entered: Arc<Barrier>,
        release: Arc<Barrier>,
    }

    impl Rpc for SlowOrphan {
        fn call(&self, method: &str, _request: &Value) -> Result<Value> {
            ensure!(method == "getVirtualChainFromBlock");
            self.entered.wait();
            self.release.wait();
            Ok(json!({"removedChainBlockHashes":[],"addedChainBlockHashes":[]}))
        }
    }

    #[test]
    fn startup_confirmed_scan_does_not_wait_for_orphan_rpc() {
        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let rpc: Arc<dyn Rpc> = Arc::new(SlowOrphan {
            entered: Arc::clone(&entered),
            release: Arc::clone(&release),
        });
        let mut scanner = ConfirmedScanner::new();
        scanner.queue.push_back(("cc".repeat(32), "bb".repeat(32)));
        assert!(scanner.start(rpc, Instant::now()).unwrap());
        entered.wait();
        assert!(scanner.poll().is_none());
        release.wait();
        let deadline = Instant::now() + Duration::from_secs(2);
        let result = loop {
            if let Some(result) = scanner.poll() {
                break result;
            }
            assert!(Instant::now() < deadline, "orphan scan did not finish");
            std::thread::yield_now();
        };
        assert!(!result.orphaned.unwrap());
    }

    #[test]
    fn confirmed_compaction_waits_for_all_startup_proofs_and_error_retries() {
        let mut scanner = ConfirmedScanner::new();
        scanner.queue.push_back(("cc".repeat(32), "bb".repeat(32)));
        assert!(!confirmed_compaction_ready(&scanner));
        let (sender, receiver) = mpsc::sync_channel(1);
        scanner.queue.clear();
        scanner.active = Some(ConfirmedScanInFlight {
            txid: "cc".repeat(32),
            block: "bb".repeat(32),
            receiver,
        });
        assert!(!confirmed_compaction_ready(&scanner));
        drop(sender);
        let failed = scanner.poll().unwrap();
        assert!(failed.orphaned.is_err());
        scanner.queue.push_back((failed.txid, failed.block));
        assert!(!confirmed_compaction_ready(&scanner));
        scanner.queue.clear();
        assert!(confirmed_compaction_ready(&scanner));
    }

    #[test]
    fn pending_acceptance_from_previous_reorg_generation_is_discarded() {
        let result = PendingScanResult {
            txid: "cc".repeat(32),
            anchor: "aa".repeat(32),
            generation: 4,
            proof: Ok(Some(ChainAcceptance {
                accepting_block: "bb".repeat(32),
                acceptance_daa_score: 9,
            })),
        };
        assert!(pending_result_current(&result, 4));
        assert!(!pending_result_current(&result, 5));
    }

    #[test]
    fn unknown_background_rpc_error_keeps_pending_lookup_unresolved() {
        let lookup =
            pending_lookup_or_unresolved("cc", Err(anyhow::anyhow!("RPC connection timed out")));
        assert!(lookup.is_none());
    }

    struct SlowChain {
        entered: Arc<Barrier>,
        release: Arc<Barrier>,
    }

    impl Rpc for SlowChain {
        fn call(&self, method: &str, request: &Value) -> Result<Value> {
            let tip = "bb".repeat(32);
            match method {
                "getSelectedTipHash" => Ok(json!({"selectedTipHash":tip})),
                "getVirtualChainFromBlock" => {
                    if request["startHash"] == "aa".repeat(32) {
                        self.entered.wait();
                        self.release.wait();
                        Ok(json!({
                            "addedChainBlockHashes":[tip.clone()],
                            "removedChainBlockHashes":[],
                            "acceptedTransactionIds":[{
                                "acceptingBlockHash":tip,"acceptedTransactionIds":[]
                            }]
                        }))
                    } else {
                        ensure!(request["startHash"] == tip);
                        ensure!(request["includeAcceptedTransactionIds"] == false);
                        Ok(json!({"addedChainBlockHashes":[],"removedChainBlockHashes":[]}))
                    }
                }
                _ => anyhow::bail!("unexpected RPC method"),
            }
        }
    }

    #[test]
    fn pending_acceptance_scan_keeps_main_thread_free_and_runs_only_once() {
        let entered = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let rpc: Arc<dyn Rpc> = Arc::new(SlowChain {
            entered: Arc::clone(&entered),
            release: Arc::clone(&release),
        });
        let mut scanner = PendingScanner::new();
        let txid = "cc".repeat(32);
        let anchor = "aa".repeat(32);
        let now = std::time::Instant::now();
        assert!(
            scanner
                .start(
                    Arc::clone(&rpc),
                    txid.clone(),
                    anchor.clone(),
                    "bb".repeat(32),
                    now,
                    0
                )
                .unwrap()
        );
        entered.wait();
        assert!(scanner.poll().is_none());
        assert!(
            !scanner
                .start(
                    Arc::clone(&rpc),
                    txid.clone(),
                    anchor.clone(),
                    "bb".repeat(32),
                    now,
                    0
                )
                .unwrap()
        );
        release.wait();
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        let result = loop {
            if let Some(result) = scanner.poll() {
                break result;
            }
            assert!(std::time::Instant::now() < deadline, "scan did not finish");
            std::thread::yield_now();
        };
        assert_eq!(result.txid, txid);
        assert_eq!(result.anchor, anchor);
        assert!(result.proof.unwrap().is_none());
        assert!(
            !scanner
                .start(rpc, txid, anchor, "bb".repeat(32), now, 0)
                .unwrap()
        );
    }
}
