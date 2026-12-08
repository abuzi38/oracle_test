//! Offline construction: every spent input executes in the pinned Kaspa VM.
//! Live UTXO availability and final confirmation remain the caller's responsibility.
use super::*;
use crate::transactions::native;
use anyhow::{Context, bail};
use argent_runtime::{EntryCall, TxContext, args};
use kaspa_consensus_core::{
    hashing::{
        sighash::{SigHashReusedValuesUnsync, calc_schnorr_signature_hash},
        sighash_type::SIG_HASH_ALL,
    },
    tx::{CovenantBinding, PopulatedTransaction, Transaction, TransactionOutpoint, UtxoEntry},
};
use kaspa_txscript::script_builder::ScriptBuilder;
use secp256k1::{Keypair, Message, SECP256K1};
use serde_json::{Value, json};
fn boxed<T>(value: std::result::Result<T, Box<dyn std::error::Error>>) -> Result<T> {
    value.map_err(|e| anyhow::anyhow!(e.to_string()))
}
fn uint(value: &Value) -> Result<u64> {
    let text = value
        .as_str()
        .context("canonical integer string required")?;
    let n: u64 = text.parse()?;
    ensure!(n.to_string() == text, "noncanonical integer string");
    Ok(n)
}
fn bytes32(value: &Value) -> Result<[u8; 32]> {
    let text = crate::protocol::hex32(value)?;
    Ok(hex::decode(text)?.try_into().expect("validated length"))
}
fn owned_state(node: [u8; 32], amount: u64) -> Result<State> {
    ensure!(
        amount > 0 && amount <= i64::MAX as u64,
        "invalid token amount"
    );
    Ok(state! {
        amount: amount as i64,
        owner: node,
        owner_scheme: 0u8,
        borrow_scheme: 0u8,
        borrow_guard: vec![0;32],
        extension_commitment: vec![0;32]
    })
}
pub fn locked_token_state(builder: &TxBuilder<'_>, stake: &StakeState) -> Result<State> {
    let output = builder.genesis_output(STAKE_ACTOR, stake.to_state()?, CARRIER)?;
    Ok(state! {
        amount: stake.amount_atoms as i64,
        owner: output.script_public_key.script()[2..34].to_vec(),
        owner_scheme: 3u8,
        borrow_scheme: 0u8,
        borrow_guard: vec![0;32],
        extension_commitment: vec![0;32]
    })
}
struct Inputs {
    points: Vec<TransactionOutpoint>,
    entries: Vec<UtxoEntry>,
    public: Vec<Value>,
    funding_start: usize,
}
impl Inputs {
    fn new() -> Self {
        Self {
            points: vec![],
            entries: vec![],
            public: vec![],
            funding_start: 0,
        }
    }
    fn push(&mut self, proof: &Value) -> Result<usize> {
        let (point, entry) = boxed(native::entry(proof))?;
        ensure!(!self.points.contains(&point), "duplicate transaction input");
        let index = self.entries.len();
        self.points.push(point);
        self.entries.push(entry);
        self.public.push(proof.clone());
        Ok(index)
    }
    fn funding(&mut self, request: &Value, node: &[u8; 32]) -> Result<u64> {
        self.funding_start = self.points.len();
        let inputs = request["funding_utxos"]
            .as_array()
            .filter(|v| !v.is_empty())
            .context("separate owned KAS funding required")?;
        let mut total = 0u64;
        for input in inputs {
            let index = self.push(input)?;
            let entry = &self.entries[index];
            ensure!(
                entry.covenant_id.is_none() && entry.script_public_key == native::p2pk(node),
                "funding must be ordinary same-key KAS"
            );
            total = total
                .checked_add(entry.amount)
                .context("funding total overflow")?;
        }
        Ok(total)
    }
    fn add_funding<'a>(
        &self,
        mut context: TxContext<'a>,
        signatures: Option<&[Vec<u8>]>,
    ) -> Result<TxContext<'a>> {
        for index in self.funding_start..self.entries.len() {
            let dummy = vec![0; 65];
            let signature = signatures.map_or(&dummy, |v| &v[index]);
            context = context.input(
                self.points[index],
                self.entries[index].clone(),
                ScriptBuilder::new().add_data(signature)?.drain(),
                0,
            );
        }
        Ok(context)
    }
}
fn signature(
    tx: &Transaction,
    entries: &[UtxoEntry],
    index: usize,
    key: &Keypair,
) -> Result<Vec<u8>> {
    let digest = calc_schnorr_signature_hash(
        &PopulatedTransaction::new(tx, entries.to_vec()),
        index,
        SIG_HASH_ALL,
        &SigHashReusedValuesUnsync::new(),
    );
    let mut signature = SECP256K1
        .sign_schnorr_no_aux_rand(&Message::from_digest_slice(&digest.as_bytes())?, key)
        .as_ref()
        .to_vec();
    signature.push(1);
    Ok(signature)
}
fn finish<F>(request: &Value, key: &Keypair, inputs: &Inputs, assemble: F) -> Result<Value>
where
    F: Fn(u64, Option<&[Vec<u8>]>) -> Result<Transaction>,
{
    let policy = boxed(native::FeePolicy::from_request(request))?;
    let ceiling = uint(&request["max_fee_sompi"])?;
    ensure!(ceiling > 0, "positive fee ceiling required");
    let mut fee = 10_000;
    for _ in 0..32 {
        let unsigned = assemble(fee, None)?;
        let signatures = (0..inputs.entries.len())
            .map(|i| signature(&unsigned, &inputs.entries, i, key))
            .collect::<Result<Vec<_>>>()?;
        let mut tx = assemble(fee, Some(&signatures))?;
        argent_runtime::execute_transaction_with_covenants(&mut tx, inputs.entries.clone())?;
        let mass = boxed(native::mass(&mut tx, &inputs.entries))?;
        let needed = boxed(policy.required(mass, &tx))?;
        if needed > ceiling {
            return Err(crate::wallet::FeeCeilingExceeded {
                required: needed,
                ceiling,
            }
            .into());
        }
        if fee < needed {
            fee = needed;
            continue;
        }
        for index in 0..inputs.entries.len() {
            argent_runtime::execute_input_with_covenants(&tx, inputs.entries.clone(), index)?;
        }
        let total_in = inputs
            .entries
            .iter()
            .try_fold(0u64, |sum, e| sum.checked_add(e.amount))
            .context("input value overflow")?;
        let total_out = tx
            .outputs
            .iter()
            .try_fold(0u64, |sum, o| sum.checked_add(o.value))
            .context("output value overflow")?;
        ensure!(
            total_in.checked_sub(total_out) == Some(fee),
            "native value conservation differs"
        );
        return Ok(json!({
            "txid": tx.id().to_string(),
            "transaction": native::rpc(&tx),
            "fee_sompi": fee.to_string(),
            "mass": mass,
            "inputs": inputs.points.iter().map(|p|json!({"txid":p.transaction_id.to_string(),"index":p.index})).collect::<Vec<_>>(),
            "input_utxos": inputs.public,
            "vm_checked": true
        }));
    }
    bail!("fee convergence failed")
}
fn canonical(builder: &TxBuilder<'_>, actor: &str, state: State, entry: &UtxoEntry) -> Result<()> {
    ensure!(entry.covenant_id.is_some(), "missing covenant ID");
    let expected = builder.covenant_utxo(
        actor,
        state,
        entry.amount,
        entry.block_daa_score,
        false,
        entry.covenant_id,
    )?;
    ensure!(
        expected.script_public_key == entry.script_public_key,
        "input does not match canonical covenant"
    );
    Ok(())
}
fn change(total: u64, carrier: u64, fee: u64) -> Result<u64> {
    total
        .checked_sub(carrier)
        .and_then(|n| n.checked_sub(fee))
        .filter(|n| *n >= 10_000)
        .ok_or_else(|| anyhow::Error::new(crate::wallet::InsufficientFunding))
}

mod adjust;
mod receipts;
mod register;
mod state;
use adjust::{adjust, withdraw};
use receipts::{attest, reclaim};
use register::register;
pub(crate) use state::descriptor;
use state::read_stake;
pub use state::{canonical_stake_id, stake_from_descriptor};

pub fn build(operation: &str, request: &Value, key: &Keypair) -> Result<Value> {
    let node = key.x_only_public_key().0.serialize();
    ensure!(
        bytes32(&request["node_key"])? == node,
        "request node differs from signer"
    );
    let artifacts = super::artifacts()?;
    let builder = artifacts.builder()?;
    match operation {
        "stake-v5-register" => register(request, key, &builder, node),
        "stake-v5-topup" => adjust(request, key, &builder, node, true),
        "stake-v5-withdraw-partial" => adjust(request, key, &builder, node, false),
        "stake-v5-withdraw" => withdraw(request, key, &builder, node),
        "stake-v5-reclaim" => reclaim(request, key, &builder, node),
        "stake-v5-attest" => attest(request, key, &builder, node),
        _ => bail!("unknown stake-v5 operation"),
    }
}

fn proof_for(tx: &Transaction, index: usize) -> Value {
    let o = &tx.outputs[index];
    let mut u = json!({
        "amount": o.value.to_string(),
        "scriptPublicKey": {"version":o.script_public_key.version(),"scriptPublicKey":hex::encode(o.script_public_key.script())},
        "blockDaaScore": "0",
        "isCoinbase": false
    });
    if let Some(c) = o.covenant {
        u["covenantId"] = json!(c.covenant_id.to_string());
    }
    json!({"outpoint":{"transactionId":tx.id().to_string(),"index":index},"utxoEntry":u})
}
