//! Fair per-job dispatch, one in-flight owner per round, and bounded result handoff.
use super::*;
impl Daemon {
    fn active_rounds(&self) -> usize {
        self.collections.len()
    }
    pub(super) fn schedule(&mut self, time: u64) -> Result<()> {
        self.attempted.retain(|_, expiry| *expiry > time);
        if !self.discovery_healthy
            || !self.publication.paid_ready()
            || !self.broadcast_allowed
            || self.active_rounds() >= self.config.workers
        {
            return Ok(());
        }
        let mut jobs = self.store.jobs()?;
        jobs.sort_by(|a, b| a["job_id"].as_str().cmp(&b["job_id"].as_str()));
        if let Some(last) = &self.last_job {
            let position = jobs
                .iter()
                .position(|r| r["job_id"].as_str().is_some_and(|id| id > last.as_str()))
                .unwrap_or(0);
            jobs.rotate_left(position);
        }
        for record in jobs {
            // A reorganization preserves the immutable job/report identity but
            // clears its acceptance origin. Neither that quarantine nor a
            // legacy row without a proved origin authorizes fresh API work.
            if record["discovered_anchor"].as_str().is_none() {
                continue;
            }
            if !self.publication.paid_ready() || !self.broadcast_allowed {
                continue;
            }
            if self.active_rounds() >= self.config.workers {
                break;
            }
            for index in due_rounds(&record["manifest"], time as i64)? {
                let key = (text(&record["job_id"])?.to_owned(), index as u64);
                if self.collections.contains_key(&key)
                    || self.attempted.contains_key(&key)
                    || self.store.get_report(&key.0, index)?.is_some()
                    || self.store.collected_round(&key.0, index)?.is_some()
                {
                    continue;
                }
                self.store.check_report_capacity()?;
                let worker = self.worker.clone();
                let manifest = record["manifest"].clone();
                let cancellation = Cancellation::default();
                let token = cancellation.clone();
                let round = index as u64;
                let sender = self.publication.sender();
                let original = record.clone();
                let task_key = key.clone();
                let handle = thread::Builder::new()
                    .name("oracle-collection".into())
                    .spawn(move || {
                        let value = worker.collect_cancellable(&manifest, round, None, &token)?;
                        sender.prepare(PublicationTask {
                            key: task_key,
                            record: original,
                            value,
                            cancellation: token,
                        })?;
                        Ok(Value::Null)
                    })?;
                let t = &record["manifest"]["time"];
                let expiry = uint(&t["start"])?
                    .checked_add(
                        round
                            .checked_mul(uint(&t["step"])?)
                            .context("round overflow")?,
                    )
                    .and_then(|target| {
                        target.checked_add(
                            t["window"]
                                .as_u64()
                                .unwrap_or(uint(&t["step"]).unwrap_or(0).min(60)),
                        )
                    })
                    .context("collection window overflow")?;
                self.last_job = Some(key.0.clone());
                self.attempted.insert(key.clone(), expiry);
                self.collections.insert(
                    key,
                    Collection {
                        handle: Some(handle),
                        cancellation,
                    },
                );
                // Offer each job one slot before returning to earlier jobs.
                break;
            }
        }
        Ok(())
    }
    pub(super) fn finish_collections(&mut self) -> Result<()> {
        let finished: Vec<_> = self
            .collections
            .iter()
            .filter(|(_, c)| c.handle.as_ref().is_some_and(|h| h.is_finished()))
            .map(|(k, _)| k.clone())
            .collect();
        for key in finished {
            let c = self
                .collections
                .get_mut(&key)
                .context("collection owner missing")?;
            let handle = c.handle.take().context("collection handle missing")?;
            if !matches!(handle.join(), Ok(Ok(_))) {
                self.collections.remove(&key);
                crate::logging::event("round_collection_failed_or_expired");
            }
            // Successful handles have transferred to the publisher. Retain their
            // key until its durable preparation/submission attempt acknowledges.
        }
        for key in self.publication.completed() {
            self.collections.remove(&key);
        }
        Ok(())
    }
}
