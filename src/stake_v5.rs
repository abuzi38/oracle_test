//! Versioned additive stake. Any amount change resets the whole stake age.
use anyhow::{Result, ensure};
use argent_artifact::Artifact;
use argent_runtime::{ArtifactBundle, ArtifactValue, TxBuilder, state};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    sync::{Arc, OnceLock},
};
pub mod builder;
pub use crate::covenant_common::Outpoint;
pub type State = BTreeMap<String, ArtifactValue>;
pub const PROTOCOL: u16 = 5;
pub const STAKE_ACTOR: &str = "attested_stake::Stake";
pub const TOKEN_ACTOR: &str = crate::covenant_common::TOKEN_ACTOR;
pub const CARRIER: u64 = 100_000_000;
pub const RECEIPT_CARRIER: u64 = 50_000_000;
pub const MATURITY_DAA: u64 = 864_000;
pub const TIER_ATOMS: u64 = 700_000_000_000;
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StakeState {
    pub network: [u8; 32],
    pub node: [u8; 32],
    pub amount_atoms: u64,
    pub genesis_atoms: u64,
    pub origin_author: Outpoint,
    pub birth_daa: u64,
}
impl StakeState {
    pub fn new(
        network: [u8; 32],
        node: [u8; 32],
        amount_atoms: u64,
        origin_author: Outpoint,
    ) -> Result<Self> {
        let value = Self {
            network,
            node,
            amount_atoms,
            genesis_atoms: amount_atoms,
            origin_author,
            birth_daa: 0,
        };
        value.to_state()?;
        Ok(value)
    }
    pub fn to_state(&self) -> Result<State> {
        ensure!(
            (1..=i64::MAX as u64).contains(&self.amount_atoms)
                && (1..=i64::MAX as u64).contains(&self.genesis_atoms),
            "positive bounded stake quantity required"
        );
        secp256k1::XOnlyPublicKey::from_slice(&self.node)?;
        Ok(state! {
            receipt: false,
            birthDaa: self.birth_daa.to_le_bytes().to_vec(),
            jobId: vec![0;32],
            answerHash: vec![0;32],
            round: vec![0;8],
            totalAtoms: self.amount_atoms.to_le_bytes().to_vec(),
            nodeKey: self.node,
            network: self.network,
            tokenId: hex::decode(crate::chain::contracts::TOKEN_ID)?,
            tokenTemplateHash: hex::decode(crate::chain::contracts::TEMPLATE)?,
            tokenPrefixLen: 1i64,
            tokenSuffixLen: 3885i64,
            tokenExtension: vec![0;32],
            tokenDecimals: 8i64,
            genesisAtoms: self.genesis_atoms as i64
        })
    }
}
#[derive(Clone)]
pub struct Artifacts {
    pub stake: Arc<Artifact>,
    pub token: Arc<Artifact>,
}
impl Artifacts {
    pub fn builder(&self) -> Result<TxBuilder<'_>> {
        Ok(TxBuilder::from_bundle(
            &ArtifactBundle::new(&self.stake)?.with_artifact(&self.token)?,
        )?)
    }
}
const STAKE_BYTES: &[u8] = include_bytes!("../contracts/stake-v5/build/artifact.json");
const TOKEN_BYTES: &[u8] = include_bytes!("../contracts/vendor/kcc20/upstream-token-artifact.json");
static ARTIFACTS: OnceLock<std::result::Result<Artifacts, String>> = OnceLock::new();

/// Pin and parse only immutable embedded programs. Every caller still builds
/// its own transaction state and independently verifies current chain inputs.
pub fn artifacts() -> Result<Artifacts> {
    ARTIFACTS
        .get_or_init(|| load_artifacts(STAKE_BYTES, TOKEN_BYTES).map_err(|error| error.to_string()))
        .as_ref()
        .cloned()
        .map_err(|error| anyhow::anyhow!("{error}"))
}

fn load_artifacts(stake: &[u8], token: &[u8]) -> Result<Artifacts> {
    use sha2::{Digest, Sha256};
    ensure!(
        hex::encode(Sha256::digest(stake))
            == "c91926f37be2415e14f9956379ec98fde9f60ab86d0817808415267701edbec9",
        "stake-v5 artifact pin differs"
    );
    ensure!(
        hex::encode(Sha256::digest(token))
            == "150957d0caf5b3524d1dba3d0520ad996585ac031ba10b2de795a55b52d5d432",
        "KCC artifact pin differs"
    );
    Ok(Artifacts {
        stake: Arc::new(serde_json::from_slice(stake)?),
        token: Arc::new(serde_json::from_slice(token)?),
    })
}

#[cfg(test)]
mod artifact_tests {
    use super::*;

    #[test]
    fn immutable_artifacts_share_allocations_across_calls_and_threads() -> Result<()> {
        let first = artifacts()?;
        let second = artifacts()?;
        assert!(Arc::ptr_eq(&first.stake, &second.stake));
        assert!(Arc::ptr_eq(&first.token, &second.token));
        for worker in (0..4)
            .map(|_| std::thread::spawn(artifacts))
            .collect::<Vec<_>>()
        {
            let shared = worker.join().expect("artifact worker panicked")?;
            assert!(Arc::ptr_eq(&first.stake, &shared.stake));
            assert!(Arc::ptr_eq(&first.token, &shared.token));
        }
        // Public cloneable handles cannot mutate the shared pinned artifact.
        let mut detached = second;
        Arc::make_mut(&mut detached.stake).app = "local copy".into();
        let current = artifacts()?;
        assert!(Arc::ptr_eq(&first.stake, &current.stake));
        assert_ne!(detached.stake.app, current.stake.app);
        current.builder()?;
        Ok(())
    }

    #[test]
    fn each_embedded_artifact_pin_is_required_before_loading() {
        let mut corrupt = STAKE_BYTES.to_vec();
        corrupt[0] ^= 1;
        assert!(
            load_artifacts(&corrupt, TOKEN_BYTES)
                .err()
                .unwrap()
                .to_string()
                .contains("stake-v5 artifact pin differs")
        );
        let mut corrupt = TOKEN_BYTES.to_vec();
        corrupt[0] ^= 1;
        assert!(
            load_artifacts(STAKE_BYTES, &corrupt)
                .err()
                .unwrap()
                .to_string()
                .contains("KCC artifact pin differs")
        );
    }
}
