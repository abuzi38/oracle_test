use super::*;
impl FiftyAdapter {
    pub fn embedded() -> Result<Self> {
        let raw: [&[u8]; 6] = [
            include_bytes!("../../contracts/fifty/artifacts/job/artifact.json"),
            include_bytes!("../../contracts/fifty/stake-artifact.json"),
            include_bytes!("../../contracts/fifty/token-artifact.json"),
            include_bytes!("../../contracts/fifty/artifacts/job/apps/JobPledge/artifact.json"),
            include_bytes!("../../contracts/fifty/artifacts/consumer/artifact.json"),
            include_bytes!("../../contracts/fifty/artifacts/reader/artifact.json"),
        ];
        Ok(Self {
            artifacts: raw
                .iter()
                .map(|b| serde_json::from_slice(b))
                .collect::<std::result::Result<_, _>>()?,
        })
    }
    pub fn from_artifacts(artifacts: Vec<Artifact>) -> Result<Self> {
        ensure!(!artifacts.is_empty(), "contract artifacts required");
        let adapter = Self { artifacts };
        adapter.builder()?;
        Ok(adapter)
    }
    pub fn builder(&self) -> Result<TxBuilder<'_>> {
        let mut b = ArtifactBundle::new(&self.artifacts[0])?;
        for a in &self.artifacts[1..] {
            b = b.with_artifact(a)?;
        }
        Ok(TxBuilder::from_bundle(&b)?)
    }
    pub fn validate_cell(&self, c: &ChainCell) -> Result<()> {
        ensure!(c.utxo.covenant_id.is_some(), "missing covenant id");
        let expected =
            self.builder()?
                .genesis_output(c.actor.as_str(), c.state.clone(), c.utxo.amount)?;
        ensure!(
            expected.script_public_key == c.utxo.script_public_key,
            "state/redeem does not match chain output"
        );
        Ok(())
    }
    pub fn validate_job(&self, c: &ChainCell) -> Result<JobView> {
        self.validate_cell(c)?;
        ensure!(c.actor == JOB, "job actor");
        ensure!(
            (1..=3).contains(&int(&c.state, "sourceCount")?)
                && int(&c.state, "queryAt")? >= 500_000_000_000,
            "job source/query policy"
        );
        let kind = int(&c.state, "authorityKind")?;
        ensure!(kind == 0 || kind == 1, "job authority kind");
        secp256k1::XOnlyPublicKey::from_slice(bytes(&c.state, "walletOwner")?)?;
        ensure!(bytes(&c.state, "callerId")?.len() == 32, "caller id width");
        if kind == 1 {
            ensure!(
                bytes(&c.state, "callerId")? != [0; 32],
                "nonzero covenant authority"
            );
        }
        let d = bytes(&c.state, "data")?;
        ensure!(d.len() == 6172, "journal width");
        ensure!(d[0] <= 4, "phase");
        if d[0] > 0 {
            ensure!(
                positive(&d[41..49])? > 0 && d[49..81] != [0; 32],
                "missing activated origin anchor"
            );
        }
        let count = read(&d[1..9])?;
        ensure!((0..=50).contains(&count), "count");
        let count = count as usize;
        let view = JobView {
            phase: d[0],
            count,
            records: (0..count)
                .map(|i| d[122 + i * 121..122 + (i + 1) * 121].to_vec())
                .collect(),
            median: d[81..122].try_into()?,
            birth_daa: positive(&d[41..49])?,
            network: bytes(&c.state, "network")?.try_into()?,
            manifest_hash: bytes(&c.state, "manifestHash")?.try_into()?,
        };
        ensure!(
            d[122 + count * 121..].iter().all(|b| *b == 0),
            "nonzero journal suffix"
        );
        let mut tree = NodeTree::new();
        let context = context(&view.network, &c.id()?.as_bytes(), &view.manifest_hash);
        let mut seen = HashSet::new();
        for r in &view.records {
            let key: [u8; 32] = r[..32].try_into()?;
            ensure!(seen.insert(key), "duplicate node");
            ensure!(read(&r[64..72])? >= STAKE_ATOMS, "invalid weight");
            validate_decimal(r[80..121].try_into()?)?;
            tree.insert(key, record_leaf(&context, r));
        }
        ensure!(tree.root() == d[9..41], "journal SMT mismatch");
        if count > 0 {
            ensure!(
                median(&view.records)? == view.median,
                "journal median mismatch"
            );
        } else {
            ensure!(view.median == [0; 41], "empty median");
        }
        ensure!(
            (view.phase != 0 || count == 0)
                && (view.phase != 1 || count < 50)
                && (view.phase != 2 || count == 50)
                && (view.phase != 3 || count == 0)
                && (view.phase != 4 || count > 0),
            "phase/count"
        );
        let amount = if view.phase >= 3 {
            KAS
        } else {
            101 * KAS - count as u64 * REWARD
        };
        ensure!(c.utxo.amount == amount, "job pool amount");
        Ok(view)
    }
    pub(crate) fn finish(
        &self,
        ctx: TxContext,
        entries: Vec<UtxoEntry>,
        states: Vec<(u32, String, State)>,
        slots: Vec<Slot>,
        funding: usize,
    ) -> Result<PreparedTransaction> {
        let budgets = ctx
            .inputs
            .iter()
            .map(|input| match input {
                argent_runtime::ContextInput::Ordinary(_) => 16,
                argent_runtime::ContextInput::Actor(a) => {
                    if a.actor.actor == "Job" {
                        if a.entry.name == "admit" { 768 } else { 256 }
                    } else if a.actor.actor == "Consumer" {
                        256
                    } else if a.actor.actor == "Stake" && a.state.contains_key("totalAtoms") {
                        96
                    } else {
                        64
                    }
                }
            })
            .collect();
        let tx = self.builder()?.build_unsigned(&ctx)?;
        let mut seen = HashSet::new();
        ensure!(
            tx.inputs.iter().all(|i| seen.insert(i.previous_outpoint)),
            "duplicate inputs"
        );
        let ins = entries
            .iter()
            .try_fold(0u64, |a, e| a.checked_add(e.amount))
            .context("input overflow")?;
        let outs = tx
            .outputs
            .iter()
            .try_fold(0u64, |a, o| a.checked_add(o.value))
            .context("output overflow")?;
        ensure!(ins > outs, "no fee or value creation");
        let mut signature_slots: Vec<_> = slots.iter().map(|s| s.input).collect();
        signature_slots.push(funding);
        Ok(PreparedTransaction {
            transaction: tx,
            entries,
            next_states: states,
            signature_slots,
            slots,
            budgets,
        })
    }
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
                    .checked_sub(REWARD)
                    .context("pool empty")?,
            )
            .actor_output(
                STAKE,
                r.receipt.state.clone(),
                CovenantBinding::new(3, sid),
                r.receipt.utxo.amount,
            )
            .output(p2pk(node)?, None, REWARD)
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
    pub fn prepare_genesis(&self, r: &GenesisRequest) -> Result<PreparedTransaction> {
        self.prepare_genesis_merged(r, &[])
    }
    /// KCC permits one leader and two delegators. All share the exact owner and token ID.
    pub(crate) fn prepare_genesis_merged(
        &self,
        r: &GenesisRequest,
        extra_tokens: &[ChainCell],
    ) -> Result<PreparedTransaction> {
        ensure!(
            extra_tokens.len() <= 2,
            "KCC permits at most three token inputs"
        );
        let mut total_atoms = 0i64;
        let mut carriers = 0u64;
        for token in std::iter::once(&r.token).chain(extra_tokens) {
            self.validate_cell(token)?;
            ensure!(
                token.actor == TOKEN_ACTOR && token.id()?.to_string() == TOKEN,
                "pledge token"
            );
            ensure!(
                bytes(&token.state, "owner")? == r.wallet_owner
                    && int(&token.state, "owner_scheme")? == 0,
                "wallet token ownership"
            );
            let atoms = int(&token.state, "amount")?;
            ensure!(atoms > 0, "positive token amount required");
            total_atoms = total_atoms
                .checked_add(atoms)
                .context("token amount overflow")?;
            carriers = carriers
                .checked_add(token.utxo.amount)
                .context("token carrier overflow")?;
        }
        ensure!(
            (1..=3).contains(&r.source_count) && r.query_at >= 500_000_000_000,
            "source/query bounds"
        );
        ensure!(
            !r.manifest.is_empty() && r.manifest.len() <= 8192,
            "manifest bounds"
        );
        self.validate_cell(&r.token)?;
        ensure!(
            r.token.actor == TOKEN_ACTOR && r.token.id()?.to_string() == TOKEN,
            "pledge token"
        );
        ensure!(total_atoms >= PLEDGE_ATOMS, "at least 210 tokens required");
        ensure!(
            bytes(&r.token.state, "owner")? == r.wallet_owner
                && int(&r.token.state, "owner_scheme")? == 0,
            "wallet token ownership"
        );
        ensure!(
            r.funding.change_script == p2pk(&r.wallet_owner)?,
            "genesis change owner"
        );
        let kind = if r.caller_id == [0; 32] { 0i64 } else { 1 };
        let st = state! {data:initial_data(),network:r.network.to_vec(),manifestHash:hash(&r.manifest).to_vec(),queryAt:r.query_at,sourceCount:r.source_count,authorityKind:kind,walletOwner:r.wallet_owner.to_vec(),callerId:r.caller_id.to_vec()};
        let pledge = state! {authorityKind:kind,walletOwner:r.wallet_owner.to_vec(),callerId:r.caller_id.to_vec(),tokenId:hex::decode(TOKEN)?,tokenTemplateHash:hex::decode(TEMPLATE)?,tokenPrefixLen:1i64,tokenSuffixLen:3885i64,tokenExtension:vec![0;32],tokenDecimals:8i64,boundJobId:vec![0;32]};
        let gate = self
            .builder()?
            .genesis_output(PLEDGE, pledge.clone(), KAS)?;
        let ts = token_state(
            PLEDGE_ATOMS,
            gate.script_public_key.script()[2..34].to_vec(),
            3,
        );
        let remainder = total_atoms - PLEDGE_ATOMS;
        let token_change = if remainder > 0 {
            Some(token_state(remainder, r.wallet_owner.to_vec(), 0))
        } else {
            None
        };
        let mut token_outputs = vec![ts.clone()];
        if let Some(c) = &token_change {
            token_outputs.push(c.clone());
        }
        let args = args![token_outputs, vec![0u8; 66]];
        let ctx = fund(TxContext::new(), &r.funding);
        let mut ctx = actor(ctx, &r.token, "transfer", args.clone());
        let mut entries = vec![r.funding.utxo.clone(), r.token.utxo.clone()];
        let mut slots = vec![slot(1, &r.token, "transfer", args.clone(), 1)];
        for token in extra_tokens {
            let call_args = args![vec![0u8; 65]];
            ctx = actor(ctx, token, "transfer_delegator", call_args.clone());
            slots.push(slot(
                entries.len(),
                token,
                "transfer_delegator",
                call_args,
                0,
            ));
            entries.push(token.utxo.clone());
        }
        let mut ctx = ctx
            .actor_genesis_output(0, "launch::job", JOB, st.clone(), 101 * KAS)
            .actor_genesis_output(0, "launch::pledge", PLEDGE, pledge.clone(), KAS)
            .actor_output(
                TOKEN_ACTOR,
                ts.clone(),
                CovenantBinding::new(1, r.token.id()?),
                KAS,
            );
        let mut states = vec![
            (0, JOB.into(), st),
            (1, PLEDGE.into(), pledge),
            (2, TOKEN_ACTOR.into(), ts),
        ];
        let extra = if let Some(c) = token_change {
            ctx = ctx.actor_output(
                TOKEN_ACTOR,
                c.clone(),
                CovenantBinding::new(1, r.token.id()?),
                KAS,
            );
            states.push((3, TOKEN_ACTOR.into(), c));
            KAS
        } else {
            0
        };
        ctx = ctx
            .output(
                r.funding.change_script.clone(),
                None,
                change(&r.funding, 0)?
                    .checked_add(carriers)
                    .and_then(|n| n.checked_sub(103 * KAS + extra))
                    .filter(|n| *n > 0)
                    .context("insufficient genesis/carrier funding")?,
            )
            .payload(if kind == 1 {
                let manifest = crate::protocol::loads(&r.manifest)?;
                let mut transport = b"OR50\x01".to_vec();
                transport.extend(crate::protocol::canonical(
                    &serde_json::json!({"manifest":manifest,"caller_id":hex::encode(r.caller_id)}),
                )?);
                transport
            } else {
                r.manifest.clone()
            });
        self.finish(ctx, entries, states, slots, 0)
    }
    pub fn prepare_activation(&self, r: &ActivationRequest) -> Result<PreparedTransaction> {
        self.validate_job_origin(&r.job, &r.job_origin)?;
        let view = self.validate_job(&r.job)?;
        ensure!(view.phase == 0, "job already activated");
        for c in [&r.pledge, &r.token] {
            self.validate_cell(c)?;
        }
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
            .lock_time(u64::try_from(int(&r.job.state, "queryAt")?)?);
        self.finish(ctx, entries, states, slots, funding)
    }
    pub fn prepare_finalize(&self, r: &FinalizeRequest) -> Result<PreparedTransaction> {
        self.validate_job_origin(&r.job, &r.job_origin)?;
        let view = self.validate_job(&r.job)?;
        ensure!(view.phase < 3, "already finalized");
        for c in [&r.pledge, &r.token] {
            self.validate_cell(c)?;
        }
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
