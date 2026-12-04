//! Collection threads never sign or own financial inputs. The executor freezes
//! their results before it prepares any shared-stake transaction.
use super::*;
use std::{collections::BTreeMap, sync::mpsc};

struct ActiveCollection {
    handle: JoinHandle<()>,
    cancellation: Cancellation,
}
pub(in crate::daemon::fifty) struct Collections {
    maximum: usize,
    cancellations: Option<Arc<std::sync::Mutex<BTreeMap<String, Cancellation>>>>,
    wake: Option<Wake>,
    sender: mpsc::SyncSender<(String, Result<Value>)>,
    receiver: mpsc::Receiver<(String, Result<Value>)>,
    active: BTreeMap<String, ActiveCollection>,
    completed: BTreeMap<String, Result<Value>>,
}
impl Collections {
    pub(in crate::daemon::fifty) fn new(maximum: usize) -> Self {
        let (sender, receiver) = mpsc::sync_channel(maximum);
        Self {
            maximum,
            cancellations: None,
            wake: None,
            sender,
            receiver,
            active: BTreeMap::new(),
            completed: BTreeMap::new(),
        }
    }
    pub(in crate::daemon::fifty) fn set_wake(&mut self, wake: Wake) {
        self.wake = Some(wake);
    }
    pub(in crate::daemon::fifty) fn set_cancellations(
        &mut self,
        cancellations: Arc<std::sync::Mutex<BTreeMap<String, Cancellation>>>,
    ) {
        self.cancellations = Some(cancellations);
    }
    pub(super) fn busy(&self) -> bool {
        !self.active.is_empty() || !self.completed.is_empty()
    }
    fn contains(&self, id: &str) -> bool {
        self.active.contains_key(id) || self.completed.contains_key(id)
    }
    pub(super) fn start(
        &mut self,
        id: &str,
        manifest: &Value,
        http: &HttpWorker,
        cancellation: &Cancellation,
        execution_state: impl FnOnce() -> Result<&'static str>,
    ) -> Result<bool> {
        if self.contains(id) || self.active.len() + self.completed.len() >= self.maximum {
            return Ok(false);
        }
        let id = id.to_owned();
        let manifest = manifest.clone();
        let http = http.clone();
        let cancellation = cancellation.child();
        let task_cancellation = cancellation.clone();
        let sender = self.sender.clone();
        let wake = self.wake.clone();
        let key = id.clone();
        if let Some(registry) = &self.cancellations {
            registry
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .insert(key.clone(), cancellation.clone());
        }
        // A close can commit after the caller's check but before registration.
        // Recheck here; any later close sees this child's registered token.
        match execution_state() {
            Ok("closed" | "missing") => {
                self.unregister(&key);
                return Ok(false);
            }
            Err(error) => {
                self.unregister(&key);
                return Err(error);
            }
            _ => {}
        }
        let spawned = thread::Builder::new()
            .name("oracle-collection".into())
            .spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    http.collect_fifty(&manifest, Some(now()), &task_cancellation)
                }))
                .unwrap_or_else(|_| Err(anyhow::anyhow!("collection worker panicked")));
                if sender.send((id, result)).is_ok()
                    && let Some(wake) = wake
                {
                    wake.pulse();
                }
            });
        let handle = match spawned {
            Ok(handle) => handle,
            Err(error) => {
                if let Some(registry) = &self.cancellations {
                    registry
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .remove(&key);
                }
                return Err(error.into());
            }
        };
        self.active.insert(
            key,
            ActiveCollection {
                handle,
                cancellation,
            },
        );
        Ok(true)
    }
    fn unregister(&self, id: &str) {
        if let Some(registry) = &self.cancellations {
            registry
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .remove(id);
        }
    }
    fn cancel_inactive(&self, store: &Store) -> Result<()> {
        for (id, task) in &self.active {
            if matches!(store.fifty_job_execution_state(id)?, "closed" | "missing") {
                task.cancellation.cancel();
            }
        }
        Ok(())
    }
    fn poll(&mut self) {
        while let Ok((id, result)) = self.receiver.try_recv() {
            if let Some(active) = self.active.remove(&id) {
                let _ = active.handle.join();
                if let Some(registry) = &self.cancellations {
                    registry
                        .lock()
                        .unwrap_or_else(|p| p.into_inner())
                        .remove(&id);
                }
                if active.cancellation.is_cancelled() {
                    continue;
                }
            }
            self.completed.insert(id, result);
        }
    }
}
impl Executor {
    pub(in crate::daemon::fifty) fn collections_busy(&self) -> bool {
        self.collections.busy()
    }
    pub(in crate::daemon::fifty) fn collections_commit_pending(&self) -> bool {
        !self.collections.completed.is_empty()
    }
    pub(in crate::daemon::fifty) fn flush_collections(&mut self) -> Result<()> {
        self.collections.cancel_inactive(&self.store)?;
        self.collections.poll();
        let ids: Vec<_> = self.collections.completed.keys().cloned().collect();
        let mut failure = None;
        for id in ids {
            let commit = (|| -> Result<()> {
                if self.token.is_cancelled() {
                    return Ok(());
                }
                // Closure or disappearance ends this collection. SQL failures
                // still propagate and retain the result for a bounded retry.
                match self.store.fifty_job_execution_state(&id)? {
                    "closed" | "missing" => return Ok(()),
                    "ready" | "unknown" => {}
                    _ => anyhow::bail!("Fifty collection head is unresolved"),
                }
                if self
                    .store
                    .fifty_job_rejection(&id, &self.identity.node_key)?
                    .is_some()
                {
                    return Ok(());
                }
                match &self.collections.completed[&id] {
                    Ok(observation) => {
                        self.store.save_fifty_observation(
                            &id,
                            &self.identity.node_key,
                            observation,
                        )?;
                    }
                    Err(error) if error.is::<crate::http::NoValidNumericSources>() => {
                        self.store.reject_fifty_job(
                            &id,
                            &self.identity.node_key,
                            "no_valid_numeric_sources",
                        )?;
                    }
                    Err(error) => {
                        self.cooldown.insert(
                            format!("collection:{id}"),
                            Instant::now()
                                + Duration::from_secs(self.config.poll_seconds.clamp(5, 60)),
                        );
                        crate::logging::event(&format!(
                            "collection_infrastructure_deferred {}",
                            crate::logging::discovery_failure(error)
                        ));
                    }
                }
                Ok(())
            })();
            match commit {
                Ok(()) => {
                    self.collections.completed.remove(&id);
                }
                Err(error) => {
                    failure = Some(error);
                }
            }
        }
        if let Some(error) = failure {
            return Err(error);
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "collection_tests.rs"]
mod tests;
