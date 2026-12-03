use super::*;

impl FiftyAdapter {
    pub fn prepare_finalize(&self, r: &FinalizeRequest) -> Result<PreparedTransaction> {
        self.validate_job_origin(&r.job, &r.job_origin)?;
        let view = self.validate_job(&r.job)?;
        ensure!(view.phase < 3, "already finalized");
        self.validate_job_companions(&r.job, &r.pledge, &r.token)?;
        let contract = int(&r.job.state, "authorityKind")? == 1;
        ensure!(
            contract == r.consumer.is_some(),
            "consumer required for contract authority"
        );
        let mut root = r.job.state.clone();
        let mut data = bytes(&root, "data")?.to_vec();
        let phase = if view.count == 0 { 3 } else { 4 };
        if view.phase == 0 {
            data[41..49].copy_from_slice(&integer(i64::try_from(r.job.utxo.block_daa_score)?)?);
            data[49..81].copy_from_slice(&r.pledge.id()?.as_bytes());
        }
        data[0] = phase;
        root.insert("data".into(), ArtifactValue::Bytes(data));
        let refund = r
            .job
            .utxo
            .amount
            .checked_add(r.consumer.as_ref().map(|c| c.utxo.amount).unwrap_or(0))
            .context("refund overflow")?;
        let mut caller = None;
        let owner = if let Some(c) = &r.consumer {
            self.validate_cell(c)?;
            ensure!(
                c.actor == CALLER && bytes(&r.job.state, "callerId")? == c.id()?.as_bytes(),
                "caller authority"
            );
            let mut next = c.state.clone();
            next.insert(
                "decimalValue".into(),
                ArtifactValue::Bytes(view.median.to_vec()),
            );
            next.insert("count".into(), ArtifactValue::Int(view.count as i64));
            next.insert("phase".into(), ArtifactValue::Int(phase as i64));
            next.insert(
                "boundJobId".into(),
                ArtifactValue::Bytes(r.job.id()?.as_bytes().to_vec()),
            );
            next.insert("stage".into(), ArtifactValue::Int(2));
            let spk = self
                .builder()?
                .genesis_output(CALLER, next.clone(), refund)?
                .script_public_key;
            caller = Some(next);
            spk.script()[2..34].to_vec()
        } else {
            bytes(&r.job.state, "walletOwner")?.to_vec()
        };
        let ts = token_state(PLEDGE_ATOMS, owner.clone(), if contract { 3 } else { 0 });
        let ja = args![
            r.job_origin.transaction_id.as_bytes().to_vec(),
            r.job_origin.index as i64,
            vec![0; 65],
            r.pledge.id()?.as_bytes().to_vec(),
            owner.clone()
        ];
        let pa = args![r.job.id()?.as_bytes().to_vec(), vec![0; 65], owner];
        let mut ctx = actor(TxContext::new(), &r.job, "finalize", ja.clone());
        ctx = actor(ctx, &r.pledge, "finalize", pa.clone());
        ctx = actor(
            ctx,
            &r.token,
            "transfer",
            args![vec![ts.clone()], vec![0u8, 1]],
        );
        let mut entries = vec![
            r.job.utxo.clone(),
            r.pledge.utxo.clone(),
            r.token.utxo.clone(),
        ];
        let mut slots = if contract {
            vec![]
        } else {
            vec![
                slot(0, &r.job, "finalize", ja, 2),
                slot(1, &r.pledge, "finalize", pa, 1),
            ]
        };
        if let Some(c) = &r.consumer {
            let a = args![r.job.id()?.as_bytes().to_vec(), vec![0; 65]];
            ctx = actor(ctx, c, "finalize", a.clone());
            if int(&c.state, "stage")? == 0
                || view.count < int(&c.state, "minimumAnswers")? as usize
            {
                slots.push(slot(3, c, "finalize", a, 1));
            }
            entries.push(c.utxo.clone());
        }
        let funding = entries.len();
        entries.push(r.funding.utxo.clone());
        ctx = fund(ctx, &r.funding).actor_output(
            TOKEN_ACTOR,
            ts.clone(),
            CovenantBinding::new(2, r.token.id()?),
            KAS,
        );
        let mut states = vec![(0, TOKEN_ACTOR.into(), ts)];
        if let Some(next) = caller {
            let c = r.consumer.as_ref().unwrap();
            ctx = ctx.actor_output(
                CALLER,
                next.clone(),
                CovenantBinding::new(3, c.id()?),
                refund,
            );
            states.push((1, CALLER.into(), next));
        } else {
            ctx = ctx.output(p2pk(bytes(&r.job.state, "walletOwner")?)?, None, refund);
        }
        ctx = ctx
            .actor_output(JOB, root.clone(), CovenantBinding::new(0, r.job.id()?), KAS)
            .output(
                r.funding.change_script.clone(),
                None,
                change(&r.funding, 0)?,
            );
        states.push((2, JOB.into(), root));
        self.finish(ctx, entries, states, slots, funding)
    }
}
