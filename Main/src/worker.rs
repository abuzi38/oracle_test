//! Contract-specific checks used before recording an admission as earned.
use crate::{
    acceptance::verify_signer_acceptance,
    chain::{ChainPage, ChainVerifier, SelectedChainRace},
    config::Config,
    indexer::{DueJob, IndexerReader, ProjectionVersion},
    preparation::{self, PreparedWork},
    reconcile_pool::{ReconcilePool, ReconcileRequest, ReconcileResult},
    recovery::ChainAcceptance,
    rpc_limit::LimitedRpc,
    scheduler::{JobKey, Lane, Registry},
    signer_ipc::{SignerClient, SignerResponse},
    sources,
    store::{AcceptedProof, PendingIntent, PreparedIntent, Store},
};
use anyhow::Context;
use anyhow::{Result, ensure};
use oracle_node::fifty::REWARD;
use oracle_node::{
    chain::rpc::Rpc,
    fifty,
    http::{Cancellation, HttpWorker},
};
use serde_json::Value;
use serde_json::json;
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Progress {
    Idle,
    CatchingUp,
    IndexerCatchingUp,
    Frozen(String),
    Submitted(String),
    Reconciled(String),
    Unresolved(String),
}

enum SubmissionOutcome {
    Accepted(ChainAcceptance, u64),
    NotSubmitted(String),
}

struct CollectionResult {
    key: JobKey,
    manifest: Value,
    observation: Result<sources::Observation>,
}

struct PreparationResult {
    key: JobKey,
    phase: u8,
    manifest_hash: String,
    work: Result<Option<PreparedWork>>,
}

pub struct Worker {
    config: Config,
    indexer: IndexerReader,
    store: Store,
    rpc: Arc<dyn Rpc>,
    chain: ChainVerifier,
    http: HttpWorker,
    collections: Lane<CollectionResult>,
    preparations: Lane<PreparationResult>,
    preview: successor::Preview,
    preview_rpc: Arc<LimitedRpc>,
    submissions: Lane<Result<SubmissionOutcome>>,
    completed_submissions: VecDeque<(String, Result<SubmissionOutcome>)>,
    completed_collections: VecDeque<(String, CollectionResult)>,
    completed_preparations: VecDeque<(String, PreparationResult)>,
    registry: Registry,
    scan_after: Option<String>,
    scan_version: Option<ProjectionVersion>,
    last_index_version: Option<ProjectionVersion>,
    retention_version: Option<ProjectionVersion>,
    next_retention_at: Instant,
    deferred: BTreeMap<String, Instant>,
    stake_preparing: Option<String>,
    cancel: Cancellation,
    proofs: ReconcilePool,
    pending_inflight: BTreeMap<String, Instant>,
    race_rechecks: BTreeMap<String, Instant>,
    conflict_inflight: BTreeSet<String>,
    conflict_deferred: BTreeMap<String, crate::conflict_retry::Retry>,
    next_conflict_offer_at: Instant,
    own_accepted_conflict_last_warning: BTreeMap<String, Instant>,
    next_own_conflict_cleanup_at: Instant,
    confirmed_inflight: BTreeSet<String>,
    confirmed_retry: BTreeSet<String>,
    confirmed_retry_overflow: bool,
    confirmed_audit_anchored: BTreeSet<String>,
    confirmed_audit_safe: BTreeSet<String>,
    confirmed_unanchored: BTreeSet<String>,
    unanchored_cursor: Option<String>,
    pending_cursor: Option<String>,
    confirmed_cursor: Option<String>,
    confirmed_pass_done: bool,
    next_prune_at: Instant,
    next_confirmed: bool,
    reorg_generation: u64,
}

impl Worker {
    pub fn new(config: Config, rpc: Arc<dyn Rpc>) -> Result<Self> {
        Self::with_audit_rpc(config, rpc.clone(), rpc)
    }

    pub(crate) fn with_audit_rpc(
        config: Config,
        rpc: Arc<dyn Rpc>,
        audit_rpc: Arc<dyn Rpc>,
    ) -> Result<Self> {
        let live = LimitedRpc::new(rpc, config.lanes.rpc)?;
        let preview_rpc = Arc::new(live);
        let audit = Arc::new(preview_rpc.sibling(audit_rpc));
        let rpc: Arc<dyn Rpc> = preview_rpc.clone();
        let indexer = IndexerReader::open(&config.indexer_db)?;
        let store = Store::open(&config.journal_db)?;
        let proof_workers = (config.lanes.rpc - 1).min(16);
        let proofs = ReconcilePool::with_audit_rpc(
            Arc::clone(&rpc),
            audit,
            config.lanes.rpc,
            proof_workers * 4,
        )?;
        let api_limit = config.lanes.api;
        let rpc_limit = config.lanes.rpc;
        let signer_limit = config.lanes.signer;
        let ready_limit = config.lanes.ready;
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
            http,
            collections: Lane::new(api_limit),
            preparations: Lane::new_notifying(rpc_limit),
            preview: successor::Preview::new(),
            preview_rpc,
            submissions: Lane::new_notifying(signer_limit),
            completed_submissions: VecDeque::new(),
            completed_collections: VecDeque::new(),
            completed_preparations: VecDeque::new(),
            registry: Registry::new(ready_limit),
            scan_after: None,
            scan_version: None,
            last_index_version: None,
            retention_version: None,
            next_retention_at: Instant::now(),
            deferred: BTreeMap::new(),
            stake_preparing: None,
            cancel: Cancellation::default(),
            proofs,
            pending_inflight: BTreeMap::new(),
            race_rechecks: BTreeMap::new(),
            conflict_inflight: BTreeSet::new(),
            conflict_deferred: BTreeMap::new(),
            next_conflict_offer_at: Instant::now(),
            own_accepted_conflict_last_warning: BTreeMap::new(),
            next_own_conflict_cleanup_at: Instant::now() + Duration::from_secs(60),
            confirmed_inflight: BTreeSet::new(),
            confirmed_retry: BTreeSet::new(),
            confirmed_retry_overflow: false,
            confirmed_audit_anchored: BTreeSet::new(),
            confirmed_audit_safe: BTreeSet::new(),
            confirmed_unanchored: BTreeSet::new(),
            unanchored_cursor: None,
            pending_cursor: None,
            confirmed_cursor: None,
            confirmed_pass_done: false,
            next_prune_at: Instant::now(),
            next_confirmed: false,
            reorg_generation: 0,
        })
    }

    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    pub(crate) fn last_index_version(&self) -> Option<&ProjectionVersion> {
        self.last_index_version.as_ref()
    }

    pub(crate) fn has_unresolved(&self) -> Result<bool> {
        self.store.has_unresolved()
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
        if Instant::now() >= self.next_own_conflict_cleanup_at {
            retain_pending_conflict_warnings(
                &self.store,
                &mut self.own_accepted_conflict_last_warning,
            )?;
            self.next_own_conflict_cleanup_at = Instant::now() + Duration::from_secs(60);
        }
        let durable_cursor = if let Some(cursor) = self.store.reorg_cursor()? {
            let mut cursor = cursor;
            let mut caught_up = false;
            for _ in 0..32 {
                let Some(page) = selected_chain_page_or_defer(&self.chain, &cursor)? else {
                    return Ok(Progress::CatchingUp);
                };
                if page.cursor != cursor {
                    self.store.apply_reorg(&page.removed, &page.cursor)?;
                    if !page.removed.is_empty() {
                        self.confirmed_audit_safe.clear();
                        self.registry.clear();
                        self.conflict_deferred.clear();
                        self.preview.clear();
                        self.scan_after = None;
                        self.scan_version = None;
                        self.reorg_generation = self
                            .reorg_generation
                            .checked_add(1)
                            .context("reorg generation exhausted")?;
                    }
                    cursor = page.cursor;
                }
                if page.reached_sampled_tip {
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
        let mut progress = None;
        while let Some(result) = self.proofs.try_recv() {
            match result {
                ReconcileResult::Pending {
                    txid,
                    anchor,
                    generation,
                    scan_started,
                    scan_finished,
                    acceptance,
                    ..
                } => {
                    let received = Instant::now();
                    let started = self.pending_inflight.remove(&txid);
                    if generation != self.reorg_generation {
                        continue;
                    }
                    if let Some((job, operation, current_anchor)) =
                        self.store.pending_identity(&txid)?
                    {
                        if anchor != current_anchor {
                            continue;
                        }
                        if let Some(proof) = pending_lookup_or_unresolved(&txid, acceptance) {
                            self.commit_acceptance(&txid, &job, &operation, proof)?;
                            eprintln!(
                                "{}",
                                json!({"event":"oracle_main_pending_confirmed",
                                "txid":txid,"operation":operation,
                                "queue_us":started.map(|t|scan_started.saturating_duration_since(t).as_micros()),
                                "scan_us":scan_finished.duration_since(scan_started).as_micros(),
                                "dispatch_us":received.duration_since(scan_finished).as_micros(),
                                "commit_us":received.elapsed().as_micros(),
                                "enqueue_to_commit_ms":started.map(|t|t.elapsed().as_millis())})
                            );
                            progress = Some(Progress::Reconciled(txid));
                        }
                    }
                }
                ReconcileResult::Conflict {
                    txid,
                    head,
                    inputs,
                    cursor,
                    generation,
                    scan,
                } => {
                    self.conflict_inflight.remove(&txid);
                    if generation != self.reorg_generation {
                        continue;
                    }
                    let Some((job, _, anchor)) = self.store.pending_identity(&txid)? else {
                        self.own_accepted_conflict_last_warning.remove(&txid);
                        continue;
                    };
                    let current = self.store.conflict_scan_cursor(&txid)?;
                    if current.as_deref().unwrap_or(&anchor) != cursor {
                        continue;
                    }
                    let valid = self.store.pending_detail(&job)?.into_iter().any(|entry| {
                        entry.txid == txid
                            && entry.status == "send_started"
                            && !entry.selected_conflict_observed
                            && entry.head_outpoint == head
                    }) && self.store.reserved_inputs_for_intent(&txid)? == inputs;
                    if !valid {
                        self.own_accepted_conflict_last_warning.remove(&txid);
                        continue;
                    }
                    match scan {
                        Ok(page) if page.conflict.is_some() => {
                            self.own_accepted_conflict_last_warning.remove(&txid);
                            let proof = page.conflict.expect("checked above");
                            self.store.mark_selected_conflict(&txid, &proof)?;
                            self.preview.observe(&txid, &proof);
                            stage(&job, "foreign_input_spend_selected", Some(&txid));
                            self.conflict_deferred.remove(&txid);
                        }
                        Ok(page) if page.cursor != cursor => {
                            self.own_accepted_conflict_last_warning.remove(&txid);
                            self.store.advance_conflict_scan(
                                &txid,
                                current.as_deref(),
                                &page.cursor,
                            )?;
                            self.conflict_deferred.remove(&txid);
                        }
                        Ok(_) => {
                            self.own_accepted_conflict_last_warning.remove(&txid);
                            self.conflict_deferred
                                .entry(txid)
                                .or_insert_with(|| crate::conflict_retry::Retry::new(&job, &head))
                                .defer(Instant::now(), Some(&durable_cursor), false);
                        }
                        Err(error) => {
                            if is_expected_conflict_scan_race(&error) {
                                if own_accepted_conflict_warning_due(
                                    &mut self.own_accepted_conflict_last_warning,
                                    &txid,
                                    Instant::now(),
                                ) {
                                    eprintln!(
                                        "{}",
                                        json!({"event":"oracle_main_conflict_scan_stalled","txid":txid})
                                    );
                                }
                            } else {
                                self.own_accepted_conflict_last_warning.remove(&txid);
                                eprintln!(
                                    "{}",
                                    json!({"event":"oracle_main_conflict_scan_error","txid":txid,"error":error.to_string()})
                                );
                            }
                            self.conflict_deferred
                                .entry(txid)
                                .or_insert_with(|| crate::conflict_retry::Retry::new(&job, &head))
                                .defer(
                                    Instant::now(),
                                    None,
                                    is_expected_conflict_scan_race(&error),
                                );
                        }
                    }
                }
                ReconcileResult::Confirmed {
                    txid,
                    block,
                    generation,
                    orphaned,
                } => {
                    self.confirmed_inflight.remove(&txid);
                    let anchored = self.confirmed_audit_anchored.remove(&txid);
                    if generation != self.reorg_generation {
                        if self.confirmed_retry.len() < 16 {
                            self.confirmed_retry.insert(txid);
                        } else {
                            self.confirmed_retry_overflow = true;
                        }
                        continue;
                    }
                    if self.store.confirmed_block(&txid)?.as_deref() != Some(&block) {
                        self.confirmed_retry.remove(&txid);
                        continue;
                    }
                    match orphaned {
                        Ok(true) => {
                            self.store.rollback_confirmation(&txid, &block)?;
                            self.confirmed_retry.remove(&txid);
                            self.confirmed_audit_safe.remove(&txid);
                            self.confirmed_unanchored.remove(&txid);
                        }
                        Ok(false) => {
                            self.confirmed_retry.remove(&txid);
                            if anchored {
                                self.confirmed_audit_safe.insert(txid.clone());
                                self.confirmed_unanchored.remove(&txid);
                            } else {
                                self.confirmed_unanchored.insert(txid.clone());
                                self.unanchored_cursor = Some(durable_cursor.clone());
                            }
                        }
                        Err(error) => {
                            eprintln!(
                                "{}",
                                json!({"event":"oracle_main_confirmed_scan_error","txid":txid,"error":error.to_string()})
                            );
                            if self.confirmed_retry.len() < 16 {
                                self.confirmed_retry.insert(txid);
                            } else {
                                self.confirmed_retry_overflow = true;
                            }
                        }
                    }
                }
            }
        }
        if !self.confirmed_unanchored.is_empty()
            && self.unanchored_cursor.as_deref() != Some(durable_cursor.as_str())
        {
            self.confirmed_pass_done = false;
            self.confirmed_cursor = None;
            self.confirmed_unanchored.clear();
            self.unanchored_cursor = None;
        }
        // A removed Signer proof requests one fresh read, never another send.
        // Leave the hint queued while an older read is running or capacity is full.
        for txid in self.race_rechecks.keys().cloned().collect::<Vec<_>>() {
            if self.pending_inflight.contains_key(&txid) {
                continue;
            }
            if let Some((_, _, anchor)) = self.store.pending_identity(&txid)? {
                if !self.proofs.submit(ReconcileRequest::Pending {
                    txid: txid.clone(),
                    anchor,
                    cursor: durable_cursor.clone(),
                    generation: self.reorg_generation,
                }) {
                    break;
                }
                self.pending_inflight.insert(txid.clone(), Instant::now());
                eprintln!(
                    "{}",
                    json!({"event":"oracle_main_proof_recheck","txid":txid,
                    "race_to_enqueue_ms":self.race_rechecks[&txid].elapsed().as_millis()})
                );
            }
            self.race_rechecks.remove(&txid);
        }
        // Each turn offers one page of each kind; saturated candidates remain discoverable.
        let mut cursor_daa = None;
        let first = self.next_confirmed;
        self.next_confirmed = !self.next_confirmed;
        for confirmed in [first, !first] {
            if confirmed {
                if !self.confirmed_pass_done {
                    let page = self
                        .store
                        .confirmed_page(self.confirmed_cursor.as_deref(), 8)?;
                    if page.is_empty() {
                        self.confirmed_pass_done = true;
                    }
                    for entry in page {
                        let txid = entry.intent.txid;
                        if !self.confirmed_inflight.contains(&txid) {
                            let request = ReconcileRequest::Confirmed {
                                txid: txid.clone(),
                                block: entry.proof.accepting_block,
                                generation: self.reorg_generation,
                            };
                            let cursor_daa = match cursor_daa {
                                Some(daa) => daa,
                                None => {
                                    let daa = decimal(&self.rpc.call(
                                        "getBlock",
                                        &json!({"hash":durable_cursor,"includeTransactions":false}),
                                    )?["block"]["header"]["daaScore"])?;
                                    cursor_daa = Some(daa);
                                    daa
                                }
                            };
                            if !self.proofs.submit(request) {
                                break;
                            }
                            if cursor_daa > entry.proof.acceptance_daa_score {
                                self.confirmed_audit_anchored.insert(txid.clone());
                            }
                            self.confirmed_inflight.insert(txid.clone());
                        }
                        self.confirmed_cursor = Some(txid);
                    }
                } else if let Some(txid) = self
                    .confirmed_retry
                    .iter()
                    .find(|id| !self.confirmed_inflight.contains(*id))
                    .cloned()
                {
                    if let Some(block) = self.store.confirmed_block(&txid)? {
                        if self.proofs.submit(ReconcileRequest::Confirmed {
                            txid: txid.clone(),
                            block,
                            generation: self.reorg_generation,
                        }) {
                            self.confirmed_inflight.insert(txid);
                        }
                    } else {
                        self.confirmed_retry.remove(&txid);
                    }
                }
            } else {
                let page = self.store.pending_page(self.pending_cursor.as_deref(), 8)?;
                // Do not spend a worker turn reading an empty second page for a single intent.
                let single = self.pending_cursor.is_none() && page.len() == 1;
                if page.is_empty() {
                    self.pending_cursor = None;
                }
                for entry in page {
                    let conflict_inputs = conflict_scan_inputs_for_pending(&self.store, &entry)?;
                    let txid = entry.intent.txid.clone();
                    if entry.status == "prepared" {
                        self.store.cancel_prepared(&txid)?;
                    } else if !self.pending_inflight.contains_key(&txid) {
                        let request = ReconcileRequest::Pending {
                            txid: txid.clone(),
                            anchor: entry.intent.pre_submit_anchor.clone(),
                            cursor: durable_cursor.clone(),
                            generation: self.reorg_generation,
                        };
                        if !self.proofs.submit(request) {
                            break;
                        }
                        self.pending_inflight.insert(txid.clone(), Instant::now());
                    }
                    if let Some(inputs) = conflict_inputs {
                        if !self.conflict_inflight.contains(&txid)
                            && !self
                                .conflict_deferred
                                .get(&txid)
                                .is_some_and(|retry| !retry.ready(Instant::now(), &durable_cursor))
                        {
                            let cursor = self
                                .store
                                .conflict_scan_cursor(&txid)?
                                .unwrap_or_else(|| entry.intent.pre_submit_anchor.clone());
                            if submit_paced_conflict_scan(
                                &mut self.next_conflict_offer_at,
                                Instant::now(),
                                || {
                                    self.proofs.submit(ReconcileRequest::Conflict {
                                        txid: txid.clone(),
                                        head: entry.intent.head_outpoint,
                                        inputs,
                                        cursor,
                                        generation: self.reorg_generation,
                                    })
                                },
                            ) {
                                self.conflict_inflight.insert(txid.clone());
                                if let Some(retry) = self.conflict_deferred.get_mut(&txid) {
                                    retry.scan_started();
                                }
                            }
                        }
                    }
                    self.pending_cursor = (!single).then_some(txid);
                }
            }
        }
        if self.confirmed_pass_done
            && self.confirmed_inflight.is_empty()
            && self.confirmed_retry.is_empty()
            && self.confirmed_retry_overflow
        {
            self.confirmed_retry_overflow = false;
            self.confirmed_pass_done = false;
            self.confirmed_cursor = None;
        }
        if self.confirmed_pass_done
            && self.confirmed_inflight.is_empty()
            && self.confirmed_retry.is_empty()
            && !self.confirmed_retry_overflow
            && self.confirmed_unanchored.is_empty()
            && !self.store.has_unresolved()?
            && Instant::now() >= self.next_prune_at
        {
            // A reorg may have happened since the audit result arrived. Never
            // compact against a cursor that has already left the selected chain.
            if self.chain.cursor_health(&durable_cursor).is_err() {
                return Ok(Progress::CatchingUp);
            }
            let current_daa =
                decimal(&self.rpc.call("getBlockDagInfo", &json!({}))?["virtualDaaScore"])?;
            let finality = kaspa_consensus_core::config::params::MAINNET_PARAMS.finality_depth();
            // Only compact rows checked after the durable cursor passed them.
            let checked = self.store.prune_audited_before(
                current_daa.saturating_sub(finality),
                &self.confirmed_audit_safe,
            )?;
            for txid in checked {
                self.confirmed_audit_safe.remove(&txid);
            }
            if self.confirmed_audit_safe.is_empty() {
                self.confirmed_pass_done = false;
                self.confirmed_cursor = None;
                self.next_prune_at = Instant::now() + Duration::from_secs(60);
            } else {
                self.next_prune_at = Instant::now() + Duration::from_secs(1);
            }
        }
        Ok(progress.unwrap_or(Progress::Idle))
    }

    fn commit_acceptance(
        &mut self,
        txid: &str,
        job: &str,
        operation: &str,
        proof: ChainAcceptance,
    ) -> Result<()> {
        confirm_verified(&mut self.store, txid, operation, proof)?;
        self.preview.discard(txid);
        self.own_accepted_conflict_last_warning.remove(txid);
        self.conflict_deferred.remove(txid);
        stage_action(job, "journal_confirmed", txid, operation);
        // A newly confirmed block needs its own orphan audit before compaction.
        self.confirmed_pass_done = false;
        self.confirmed_cursor = None;
        Ok(())
    }

    // Retain only the unsigned candidate. The next step checks the generation,
    // job head, manifest and both input snapshots again, including a new anchor.
    fn retry_cursor(
        &mut self,
        id: String,
        result: PreparationResult,
        progress: Progress,
        phase: &str,
    ) -> Progress {
        eprintln!(
            "{}",
            json!({"event":"oracle_main_cursor_retry","job_id":id,"phase":phase,
                "timestamp_ms":SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis()})
        );
        self.completed_preparations.push_front((id, result));
        if progress == Progress::Idle {
            Progress::IndexerCatchingUp
        } else {
            progress
        }
    }

    /// Poll independent lanes, then dispatch a bounded number of due jobs.
    pub fn step(&mut self) -> Result<Progress> {
        self.last_index_version = None;
        self.completed_submissions.extend(self.submissions.poll());
        self.completed_submissions.retain(|(txid, reply)| {
            if matches!(reply, Err(e) if e.is::<crate::acceptance::SignerAcceptanceRace>()) {
                self.race_rechecks
                    .entry(txid.clone())
                    .or_insert_with(Instant::now);
                eprintln!(
                    "{}",
                    json!({"event":"oracle_main_signer_proof_race","txid":txid})
                );
                return false;
            }
            true
        });
        let reconciled = self.reconcile_pending()?;
        self.completed_collections.extend(self.collections.poll());
        let prepared = self.preparations.poll();
        self.completed_preparations.extend(prepared);
        for id in self.collections.take_disconnected() {
            self.registry.invalidate(&id);
            report_job_error(&id, &"API task disconnected");
        }
        for id in self.preparations.take_disconnected() {
            self.registry.invalidate(&id);
            if self.stake_preparing.as_deref() == Some(&id) {
                self.stake_preparing = None;
            }
            report_job_error(&id, &"preparation task disconnected");
        }
        for txid in self.submissions.take_disconnected() {
            eprintln!(
                "{}",
                json!({"event":"oracle_main_signer_task_disconnected","txid":txid})
            );
        }
        if !matches!(reconciled, Progress::Idle | Progress::Unresolved(_)) {
            // Durable transitions wait for recovery, but completed tasks are retained.
            return Ok(reconciled);
        }
        let mut progress = Progress::Idle;
        while let Some((txid, reply)) = self.completed_submissions.pop_front() {
            match reply {
                Ok(SubmissionOutcome::Accepted(proof, generation))
                    if generation == self.reorg_generation =>
                {
                    if let Some((job, operation, _)) = self.store.pending_identity(&txid)? {
                        stage_action(&job, "signer_accepted", &txid, &operation);
                        self.commit_acceptance(&txid, &job, &operation, proof)?;
                        progress = Progress::Reconciled(txid);
                    }
                }
                Ok(SubmissionOutcome::NotSubmitted(message)) => {
                    if let Some((job, operation, _)) = self.store.pending_identity(&txid)? {
                        commit_not_submitted(&mut self.store, &txid, &job, &operation)?;
                        self.preview.discard(&txid);
                        self.conflict_deferred.remove(&txid);
                        eprintln!(
                            "{}",
                            json!({"event":"oracle_main_signer_not_submitted","txid":txid,"job_id":job,"operation":operation,"reason":message})
                        );
                        progress = Progress::Reconciled(txid);
                    }
                }
                Ok(_) => {}
                Err(error) => eprintln!(
                    "{}",
                    json!({"event":"oracle_main_signer_error","txid":txid,"error":error.to_string()})
                ),
            }
        }
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        let version = self.indexer.version()?;
        self.last_index_version = Some(version.clone());
        if let Some(wait) = indexer_cursor_gate(&self.chain, &version.cursor, progress.clone())? {
            // The Indexer keeps its last committed cursor while it validates a
            // replacement branch. Wait for its next atomic projection update,
            // but still report any acceptance already committed this step.
            return Ok(wait);
        }
        if self
            .scan_version
            .as_ref()
            .is_none_or(|old| !old.same_jobs(&version))
        {
            // Continue the current keyset pass; restart from the beginning at its end.
            // Resetting here can starve high IDs during continuous updates.
            self.scan_version = Some(version.clone());
            self.deferred.clear();
        }
        self.deferred.retain(|_, until| *until > Instant::now());
        if Instant::now() >= self.next_retention_at
            || self
                .retention_version
                .as_ref()
                .is_none_or(|old| !old.same_jobs(&version))
        {
            let state = self.rpc.call("getBlockDagInfo", &json!({}))?;
            self.store.note_open_jobs(
                &self.indexer.open_ids()?,
                decimal(&state["virtualDaaScore"])?,
                kaspa_consensus_core::config::params::MAINNET_PARAMS.finality_depth(),
            )?;
            self.retention_version = Some(version.clone());
            self.next_retention_at = Instant::now() + Duration::from_secs(60);
        }
        let (mut pending_jobs, mut stake_busy) = self.store.pending_summary()?;
        while let Some((id, result)) = self.completed_collections.pop_front() {
            self.registry.finish(&result.key);
            if result.key.generation != self.reorg_generation
                || !head_available(&self.store, &pending_jobs, &id, &result.key.head)?
            {
                continue;
            }
            let current = match self.indexer.read_job(&id, &result.key.head, &version) {
                Ok(record) => record,
                Err(_) => None,
            };
            let Some(current) = current else { continue };
            if current.manifest != result.manifest {
                continue;
            }
            let adapter = fifty::adapter_for_cell(&current.cell)?;
            if !adapter.uses_server_clock() {
                let query_at = current.manifest["query_at"]
                    .as_u64()
                    .context("job query time missing")?;
                let median =
                    decimal(&self.rpc.call("getBlockDagInfo", &json!({}))?["pastMedianTime"])?;
                if median <= query_at.saturating_mul(1000) {
                    continue;
                }
            }
            // Revalidate lineage immediately before the durable freeze.
            if self.chain.cursor_health(&version.cursor).is_err() {
                continue;
            }
            let latest = self.indexer.version()?;
            if self
                .indexer
                .read_job(&id, &result.key.head, &latest)?
                .is_none_or(|job| job.manifest != result.manifest)
            {
                continue;
            }
            match result.observation {
                Ok(observation) => {
                    self.store
                        .freeze(&id, &self.config.node_key, &observation.as_value())?;
                    progress = Progress::Frozen(id);
                }
                Err(error) => report_job_error(&id, &error),
            }
        }
        while let Some((id, result)) = self.completed_preparations.pop_front() {
            if result.phase == 1 && self.stake_preparing.as_deref() == Some(&id) {
                self.stake_preparing = None;
            }
            self.registry.finish(&result.key);
            if result.key.generation != self.reorg_generation
                || !head_available(&self.store, &pending_jobs, &id, &result.key.head)?
            {
                continue;
            }
            let Some(work) = (match result.work {
                Ok(work) => work,
                Err(error) => {
                    if error.is::<crate::chain::JobHeadNotLive>() {
                        match self.indexer.version().and_then(|latest| {
                            self.indexer.read_job(&id, &result.key.head, &latest)
                        }) {
                            Ok(current) if is_stale_preparation(&error, current.is_some()) => {
                                // A stale head must not delay the next open projection.
                                continue;
                            }
                            Ok(_) => report_job_error(&id, &error),
                            Err(read_error) => report_job_error(&id, &read_error),
                        }
                    } else {
                        report_job_error(&id, &error);
                    }
                    self.deferred
                        .insert(id, Instant::now() + Duration::from_secs(1));
                    continue;
                }
            }) else {
                self.deferred
                    .insert(id, Instant::now() + Duration::from_secs(1));
                continue;
            };
            let current = match self.indexer.read_job(&id, &result.key.head, &version) {
                Ok(record) => record,
                Err(_) => None,
            };
            let Some(current) = current else { continue };
            if oracle_node::fifty_manifest::hash(&current.manifest)? != result.manifest_hash
                || work.head_outpoint != result.key.head
            {
                continue;
            }
            // Also covers cached successor previews and cursor retries. A
            // receipt can lose its confirmation while preparation is in flight.
            let reward = oracle_node::fifty_manifest::reward_sompi(&current.manifest)?;
            if reward < self.config.min_reward_sompi
                && !paid_admission(
                    &self.store,
                    &self.config.node_key,
                    &id,
                    &result.manifest_hash,
                    &work,
                )?
            {
                continue;
            }
            if !self.submissions.has_capacity() {
                self.deferred
                    .insert(id, Instant::now() + Duration::from_millis(250));
                continue;
            }
            if stake_busy && matches!(work.action, Action::Receipt | Action::Admit) {
                stage(&id, "stake_wait", Some(&work.txid));
                self.deferred
                    .insert(id, Instant::now() + Duration::from_millis(250));
                continue;
            }
            // No journal write or Signer call precedes these live checks.
            if let Err(error) = self
                .chain
                .validate_before_submit(&version.cursor, &work.inputs)
            {
                if cursor_changed(&error) {
                    return Ok(self.retry_cursor(
                        id,
                        PreparationResult {
                            work: Ok(Some(work)),
                            ..result
                        },
                        progress,
                        "before_reservation",
                    ));
                }
                report_job_error(&id, &error);
                self.deferred
                    .insert(id, Instant::now() + Duration::from_millis(250));
                continue;
            }
            let anchor = match self.chain.cursor_health(&version.cursor) {
                Ok(health) => health.tip,
                Err(error) if cursor_changed(&error) => {
                    return Ok(self.retry_cursor(
                        id,
                        PreparationResult {
                            work: Ok(Some(work)),
                            ..result
                        },
                        progress,
                        "anchor",
                    ));
                }
                Err(error) => return Err(error),
            };
            let input_ids: Vec<String> = work
                .inputs
                .iter()
                .map(|input| format!("{}:{}", input.outpoint.transaction_id, input.outpoint.index))
                .collect();
            let durable = PreparedIntent {
                txid: work.txid.clone(),
                job_id: id.clone(),
                operation: work.action_name().into(),
                head_outpoint: work.head_outpoint.clone(),
                pre_submit_anchor: anchor,
                node_key: self.config.node_key.clone(),
                admission_previous_pool_sompi: work.admission_previous_pool_sompi,
                unsigned_transaction: work.preview["transaction"].clone(),
            };
            if !head_operation_available(&self.store, &id, &result.key.head, work.action_name())? {
                continue;
            }
            if !self.store.reserve_priced(&durable, &input_ids, reward)? {
                self.deferred
                    .insert(id, Instant::now() + Duration::from_millis(250));
                continue;
            }
            if let Err(error) = self
                .chain
                .validate_before_submit(&version.cursor, &work.inputs)
            {
                self.store.cancel_prepared(&work.txid)?;
                if cursor_changed(&error) {
                    return Ok(self.retry_cursor(
                        id,
                        PreparationResult {
                            work: Ok(Some(work)),
                            ..result
                        },
                        progress,
                        "after_reservation",
                    ));
                }
                report_job_error(&id, &error);
                continue;
            }
            let latest_check = (|| -> Result<bool> {
                let latest = self.indexer.version()?;
                Ok(self
                    .indexer
                    .read_job(&id, &result.key.head, &latest)?
                    .is_some_and(|job| {
                        oracle_node::fifty_manifest::hash(&job.manifest)
                            .ok()
                            .as_deref()
                            == Some(result.manifest_hash.as_str())
                    }))
            })();
            if !matches!(&latest_check, Ok(true)) {
                self.store.cancel_prepared(&work.txid)?;
                if let Err(error) = latest_check {
                    report_job_error(&id, &error);
                }
                continue;
            }
            stage_action(&id, "prepared", &work.txid, work.action_name());
            self.store.mark_send_started(&work.txid)?;
            stage_action(&id, "send_started", &work.txid, work.action_name());
            let request = work.signer_request();
            let txid = work.txid.clone();
            let socket = self.config.signer_socket.clone();
            let rpc = Arc::clone(&self.rpc);
            let generation = self.reorg_generation;
            let max_fee = self.config.max_fee_sompi;
            if !self.submissions.start(txid.clone(), move || {
                let signer = SignerClient::new(socket, Duration::from_secs(130), 4 * 1024 * 1024)?;
                let reply = signer.submit_oracle(&request, &txid)?;
                if let SignerResponse::NotSubmitted {
                    txid: returned,
                    message,
                } = reply
                {
                    ensure!(
                        returned == txid,
                        "Signer non-submission ID differs from durable intent"
                    );
                    return Ok(SubmissionOutcome::NotSubmitted(message));
                }
                let proof = accepted_signer_reply(reply, &txid, max_fee)?;
                let verified = verify_signer_acceptance(rpc.as_ref(), &txid, &proof)?;
                Ok(SubmissionOutcome::Accepted(verified, generation))
            }) {
                eprintln!(
                    "{}",
                    json!({"event":"oracle_main_signer_spawn_failed","txid":work.txid})
                );
                return Ok(Progress::Unresolved(work.txid));
            }
            pending_jobs.insert(id);
            if matches!(work.action, Action::Receipt | Action::Admit) {
                stake_busy = true;
            }
            progress = Progress::Submitted(work.txid);
        }
        let page = match self
            .indexer
            .due_page(now, self.scan_after.as_deref(), 64, Some(&version))
        {
            Ok(page) => page,
            Err(error) => {
                if !is_expected_due_page_race(&error) {
                    eprintln!(
                        "{}",
                        json!({"event":"oracle_main_due_page_error","error":error.to_string()})
                    );
                }
                return Ok(progress);
            }
        };
        let mut last_offered = self.scan_after.clone();
        for row in &page.rows {
            last_offered = Some(crate::indexer::due_cursor(row));
            if pending_jobs.contains(&row.id) {
                for (txid, retry) in &mut self.conflict_deferred {
                    if retry.hint(Instant::now(), &row.id, &row.head) {
                        stage(&row.id, "successor_seen", Some(txid));
                        crate::runtime::Dispatcher::current().notify();
                    }
                }
                // A failed preview is a cache miss, never a recovery failure.
                let _ = self.preview_successor(row, &version);
                continue;
            }
            if !head_available(&self.store, &pending_jobs, &row.id, &row.head)?
                || self
                    .deferred
                    .get(&row.id)
                    .is_some_and(|until| *until > Instant::now())
            {
                continue;
            }
            if offer_due_job(
                &mut self.registry,
                &self.store,
                &self.config.node_key,
                row,
                self.reorg_generation,
                Instant::now(),
            )? {
                stage(&row.id, "queued", None);
            }
        }
        self.scan_after = if page.rows.is_empty()
            || (last_offered == page.rows.last().map(crate::indexer::due_cursor)
                && page.next.is_none())
        {
            None
        } else {
            last_offered
        };
        if self.registry.is_empty() {
            return Ok(progress);
        }
        let state = self.rpc.call("getBlockDagInfo", &json!({}))?;
        let daa = decimal(&state["virtualDaaScore"])?;
        let median = decimal(&state["pastMedianTime"])?;
        let mut dispatched = 0;
        while dispatched < self.config.lanes.api + self.config.lanes.rpc
            && (self.collections.has_capacity() || self.preparations.has_capacity())
        {
            let key = if stake_busy || self.stake_preparing.is_some() {
                self.registry.dispatch_without_stake(Instant::now())
            } else {
                self.registry.dispatch(Instant::now())
            };
            let Some(key) = key else {
                break;
            };
            dispatched += 1;
            if !head_available(&self.store, &pending_jobs, &key.id, &key.head)?
                || self
                    .deferred
                    .get(&key.id)
                    .is_some_and(|until| *until > Instant::now())
            {
                self.registry.finish(&key);
                continue;
            }
            let record = match self.indexer.read_job(&key.id, &key.head, &version) {
                Ok(record) => record,
                Err(_) => None,
            };
            let Some(record) = record else {
                self.registry.finish(&key);
                continue;
            };
            let adapter = match fifty::adapter_for_cell(&record.cell) {
                Ok(adapter) => adapter,
                Err(error) => {
                    self.registry.finish(&key);
                    report_job_error(&key.id, &error);
                    continue;
                }
            };
            let Ok(offer) = preparation::bound_offer(
                &adapter,
                &record.cell,
                &record.manifest,
                self.config.min_reward_sompi,
            ) else {
                self.registry.finish(&key);
                continue;
            };
            // Only already paid work can pass a newly raised minimum. Never
            // collect a fresh answer or start a new receipt for such a job.
            if offer.admission_only
                && !can_resume(
                    &self.store,
                    &key.id,
                    &self.config.node_key,
                    record.phase,
                    &offer.manifest_hash,
                )?
            {
                self.registry.finish(&key);
                continue;
            }
            if !adapter.uses_server_clock() {
                let Some(query_at) = record.manifest["query_at"].as_u64() else {
                    self.registry.finish(&key);
                    report_job_error(&key.id, &"job query time missing");
                    continue;
                };
                if median <= query_at.saturating_mul(1000) {
                    self.registry.finish(&key);
                    self.deferred
                        .insert(key.id.clone(), Instant::now() + Duration::from_secs(1));
                    continue;
                }
            }
            let frozen = match self.store.frozen(&key.id, &self.config.node_key) {
                Ok(frozen) => frozen,
                Err(error) => {
                    self.registry.finish(&key);
                    report_job_error(&key.id, &error);
                    continue;
                }
            };
            if let Some(frozen) = frozen {
                if record.phase == 1 && (stake_busy || self.stake_preparing.is_some()) {
                    self.registry.set_stake_ready(&key, true);
                    self.registry.requeue(&key);
                    continue;
                }
                if record.phase == 1
                    && self.store.has_confirmed_receipt(&key.id)?
                    && let Some(work) = self.preview.take(&key, &frozen)
                    && work.intent["admission"]["current_daa"]
                        .as_u64()
                        .is_some_and(|at| at <= daa)
                {
                    stage(&key.id, "preview_reused", Some(&work.txid));
                    self.stake_preparing = Some(key.id.clone());
                    self.completed_preparations.push_back((
                        key.id.clone(),
                        PreparationResult {
                            key,
                            phase: 1,
                            manifest_hash: frozen.manifest_hash,
                            work: Ok(Some(work)),
                        },
                    ));
                    crate::runtime::Dispatcher::current().notify();
                    continue;
                }
                if !self.preparations.has_capacity() {
                    self.registry.finish(&key);
                    self.deferred
                        .insert(key.id.clone(), Instant::now() + Duration::from_millis(250));
                    continue;
                }
                let config = self.config.clone();
                let rpc = Arc::clone(&self.rpc);
                let reserved = match self.store.reserved_outpoints() {
                    Ok(reserved) => reserved,
                    Err(error) => {
                        self.registry.finish(&key);
                        report_job_error(&key.id, &error);
                        continue;
                    }
                };
                let task_key = key.clone();
                let phase = record.phase;
                let manifest_hash = frozen.manifest_hash.clone();
                if self
                    .preparations
                    .start(key.id.clone(), move || PreparationResult {
                        key: task_key,
                        phase,
                        manifest_hash,
                        work: preparation::prepare(
                            &config, rpc, record, frozen, daa, median, reserved,
                        ),
                    })
                {
                    if phase == 1 {
                        self.stake_preparing = Some(key.id.clone());
                    }
                } else {
                    self.registry.finish(&key);
                }
            } else {
                if !self.collections.has_capacity() {
                    self.registry.finish(&key);
                    continue;
                }
                let manifest = record.manifest.clone();
                let http = self.http.clone();
                let cancel = self.cancel.clone();
                let task_key = key.clone();
                let id = key.id.clone();
                if !self.collections.start(key.id.clone(), move || {
                    stage(&id, "api_start", None);
                    let observation = sources::collect(&manifest, now, &http, &cancel);
                    stage(&id, "api_done", None);
                    CollectionResult {
                        key: task_key,
                        manifest,
                        observation,
                    }
                }) {
                    self.registry.finish(&key);
                }
            }
        }
        Ok(progress)
    }
}

fn selected_chain_page_or_defer(chain: &ChainVerifier, cursor: &str) -> Result<Option<ChainPage>> {
    match chain.selected_chain_page(cursor) {
        Ok(page) => Ok(Some(page)),
        Err(error) if error.is::<SelectedChainRace>() => Ok(None),
        Err(error) => Err(error),
    }
}

fn cursor_changed(error: &anyhow::Error) -> bool {
    error.is::<crate::chain::RemovedIndexerCursor>() || error.is::<SelectedChainRace>()
}

fn indexer_cursor_gate(
    chain: &ChainVerifier,
    cursor: &str,
    completed_progress: Progress,
) -> Result<Option<Progress>> {
    let delta = match chain.selected_chain_delta(cursor) {
        Ok(delta) => delta,
        Err(error) if error.is::<SelectedChainRace>() => {
            return Ok(Some(if completed_progress == Progress::Idle {
                Progress::IndexerCatchingUp
            } else {
                completed_progress
            }));
        }
        Err(error) => return Err(error),
    };
    if delta.removed.is_empty() {
        Ok(None)
    } else if completed_progress == Progress::Idle {
        Ok(Some(Progress::IndexerCatchingUp))
    } else {
        Ok(Some(completed_progress))
    }
}

fn confirm_verified(
    store: &mut Store,
    txid: &str,
    operation: &str,
    proof: ChainAcceptance,
) -> Result<()> {
    store.confirm(
        txid,
        &AcceptedProof {
            accepting_block: proof.accepting_block,
            acceptance_daa_score: proof.acceptance_daa_score,
            reward_sompi: if operation == "admit" {
                store.expected_reward(txid)?
            } else {
                0
            },
        },
    )
}

fn stage(job_id: &str, stage: &str, txid: Option<&str>) {
    let timestamp_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    eprintln!(
        "{}",
        json!({"event":"oracle_job_stage", "job_id":job_id, "stage":stage, "timestamp_ms":timestamp_ms, "txid":txid})
    );
}

fn stage_action(job_id: &str, stage: &str, txid: &str, action: &str) {
    let timestamp_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    eprintln!(
        "{}",
        json!({"event":"oracle_job_stage", "job_id":job_id, "stage":stage, "timestamp_ms":timestamp_ms, "txid":txid, "action":action})
    );
}

fn report_job_error(job_id: &str, error: &dyn std::fmt::Display) {
    eprintln!(
        "{}",
        json!({"event":"oracle_main_job_error","job_id":job_id,"error":error.to_string()})
    );
}

fn is_expected_due_page_race(error: &anyhow::Error) -> bool {
    error.is::<crate::indexer::IndexerProjectionChanged>()
}

fn is_expected_conflict_scan_race(error: &anyhow::Error) -> bool {
    error.is::<crate::recovery::OwnTransactionAccepted>()
}

fn is_stale_preparation(error: &anyhow::Error, indexer_head_still_current: bool) -> bool {
    error.is::<crate::chain::JobHeadNotLive>() && !indexer_head_still_current
}

fn own_accepted_conflict_warning_due(
    last_warning: &mut BTreeMap<String, Instant>,
    txid: &str,
    now: Instant,
) -> bool {
    match last_warning.get_mut(txid) {
        Some(last) if now.duration_since(*last) >= Duration::from_secs(60) => {
            *last = now;
            true
        }
        Some(_) => false,
        None => {
            if last_warning.len() >= 1024 {
                if let Some(oldest) = last_warning
                    .iter()
                    .min_by_key(|(_, last)| *last)
                    .map(|(id, _)| id.clone())
                {
                    last_warning.remove(&oldest);
                }
            }
            last_warning.insert(txid.to_owned(), now);
            false
        }
    }
}

fn retain_pending_conflict_warnings(
    store: &Store,
    last_warning: &mut BTreeMap<String, Instant>,
) -> Result<()> {
    for txid in last_warning.keys().cloned().collect::<Vec<_>>() {
        if store.pending_identity(&txid)?.is_none() {
            last_warning.remove(&txid);
        }
    }
    Ok(())
}

fn accepted_signer_reply(
    reply: SignerResponse,
    txid: &str,
    max_fee_sompi: u64,
) -> Result<crate::signer_ipc::AcceptedProof> {
    match reply {
        SignerResponse::Accepted(proof) => {
            ensure!(
                proof.fee_sompi <= max_fee_sompi,
                "Signer fee exceeds Main ceiling"
            );
            ensure!(proof.txid == txid, "Signer transaction ID differs");
            Ok(proof)
        }
        SignerResponse::Failed { code, message } => {
            anyhow::bail!("Signer {code}: {message}")
        }
        SignerResponse::NodeRejected { message } => {
            anyhow::bail!("Signer node_rejected: {message}")
        }
        SignerResponse::NotSubmitted { .. } => {
            anyhow::bail!("Signer non-submission must be handled before acceptance")
        }
    }
}

fn commit_not_submitted(store: &mut Store, txid: &str, job: &str, operation: &str) -> Result<()> {
    store.mark_not_submitted(txid)?;
    stage_action(job, "signer_not_submitted", txid, operation);
    Ok(())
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

fn decimal(value: &Value) -> Result<u64> {
    value
        .as_str()
        .and_then(|v| v.parse().ok())
        .or_else(|| value.as_u64())
        .context("unsigned integer missing")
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

fn can_resume(store: &Store, id: &str, node: &str, phase: u8, manifest_hash: &str) -> Result<bool> {
    Ok(phase == 1
        && store.has_confirmed_receipt(id)?
        && store
            .frozen(id, node)?
            .is_some_and(|f| f.manifest_hash == manifest_hash))
}

fn paid_admission(
    store: &Store,
    node: &str,
    id: &str,
    manifest_hash: &str,
    work: &PreparedWork,
) -> Result<bool> {
    if work.action != Action::Admit || work.job_id != id {
        return Ok(false);
    }
    let Some(frozen) = store.frozen(id, node)? else {
        return Ok(false);
    };
    let admission = &work.intent["admission"];
    if frozen.manifest_hash != manifest_hash
        || admission["value"] != json!(fifty::parse_decimal(&frozen.selected_value)?.as_slice())
    {
        return Ok(false);
    }
    // Output 2 of the pinned receipt transaction is the carrier. Checking
    // only the job ID would also accept a different node's receipt.
    let point: fifty::Origin = serde_json::from_value(admission["receipt"]["outpoint"].clone())?;
    if point.index != 2 {
        return Ok(false);
    }
    let txid = point.transaction_id.to_string();
    if store.confirmed_block(&txid)?.is_none() {
        return Ok(false);
    }
    let receipt = store.for_reclaim(&txid)?.intent;
    Ok(receipt.operation == "receipt" && receipt.node_key == node && receipt.job_id == id)
}

fn offer_due_job(
    registry: &mut Registry,
    store: &Store,
    node_key: &str,
    row: &DueJob,
    generation: u64,
    now: Instant,
) -> Result<bool> {
    if store.has_confirmed_admit(&row.id)? {
        return Ok(false);
    }
    let admission_hint = row.phase == 1 && store.has_confirmed_receipt(&row.id)?;
    let key = JobKey {
        id: row.id.clone(),
        head: row.head.clone(),
        generation,
    };
    let stake_ready = row.phase == 1 && store.frozen(&row.id, node_key)?.is_some();
    let offered = registry.offer_with_stake_ready(
        key.clone(),
        row.phase,
        row.first_seen_ms,
        admission_hint,
        stake_ready,
        now,
    );
    Ok(offered)
}

fn head_available(
    store: &Store,
    pending_jobs: &BTreeSet<String>,
    job_id: &str,
    head: &str,
) -> Result<bool> {
    Ok(!pending_jobs.contains(job_id) && !store.has_attempt_for_head(job_id, head)?)
}

fn head_operation_available(
    store: &Store,
    job_id: &str,
    head: &str,
    operation: &str,
) -> Result<bool> {
    Ok(!store.has_confirmed_admit(job_id)?
        && !store.has_operation_attempt_for_head(job_id, head, operation)?)
}

fn conflict_scan_inputs_for_pending(
    store: &Store,
    entry: &PendingIntent,
) -> Result<Option<Vec<String>>> {
    if entry.status != "send_started" {
        return Ok(None);
    }
    let inputs = store.reserved_inputs_for_intent(&entry.intent.txid)?;
    Ok(Some(inputs))
}

fn submit_paced_conflict_scan(
    next_at: &mut Instant,
    now: Instant,
    submit: impl FnOnce() -> bool,
) -> bool {
    if now < *next_at || !submit() {
        return false;
    }
    *next_at = now + Duration::from_millis(100);
    true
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

/// Verify the committed reward output and the matching decrease of the job pool.
pub fn validate_admission_reward(
    transaction: &Value,
    node_key: &str,
    previous_pool: u64,
    next_pool: u64,
    reward: u64,
) -> Result<()> {
    ensure!(
        (oracle_node::fifty::KAS..=REWARD).contains(&reward),
        "reward outside profile bounds"
    );
    ensure!(
        node_key.len() == 64 && node_key.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "invalid node key"
    );
    ensure!(
        previous_pool.checked_sub(next_pool) == Some(reward),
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
        outputs[4]["amount"].as_str() == Some(&reward.to_string()),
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
mod immediate_tests {
    use super::*;

    #[test]
    fn confirmed_receipt_is_offered_for_admission_before_new_receipt() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("journal.db")).unwrap();
        let admitted_job = "bb".repeat(32);
        let receipt_job = "aa".repeat(32);
        let txid = "cc".repeat(32);
        let intent = PreparedIntent {
            txid: txid.clone(),
            job_id: admitted_job.clone(),
            operation: "receipt".into(),
            head_outpoint: format!("{}:0", "dd".repeat(32)),
            pre_submit_anchor: "ee".repeat(32),
            node_key: "ff".repeat(32),
            admission_previous_pool_sompi: None,
            unsigned_transaction: json!({}),
        };
        assert!(
            store
                .reserve_intent(&intent, &["receipt-input".into()])
                .unwrap()
        );
        store.mark_send_started(&txid).unwrap();
        store
            .confirm(
                &txid,
                &AcceptedProof {
                    accepting_block: "11".repeat(32),
                    acceptance_daa_score: 100,
                    reward_sompi: 0,
                },
            )
            .unwrap();
        let mut registry = Registry::new(4);
        let now = Instant::now();
        let make_row = |id: String, first_seen_ms: u64| crate::indexer::DueJob {
            id,
            phase: 1,
            head: format!("{}:0", "22".repeat(32)),
            query_at: 1,
            first_seen_ms,
        };
        let new_receipt = make_row(receipt_job.clone(), 10);
        let admission = make_row(admitted_job.clone(), 20);
        assert!(
            offer_due_job(
                &mut registry,
                &store,
                &"ff".repeat(32),
                &new_receipt,
                1,
                now
            )
            .unwrap()
        );
        assert!(
            offer_due_job(&mut registry, &store, &"ff".repeat(32), &admission, 1, now).unwrap()
        );
        assert_eq!(registry.dispatch(now).unwrap().id, admitted_job);
        assert_eq!(registry.dispatch(now).unwrap().id, receipt_job);
    }

    #[test]
    fn confirmed_receipt_on_same_head_allows_admit_but_blocks_another_receipt() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("journal.db")).unwrap();
        let job_id = "aa".repeat(32);
        let head = format!("{}:0", "bb".repeat(32));
        let txid = "cc".repeat(32);
        let intent = PreparedIntent {
            txid: txid.clone(),
            job_id: job_id.clone(),
            operation: "receipt".into(),
            head_outpoint: head.clone(),
            pre_submit_anchor: "dd".repeat(32),
            node_key: "ee".repeat(32),
            admission_previous_pool_sompi: None,
            unsigned_transaction: json!({}),
        };
        assert!(
            store
                .reserve_intent(&intent, &["receipt-input".into()])
                .unwrap()
        );
        store.mark_send_started(&txid).unwrap();
        store
            .confirm(
                &txid,
                &AcceptedProof {
                    accepting_block: "ff".repeat(32),
                    acceptance_daa_score: 100,
                    reward_sompi: 0,
                },
            )
            .unwrap();
        assert!(head_available(&store, &BTreeSet::new(), &job_id, &head).unwrap());
        assert!(!head_operation_available(&store, &job_id, &head, "receipt").unwrap());
        assert!(head_operation_available(&store, &job_id, &head, "admit").unwrap());
    }

    #[test]
    fn fifty4_price_survives_restart_and_orphan() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("journal.db");
        let mut store = Store::open(&path)?;
        let job_id = "aa".repeat(32);
        let txid = "bb".repeat(32);
        let accepting_block = "cc".repeat(32);
        let mut intent = PreparedIntent {
            txid: txid.clone(),
            job_id,
            operation: "admit".into(),
            head_outpoint: format!("{}:0", "dd".repeat(32)),
            pre_submit_anchor: "ee".repeat(32),
            node_key: "ff".repeat(32),
            admission_previous_pool_sompi: Some(1_000_000_000),
            unsigned_transaction: json!({"outputs":[null,null,{"amount":"900000000"},null,{"amount":"100000000",
                "scriptPublicKey":{"version":0,"scriptPublicKey":format!("20{}ac","ff".repeat(32))}}]}),
        };
        let kas = oracle_node::fifty::KAS;
        assert!(store.reserve_priced(&intent, &["input".into()], kas)?);
        store.mark_send_started(&txid)?;
        drop(store);
        let mut store = Store::open(&path)?;
        assert_eq!(store.expected_reward(&txid)?, kas);
        let mut proof = AcceptedProof {
            accepting_block: accepting_block.clone(),
            acceptance_daa_score: 100,
            reward_sompi: REWARD,
        };
        assert!(store.confirm(&txid, &proof).is_err());
        proof.reward_sompi = kas;
        store.confirm(&txid, &proof)?;
        store.rollback_confirmation(&txid, &accepting_block)?;
        assert_eq!(store.expected_reward(&txid)?, kas);
        intent.txid = "aa".repeat(32);
        assert!(
            store
                .reserve_priced(&intent, &["other".into()], kas + 1)
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn confirmed_admit_is_not_queued_again_and_reorg_reopens_offer() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("journal.db")).unwrap();
        let job_id = "aa".repeat(32);
        let txid = "bb".repeat(32);
        let accepting_block = "cc".repeat(32);
        let intent = PreparedIntent {
            txid: txid.clone(),
            job_id: job_id.clone(),
            operation: "admit".into(),
            head_outpoint: format!("{}:0", "dd".repeat(32)),
            pre_submit_anchor: "ee".repeat(32),
            node_key: "ff".repeat(32),
            admission_previous_pool_sompi: Some(1_000_000_000),
            unsigned_transaction: json!({"outputs":[null,null,{"amount":"800000000"},null,{
                "amount":REWARD.to_string(),
                "scriptPublicKey":{"version":0,"scriptPublicKey":format!("20{}ac", "ff".repeat(32))}
            }]}),
        };
        assert!(
            store
                .reserve_intent(&intent, &["admit-input".into()])
                .unwrap()
        );
        store.mark_send_started(&txid).unwrap();
        store
            .confirm(
                &txid,
                &AcceptedProof {
                    accepting_block: accepting_block.clone(),
                    acceptance_daa_score: 100,
                    reward_sompi: REWARD,
                },
            )
            .unwrap();
        let row = DueJob {
            id: job_id,
            phase: 1,
            head: format!("{}:0", "11".repeat(32)),
            query_at: 1,
            first_seen_ms: 10,
        };
        let mut registry = Registry::new(4);
        let now = Instant::now();
        assert!(!offer_due_job(&mut registry, &store, &"ff".repeat(32), &row, 1, now).unwrap());
        assert!(!head_operation_available(&store, &row.id, &row.head, "admit").unwrap());
        store
            .rollback_confirmation(&txid, &accepting_block)
            .unwrap();
        assert!(offer_due_job(&mut registry, &store, &"ff".repeat(32), &row, 2, now).unwrap());
    }

    #[test]
    fn receipt_conflict_scan_uses_reserved_inputs_without_job_head() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("journal.db")).unwrap();
        let head = format!("{}:0", "aa".repeat(32));
        let intent = PreparedIntent {
            txid: "bb".repeat(32),
            job_id: "cc".repeat(32),
            operation: "receipt".into(),
            head_outpoint: head.clone(),
            pre_submit_anchor: "dd".repeat(32),
            node_key: "ee".repeat(32),
            admission_previous_pool_sompi: None,
            unsigned_transaction: json!({}),
        };
        let mut inputs = vec![
            format!("{}:0", "ff".repeat(32)),
            format!("{}:1", "11".repeat(32)),
        ];
        inputs.sort();
        assert!(store.reserve_intent(&intent, &inputs).unwrap());
        store.mark_send_started(&intent.txid).unwrap();
        let pending = store.pending().unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(
            conflict_scan_inputs_for_pending(&store, &pending[0]).unwrap(),
            Some(inputs)
        );
        assert!(
            !conflict_scan_inputs_for_pending(&store, &pending[0])
                .unwrap()
                .unwrap()
                .contains(&head)
        );
    }

    #[test]
    fn conflict_scan_pacer_caps_offers_and_retries_after_full_pool() {
        let now = Instant::now();
        let mut next = now;
        assert!(!submit_paced_conflict_scan(&mut next, now, || false));
        assert_eq!(next, now);
        assert!(submit_paced_conflict_scan(&mut next, now, || true));
        assert_eq!(next, now + Duration::from_millis(100));
        for _ in 0..300 {
            assert!(!submit_paced_conflict_scan(&mut next, now, || true));
        }
        assert!(!submit_paced_conflict_scan(
            &mut next,
            now + Duration::from_millis(99),
            || true
        ));
        assert!(submit_paced_conflict_scan(
            &mut next,
            now + Duration::from_millis(100),
            || true
        ));
        assert_eq!(next, now + Duration::from_millis(200));
    }

    #[test]
    fn authenticated_not_submitted_receipt_becomes_terminal_without_replay() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("journal.db")).unwrap();
        let head = format!("{}:0", "aa".repeat(32));
        let intent = PreparedIntent {
            txid: "bb".repeat(32),
            job_id: "cc".repeat(32),
            operation: "receipt".into(),
            head_outpoint: head.clone(),
            pre_submit_anchor: "dd".repeat(32),
            node_key: "ee".repeat(32),
            admission_previous_pool_sompi: None,
            unsigned_transaction: json!({}),
        };
        assert!(
            store
                .reserve_intent(&intent, &["receipt-input".into()])
                .unwrap()
        );
        store.mark_send_started(&intent.txid).unwrap();
        commit_not_submitted(&mut store, &intent.txid, &intent.job_id, "receipt").unwrap();
        assert!(store.pending().unwrap().is_empty());
        assert!(!head_available(&store, &BTreeSet::new(), &intent.job_id, &head).unwrap());
        assert!(!head_operation_available(&store, &intent.job_id, &head, "receipt").unwrap());
    }

    #[test]
    fn stake_wait_keeps_frozen_admission_queued_but_allows_api_collection() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("journal.db")).unwrap();
        let node_key = "ff".repeat(32);
        let older = "bb".repeat(32);
        let younger = "aa".repeat(32);
        store
            .freeze(
                &older,
                &node_key,
                &json!({
                    "manifest_hash":"cc".repeat(32), "query_at":1, "collected_at":1,
                    "selected_source_index":0, "selected_value":"1"
                }),
            )
            .unwrap();
        let row = |id: String, first_seen_ms| DueJob {
            id,
            phase: 1,
            head: format!("{}:0", "dd".repeat(32)),
            query_at: 1,
            first_seen_ms,
        };
        let mut registry = Registry::new(3);
        let now = Instant::now();
        assert!(
            offer_due_job(
                &mut registry,
                &store,
                &node_key,
                &row(older.clone(), 10),
                1,
                now
            )
            .unwrap()
        );
        assert!(
            offer_due_job(
                &mut registry,
                &store,
                &node_key,
                &row(younger.clone(), 20),
                1,
                now
            )
            .unwrap()
        );
        assert_eq!(registry.dispatch_without_stake(now).unwrap().id, younger);
        assert_eq!(registry.dispatch_without_stake(now), None);
        assert_eq!(registry.dispatch(now).unwrap().id, older);
    }

    #[test]
    fn expected_projection_and_own_acceptance_races_are_not_errors() {
        assert!(is_expected_due_page_race(&anyhow::Error::new(
            crate::indexer::IndexerProjectionChanged
        )));
        assert!(!is_expected_due_page_race(&anyhow::anyhow!(
            "Indexer jobs changed during pagination"
        )));
        assert!(is_expected_conflict_scan_race(&anyhow::Error::new(
            crate::recovery::OwnTransactionAccepted
        )));
        assert!(!is_expected_conflict_scan_race(&anyhow::anyhow!(
            "own transaction is accepted; conflict proof unavailable"
        )));
    }

    #[test]
    fn stale_head_is_discarded_only_after_indexer_head_changed() {
        let stale = anyhow::Error::new(crate::chain::JobHeadNotLive);
        assert!(is_stale_preparation(&stale, false));
        assert!(!is_stale_preparation(&stale, true));
        assert!(!is_stale_preparation(&anyhow::anyhow!("RPC failed"), false));
    }

    #[test]
    fn own_accepted_conflict_only_warns_after_sustained_unresolved_status() {
        let mut last = BTreeMap::new();
        let now = Instant::now();
        assert!(!own_accepted_conflict_warning_due(&mut last, "tx", now));
        assert!(!own_accepted_conflict_warning_due(
            &mut last,
            "tx",
            now + Duration::from_secs(59)
        ));
        assert!(own_accepted_conflict_warning_due(
            &mut last,
            "tx",
            now + Duration::from_secs(60)
        ));
        assert!(!own_accepted_conflict_warning_due(
            &mut last,
            "tx",
            now + Duration::from_secs(61)
        ));
        for i in 0..1024 {
            own_accepted_conflict_warning_due(&mut last, &format!("tx{i}"), now);
        }
        assert!(last.len() <= 1024);
    }

    #[test]
    fn own_accepted_conflict_warning_tracking_drops_resolved_intents() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("journal.db")).unwrap();
        let txid = "11".repeat(32);
        let intent = PreparedIntent {
            txid: txid.clone(),
            job_id: "job".into(),
            operation: "receipt".into(),
            head_outpoint: "head".into(),
            pre_submit_anchor: "aa".repeat(32),
            node_key: "bb".repeat(32),
            admission_previous_pool_sompi: None,
            unsigned_transaction: json!({}),
        };
        store.reserve_intent(&intent, &["input".into()]).unwrap();
        store.mark_send_started(&txid).unwrap();
        let mut tracked = BTreeMap::from([(txid.clone(), Instant::now())]);
        retain_pending_conflict_warnings(&store, &mut tracked).unwrap();
        assert!(tracked.contains_key(&txid));
        store
            .confirm(
                &txid,
                &AcceptedProof {
                    accepting_block: "cc".repeat(32),
                    acceptance_daa_score: 10,
                    reward_sompi: 0,
                },
            )
            .unwrap();
        retain_pending_conflict_warnings(&store, &mut tracked).unwrap();
        assert!(tracked.is_empty());
    }

    struct ContinuallyMovingTipRpc {
        reads: std::sync::atomic::AtomicUsize,
    }

    impl Rpc for ContinuallyMovingTipRpc {
        fn call(&self, method: &str, _: &Value) -> Result<Value> {
            match method {
                "getInfo" => Ok(json!({"isSynced":true,"isUtxoIndexed":true})),
                "getBlockDagInfo" => Ok(json!({"networkName":"kaspa-mainnet"})),
                "getSelectedTipHash" => {
                    let n = self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    Ok(
                        json!({"selectedTipHash":if n % 2 == 0 {"bb".repeat(32)} else {"cc".repeat(32)}}),
                    )
                }
                "getVirtualChainFromBlock" => Ok(json!({
                    "removedChainBlockHashes":[],"addedChainBlockHashes":[]
                })),
                _ => anyhow::bail!("unexpected RPC method"),
            }
        }
    }

    #[test]
    fn moving_selected_tip_defers_new_job_work_without_reporting_rpc_failure() {
        let chain = ChainVerifier::new(Arc::new(ContinuallyMovingTipRpc {
            reads: std::sync::atomic::AtomicUsize::new(0),
        }));
        assert_eq!(
            indexer_cursor_gate(&chain, &"aa".repeat(32), Progress::Idle).unwrap(),
            Some(Progress::IndexerCatchingUp)
        );
    }

    #[test]
    fn moving_tip_during_recovery_defers_without_main_error() {
        let chain = ChainVerifier::new(Arc::new(ContinuallyMovingTipRpc {
            reads: std::sync::atomic::AtomicUsize::new(0),
        }));
        assert!(
            selected_chain_page_or_defer(&chain, &"aa".repeat(32))
                .unwrap()
                .is_none()
        );
    }

    struct IndexerCursorRpc {
        removed: bool,
        rpc_error: bool,
    }

    impl Rpc for IndexerCursorRpc {
        fn call(&self, method: &str, _: &Value) -> Result<Value> {
            match method {
                "getInfo" => Ok(json!({"isSynced":true,"isUtxoIndexed":true})),
                "getBlockDagInfo" => Ok(json!({"networkName":"kaspa-mainnet"})),
                "getSelectedTipHash" => Ok(json!({"selectedTipHash":"bb".repeat(32)})),
                "getVirtualChainFromBlock" if self.rpc_error => anyhow::bail!("RPC unavailable"),
                "getVirtualChainFromBlock" => Ok(json!({
                    "removedChainBlockHashes":if self.removed {vec!["aa".repeat(32)]} else {vec![]},
                    "addedChainBlockHashes":["bb".repeat(32)]
                })),
                _ => anyhow::bail!("unexpected RPC method"),
            }
        }
    }

    #[test]
    fn off_chain_indexer_cursor_waits_but_rpc_failure_remains_an_error() {
        let cursor = "aa".repeat(32);
        for (removed, rpc_error, progress, expected) in [
            (
                true,
                false,
                Progress::Idle,
                Some(Some(Progress::IndexerCatchingUp)),
            ),
            (
                true,
                false,
                Progress::Reconciled("tx".into()),
                Some(Some(Progress::Reconciled("tx".into()))),
            ),
            (false, false, Progress::Idle, Some(None)),
            (false, true, Progress::Idle, None),
        ] {
            let chain = ChainVerifier::new(Arc::new(IndexerCursorRpc { removed, rpc_error }));
            assert_eq!(
                indexer_cursor_gate(&chain, &cursor, progress).ok(),
                expected
            );
        }
    }

    #[test]
    fn selected_old_head_allows_only_a_new_head_into_job_queue() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("journal.db")).unwrap();
        let old_head = format!("{}:0", "aa".repeat(32));
        let new_head = format!("{}:1", "bb".repeat(32));
        let txid = "11".repeat(32);
        let intent = PreparedIntent {
            txid: txid.clone(),
            job_id: "job".into(),
            operation: "activate".into(),
            head_outpoint: old_head.clone(),
            pre_submit_anchor: "cc".repeat(32),
            node_key: "dd".repeat(32),
            admission_previous_pool_sompi: None,
            unsigned_transaction: json!({}),
        };
        assert!(store.reserve_intent(&intent, &[old_head.clone()]).unwrap());
        store.mark_send_started(&txid).unwrap();
        let (blocked, _) = store.pending_summary().unwrap();
        assert!(!head_available(&store, &blocked, "job", &new_head).unwrap());
        store
            .mark_selected_conflict(
                &txid,
                &crate::recovery::SelectedConflict {
                    spender_txid: "22".repeat(32),
                    spent_outpoint: old_head.clone(),
                    accepting_block: "ee".repeat(32),
                    acceptance_blue_score: 100,
                    checked_blue_score: 111,
                },
            )
            .unwrap();
        let (blocked, _) = store.pending_summary().unwrap();
        assert!(!head_available(&store, &blocked, "job", &old_head).unwrap());
        assert!(head_available(&store, &blocked, "job", &new_head).unwrap());
    }
    struct Chain;
    impl Rpc for Chain {
        fn call(&self, method: &str, params: &Value) -> Result<Value> {
            match method {
                "getVirtualChainFromBlock" if params["includeAcceptedTransactionIds"] == true => {
                    Ok(
                        json!({"removedChainBlockHashes":[],"addedChainBlockHashes":["cc".repeat(32)],"acceptedTransactionIds":[{"acceptingBlockHash":"cc".repeat(32),"acceptedTransactionIds":["11".repeat(32)]}]}),
                    )
                }
                "getVirtualChainFromBlock" => {
                    Ok(json!({"removedChainBlockHashes":[],"addedChainBlockHashes":[]}))
                }
                "getBlock" => Ok(
                    json!({"block":{"header":{"daaScore":"42"},"verboseData":{"selectedParentHash":"dd".repeat(32)}}}),
                ),
                _ => anyhow::bail!("unexpected RPC"),
            }
        }
    }
    #[test]
    fn signer_proof_confirms_durable_intent_without_anchor_scan() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(&dir.path().join("journal.db")).unwrap();
        let txid = "11".repeat(32);
        let intent = PreparedIntent {
            txid: txid.clone(),
            job_id: "job".into(),
            operation: "receipt".into(),
            head_outpoint: "head".into(),
            pre_submit_anchor: "aa".repeat(32),
            node_key: "bb".repeat(32),
            admission_previous_pool_sompi: None,
            unsigned_transaction: json!({}),
        };
        assert!(store.reserve_intent(&intent, &["input".into()]).unwrap());
        store.mark_send_started(&txid).unwrap();
        let reply = SignerResponse::Accepted(crate::signer_ipc::AcceptedProof {
            txid: txid.clone(),
            accepting_block: "cc".repeat(32),
            fee_sompi: 1,
        });
        let signer_proof = accepted_signer_reply(reply, &txid, 1).unwrap();
        let proof = verify_signer_acceptance(&Chain, &txid, &signer_proof).unwrap();
        confirm_verified(&mut store, &txid, "receipt", proof).unwrap();
        assert_eq!(store.confirmed_page(None, 1).unwrap()[0].intent.txid, txid);
        assert!(store.mark_send_started(&txid).is_err());
    }
}

#[cfg(test)]
#[path = "signer_race_tests.rs"]
mod signer_race_tests;

#[cfg(test)]
#[path = "cursor_retry_tests.rs"]
mod cursor_retry_tests;

#[path = "successor.rs"]
mod successor;
