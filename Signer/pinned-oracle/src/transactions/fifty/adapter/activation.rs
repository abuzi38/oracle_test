use super::*;

impl FiftyAdapter {
    pub fn prepare_activation(&self, r: &ActivationRequest) -> Result<PreparedTransaction> {
        self.validate_manifest_bytes(&r.manifest)?;
        if self.profile() == crate::fifty_manifest::PROFILE_V4 {
            ensure!(
                self.reward(&r.job)?
                    == crate::fifty_manifest::reward_sompi(&serde_json::from_slice(&r.manifest)?)?,
                "manifest and Job reward differ"
            );
        }
        self.validate_job_origin(&r.job, &r.job_origin)?;
        let view = self.validate_job(&r.job)?;
        ensure!(view.phase == 0, "job already activated");
        self.validate_job_companions(&r.job, &r.pledge, &r.token)?;
        ensure!(
            hash(&r.manifest) == view.manifest_hash
                && !r.manifest.is_empty()
                && r.manifest.len() <= 8192,
            "manifest hash/bounds"
        );
        let mut root = r.job.state.clone();
        let mut d = bytes(&root, "data")?.to_vec();
        d[0] = 1;
        d[41..49].copy_from_slice(&integer(i64::try_from(r.job.utxo.block_daa_score)?)?);
        d[49..81].copy_from_slice(&r.pledge.id()?.as_bytes());
        root.insert("data".into(), ArtifactValue::Bytes(d));
        let mut ps = r.pledge.state.clone();
        ps.insert(
            "boundJobId".into(),
            ArtifactValue::Bytes(r.job.id()?.as_bytes().to_vec()),
        );
        let gh = self
            .builder()?
            .genesis_output(PLEDGE, ps.clone(), r.pledge.utxo.amount)?
            .script_public_key
            .script()[2..34]
            .to_vec();
        let ts = token_state(PLEDGE_ATOMS, gh.clone(), 3);
        let mut entries = vec![
            r.job.utxo.clone(),
            r.pledge.utxo.clone(),
            r.token.utxo.clone(),
        ];
        let mut ctx = actor(
            TxContext::new(),
            &r.job,
            "activate",
            args![
                r.job_origin.transaction_id.as_bytes().to_vec(),
                r.job_origin.index as i64,
                r.pledge.id()?.as_bytes().to_vec()
            ],
        );
        ctx = actor(
            ctx,
            &r.pledge,
            "activate",
            args![r.job.id()?.as_bytes().to_vec(), gh],
        );
        ctx = actor(
            ctx,
            &r.token,
            "transfer",
            args![vec![ts.clone()], vec![0u8, 1]],
        );
        let mut slots = vec![];
        let mut caller_state = None;
        if let Some(c) = &r.consumer {
            self.validate_cell(c)?;
            ensure!(
                c.actor == CALLER
                    && int(&r.job.state, "authorityKind")? == 1
                    && bytes(&r.job.state, "callerId")? == c.id()?.as_bytes(),
                "consumer authority"
            );
            let a = args![r.job.id()?.as_bytes().to_vec(), vec![0; 65]];
            ctx = actor(ctx, c, "request", a.clone());
            slots.push(slot(3, c, "request", a, 1));
            entries.push(c.utxo.clone());
            let mut next = c.state.clone();
            next.insert(
                "boundJobId".into(),
                ArtifactValue::Bytes(r.job.id()?.as_bytes().to_vec()),
            );
            next.insert("stage".into(), ArtifactValue::Int(1));
            caller_state = Some(next);
        }
        let funding = entries.len();
        entries.push(r.funding.utxo.clone());
        ctx = fund(ctx, &r.funding)
            .actor_output(
                JOB,
                root.clone(),
                CovenantBinding::new(0, r.job.id()?),
                r.job.utxo.amount,
            )
            .actor_output(
                PLEDGE,
                ps.clone(),
                CovenantBinding::new(1, r.pledge.id()?),
                r.pledge.utxo.amount,
            )
            .actor_output(
                TOKEN_ACTOR,
                ts.clone(),
                CovenantBinding::new(2, r.token.id()?),
                r.token.utxo.amount,
            );
        let mut states = vec![
            (0, JOB.into(), root),
            (1, PLEDGE.into(), ps),
            (2, TOKEN_ACTOR.into(), ts),
        ];
        if let Some(next) = caller_state {
            let c = r.consumer.as_ref().unwrap();
            ctx = ctx.actor_output(
                CALLER,
                next.clone(),
                CovenantBinding::new(3, c.id()?),
                c.utxo.amount,
            );
            states.push((3, CALLER.into(), next));
        }
        ctx = ctx
            .output(
                r.funding.change_script.clone(),
                None,
                change(&r.funding, 0)?,
            )
            .payload(r.manifest.clone())
            .lock_time(if self.uses_server_clock() {
                0
            } else {
                u64::try_from(int(&r.job.state, "queryAt")?)?
            });
        self.finish(ctx, entries, states, slots, funding)
    }
}
