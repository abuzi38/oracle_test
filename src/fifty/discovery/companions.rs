use super::*;

impl FiftyAdapter {
    pub fn discover_job_companions(
        &self,
        job: &ChainCell,
        tx: &Transaction,
        daa: u64,
    ) -> Result<(ChainCell, ChainCell)> {
        let view = self.validate_job(job)?;
        ensure!(view.phase < 3, "closed job has no pledge");
        ensure!(
            job.outpoint.transaction_id == tx.id() && job.utxo.block_daa_score == daa,
            "job companion acceptance snapshot differs"
        );
        let ps = pledge_state(job, view.phase)?;
        let pledge = ChainCell::from_tx(tx, 1, daa, PLEDGE, ps)?;
        self.validate_cell(&pledge)?;
        if view.phase > 0 {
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
        self.validate_cell(&token)?;
        self.validate_job_companions(job, &pledge, &token)?;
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
