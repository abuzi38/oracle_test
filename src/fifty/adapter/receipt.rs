use super::*;

impl FiftyAdapter {
    pub fn prepare_receipt(&self, r: &ReceiptRequest) -> Result<PreparedTransaction> {
        self.validate_job_origin(&r.job, &r.job_origin)?;
        let view = self.validate_job(&r.job)?;
        ensure!(view.phase == 1, "job not accepting");
        validate_decimal(&r.value)?;
        self.validate_cell(&r.stake)?;
        self.validate_cell(&r.token)?;
        validate_stake_token(&r.stake, &r.token)?;
        ensure!(!boolean(&r.stake.state, "receipt")?, "stake gate required");
        let node = bytes(&r.stake.state, "nodeKey")?;
        ensure!(
            bytes(&r.stake.state, "network")? == view.network,
            "stake network"
        );
        let stored = positive(bytes(&r.stake.state, "birthDaa")?)?;
        let birth = if stored == 0 {
            r.stake.utxo.block_daa_score
        } else {
            stored
        };
        ensure!(
            birth > 0 && birth < view.birth_daa,
            "original stake must predate job"
        );
        let payload = answer_payload(
            &view.network,
            &r.job.id()?.as_bytes(),
            node.try_into()?,
            &r.value,
        );
        let mut next = r.stake.state.clone();
        next.insert(
            "birthDaa".into(),
            ArtifactValue::Bytes(birth.to_le_bytes().to_vec()),
        );
        let gate = self.builder()?.genesis_output(STAKE, next.clone(), KAS)?;
        let tokens = token_state(
            stake_atoms(&r.stake.state)?,
            gate.script_public_key.script()[2..34].to_vec(),
            3,
        );
        let mut receipt = next.clone();
        receipt.insert("receipt".into(), ArtifactValue::Bool(true));
        receipt.insert(
            "jobId".into(),
            ArtifactValue::Bytes(r.job.id()?.as_bytes().to_vec()),
        );
        receipt.insert("round".into(), ArtifactValue::Bytes(vec![0; 8]));
        receipt.insert(
            "answerHash".into(),
            ArtifactValue::Bytes(hash(&payload).to_vec()),
        );
        let a = args![
            vec![0; 65],
            r.stake_origin.transaction_id.as_bytes().to_vec(),
            r.stake_origin.index as i64,
            r.job.id()?.as_bytes().to_vec(),
            vec![0; 8]
        ];
        let ctx = actor(TxContext::new(), &r.stake, "attest", a.clone());
        let ctx = actor(
            ctx,
            &r.token,
            "transfer",
            args![vec![tokens.clone()], vec![0u8, 0]],
        );
        let ctx = fund(ctx, &r.funding)
            .actor_output(
                STAKE,
                next.clone(),
                CovenantBinding::new(0, r.stake.id()?),
                r.stake.utxo.amount,
            )
            .actor_output(
                TOKEN_ACTOR,
                tokens.clone(),
                CovenantBinding::new(1, r.token.id()?),
                r.token.utxo.amount,
            )
            .actor_output(
                STAKE,
                receipt.clone(),
                CovenantBinding::new(0, r.stake.id()?),
                KAS / 2,
            )
            .output(
                r.funding.change_script.clone(),
                None,
                change(&r.funding, KAS / 2)?,
            )
            .payload(payload);
        self.finish(
            ctx,
            vec![
                r.stake.utxo.clone(),
                r.token.utxo.clone(),
                r.funding.utxo.clone(),
            ],
            vec![
                (0, STAKE.into(), next),
                (1, TOKEN_ACTOR.into(), tokens),
                (2, STAKE.into(), receipt),
            ],
            vec![slot(0, &r.stake, "attest", a, 0)],
            2,
        )
    }
}
