//! Existing library discovery methods forward to the canonical Kaspa implementation.
use super::{ChainCell, FiftyAdapter, Origin};
use anyhow::Result;
use kaspa_consensus_core::tx::Transaction;
impl FiftyAdapter {
    pub fn discover_jobs(
        &self,
        manifest: &serde_json::Value,
        tx: &Transaction,
        daa: u64,
    ) -> Result<Vec<(ChainCell, Origin)>> {
        crate::kaspa::fifty_discovery::discover_jobs(self, manifest, tx, daa)
    }
    pub fn derive_job_successor(
        &self,
        previous: &ChainCell,
        tx: &Transaction,
        daa: u64,
    ) -> Result<Option<ChainCell>> {
        crate::kaspa::fifty_discovery::derive_job_successor(self, previous, tx, daa)
    }
    pub fn discover_job_companions(
        &self,
        job: &ChainCell,
        tx: &Transaction,
        daa: u64,
    ) -> Result<(ChainCell, ChainCell)> {
        crate::kaspa::fifty_discovery::discover_job_companions(self, job, tx, daa)
    }
}
