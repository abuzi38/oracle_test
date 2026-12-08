//! Pure pinned genesis identity verification.
use super::super::{ArtifactValue, ChainCell, FiftyAdapter, JOB, KAS, Origin, initial_data};
use anyhow::{Result, ensure};
impl FiftyAdapter {
    pub fn validate_job_origin(&self, job: &ChainCell, origin: &Origin) -> Result<()> {
        self.validate_job(job)?;
        let mut initial = job.state.clone();
        initial.insert("data".into(), ArtifactValue::Bytes(initial_data()));
        let output = self.builder()?.genesis_output(JOB, initial, 101 * KAS)?;
        let expected = kaspa_consensus_core::hashing::covenant_id::covenant_id(
            *origin,
            std::iter::once((0, &output)),
        );
        ensure!(expected == job.id()?, "job genesis origin mismatch");
        Ok(())
    }
}
