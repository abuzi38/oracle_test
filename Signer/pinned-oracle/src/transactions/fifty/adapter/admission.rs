use super::*;

impl FiftyAdapter {
    pub fn prepare_admission(&self, r: &AdmissionRequest) -> Result<PreparedTransaction> {
        self.validate_job_origin(&r.job, &r.job_origin)?;
        let view = self.validate_job(&r.job)?;
        ensure!(view.phase == 1 && view.count < 50, "job not accepting");
        validate_decimal(&r.value)?;
        for c in [&r.stake, &r.token, &r.receipt] {
            self.validate_cell(c)?;
        }
        ensure!(
            r.stake.actor == STAKE && r.receipt.actor == STAKE && r.token.actor == TOKEN_ACTOR,
            "admission actors"
        );
        let node = bytes(&r.stake.state, "nodeKey")?;
        ensure!(node.len() == 32, "node key");
        let sid = r.stake.id()?;
        ensure!(sid == r.receipt.id()?, "receipt stake id");
        ensure!(
            !boolean(&r.stake.state, "receipt")? && boolean(&r.receipt.state, "receipt")?,
            "gate/receipt kinds"
        );
        ensure!(
            bytes(&r.stake.state, "network")? == view.network
                && bytes(&r.receipt.state, "network")? == view.network,
            "network"
        );
        for field in ["nodeKey", "birthDaa"] {
            ensure!(
                bytes(&r.stake.state, field)? == bytes(&r.receipt.state, field)?,
                "receipt mismatch {field}"
            );
        }
        let atoms = stake_atoms(&r.stake.state)?;
        ensure!(
            atoms >= STAKE_ATOMS && atoms == stake_atoms(&r.receipt.state)?,
            "stake amount"
        );
        let birth = positive(bytes(&r.stake.state, "birthDaa")?)?;
        ensure!(birth > 0 && birth < view.birth_daa, "stake born after job");
        let maturity = birth.checked_add(WAIT + 1).context("maturity overflow")?;
        ensure!(
            r.current_daa > maturity,
            "immature stake or nonfinal locktime"
        );
        let payload = answer_payload(
            &view.network,
            &r.job.id()?.as_bytes(),
            node.try_into()?,
            &r.value,
        );
        ensure!(
            bytes(&r.receipt.state, "jobId")? == r.job.id()?.as_bytes()
                && bytes(&r.receipt.state, "round")? == [0; 8],
            "receipt job/round"
        );
        ensure!(
            bytes(&r.receipt.state, "answerHash")? == hash(&payload),
            "receipt payload"
        );
        validate_stake_token(&r.stake, &r.token)?;
        let mut record = node.to_vec();
        record.extend(sid.as_bytes());
        record.extend(integer(atoms)?);
        record.extend(bytes(&r.stake.state, "birthDaa")?);
        record.extend(r.value);
        let context = context(&view.network, &r.job.id()?.as_bytes(), &view.manifest_hash);
        let mut tree = NodeTree::new();
        for old in &view.records {
            ensure!(&old[..32] != node, "duplicate node admission");
            tree.insert(old[..32].try_into()?, record_leaf(&context, old));
        }
        let key = node.try_into()?;
        let proof = tree.proof(key);
        tree.insert(key, record_leaf(&context, &record));
        let mut records = view.records.clone();
        records.push(record.clone());
        let candidate = median(&records)?;
        let mut data = bytes(&r.job.state, "data")?.to_vec();
        data[1..9].copy_from_slice(&integer((view.count + 1) as i64)?);
        data[9..41].copy_from_slice(&tree.root());
        data[81..122].copy_from_slice(&candidate);
        data[122 + view.count * 121..122 + (view.count + 1) * 121].copy_from_slice(&record);
        if view.count == 49 {
            data[0] = 2;
        }
        let mut next = r.job.state.clone();
        next.insert("data".into(), ArtifactValue::Bytes(data));
        let node_args = args![
            vec![0; 65],
            r.stake_origin.transaction_id.as_bytes().to_vec(),
            r.stake_origin.index as i64
        ];
        let job_args = args![
            r.job_origin.transaction_id.as_bytes().to_vec(),
            r.job_origin.index as i64,
            sid.as_bytes().to_vec(),
            node.to_vec(),
            vec![0; 65],
            r.value.to_vec(),
            vec![0; 8],
            proof,
            record,
            candidate.to_vec()
        ];
        let entries = vec![
            r.stake.utxo.clone(),
            r.token.utxo.clone(),
            r.job.utxo.clone(),
            r.receipt.utxo.clone(),
            r.funding.utxo.clone(),
        ];
        let mut ctx = TxContext::new();
        ctx = actor(ctx, &r.stake, "advance", node_args.clone()).actor_input(
            TOKEN_ACTOR,
            r.token.state.clone(),
            EntryCall::new("transfer").args(args![vec![r.token.state.clone()], vec![0u8, 0]]),
            r.token.outpoint,
            r.token.utxo.clone(),
            0,
        );
        ctx = actor(ctx, &r.job, "admit", job_args.clone());
        ctx = actor(
            ctx,
            &r.receipt,
            "consume",
            args![
                r.stake_origin.transaction_id.as_bytes().to_vec(),
                r.stake_origin.index as i64,
                node.to_vec(),
                view.network.to_vec(),
                r.job.id()?.as_bytes().to_vec(),
                bytes(&r.receipt.state, "answerHash")?.to_vec(),
                vec![0; 8],
                bytes(&r.receipt.state, "birthDaa")?.to_vec(),
                atoms,
                3i64
            ],
        );
        ctx = fund(ctx, &r.funding)
            .actor_output(
                STAKE,
                r.stake.state.clone(),
                CovenantBinding::new(0, sid),
                r.stake.utxo.amount,
            )
            .actor_output(
                TOKEN_ACTOR,
                r.token.state.clone(),
                CovenantBinding::new(1, r.token.id()?),
                r.token.utxo.amount,
            )
            .actor_output(
                JOB,
                next.clone(),
                CovenantBinding::new(2, r.job.id()?),
                r.job
                    .utxo
                    .amount
                    .checked_sub(self.reward(&r.job)?)
                    .context("pool empty")?,
            )
            .actor_output(
                STAKE,
                r.receipt.state.clone(),
                CovenantBinding::new(3, sid),
                r.receipt.utxo.amount,
            )
            .output(p2pk(node)?, None, self.reward(&r.job)?)
            .output(
                r.funding.change_script.clone(),
                None,
                change(&r.funding, 0)?,
            )
            .payload(payload)
            .lock_time(maturity);
        self.finish(
            ctx,
            entries,
            vec![
                (0, STAKE.into(), r.stake.state.clone()),
                (1, TOKEN_ACTOR.into(), r.token.state.clone()),
                (2, JOB.into(), next),
                (3, STAKE.into(), r.receipt.state.clone()),
            ],
            vec![
                slot(0, &r.stake, "advance", node_args, 0),
                slot(2, &r.job, "admit", job_args, 4),
            ],
            4,
        )
    }
}
