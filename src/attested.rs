//! Version-four stake-backed answers. Statements are claims until their native
//! covenant execution and accepted-chain membership have been independently checked.
use anyhow::{Result, ensure};
use argent_artifact::Artifact;
use argent_runtime::{ArtifactBundle, ArtifactValue, TxBuilder, state};
use kaspa_consensus_core::tx::TransactionOutpoint;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
pub mod builder;
pub const PROTOCOL: u16 = 4;
pub const STAKE_ACTOR: &str = "attested_stake::Stake";
pub const TOKEN_ACTOR: &str = "kcc20_public_mint::KCC20";
pub const ANSWER_DOMAIN: &[u8] = b"ORAKEL-JOB-ANSWER\0v2\0";
pub const MIN_STAKE: u64 = 700_000_000_000;
pub const CARRIER: u64 = 100_000_000;
pub const RECEIPT_CARRIER: u64 = 50_000_000;
pub const MATURITY_DAA: u64 = 864_000;
pub const MAX_PAYLOAD: usize = 49_152;
pub type State = BTreeMap<String, ArtifactValue>;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Outpoint {
    pub txid: [u8; 32],
    pub index: u32,
}
impl Outpoint {
    pub fn native(self) -> Result<TransactionOutpoint> {
        Ok(TransactionOutpoint::new(
            hex::encode(self.txid).parse()?,
            self.index,
        ))
    }
    pub fn from_native(value: TransactionOutpoint) -> Self {
        Self {
            txid: value.transaction_id.as_bytes(),
            index: value.index,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StakeState {
    pub network: [u8; 32],
    pub node: [u8; 32],
    pub amount_atoms: u64,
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
            origin_author,
            birth_daa: 0,
        };
        value.to_state()?;
        Ok(value)
    }
    pub fn to_state(&self) -> Result<State> {
        self.fields(false, [0; 32], [0; 32], 0)
    }
    pub fn receipt_state(&self, envelope: &ProofEnvelope) -> Result<State> {
        envelope.validate()?;
        ensure!(
            self.node == envelope.answer.node
                && self.network == envelope.answer.network
                && self.amount_atoms == envelope.stake.amount_atoms
                && self.birth_daa == envelope.stake.origin_daa
                && self.origin_author == envelope.stake.origin_author,
            "receipt stake identity differs"
        );
        self.fields(
            true,
            envelope.answer.job,
            envelope.digest()?,
            envelope.answer.round,
        )
    }
    fn fields(
        &self,
        receipt: bool,
        job: [u8; 32],
        answer_hash: [u8; 32],
        round: u64,
    ) -> Result<State> {
        ensure!(
            (MIN_STAKE..=i64::MAX as u64).contains(&self.amount_atoms),
            "stake amount outside supported range"
        );
        secp256k1::XOnlyPublicKey::from_slice(&self.node)?;
        Ok(
            state! {receipt:receipt,birthDaa:self.birth_daa.to_le_bytes().to_vec(),jobId:job,answerHash:answer_hash,round:round.to_le_bytes().to_vec(),nodeKey:self.node,network:self.network,tokenId:hex::decode(crate::chain::contracts::TOKEN_ID)?,tokenTemplateHash:hex::decode(crate::chain::contracts::TEMPLATE)?,tokenPrefixLen:1i64,tokenSuffixLen:3885i64,tokenExtension:vec![0;32],tokenDecimals:8i64,lockedAtoms:self.amount_atoms as i64},
        )
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Answer {
    pub network: [u8; 32],
    pub job: [u8; 32],
    pub node: [u8; 32],
    pub round: u64,
    /// Node-authored observation time, never an authenticated deposit timestamp.
    pub observed_at: u64,
    pub values: Vec<serde_json::Value>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StakeAttestation {
    pub token: [u8; 32],
    pub amount_atoms: u64,
    pub origin_daa: u64,
    /// Zero only for the canonical initial Gate; otherwise equals origin_daa.
    pub gate_birth_daa: u64,
    pub origin_author: Outpoint,
    pub gate_input: Outpoint,
    pub token_input: Outpoint,
    pub stake_id: [u8; 32],
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProofEnvelope {
    pub protocol: u16,
    pub answer: Answer,
    pub stake: StakeAttestation,
}
impl ProofEnvelope {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.protocol == PROTOCOL,
            "unsupported stake-answer protocol"
        );
        secp256k1::XOnlyPublicKey::from_slice(&self.answer.node)?;
        ensure!(self.answer.round <= i64::MAX as u64, "invalid answer round");
        ensure!(
            (1..=3).contains(&self.answer.values.len()),
            "answer requires one to three source values"
        );
        ensure!(
            self.stake.token == hex::decode(crate::chain::contracts::TOKEN_ID)?.as_slice(),
            "stake token differs"
        );
        ensure!(
            (MIN_STAKE..=i64::MAX as u64).contains(&self.stake.amount_atoms),
            "stake amount outside supported range"
        );
        ensure!(self.stake.origin_daa > 0, "unconfirmed stake origin");
        ensure!(
            self.stake.gate_birth_daa == 0 || self.stake.gate_birth_daa == self.stake.origin_daa,
            "gate origin differs"
        );
        ensure!(
            self.stake.gate_input.index == 0
                && self.stake.token_input.index == 1
                && self.stake.gate_input.txid == self.stake.token_input.txid,
            "stake pair identity differs"
        );
        Ok(())
    }
    pub fn encode(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let mut bytes = ANSWER_DOMAIN.to_vec();
        bytes.extend(self.answer.network);
        bytes.extend(self.answer.job);
        bytes.extend(self.answer.node);
        bytes.extend(self.answer.round.to_le_bytes());
        bytes.extend(crate::protocol::canonical(&serde_json::to_value(self)?)?);
        ensure!(
            bytes.len() <= MAX_PAYLOAD,
            "stake-answer payload exceeds bound"
        );
        Ok(bytes)
    }
    pub fn decode(payload: &[u8]) -> Result<Self> {
        let prefix = ANSWER_DOMAIN.len() + 104;
        ensure!(
            payload.starts_with(ANSWER_DOMAIN)
                && payload.len() > prefix
                && payload.len() <= MAX_PAYLOAD,
            "invalid stake-answer payload"
        );
        // Strict duplicate-key parsing prevents different interpretations of one statement.
        let parsed = crate::protocol::loads(&payload[prefix..])?;
        let value: Self = serde_json::from_value(parsed)?;
        ensure!(
            value.encode()? == payload,
            "noncanonical stake-answer payload"
        );
        Ok(value)
    }
    pub fn digest(&self) -> Result<[u8; 32]> {
        Ok(Sha256::digest(self.encode()?).into())
    }
}

pub struct Artifacts {
    pub stake: Artifact,
    pub token: Artifact,
    pub payment: Artifact,
}
impl Artifacts {
    pub fn builder(&self) -> Result<TxBuilder<'_>> {
        Ok(TxBuilder::from_bundle(
            &ArtifactBundle::new(&self.payment)?
                .with_artifact(&self.stake)?
                .with_artifact(&self.token)?,
        )?)
    }
}
// Artifact pins are populated only after the new source has compiled and passed VM probes.
pub fn artifacts() -> Result<Artifacts> {
    fn pinned(raw: &[u8], expected: &str) -> Result<Artifact> {
        ensure!(
            hex::encode(Sha256::digest(raw)) == expected,
            "attested artifact pin differs"
        );
        Ok(serde_json::from_slice(raw)?)
    }
    Ok(Artifacts {
        payment: pinned(
            include_bytes!("../contracts/attested/payment-build/artifact.json"),
            "4483406ca17ab5568c084060c48a93a26ed593349275269cf9a9a214dad6ec6b",
        )?,
        stake: pinned(
            include_bytes!("../contracts/attested/stake-build/artifact.json"),
            "71d696716bf2991fb95578d7d9c8e61d1099695b7be9ec99d554996f73d660fb",
        )?,
        token: pinned(
            include_bytes!("../contracts/vendor/kcc20/upstream-token-artifact.json"),
            "150957d0caf5b3524d1dba3d0520ad996585ac031ba10b2de795a55b52d5d432",
        )?,
    })
}
