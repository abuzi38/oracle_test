//! Synthetic native UTXOs and genuine existing stake/token programs; no RPC or funds.
#![allow(dead_code)]
use super::fixture::{KAS, key, p2pk, public, signature};
use anyhow::Result;
use argent_artifact::Artifact;
use argent_runtime::{
    ArtifactBundle, ArtifactValue, CovenantOutput, EntryCall, TxBuilder, TxContext, args, state,
};
use kaspa_consensus_core::tx::{CovenantBinding, Transaction, TransactionOutpoint, UtxoEntry};
use kaspa_txscript::script_builder::ScriptBuilder;
use std::collections::BTreeMap;
pub type State = BTreeMap<String, ArtifactValue>;
pub const BIRTH: u64 = 500_000_000;
pub const WAIT: u64 = 864_000;
pub const FEE: u64 = 1_000_000;
pub const FUND: u64 = 20 * KAS;
pub const ATOMS: i64 = 700_000_000_000;
pub const TOKEN: &str = "bc25bca8b5a69315aac8513a8d44cf61fb8a91fe6b87d20be718e38fed42039e";
pub const TEMPLATE: &str = "9703112ee6e3555107cd168858992b77d3b74f655205b2b463b1f9ec2ec73cf7";
pub const STAKE: &str = "attested_stake::Stake";
pub const TOKEN_ACTOR: &str = "kcc20_public_mint::KCC20";
fn artifact(path: &str) -> Result<Artifact> {
    Ok(serde_json::from_slice(&std::fs::read(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(path),
    )?)?)
}
pub fn token_state(amount: i64, owner: Vec<u8>, scheme: u8) -> State {
    state! {amount: amount, owner: owner, owner_scheme: scheme, borrow_scheme: 0u8, borrow_guard: vec![0;32], extension_commitment: vec![0;32]}
}
fn int(state: &State, field: &str) -> i64 {
    match state[field] {
        ArtifactValue::Int(n) => n,
        _ => panic!("integer"),
    }
}
pub fn successor(tx: &Transaction, index: u32, daa: u64) -> Result<CovenantOutput> {
    let mut output = CovenantOutput::from_tx(tx, index)?;
    output.utxo.block_daa_score = daa;
    Ok(output)
}
pub struct Lab {
    pub job: Artifact,
    pub stake: Artifact,
    pub token: Artifact,
    pub pledge: Artifact,
    pub consumer: Artifact,
    pub reader: Artifact,
}
impl Lab {
    pub fn new() -> Result<Self> {
        Ok(Self {
            job: artifact("contracts/fifty-v2/artifacts/job/artifact.json")?,
            consumer: artifact("contracts/fifty-v2/artifacts/consumer/artifact.json")?,
            reader: artifact("contracts/fifty-v2/artifacts/reader/artifact.json")?,
            pledge: artifact("contracts/fifty-v2/artifacts/job/apps/JobPledge/artifact.json")?,
            stake: artifact("contracts/stake-v5/build/artifact.json")?,
            token: artifact("contracts/vendor/kcc20/upstream-token-artifact.json")?,
        })
    }
    pub fn builder(&self) -> Result<TxBuilder<'_>> {
        let bundle = ArtifactBundle::new(&self.job)?
            .with_artifact(&self.stake)?
            .with_artifact(&self.token)?
            .with_artifact(&self.pledge)?
            .with_artifact(&self.consumer)?
            .with_artifact(&self.reader)?;
        Ok(TxBuilder::from_bundle(&bundle)?)
    }
    pub fn register_full(
        &self,
        node: u16,
        born_mature: bool,
        author_index: u32,
        atoms: i64,
        decimals: i64,
        original_birth: u64,
    ) -> Result<StakeCell> {
        self.register_at(
            node,
            born_mature,
            author_index,
            atoms,
            decimals,
            original_birth,
            BIRTH,
        )
    }
    #[allow(clippy::too_many_arguments)] // Explicit independent covenant-state fixture fields.
    pub fn register_at(
        &self,
        node: u16,
        born_mature: bool,
        author_index: u32,
        atoms: i64,
        decimals: i64,
        original_birth: u64,
        born_at: u64,
    ) -> Result<StakeCell> {
        self.register_at_network(
            node,
            born_mature,
            author_index,
            atoms,
            decimals,
            original_birth,
            born_at,
            vec![9u8; 32],
        )
    }
    #[allow(clippy::too_many_arguments)] // Explicit independent covenant-state fixture fields.
    pub fn register_at_network(
        &self,
        node: u16,
        born_mature: bool,
        author_index: u32,
        atoms: i64,
        decimals: i64,
        original_birth: u64,
        born_at: u64,
        network: Vec<u8>,
    ) -> Result<StakeCell> {
        let builder = self.builder()?;
        let owner = node_key(node);
        let author = tagged_point(node, 0, author_index);
        let st = state! {receipt:born_mature,birthDaa:original_birth.to_le_bytes().to_vec(),jobId:vec![0;32],answerHash:vec![0;32],round:vec![0;8],network:network,nodeKey:public(&owner),tokenId:hex::decode(TOKEN)?,tokenTemplateHash:hex::decode(TEMPLATE)?,tokenPrefixLen:1i64,tokenSuffixLen:3885i64,tokenExtension:vec![0;32],tokenDecimals:decimals,totalAtoms:(atoms as u64).to_le_bytes().to_vec(),genesisAtoms:atoms};
        let gate = builder.genesis_output(STAKE, st.clone(), KAS)?;
        let hash = gate.script_public_key.script()[2..34].to_vec();
        let tokens = token_state(atoms, hash, 3);
        let initial = token_state(atoms, public(&owner), 0);
        let entries = vec![
            UtxoEntry::new(FUND, p2pk(&public(&owner)), born_at - 1, false, None),
            builder.covenant_utxo(
                TOKEN_ACTOR,
                initial.clone(),
                KAS,
                born_at - 1,
                false,
                Some(TOKEN.parse()?),
            )?,
        ];
        let make = |sig: Vec<u8>| -> Result<Transaction> {
            let mut witness = vec![0];
            witness.extend(sig);
            Ok(builder.build_unsigned(
                &TxContext::new()
                    .input(author, entries[0].clone(), vec![], 0)
                    .actor_input(
                        TOKEN_ACTOR,
                        initial.clone(),
                        EntryCall::new("transfer").args(args![vec![tokens.clone()], witness]),
                        tagged_point(node, 1, 0),
                        entries[1].clone(),
                        0,
                    )
                    .actor_genesis_output(0, "launch::stake", STAKE, st.clone(), KAS)
                    .actor_output(
                        TOKEN_ACTOR,
                        tokens.clone(),
                        CovenantBinding::new(1, TOKEN.parse()?),
                        KAS,
                    )
                    .output(p2pk(&public(&owner)), None, FUND - KAS - FEE),
            )?)
        };
        let unsigned = make(vec![0; 65])?;
        let mut tx = make(signature(&unsigned, &entries, 1, &owner))?;
        tx.inputs[0].signature_script = ScriptBuilder::new()
            .add_data(&signature(&tx, &entries, 0, &owner))?
            .drain();
        crate::evidence::pass(
            &format!("register_stake_{node}"),
            &mut tx,
            &entries,
            born_at,
        )?;
        Ok(StakeCell {
            state: st,
            gate: successor(&tx, 0, born_at)?,
            token: successor(&tx, 1, born_at)?,
            tokens,
            author,
            node,
            job: [7; 32],
            receipt: None,
        })
    }

    pub fn publish(&self, cell: &mut StakeCell, payload: Vec<u8>) -> Result<(u64, u64)> {
        self.publish_round(cell, payload, vec![0u8; 8])
    }
    pub fn publish_round(
        &self,
        cell: &mut StakeCell,
        payload: Vec<u8>,
        round: Vec<u8>,
    ) -> Result<(u64, u64)> {
        use sha2::{Digest, Sha256};
        let builder = self.builder()?;
        let stored_birth = match &cell.state["birthDaa"] {
            ArtifactValue::Bytes(v) => u64::from_le_bytes(v.as_slice().try_into()?),
            _ => unreachable!(),
        };
        let birth = if stored_birth == 0 {
            cell.gate.utxo.block_daa_score
        } else {
            stored_birth
        };
        let now = cell
            .gate
            .utxo
            .block_daa_score
            .max(cell.token.utxo.block_daa_score)
            + 1;
        let node = node_key(cell.node);
        let sponsor = key(2);
        let atoms = match &cell.state["totalAtoms"] {
            ArtifactValue::Bytes(v) => u64::from_le_bytes(v.clone().try_into().unwrap()) as i64,
            _ => unreachable!(),
        };
        let mut next = cell.state.clone();
        next.insert(
            "birthDaa".into(),
            ArtifactValue::Bytes(birth.to_le_bytes().to_vec()),
        );
        let spk = builder
            .genesis_output(STAKE, next.clone(), KAS)?
            .script_public_key;
        let tokens = token_state(atoms, spk.script()[2..34].to_vec(), 3);
        let mut receipt = next.clone();
        receipt.insert("receipt".into(), ArtifactValue::Bool(true));
        receipt.insert("jobId".into(), ArtifactValue::Bytes(cell.job.to_vec()));
        receipt.insert("round".into(), ArtifactValue::Bytes(round.clone()));
        receipt.insert(
            "answerHash".into(),
            ArtifactValue::Bytes(Sha256::digest(&payload).to_vec()),
        );
        let entries = vec![
            cell.gate.utxo.clone(),
            cell.token.utxo.clone(),
            UtxoEntry::new(FUND, p2pk(&public(&sponsor)), BIRTH - 1, false, None),
        ];
        let make = |sig: Vec<u8>| -> Result<Transaction> {
            Ok(builder.build_unsigned(
                &TxContext::new()
                    .actor_input(
                        STAKE,
                        cell.state.clone(),
                        EntryCall::new("attest").args(args![
                            sig,
                            cell.author.transaction_id.as_bytes().to_vec(),
                            cell.author.index as i64,
                            cell.job.to_vec(),
                            round.clone()
                        ]),
                        cell.gate.outpoint,
                        entries[0].clone(),
                        0,
                    )
                    .actor_input(
                        TOKEN_ACTOR,
                        cell.tokens.clone(),
                        EntryCall::new("transfer").args(args![vec![tokens.clone()], vec![0u8, 0]]),
                        cell.token.outpoint,
                        entries[1].clone(),
                        0,
                    )
                    .input(
                        tagged_point(cell.node, 100, now as u32),
                        entries[2].clone(),
                        vec![],
                        0,
                    )
                    .actor_output(
                        STAKE,
                        next.clone(),
                        CovenantBinding::new(0, cell.gate.covenant_id),
                        KAS,
                    )
                    .actor_output(
                        TOKEN_ACTOR,
                        tokens.clone(),
                        CovenantBinding::new(1, TOKEN.parse()?),
                        KAS,
                    )
                    .actor_output(
                        STAKE,
                        receipt.clone(),
                        CovenantBinding::new(0, cell.gate.covenant_id),
                        KAS / 2,
                    )
                    .output(p2pk(&public(&sponsor)), None, FUND - KAS / 2 - FEE)
                    .payload(payload.clone()),
            )?)
        };
        let unsigned = make(vec![0; 65])?;
        let mut tx = make(signature(&unsigned, &entries, 0, &node))?;
        tx.inputs[2].signature_script = ScriptBuilder::new()
            .add_data(&signature(&tx, &entries, 2, &sponsor))?
            .drain();
        let mass = crate::evidence::pass(
            &format!("publish_receipt_{}", cell.node),
            &mut tx,
            &entries,
            now,
        )?;
        let result = (FEE, mass);
        cell.state = next;
        cell.tokens = tokens;
        cell.gate = successor(&tx, 0, now)?;
        cell.token = successor(&tx, 1, now)?;
        cell.receipt = Some((receipt, successor(&tx, 2, now)?));
        Ok(result)
    }
}
pub struct StakeCell {
    pub state: State,
    pub gate: CovenantOutput,
    pub token: CovenantOutput,
    pub tokens: State,
    pub author: TransactionOutpoint,
    pub node: u16,
    pub job: [u8; 32],
    pub receipt: Option<(State, CovenantOutput)>,
}

// Public deterministic fixture secrets; never wallet identities or live funds.
pub fn node_key(node: u16) -> secp256k1::Keypair {
    use sha2::{Digest, Sha256};
    let mut preimage = b"ORACLE-COLLECT-TEST-NODE".to_vec();
    preimage.extend(node.to_le_bytes());
    let seed = Sha256::digest(preimage);
    secp256k1::Keypair::from_seckey_slice(secp256k1::SECP256K1, &seed).unwrap()
}
pub fn tagged_point(node: u16, tag: u8, index: u32) -> TransactionOutpoint {
    use sha2::{Digest, Sha256};
    let mut preimage = b"ORACLE-COLLECT-TEST-OUTPOINT".to_vec();
    preimage.extend(node.to_le_bytes());
    preimage.push(tag);
    TransactionOutpoint::new(
        hex::encode(Sha256::digest(preimage)).parse().unwrap(),
        index,
    )
}
