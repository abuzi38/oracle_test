//! Native accepted companion group proof, after exact pinned cell reconstruction.
use crate::transactions::fifty::{ChainCell, FiftyAdapter, reconstruct_companion_cells};
use anyhow::{Context, Result, ensure};
use kaspa_consensus_core::tx::Transaction;

pub(crate) fn discover_job_companions(
    adapter: &FiftyAdapter,
    job: &ChainCell,
    tx: &Transaction,
    daa: u64,
) -> Result<(ChainCell, ChainCell)> {
    let view = adapter.validate_job(job)?;
    ensure!(view.phase < 3, "closed job has no pledge");
    ensure!(
        job.outpoint.transaction_id == tx.id() && job.utxo.block_daa_score == daa,
        "job companion acceptance snapshot differs"
    );
    let (pledge, token) = reconstruct_companion_cells(adapter, job, tx, daa, view.phase)?;
    if view.phase == 0 {
        // Prove the actual native genesis group, including additional
        // grouped outputs permitted by consensus. A script match alone
        // does not establish a genuine covenant origin.
        let binding = tx.outputs[1].covenant.context("pledge covenant missing")?;
        let author = tx
            .inputs
            .get(binding.authorizing_input as usize)
            .context("pledge authorizing input missing")?;
        let mut group = vec![];
        for (index, output) in tx.outputs.iter().enumerate() {
            if let Some(member) = output.covenant
                && member.covenant_id == binding.covenant_id
            {
                ensure!(
                    member.authorizing_input == binding.authorizing_input,
                    "pledge genesis authorizing inputs differ"
                );
                let mut output = output.clone();
                output.covenant = None;
                group.push((index as u32, output));
            }
        }
        let expected = kaspa_consensus_core::hashing::covenant_id::covenant_id(
            author.previous_outpoint,
            group.iter().map(|(index, output)| (*index, output)),
        );
        ensure!(expected == pledge.id()?, "pledge genesis origin mismatch");
    }
    Ok((pledge, token))
}
