//! Read-only collection begins from accepted due jobs independently of signing.
use super::*;
impl Executor {
    pub(super) fn start_due_collections(&mut self, jobs: &[Value]) -> Result<()> {
        for row in jobs {
            if self.token.is_cancelled() {
                break;
            }
            let id = text(&row["job_id"])?;
            // Share the bounded keyset traversal with transaction preparation.
            // A page waiting for finality must not hide later due API jobs.
            self.after = Some(id.to_owned());
            if !crate::fifty_manifest::is_supported(&row["record"]["manifest"]["profile"])
                || self.store.fifty_job_execution_state(id)? != "ready"
                || self
                    .store
                    .fifty_job_rejection(id, &self.identity.node_key)?
                    .is_some()
                || self
                    .store
                    .fifty_observation(id, &self.identity.node_key)?
                    .is_some()
                || self.cooldown.contains_key(&format!("collection:{id}"))
            {
                continue;
            }
            let record = &row["record"];
            let manifest = &record["manifest"];
            if now() < uint(&manifest["query_at"])? {
                continue;
            }
            let job: ChainCell = serde_json::from_value(record["job"].clone())?;
            let adapter = crate::fifty::adapter_for_cell(&job)?;
            let view = adapter.validate_job(&job)?;
            validate_job_manifest(&adapter, &job, &view, manifest)?;
            if !matches!(view.phase, 0 | 1)
                || view
                    .records
                    .iter()
                    .any(|r| hex::encode(&r[..32]) == self.identity.node_key)
            {
                continue;
            }
            self.ensure_current(row)?;
            self.collections
                .start(id, manifest, &self.http, &self.token, || {
                    self.store.fifty_job_execution_state(id)
                })?;
        }
        Ok(())
    }
}
