use super::*;

impl FiftyAdapter {
    pub fn prepare_genesis(&self, r: &GenesisRequest) -> Result<PreparedTransaction> {
        self.prepare_genesis_merged(r, &[])
    }
    /// KCC permits one leader and two delegators. All share the exact owner and token ID.
    pub(crate) fn prepare_genesis_merged(
        &self,
        r: &GenesisRequest,
        extra_tokens: &[ChainCell],
    ) -> Result<PreparedTransaction> {
        self.validate_manifest_bytes(&r.manifest)?;
        if self.uses_server_clock() {
            let manifest: serde_json::Value = serde_json::from_slice(&r.manifest)?;
            ensure!(
                manifest["query_at"]
                    .as_i64()
                    .and_then(|v| v.checked_mul(1000))
                    == Some(r.query_at)
                    && manifest["sources"].as_array().map(|v| v.len() as i64)
                        == Some(r.source_count)
                    && manifest["owner"].as_str() == Some(hex::encode(r.wallet_owner).as_str())
                    && r.network == crate::governance::network_id("kaspa-mainnet"),
                "genesis manifest metadata differs"
            );
        }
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
        ensure!(total_atoms >= PLEDGE_ATOMS, "at least 210 tokens required");
        ensure!(
            r.funding.change_script == p2pk(&r.wallet_owner)?,
            "genesis change owner"
        );
        let kind = if r.caller_id == [0; 32] { 0i64 } else { 1 };
        let mut st = state! {
            data: initial_data(),
            network: r.network.to_vec(),
            manifestHash: hash(&r.manifest).to_vec(),
            queryAt: r.query_at,
            sourceCount: r.source_count,
            authorityKind: kind,
            walletOwner: r.wallet_owner.to_vec(),
            callerId: r.caller_id.to_vec()
        };
        if self.profile() == crate::fifty_manifest::PROFILE_V4 {
            let manifest = serde_json::from_slice(&r.manifest)?;
            st.insert(
                "rewardSompi".into(),
                ArtifactValue::Int(crate::fifty_manifest::reward_sompi(&manifest)? as i64),
            );
        }
        let pledge = state! {
            authorityKind: kind,
            walletOwner: r.wallet_owner.to_vec(),
            callerId: r.caller_id.to_vec(),
            tokenId: hex::decode(TOKEN)?,
            tokenTemplateHash: hex::decode(TEMPLATE)?,
            tokenPrefixLen: 1i64,
            tokenSuffixLen: 3885i64,
            tokenExtension: vec![0;32],
            tokenDecimals: 8i64,
            boundJobId: vec![0;32]
        };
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
}
