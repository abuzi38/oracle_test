//! Pinned payment/stake protocol shared by discovery and the isolated wallet.
//! Chain acceptance and unspentness must still come from the configured node.
use anyhow::{Result, ensure};
use argent_runtime::{ArtifactValue, TxBuilder, state};
use kaspa_consensus_core::tx::{Transaction, TransactionOutpoint, TransactionOutput, UtxoEntry};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
pub mod merkle;
pub use merkle::{Tree, claim_key, root_from_proof};
pub type State = BTreeMap<String, ArtifactValue>;
pub const PAYMENT_ACTOR: &str = "Payment";
pub const STAKE_ACTOR: &str = crate::attested::STAKE_ACTOR;
pub const TOKEN_ACTOR: &str = "kcc20_public_mint::KCC20";
pub const MATURITY_DAA: u64 = 864_000;
pub const REWARD: u64 = 100_000_000;
pub const MAX_BUDGET: u64 = 300 * REWARD;
pub const MIN_STAKE: u64 = 700_000_000_000;
pub const ANSWER_DOMAIN: &[u8] = crate::attested::ANSWER_DOMAIN;
pub const MAX_ANSWER: usize = 49152;
pub fn network_id(network: &str) -> [u8; 32] {
    let mut data = b"ORAKEL-NETWORK\0v1\0".to_vec();
    data.extend_from_slice(network.as_bytes());
    Sha256::digest(data).into()
}
pub use crate::attested::{Artifacts, artifacts};
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct PaymentState {
    pub network: [u8; 32],
    pub job_id: [u8; 32],
    pub original_job_txid: [u8; 32],
    pub owner: [u8; 32],
    pub refund_after: u64,
    pub remaining: u64,
    pub reserve: u64,
    pub paid_root: [u8; 32],
    pub last_answer_hash: [u8; 32],
}
impl PaymentState {
    pub fn new(
        network: [u8; 32],
        job_id: [u8; 32],
        owner: [u8; 32],
        refund_after: u64,
        remaining: u64,
        reserve: u64,
    ) -> Result<Self> {
        let value = Self {
            network,
            job_id,
            original_job_txid: [0; 32],
            owner,
            refund_after,
            remaining,
            reserve,
            paid_root: Tree::new().root(),
            last_answer_hash: [0; 32],
        };
        value.to_state()?;
        Ok(value)
    }
    pub fn to_state(&self) -> Result<State> {
        ensure!(
            self.remaining <= MAX_BUDGET && self.remaining.is_multiple_of(REWARD),
            "invalid payment budget"
        );
        ensure!(
            self.refund_after >= 500_000_000_000 && self.refund_after <= i64::MAX as u64,
            "invalid refund timestamp"
        );
        ensure!(
            self.reserve > 0
                && self
                    .remaining
                    .checked_add(self.reserve)
                    .is_some_and(|v| v <= i64::MAX as u64),
            "invalid payment reserve"
        );
        secp256k1::XOnlyPublicKey::from_slice(&self.owner)?;
        Ok(
            state! {network:self.network,jobId:self.job_id,originalJobTxId:self.original_job_txid,owner:self.owner,
            stakeTokenId:hex::decode(crate::chain::contracts::TOKEN_ID)?,stakeTokenTemplateHash:hex::decode(crate::chain::contracts::TEMPLATE)?,
            stakeTokenPrefixLen:1i64,stakeTokenSuffixLen:3885i64,stakeTokenExtension:vec![0;32],stakeTokenDecimals:8i64,
            refundAfter:self.refund_after as i64,remaining:self.remaining as i64,reserve:self.reserve as i64,paidRoot:self.paid_root,lastAnswerHash:self.last_answer_hash},
        )
    }
    pub fn value(&self) -> Result<u64> {
        self.to_state()?;
        Ok(self.remaining + self.reserve)
    }
}
pub fn payment_state(
    network: [u8; 32],
    job: [u8; 32],
    owner: [u8; 32],
    refund_after: u64,
    budget: u64,
    reserve: u64,
) -> Result<State> {
    PaymentState::new(network, job, owner, refund_after, budget, reserve)?.to_state()
}
pub fn next_payment_state(
    current: &PaymentState,
    node: [u8; 32],
    payload: &[u8],
    proof: &[u8],
) -> Result<PaymentState> {
    current.to_state()?;
    let envelope = crate::attested::ProofEnvelope::decode(payload)?;
    ensure!(
        envelope.answer.network == current.network && envelope.answer.node == node,
        "payment answer identity differs"
    );
    ensure!(
        current.original_job_txid == [0; 32] || envelope.answer.job == current.original_job_txid,
        "payment answer job instance differs"
    );
    let key = claim_key(&current.network, &current.job_id, &node);
    ensure!(
        root_from_proof(key, false, proof) == Some(current.paid_root),
        "already paid or stale Merkle proof"
    );
    let mut next = current.clone();
    next.remaining = next
        .remaining
        .checked_sub(REWARD)
        .ok_or_else(|| anyhow::anyhow!("payment budget exhausted"))?;
    next.paid_root =
        root_from_proof(key, true, proof).ok_or_else(|| anyhow::anyhow!("invalid Merkle proof"))?;
    next.last_answer_hash = Sha256::digest(payload).into();
    next.original_job_txid = envelope.answer.job;
    Ok(next)
}
pub fn validate_payment_output(state: &PaymentState, output: &TransactionOutput) -> Result<()> {
    let arts = artifacts()?;
    let builder = arts.builder()?;
    let expected = builder.genesis_output(PAYMENT_ACTOR, state.to_state()?, state.value()?)?;
    ensure!(
        expected.script_public_key == output.script_public_key && output.value == state.value()?,
        "payment output differs"
    );
    Ok(())
}
pub fn validate_claim_transition(
    tx: &Transaction,
    previous: TransactionOutpoint,
    utxo: &UtxoEntry,
    current: &PaymentState,
    tree: &Tree,
) -> Result<(PaymentState, [u8; 32])> {
    ensure!(
        tx.inputs.len() >= 4 && tx.inputs[2].previous_outpoint == previous,
        "payment input differs"
    );
    validate_payment_output(
        current,
        &TransactionOutput::new(utxo.amount, utxo.script_public_key.clone()),
    )?;
    ensure!(
        tree.root() == current.paid_root,
        "payment journal root differs"
    );
    ensure!(
        tx.payload.len() > ANSWER_DOMAIN.len() + 96 && tx.payload.starts_with(ANSWER_DOMAIN),
        "missing signed job answer"
    );
    let node: [u8; 32] =
        tx.payload[ANSWER_DOMAIN.len() + 64..ANSWER_DOMAIN.len() + 96].try_into()?;
    let key = claim_key(&current.network, &current.job_id, &node);
    let envelope = crate::attested::ProofEnvelope::decode(&tx.payload)?;
    let source_job = if current.original_job_txid == [0; 32] {
        <[u8; 32]>::try_from(previous.transaction_id.as_bytes().as_slice())
            .expect("native transaction ID length")
    } else {
        current.original_job_txid
    };
    ensure!(
        envelope.answer.job == source_job,
        "claim belongs to a different job transaction"
    );
    let next = next_payment_state(current, node, &tx.payload, &tree.proof(key))?;
    let cid = utxo
        .covenant_id
        .ok_or_else(|| anyhow::anyhow!("payment CID missing"))?;
    ensure!(tx.outputs.len() >= 5, "claim outputs missing");
    let mut stake = crate::attested::StakeState::new(
        envelope.answer.network,
        node,
        envelope.stake.amount_atoms,
        envelope.stake.origin_author,
    )?;
    stake.birth_daa = envelope.stake.origin_daa;
    let artifacts = artifacts()?;
    let builder = artifacts.builder()?;
    let receipt = builder.genesis_output(
        crate::attested::STAKE_ACTOR,
        stake.receipt_state(&envelope)?,
        crate::attested::RECEIPT_CARRIER,
    )?;
    let stake_id = hex::encode(crate::attested::builder::canonical_stake_id(
        &builder, &stake,
    )?)
    .parse()?;
    ensure!(
        tx.outputs[4].script_public_key == receipt.script_public_key
            && tx.outputs[4].value == crate::attested::RECEIPT_CARRIER
            && tx.outputs[4].covenant
                == Some(kaspa_consensus_core::tx::CovenantBinding::new(3, stake_id)),
        "claim must preserve authentic published answer receipt"
    );
    validate_payment_output(&next, &tx.outputs[2])?;
    ensure!(
        tx.outputs[2].covenant == Some(kaspa_consensus_core::tx::CovenantBinding::new(2, cid)),
        "payment continuation binding differs"
    );
    let mut code = vec![32];
    code.extend(node);
    code.push(0xac);
    ensure!(
        tx.outputs[3].value == REWARD
            && tx.outputs[3].script_public_key.version() == 0
            && tx.outputs[3].script_public_key.script() == code,
        "reward differs"
    );
    ensure!(
        tx.outputs
            .iter()
            .filter(|o| o.covenant.is_some_and(|c| c.covenant_id == cid))
            .count()
            == 1,
        "payment continuation count differs"
    );
    Ok((next, node))
}
fn native_transaction(value: &serde_json::Value) -> Result<Transaction> {
    crate::chain::rpc::to_native_transaction(value)?
        .try_into()
        .map_err(|e| anyhow::anyhow!("invalid governance transaction: {e}"))
}
fn output_proof(tx: &Transaction, index: usize) -> Result<serde_json::Value> {
    let output = tx
        .outputs
        .get(index)
        .ok_or_else(|| anyhow::anyhow!("missing payment output"))?;
    Ok(
        serde_json::json!({"outpoint":{"transactionId":tx.id().to_string(),"index":index},"utxoEntry":{"amount":output.value.to_string(),"scriptPublicKey":{"version":output.script_public_key.version(),"scriptPublicKey":hex::encode(output.script_public_key.script())},"blockDaaScore":"0","isCoinbase":false,"covenantId":output.covenant.map(|c|c.covenant_id.to_string())}}),
    )
}
fn proof_entry(value: &serde_json::Value) -> Result<(TransactionOutpoint, UtxoEntry)> {
    let o = &value["outpoint"];
    let u = &value["utxoEntry"];
    let number = |v: &serde_json::Value| -> Result<u64> {
        let text = v
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("canonical integer string required"))?;
        let n: u64 = text.parse()?;
        ensure!(n.to_string() == text, "noncanonical integer");
        Ok(n)
    };
    ensure!(
        u["isCoinbase"] == false && u["scriptPublicKey"]["version"] == 0,
        "unsupported payment UTXO"
    );
    let point = TransactionOutpoint::new(
        o["transactionId"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("outpoint ID missing"))?
            .parse()?,
        u32::try_from(
            o["index"]
                .as_u64()
                .ok_or_else(|| anyhow::anyhow!("output index missing"))?,
        )?,
    );
    let entry = UtxoEntry::new(
        number(&u["amount"])?,
        kaspa_consensus_core::tx::ScriptPublicKey::new(
            0,
            hex::decode(
                u["scriptPublicKey"]["scriptPublicKey"]
                    .as_str()
                    .ok_or_else(|| anyhow::anyhow!("script missing"))?,
            )?
            .into(),
        ),
        number(&u["blockDaaScore"])?,
        false,
        Some(
            u["covenantId"]
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("payment covenant ID missing"))?
                .parse()?,
        ),
    );
    Ok((point, entry))
}
/// Called only for a creation transaction already accepted by the synchronized chain.
/// A paid job has exactly one authoritative payment family at output 3 of this TX.
pub fn genesis_head(
    manifest: &serde_json::Value,
    txid: &str,
    transaction: &serde_json::Value,
) -> Result<serde_json::Value> {
    crate::job_builder::validate_payment(manifest)?;
    let tx = native_transaction(transaction)?;
    ensure!(
        tx.id().to_string() == txid,
        "payment genesis transaction ID differs"
    );
    ensure!(
        tx.outputs.len() >= 4 && !tx.inputs.is_empty(),
        "paid creation shape differs"
    );
    let job_hash = crate::protocol::job_hash(manifest)?;
    let job: [u8; 32] = hex::decode(&job_hash)?
        .try_into()
        .map_err(|_| anyhow::anyhow!("invalid job hash"))?;
    let owner: [u8; 32] = hex::decode(
        manifest["owner"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("owner missing"))?,
    )?
    .try_into()
    .map_err(|_| anyhow::anyhow!("invalid owner"))?;
    let deadline = manifest["time"]["end"]
        .as_u64()
        .ok_or_else(|| anyhow::anyhow!("job end missing"))?
        .checked_mul(1000)
        .ok_or_else(|| anyhow::anyhow!("deadline overflow"))?;
    let state = PaymentState::new(
        network_id("kaspa-mainnet"),
        job,
        owner,
        deadline,
        MAX_BUDGET,
        REWARD,
    )?;
    validate_payment_output(&state, &tx.outputs[3])?;
    // Recompute the exact genesis group: no payment CID supplied by a client is accepted.
    let mut canonical = tx.clone();
    canonical.outputs[3].covenant = None;
    let group = kaspa_consensus_core::tx::GenesisCovenantGroup::new(0, vec![3]);
    TxBuilder::populate_genesis_covenants(&mut canonical, &[group])?;
    ensure!(
        canonical.outputs[3].covenant == tx.outputs[3].covenant,
        "payment genesis binding differs"
    );
    Ok(
        serde_json::json!({"payment_id":txid,"job_txid":txid,"paid_job_id":job_hash,"state":state,"utxo":output_proof(&tx,3)?,"paid_keys":[],"closed":false,"manifest":manifest}),
    )
}
/// Replay an accepted spend against the previous canonical state and paid set.
/// It is deliberately not an unconfirmed-mempool admission or signature verifier.
pub fn advance_head(
    head: &serde_json::Value,
    transaction: &serde_json::Value,
) -> Result<serde_json::Value> {
    ensure!(head["closed"] == false, "payment already closed");
    let current: PaymentState = serde_json::from_value(head["state"].clone())?;
    let (point, utxo) = proof_entry(&head["utxo"])?;
    let tx = native_transaction(transaction)?;
    let mut tree = Tree::new();
    let mut nodes = std::collections::BTreeSet::new();
    for value in head["paid_keys"]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("paid set missing"))?
    {
        let node: [u8; 32] = hex::decode(
            value
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("invalid paid key"))?,
        )?
        .try_into()
        .map_err(|_| anyhow::anyhow!("invalid paid key length"))?;
        ensure!(nodes.insert(node), "duplicate paid journal key");
        tree.insert(claim_key(&current.network, &current.job_id, &node));
    }
    ensure!(
        tree.root() == current.paid_root,
        "paid journal root differs"
    );
    let mut next = head.clone();
    if tx.outputs.iter().any(|o| {
        o.covenant
            .is_some_and(|c| Some(c.covenant_id) == utxo.covenant_id)
    }) {
        let (state, node) = validate_claim_transition(&tx, point, &utxo, &current, &tree)?;
        ensure!(nodes.insert(node), "duplicate node reward");
        next["state"] = serde_json::to_value(state)?;
        next["utxo"] = output_proof(&tx, 2)?;
        next["paid_keys"] = serde_json::json!(nodes.iter().map(hex::encode).collect::<Vec<_>>());
    } else {
        ensure!(
            tx.inputs
                .iter()
                .filter(|i| i.previous_outpoint == point)
                .count()
                == 1,
            "payment spend missing"
        );
        ensure!(
            !tx.outputs.iter().any(|o| o
                .covenant
                .is_some_and(|c| Some(c.covenant_id) == utxo.covenant_id)),
            "invalid payment successor"
        );
        let mut spk = vec![32];
        spk.extend(current.owner);
        spk.push(0xac);
        ensure!(
            tx.lock_time >= current.refund_after
                && tx.outputs.iter().any(|o| o.value == utxo.amount
                    && o.script_public_key.version() == 0
                    && o.script_public_key.script() == spk),
            "invalid payment refund"
        );
        next["closed"] = serde_json::json!(true);
    }
    Ok(next)
}
