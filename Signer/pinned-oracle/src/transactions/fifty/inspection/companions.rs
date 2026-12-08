//! Pinned companion programs and funds; no chain acceptance assertions.
use super::super::{
    ChainCell, FiftyAdapter, KAS, PLEDGE, PLEDGE_ATOMS, State, TEMPLATE, TOKEN, TOKEN_ACTOR, bytes,
    int, token_state,
};
use anyhow::{Result, ensure};
use argent_runtime::state;
use kaspa_consensus_core::tx::Transaction;

pub(crate) fn reconstruct_companion_cells(
    adapter: &FiftyAdapter,
    job: &ChainCell,
    tx: &Transaction,
    daa: u64,
    phase: u8,
) -> Result<(ChainCell, ChainCell)> {
    let ps = pledge_state(job, phase)?;
    let pledge = ChainCell::from_tx(tx, 1, daa, PLEDGE, ps)?;
    adapter.validate_cell(&pledge)?;
    if phase > 0 {
        ensure!(
            bytes(&job.state, "data")?[49..81] == pledge.id()?.as_bytes(),
            "pledge binding"
        );
    }
    let ts = token_state(
        PLEDGE_ATOMS,
        pledge.utxo.script_public_key.script()[2..34].to_vec(),
        3,
    );
    let token = ChainCell::from_tx(tx, 2, daa, TOKEN_ACTOR, ts)?;
    adapter.validate_cell(&token)?;
    adapter.validate_job_companions(job, &pledge, &token)?;
    Ok((pledge, token))
}
impl FiftyAdapter {
    /// Check the exact sibling funds and pinned programs before preparing a spend.
    pub fn validate_job_companions(
        &self,
        job: &ChainCell,
        pledge: &ChainCell,
        token: &ChainCell,
    ) -> Result<()> {
        let view = self.validate_job(job)?;
        ensure!(view.phase < 3, "closed job has no pledge");
        ensure!(
            pledge.actor == PLEDGE && token.actor == TOKEN_ACTOR,
            "job companion actors"
        );
        ensure!(
            pledge.utxo.amount == KAS,
            "pledge must carry exactly one KAS"
        );
        ensure!(
            pledge.outpoint.index == 1
                && token.outpoint.index == 2
                && pledge.outpoint.transaction_id == token.outpoint.transaction_id
                && pledge.utxo.block_daa_score == token.utxo.block_daa_score
                && !pledge.utxo.is_coinbase
                && !token.utxo.is_coinbase,
            "pledge/token sibling identity differs"
        );
        if view.phase == 0 {
            ensure!(
                job.outpoint.index == 0
                    && job.outpoint.transaction_id == pledge.outpoint.transaction_id
                    && job.utxo.block_daa_score == pledge.utxo.block_daa_score,
                "job genesis sibling identity differs"
            );
        } else {
            ensure!(
                bytes(&job.state, "data")?[49..81] == pledge.id()?.as_bytes(),
                "pledge binding"
            );
        }
        let builder = self.builder()?;
        let expected = builder.genesis_output(PLEDGE, pledge_state(job, view.phase)?, KAS)?;
        ensure!(
            expected.script_public_key == pledge.utxo.script_public_key,
            "pledge authority/state differs"
        );
        self.validate_cell(pledge)?;
        let expected_tokens = token_state(
            PLEDGE_ATOMS,
            pledge.utxo.script_public_key.script()[2..34].to_vec(),
            3,
        );
        let expected = builder.genesis_output(TOKEN_ACTOR, expected_tokens, token.utxo.amount)?;
        ensure!(
            expected.script_public_key == token.utxo.script_public_key
                && token.id()?.to_string() == TOKEN,
            "pledge token amount/owner/lineage differs"
        );
        self.validate_cell(token)?;
        Ok(())
    }
}

fn pledge_state(job: &ChainCell, phase: u8) -> Result<State> {
    let bound_job = if phase == 0 {
        vec![0; 32]
    } else {
        job.id()?.as_bytes().to_vec()
    };
    Ok(state! {
        authorityKind: int(&job.state, "authorityKind")?,
        walletOwner: bytes(&job.state, "walletOwner")?.to_vec(),
        callerId: bytes(&job.state, "callerId")?.to_vec(),
        tokenId: hex::decode(TOKEN)?,
        tokenTemplateHash: hex::decode(TEMPLATE)?,
        tokenPrefixLen: 1i64,
        tokenSuffixLen: 3885i64,
        tokenExtension: vec![0;32],
        tokenDecimals: 8i64,
        boundJobId: bound_job
    })
}
