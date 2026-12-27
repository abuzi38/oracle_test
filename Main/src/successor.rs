//! One optional read-only admission preview. The normal dispatch path owns
//! the decision to use it and still performs all durable submission checks.
use super::*;
use crate::{
    recovery::{CONFLICT_CONFIRMATIONS, SelectedConflict},
    store::{FrozenObservation, PendingDetail},
};

struct Candidate {
    key: JobKey,
    previous: String,
    spent: String,
    frozen: FrozenObservation,
    started: Instant,
    proven: bool,
}

impl Candidate {
    fn observe(&mut self, txid: &str, proof: &SelectedConflict) {
        if self.previous == txid
            && self.spent == proof.spent_outpoint
            && self.key.head == format!("{}:2", proof.spender_txid)
            && proof
                .checked_blue_score
                .saturating_sub(proof.acceptance_blue_score)
                > CONFLICT_CONFIRMATIONS
        {
            self.proven = true;
        }
    }

    fn matches(&self, key: &JobKey, frozen: &FrozenObservation, now: Instant) -> bool {
        self.proven
            && &self.key == key
            && &self.frozen == frozen
            && now.duration_since(self.started) < Duration::from_secs(5)
    }
}

fn predecessor<'a>(entries: &'a [PendingDetail], head: &str) -> Option<&'a PendingDetail> {
    let mut unresolved = entries.iter().filter(|e| !e.selected_conflict_observed);
    let entry = unresolved.next()?;
    let successor = head.strip_suffix(":2")?;
    (unresolved.next().is_none()
        && entry.status == "send_started"
        && entry.operation == "admit"
        && head != entry.head_outpoint
        && successor != entry.txid)
        .then_some(entry)
}

pub(super) struct Preview {
    lane: Lane<Option<PreparedWork>>,
    candidate: Option<Candidate>,
    ready: Option<PreparedWork>,
}

impl Preview {
    pub(super) fn new() -> Self {
        Self {
            lane: Lane::new_notifying(1),
            candidate: None,
            ready: None,
        }
    }

    pub(super) fn clear(&mut self) {
        self.candidate = None;
        self.ready = None;
    }

    pub(super) fn discard(&mut self, txid: &str) {
        if self.candidate.as_ref().is_some_and(|c| c.previous == txid) {
            self.clear();
        }
    }

    pub(super) fn observe(&mut self, txid: &str, proof: &SelectedConflict) {
        if let Some(c) = self.candidate.as_mut() {
            c.observe(txid, proof);
        }
    }

    fn poll(&mut self) {
        for (_, work) in self.lane.poll() {
            if let Some(c) = &self.candidate {
                self.ready = work.filter(|w| {
                    w.action == Action::Admit
                        && w.job_id == c.key.id
                        && w.head_outpoint == c.key.head
                });
                stage(
                    &c.key.id,
                    if self.ready.is_some() {
                        "preview_ready"
                    } else {
                        "preview_miss"
                    },
                    Some(&c.previous),
                );
            }
        }
        if !self.lane.take_disconnected().is_empty() {
            self.clear();
        }
    }

    pub(super) fn take(
        &mut self,
        key: &JobKey,
        frozen: &FrozenObservation,
    ) -> Option<PreparedWork> {
        self.poll();
        if self.candidate.as_ref()?.key.id != key.id {
            return None;
        }
        let candidate = self.candidate.take()?;
        let work = self.ready.take()?;
        candidate
            .matches(key, frozen, Instant::now())
            .then_some(work)
    }
}

impl Worker {
    pub(super) fn preview_successor(
        &mut self,
        row: &DueJob,
        version: &ProjectionVersion,
    ) -> Result<()> {
        if row.phase != 1 {
            return Ok(());
        }
        self.preview.poll();
        if !self.preview.lane.has_capacity() {
            return Ok(());
        }
        let key = JobKey {
            id: row.id.clone(),
            head: row.head.clone(),
            generation: self.reorg_generation,
        };
        if self
            .preview
            .candidate
            .as_ref()
            .is_some_and(|c| c.key == key)
        {
            return Ok(());
        }
        let entries = self.store.pending_detail(&row.id)?;
        let Some(old) = predecessor(&entries, &row.head) else {
            return Ok(());
        };
        if self.store.has_confirmed_admit(&row.id)?
            || !self.store.has_confirmed_receipt(&row.id)?
            || self.store.has_attempt_for_head(&row.id, &row.head)?
        {
            return Ok(());
        }
        let Some(frozen) = self.store.frozen(&row.id, &self.config.node_key)? else {
            return Ok(());
        };
        let Some(record) = self.indexer.read_job(&row.id, &row.head, version)? else {
            return Ok(());
        };
        if record.phase != 1 {
            return Ok(());
        }
        let reserved = self.store.reserved_outpoints()?;
        let config = self.config.clone();
        let rpc = self.preview_rpc.preview();
        let candidate = Candidate {
            key,
            previous: old.txid.clone(),
            spent: old.head_outpoint.clone(),
            frozen: frozen.clone(),
            started: Instant::now(),
            proven: false,
        };
        let txid = old.txid.clone();
        let id = row.id.clone();
        if self.preview.lane.start(row.id.clone(), move || {
            let start=Instant::now();
            let result=(|| -> Result<Option<PreparedWork>> {
            let state = rpc.call("getBlockDagInfo", &json!({}))?;
            let daa = decimal(&state["virtualDaaScore"])?;
            let median = decimal(&state["pastMedianTime"])?;
            preparation::prepare(&config, rpc, record, frozen, daa, median, reserved)
            })();
            let reason=match &result {
                Ok(Some(work)) if work.action==Action::Admit=>"ready",
                Ok(Some(_))=>"not_admit",
                Ok(None)=>"ineligible",
                Err(e) if e.is::<crate::chain::JobHeadNotLive>()=>"head_changed",
                Err(e) if e.chain().any(|cause|cause.to_string()=="no spare preview capacity")=>"capacity",
                Err(e) if e.chain().any(|cause|cause.to_string()=="insufficient unreserved KAS funding")=>"funding",
                Err(_)=>"preparation_error"
            };
            eprintln!("{}",json!({"event":"oracle_main_preview_result","job_id":id,"txid":txid,"reason":reason,"elapsed_ms":start.elapsed().as_millis()}));
            result.ok().flatten()
        }) {
            self.preview.ready = None;
            self.preview.candidate = Some(candidate);
            stage(&row.id, "preview_started", Some(&old.txid));
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "successor_tests.rs"]
mod tests;
