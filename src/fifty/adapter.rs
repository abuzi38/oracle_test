mod activation;
mod admission;
mod finalize;
mod genesis;
mod receipt;

use super::*;
impl FiftyAdapter {
    /// Load only the exact pinned Fifty2/V5 contract set.
    pub fn embedded() -> Result<Self> {
        crate::fifty_v2::embedded()
    }
    /// Classify the exact pinned Job program, never a manifest or state hint.
    pub fn uses_server_clock(&self) -> bool {
        static JOB: std::sync::OnceLock<Option<Artifact>> = std::sync::OnceLock::new();
        JOB.get_or_init(|| {
            serde_json::from_slice(include_bytes!(
                "../../contracts/fifty-v3/artifacts/job/artifact.json"
            ))
            .ok()
        })
        .as_ref()
        .is_some_and(|job| self.artifacts.first() == Some(job))
    }
    pub(crate) fn validate_manifest(&self, manifest: &serde_json::Value) -> Result<()> {
        if self.uses_server_clock() {
            crate::fifty_manifest::validate(manifest)?;
            ensure!(
                manifest["profile"] == crate::fifty_manifest::PROFILE_V3,
                "manifest and pinned Job profile differ"
            );
        } else if let Some(profile) = manifest.get("profile") {
            ensure!(
                profile == crate::fifty_manifest::PROFILE_V2,
                "manifest and pinned Job profile differ"
            );
        }
        Ok(())
    }
    fn validate_manifest_bytes(&self, raw: &[u8]) -> Result<()> {
        let manifest = serde_json::from_slice::<serde_json::Value>(raw);
        if self.uses_server_clock() {
            let manifest = manifest?;
            self.validate_manifest(&manifest)?;
            ensure!(
                crate::protocol::canonical(&manifest)? == raw,
                "canonical server-clock manifest required"
            );
        } else if let Ok(manifest) = manifest {
            self.validate_manifest(&manifest)?;
        }
        Ok(())
    }
    pub fn from_artifacts(artifacts: Vec<Artifact>) -> Result<Self> {
        ensure!(!artifacts.is_empty(), "contract artifacts required");
        let adapter = Self {
            artifacts: artifacts.into(),
        };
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
}

#[cfg(test)]
mod cache_tests {
    use super::*;
    use std::sync::Arc;

    #[test]
    fn concurrent_cached_handles_share_only_immutable_artifacts() -> Result<()> {
        let adapter = crate::fifty_v2::embedded()?;
        let allocations = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..8)
                .map(|_| scope.spawn(|| crate::fifty_v2::embedded().map(|a| a.artifacts)))
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().unwrap())
                .collect::<Result<Vec<_>>>()
        })?;
        assert_eq!(adapter.artifacts.len(), 6);
        assert!(
            allocations
                .iter()
                .all(|other| Arc::ptr_eq(&adapter.artifacts, other))
        );
        Ok(())
    }

    fn signed_genesis(adapter: &FiftyAdapter) -> Result<Transaction> {
        use kaspa_consensus_core::hashing::{
            sighash::{SigHashReusedValuesUnsync, calc_schnorr_signature_hash},
            sighash_type::SIG_HASH_ALL,
        };
        use secp256k1::{Keypair, Message, SECP256K1};
        let key = Keypair::from_seckey_slice(SECP256K1, &[37; 32])?;
        let node = key.x_only_public_key().0.serialize();
        let script = p2pk(&node)?;
        let author = TransactionOutpoint::new([7; 32].into(), 0);
        let state = crate::stake_v5::StakeState::new(
            crate::governance::network_id("kaspa-mainnet"),
            node,
            STAKE_ATOMS as u64,
            crate::covenant_common::Outpoint::from_native(author),
        )?
        .to_state()?;
        let entry = UtxoEntry::new(10 * KAS, script.clone(), 500_000_000, false, None);
        let context = TxContext::new()
            .input(author, entry.clone(), vec![], 0)
            .actor_genesis_output(0, "launch::stake", STAKE, state.clone(), KAS)
            .output(script, None, 9 * KAS - 1_000_000);
        let mut prepared = adapter.finish(
            context,
            vec![entry.clone()],
            vec![(0, STAKE.into(), state)],
            vec![],
            0,
        )?;
        prepared.prepare_for_signing()?;
        let digest = calc_schnorr_signature_hash(
            &PopulatedTransaction::new(&prepared.transaction, prepared.entries.clone()),
            0,
            SIG_HASH_ALL,
            &SigHashReusedValuesUnsync::new(),
        );
        let mut signature = SECP256K1
            .sign_schnorr_no_aux_rand(&Message::from_digest_slice(&digest.as_bytes())?, &key)
            .as_ref()
            .to_vec();
        signature.push(1);
        let transaction = prepared.complete_signatures(&BTreeMap::from([(0, signature)]))?;
        argent_runtime::execute_input_with_covenants(&transaction, vec![entry], 0)?;
        Ok(transaction)
    }

    #[test]
    fn cache_preserves_generated_outputs_and_signed_native_transactions() -> Result<()> {
        let cached = crate::fifty_v2::embedded()?;
        let independent = FiftyAdapter::from_artifacts(cached.artifacts.to_vec())?;
        assert!(!Arc::ptr_eq(&cached.artifacts, &independent.artifacts));
        let first = signed_genesis(&cached)?;
        let second = signed_genesis(&independent)?;
        assert_eq!(first.id(), second.id());
        assert_eq!(
            crate::wallet::native::rpc(&first),
            crate::wallet::native::rpc(&second)
        );
        Ok(())
    }
}

#[cfg(test)]
mod server_clock_tests;
