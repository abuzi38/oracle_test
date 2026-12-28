//! The pinned Fifty2 profile. Pure builders: no keys, network or wallet IO.
use crate::transactions::encoding::{decode_i64 as read, encode_i64 as integer};
use anyhow::{Context, Result, bail, ensure};
use argent_artifact::Artifact;
use argent_runtime::{
    ArtifactBundle, ArtifactValue, CovenantOutput, EntryCall, TxBuilder, TxContext, args, state,
};
use kaspa_consensus_core::tx::{
    CovenantBinding, PopulatedTransaction, ScriptPublicKey, Transaction, TransactionOutpoint,
    UtxoEntry,
};
use kaspa_txscript::script_builder::ScriptBuilder;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
pub type State = BTreeMap<String, ArtifactValue>;
pub type Origin = TransactionOutpoint;
pub const KAS: u64 = 100_000_000;
pub const REWARD: u64 = 2 * KAS;
pub const STAKE_ATOMS: i64 = 700_000_000_000;
pub const PLEDGE_ATOMS: i64 = 21_000_000_000;
pub const WAIT: u64 = 864_000;
pub const JOB: &str = "oracle_fifty::Job";
pub const STAKE: &str = "attested_stake::Stake";
pub const TOKEN_ACTOR: &str = "kcc20_public_mint::KCC20";
pub const PLEDGE: &str = "job_pledge::Pledge";
pub const CALLER: &str = "fifty_consumer::Consumer";
pub const TOKEN: &str = "bc25bca8b5a69315aac8513a8d44cf61fb8a91fe6b87d20be718e38fed42039e";
pub const TEMPLATE: &str = "9703112ee6e3555107cd168858992b77d3b74f655205b2b463b1f9ec2ec73cf7";
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct ChainCell {
    pub actor: String,
    pub state: State,
    pub outpoint: TransactionOutpoint,
    pub utxo: UtxoEntry,
}
impl ChainCell {
    pub fn id(&self) -> Result<kaspa_consensus_core::Hash> {
        self.utxo.covenant_id.context("missing covenant id")
    }
    pub fn from_tx(
        tx: &Transaction,
        index: u32,
        daa: u64,
        actor: impl Into<String>,
        state: State,
    ) -> Result<Self> {
        let mut c = CovenantOutput::from_tx(tx, index)?;
        c.utxo.block_daa_score = daa;
        Ok(Self {
            actor: actor.into(),
            state,
            outpoint: c.outpoint,
            utxo: c.utxo,
        })
    }
}
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct FundingInput {
    pub outpoint: TransactionOutpoint,
    pub utxo: UtxoEntry,
    pub change_script: ScriptPublicKey,
    pub fee: u64,
}
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct AdmissionRequest {
    pub job: ChainCell,
    pub stake: ChainCell,
    pub token: ChainCell,
    pub receipt: ChainCell,
    pub job_origin: Origin,
    pub stake_origin: Origin,
    #[serde(with = "wire41")]
    pub value: [u8; 41],
    pub funding: FundingInput,
    pub current_daa: u64,
}
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct ReceiptRequest {
    pub job: ChainCell,
    pub job_origin: Origin,
    pub stake: ChainCell,
    pub token: ChainCell,
    pub stake_origin: Origin,
    #[serde(with = "wire41")]
    pub value: [u8; 41],
    pub funding: FundingInput,
}
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct ActivationRequest {
    pub job: ChainCell,
    pub pledge: ChainCell,
    pub token: ChainCell,
    pub job_origin: Origin,
    pub consumer: Option<ChainCell>,
    pub manifest: Vec<u8>,
    pub funding: FundingInput,
}
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct GenesisRequest {
    pub network: [u8; 32],
    pub manifest: Vec<u8>,
    pub query_at: i64,
    pub wallet_owner: [u8; 32],
    pub caller_id: [u8; 32],
    pub source_count: i64,
    pub token: ChainCell,
    pub funding: FundingInput,
}
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct FinalizeRequest {
    pub job: ChainCell,
    pub pledge: ChainCell,
    pub token: ChainCell,
    pub job_origin: Origin,
    pub consumer: Option<ChainCell>,
    pub funding: FundingInput,
}
#[derive(Clone, Debug)]
pub struct JobView {
    pub phase: u8,
    pub count: usize,
    pub records: Vec<Vec<u8>>,
    pub median: [u8; 41],
    pub birth_daa: u64,
    pub network: [u8; 32],
    pub manifest_hash: [u8; 32],
}
#[derive(Clone)]
pub(crate) struct Slot {
    pub(crate) input: usize,
    pub(crate) entry: String,
}
/// Sign on `transaction` only after `prepare_for_signing`. Once signatures are
/// attached no output, payload, compute budget or storage mass may be changed.
pub struct PreparedTransaction {
    pub transaction: Transaction,
    pub entries: Vec<UtxoEntry>,
    pub next_states: Vec<(u32, String, State)>,
    pub signature_slots: Vec<usize>,
    slots: Vec<Slot>,
    budgets: Vec<u16>,
}
impl PreparedTransaction {
    pub fn complete_signatures(
        &self,
        signatures: &BTreeMap<usize, Vec<u8>>,
    ) -> Result<Transaction> {
        ensure!(
            signatures.len() == self.signature_slots.len(),
            "exact signature set required"
        );
        let mut tx = self.transaction.clone();
        for &i in &self.signature_slots {
            let sig = signatures.get(&i).context("missing signature")?;
            ensure!(sig.len() == 65 && sig[64] == 1, "SIGALL signature required");
            if let Some(slot) = self.slots.iter().find(|s| s.input == i) {
                replace_signature(
                    &mut tx.inputs[i].signature_script,
                    sig,
                    slot.entry == "transfer",
                )?;
            } else {
                tx.inputs[i].signature_script = ScriptBuilder::new().add_data(sig)?.drain();
            }
        }
        tx.finalize();
        Ok(tx)
    }
    /// Resolve compute/storage mass before generating SIGALL signatures.
    pub fn prepare_for_signing(&mut self) -> Result<()> {
        use kaspa_consensus_core::{config::params::MAINNET_PARAMS, mass::MassCalculator};
        // Conservative fixed per-entry commitments; verified on the signed clone.
        for (input, budget) in self.transaction.inputs.iter_mut().zip(&self.budgets) {
            input.compute_commit = kaspa_consensus_core::mass::ComputeBudget(*budget).into();
        }
        let calculator = MassCalculator::new_with_consensus_params(&MAINNET_PARAMS);
        let mass = calculator
            .calc_contextual_masses(&PopulatedTransaction::new(
                &self.transaction,
                self.entries.clone(),
            ))
            .context("contextual mass")?;
        self.transaction.set_storage_mass(mass.storage_mass);
        self.transaction.finalize();
        Ok(())
    }
}
#[derive(Clone)]
pub struct FiftyAdapter {
    artifacts: std::sync::Arc<[Artifact]>,
}
fn bytes<'a>(s: &'a State, k: &str) -> Result<&'a [u8]> {
    match s.get(k) {
        Some(ArtifactValue::Bytes(v)) => Ok(v),
        _ => bail!("missing bytes {k}"),
    }
}
fn int(s: &State, k: &str) -> Result<i64> {
    match s.get(k) {
        Some(ArtifactValue::Int(v)) => Ok(*v),
        Some(ArtifactValue::Byte(v)) => Ok(*v as i64),
        _ => bail!("missing int {k}"),
    }
}
fn boolean(s: &State, k: &str) -> Result<bool> {
    match s.get(k) {
        Some(ArtifactValue::Bool(v)) => Ok(*v),
        _ => bail!("missing bool {k}"),
    }
}
fn positive(raw: &[u8]) -> Result<u64> {
    let n = read(raw)?;
    ensure!(n >= 0, "negative unsigned integer");
    Ok(n as u64)
}
fn hash(data: impl AsRef<[u8]>) -> [u8; 32] {
    Sha256::digest(data).into()
}
fn context(network: &[u8; 32], id: &[u8; 32], manifest: &[u8; 32]) -> [u8; 32] {
    let mut b = b"ORAKEL-50-CONTEXT".to_vec();
    b.extend(network);
    b.extend(id);
    b.extend(manifest);
    b.extend([0; 8]);
    hash(b)
}
pub fn answer_payload(
    network: &[u8; 32],
    job: &[u8; 32],
    node: &[u8; 32],
    value: &[u8; 41],
) -> Vec<u8> {
    let mut b = b"ORAKEL-JOB-ANSWER\0v2\0".to_vec();
    b.extend(network);
    b.extend(job);
    b.extend(node);
    b.extend([0; 8]);
    b.extend(b"EXACT64");
    b.extend(value);
    b
}
fn p2pk(key: &[u8]) -> Result<ScriptPublicKey> {
    ensure!(key.len() == 32, "pubkey width");
    let mut s = vec![32];
    s.extend(key);
    s.push(0xac);
    Ok(ScriptPublicKey::new(0, s.into()))
}
fn change(f: &FundingInput, extra: u64) -> Result<u64> {
    ensure!(
        f.utxo.covenant_id.is_none(),
        "ordinary fee funding required"
    );
    ensure!(f.fee > 0, "positive fee required");
    f.utxo
        .amount
        .checked_sub(extra)
        .and_then(|v| v.checked_sub(f.fee))
        .filter(|n| *n > 0)
        .context("insufficient separate fee funding")
}
fn fund(ctx: TxContext<'static>, f: &FundingInput) -> TxContext<'static> {
    ctx.input(f.outpoint, f.utxo.clone(), vec![0u8; 66], 0)
}
fn actor(
    ctx: TxContext<'static>,
    c: &ChainCell,
    entry: &str,
    args: Vec<argent_runtime::ArgValue>,
) -> TxContext<'static> {
    ctx.actor_input(
        c.actor.as_str(),
        c.state.clone(),
        EntryCall::new(entry.to_string()).args(args),
        c.outpoint,
        c.utxo.clone(),
        0,
    )
}
fn slot(
    input: usize,
    _c: &ChainCell,
    entry: &str,
    _args: Vec<argent_runtime::ArgValue>,
    _argument: usize,
) -> Slot {
    Slot {
        input,
        entry: entry.into(),
    }
}
fn token_state(amount: i64, owner: Vec<u8>, scheme: u8) -> State {
    state! {amount:amount,owner:owner,owner_scheme:scheme,borrow_scheme:0u8,borrow_guard:vec![0;32],extension_commitment:vec![0;32]}
}
fn stake_atoms(state: &State) -> Result<i64> {
    ensure!(
        !state.contains_key("lockedAtoms"),
        "unsupported legacy stake layout"
    );
    read(bytes(state, "totalAtoms")?)
}
fn validate_stake_token(stake: &ChainCell, token: &ChainCell) -> Result<()> {
    ensure!(token.id()?.to_string() == TOKEN, "stake token id");
    ensure!(
        int(&token.state, "amount")? == stake_atoms(&stake.state)?
            && stake_atoms(&stake.state)? >= STAKE_ATOMS,
        "locked tokens"
    );
    ensure!(
        int(&stake.state, "tokenDecimals")? == 8
            && bytes(&stake.state, "tokenId")? == hex::decode(TOKEN)?
            && bytes(&stake.state, "tokenTemplateHash")? == hex::decode(TEMPLATE)?,
        "token profile"
    );
    ensure!(
        int(&token.state, "owner_scheme")? == 3,
        "token covenant ownership"
    );
    ensure!(
        bytes(&token.state, "owner")? == &stake.utxo.script_public_key.script()[2..34],
        "token gate owner"
    );
    Ok(())
}
fn initial_data() -> Vec<u8> {
    let mut d = vec![0; 6172];
    d[9..41].copy_from_slice(&NodeTree::new().root());
    d
}
fn replace_signature(script: &mut [u8], sig: &[u8], token: bool) -> Result<()> {
    let mut cursor = 0;
    let mut found = None;
    while cursor < script.len() {
        let op = script[cursor];
        cursor += 1;
        let length = match op {
            1..=75 => op as usize,
            76 => {
                ensure!(cursor < script.len(), "pushdata1");
                let n = script[cursor] as usize;
                cursor += 1;
                n
            }
            77 => {
                ensure!(cursor + 2 <= script.len(), "pushdata2");
                let n = u16::from_le_bytes(script[cursor..cursor + 2].try_into()?) as usize;
                cursor += 2;
                n
            }
            78 => {
                ensure!(cursor + 4 <= script.len(), "pushdata4");
                let n = u32::from_le_bytes(script[cursor..cursor + 4].try_into()?) as usize;
                cursor += 4;
                n
            }
            _ => continue,
        };
        ensure!(cursor + length <= script.len(), "push bounds");
        let data = &script[cursor..cursor + length];
        let offset = if token { 1 } else { 0 };
        if length == 65 + offset && data.iter().all(|b| *b == 0) {
            ensure!(found.is_none(), "ambiguous signature placeholder");
            found = Some(cursor + offset);
        }
        cursor += length;
    }
    let start = found.context("signature placeholder missing")?;
    script[start..start + 65].copy_from_slice(sig);
    Ok(())
}
mod wire41 {
    use serde::{Deserialize, Deserializer, Serializer, de::Error};
    pub fn serialize<S: Serializer>(v: &[u8; 41], s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(v.iter())
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<[u8; 41], D::Error> {
        let v = Vec::<u8>::deserialize(d)?;
        v.try_into()
            .map_err(|_| D::Error::custom("EXACT64 requires 41 bytes"))
    }
}

mod adapter;
mod discovery_compat;
mod inspection;
pub(crate) use inspection::{
    JobCandidates, Phase0Evidence, initial_job_candidates, match_job_candidate,
    reconstruct_companion_cells, successor_job_candidates,
};
mod funding;
mod median;
mod smt;
pub use crate::kaspa::fifty_discovery::parse_manifest_payload;
pub use crate::sources::{parse_decimal, validate_decimal};
use median::median;
use smt::{NodeTree, record_leaf};

/// Select only an exact pinned script/state match; state hints alone never select a program.
pub fn adapter_for_cell(cell: &ChainCell) -> Result<FiftyAdapter> {
    if cell.state.contains_key("rewardSompi") {
        let adapter = crate::fifty_v4::embedded()?;
        adapter.validate_cell(cell)?;
        adapter.reward(cell)?;
        return Ok(adapter);
    }
    let current = crate::fifty_v3::embedded()?;
    if current.validate_cell(cell).is_ok() {
        return Ok(current);
    }
    let legacy = crate::fifty_v2::embedded()?;
    legacy.validate_cell(cell)?;
    Ok(legacy)
}
