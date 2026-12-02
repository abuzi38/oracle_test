//! Offline construction: every spent input executes in the pinned Kaspa VM.
//! Live UTXO availability and final confirmation remain the caller's responsibility.
use super::*;
use crate::wallet::native;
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
    Ok(
        state! {amount:amount as i64,owner:node,owner_scheme:0u8,borrow_scheme:0u8,borrow_guard:vec![0;32],extension_commitment:vec![0;32]},
    )
}
pub fn locked_token_state(builder: &TxBuilder<'_>, stake: &StakeState) -> Result<State> {
    let output = builder.genesis_output(STAKE_ACTOR, stake.to_state()?, CARRIER)?;
    Ok(
        state! {amount:stake.amount_atoms as i64,owner:output.script_public_key.script()[2..34].to_vec(),owner_scheme:3u8,borrow_scheme:0u8,borrow_guard:vec![0;32],extension_commitment:vec![0;32]},
    )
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
        ensure!(needed <= ceiling, "fee ceiling exceeded");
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
        return Ok(
            json!({"txid":tx.id().to_string(),"transaction":native::rpc(&tx),"fee_sompi":fee.to_string(),"mass":mass,"inputs":inputs.points.iter().map(|p|json!({"txid":p.transaction_id.to_string(),"index":p.index})).collect::<Vec<_>>(),"input_utxos":inputs.public,"vm_checked":true}),
        );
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
pub(crate) fn descriptor(prepared: &mut Value, stake: &StakeState) -> Result<()> {
    let mut value = json!({"protocol":PROTOCOL,"network_id":hex::encode(stake.network),"node_key":hex::encode(stake.node),"amount_raw":stake.amount_atoms.to_string(),"birth_daa":stake.birth_daa.to_string(),"genesis_atoms":stake.genesis_atoms.to_string(),"genesis_author":{"transactionId":hex::encode(stake.origin_author.txid),"index":stake.origin_author.index}});
    for (field, index) in [("gate", 0usize), ("token", 1usize)] {
        let output = &prepared["transaction"]["outputs"][index];
        value[field] = json!({"outpoint":{"transactionId":prepared["txid"],"index":index},"utxoEntry":{"amount":output["amount"],"scriptPublicKey":output["scriptPublicKey"],"blockDaaScore":"0","isCoinbase":false,"covenantId":output["covenant"]["covenantId"]}});
    }
    prepared["stake_state"] = value;
    Ok(())
}
pub fn stake_from_descriptor(value: &Value) -> Result<StakeState> {
    ensure!(value["protocol"] == PROTOCOL, "stake protocol differs");
    let state = StakeState {
        network: bytes32(&value["network_id"])?,
        node: bytes32(&value["node_key"])?,
        amount_atoms: uint(&value["amount_raw"])?,
        birth_daa: uint(&value["birth_daa"])?,
        genesis_atoms: uint(&value["genesis_atoms"])?,
        origin_author: Outpoint {
            txid: bytes32(&value["genesis_author"]["transactionId"])?,
            index: value["genesis_author"]["index"]
                .as_u64()
                .filter(|n| *n <= u32::MAX as u64)
                .context("invalid genesis author index")? as u32,
        },
    };
    state.to_state()?;
    Ok(state)
}
/// Native CovenantID is reconstructed from the one-output uninitialized Gate
/// genesis, not taken on faith from a node-provided state descriptor.
pub fn canonical_stake_id(builder: &TxBuilder<'_>, stake: &StakeState) -> Result<[u8; 32]> {
    let mut initial = stake.clone();
    initial.birth_daa = 0;
    initial.amount_atoms = initial.genesis_atoms;
    let tx = builder.build_unsigned(
        &TxContext::new()
            .input(
                stake.origin_author.native()?,
                UtxoEntry::new(CARRIER, native::p2pk(&stake.node), 0, false, None),
                vec![],
                0,
            )
            .actor_genesis_output(
                0,
                "launch::stake",
                STAKE_ACTOR,
                initial.to_state()?,
                CARRIER,
            ),
    )?;
    Ok(tx.outputs[0]
        .covenant
        .context("missing genesis covenant")?
        .covenant_id
        .as_bytes())
}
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

fn register(
    request: &Value,
    key: &Keypair,
    builder: &TxBuilder<'_>,
    node: [u8; 32],
) -> Result<Value> {
    let amount = uint(&request["amount_raw"])?;
    let network = bytes32(&request["network_id"])?;
    let mut inputs = Inputs::new();
    let total = inputs.funding(request, &node)?;
    let funding_count = inputs.points.len();
    let stake = StakeState::new(
        network,
        node,
        amount,
        Outpoint::from_native(inputs.points[0]),
    )?;
    let target = locked_token_state(builder, &stake)?;
    let token_list = request["token_utxos"]
        .as_array()
        .filter(|v| (1..=3).contains(&v.len()))
        .context("one to three token inputs required")?;
    let mut token_states = vec![];
    let mut total_atoms = 0u64;
    let mut carrier = 0u64;
    for token in token_list {
        let atoms = uint(&token["amount_raw"])?;
        let state = owned_state(node, atoms)?;
        let index = inputs.push(token)?;
        ensure!(
            inputs.entries[index].covenant_id == Some(crate::chain::contracts::TOKEN_ID.parse()?),
            "wrong token covenant"
        );
        canonical(builder, TOKEN_ACTOR, state.clone(), &inputs.entries[index])?;
        total_atoms = total_atoms
            .checked_add(atoms)
            .context("token amount overflow")?;
        carrier = carrier
            .checked_add(inputs.entries[index].amount)
            .context("token carrier overflow")?;
        token_states.push(state);
    }
    ensure!(
        total_atoms >= amount && total_atoms <= i64::MAX as u64,
        "insufficient or overflowing token amount"
    );
    let has_token_change = total_atoms > amount;
    let mut targets = vec![target.clone()];
    if has_token_change {
        targets.push(owned_state(node, total_atoms - amount)?);
    }
    let prepared = finish(request, key, &inputs, |fee, signatures| {
        let mut context = TxContext::new();
        for index in 0..funding_count {
            let dummy = vec![0; 65];
            let signature = signatures.map_or(&dummy, |s| &s[index]);
            context = context.input(
                inputs.points[index],
                inputs.entries[index].clone(),
                ScriptBuilder::new().add_data(signature)?.drain(),
                0,
            );
        }
        for (j, state) in token_states.iter().enumerate() {
            let index = funding_count + j;
            let signature = signatures.map_or(vec![0; 65], |s| s[index].clone());
            let call = if j == 0 {
                let mut witness = vec![0];
                witness.extend(signature);
                EntryCall::new("transfer").args(args![targets.clone(), witness])
            } else {
                EntryCall::new("transfer_delegator").args(args![signature])
            };
            context = context.actor_input(
                TOKEN_ACTOR,
                state.clone(),
                call,
                inputs.points[index],
                inputs.entries[index].clone(),
                0,
            );
        }
        context = context
            .actor_genesis_output(0, "launch::stake", STAKE_ACTOR, stake.to_state()?, CARRIER)
            .actor_output(
                TOKEN_ACTOR,
                target.clone(),
                CovenantBinding::new(
                    funding_count as u16,
                    crate::chain::contracts::TOKEN_ID.parse()?,
                ),
                carrier,
            );
        if has_token_change {
            context = context.actor_output(
                TOKEN_ACTOR,
                targets[1].clone(),
                CovenantBinding::new(
                    funding_count as u16,
                    crate::chain::contracts::TOKEN_ID.parse()?,
                ),
                CARRIER,
            );
        }
        context = context.output(
            native::p2pk(&node),
            None,
            change(
                total,
                CARRIER + if has_token_change { CARRIER } else { 0 },
                fee,
            )?,
        );
        Ok(builder.build_unsigned(&context)?)
    })?;
    let mut prepared = prepared;
    descriptor(&mut prepared, &stake)?;
    Ok(prepared)
}
fn read_stake(
    request: &Value,
    builder: &TxBuilder<'_>,
    node: [u8; 32],
) -> Result<(Inputs, StakeState, StakeState, State)> {
    let current = stake_from_descriptor(&request["stake"])?;
    ensure!(
        current.node == node && current.network == bytes32(&request["network_id"])?,
        "stake ownership or network differs"
    );
    let mut inputs = Inputs::new();
    inputs.push(&request["stake"]["gate"])?;
    inputs.push(&request["stake"]["token"])?;
    ensure!(
        inputs.points[0].index == 0
            && inputs.points[1].index == 1
            && inputs.points[0].transaction_id == inputs.points[1].transaction_id,
        "stake pair identity differs"
    );
    ensure!(
        inputs.entries[0].amount == CARRIER,
        "stake Gate carrier differs"
    );
    ensure!(
        inputs.entries[1].covenant_id == Some(crate::chain::contracts::TOKEN_ID.parse()?),
        "wrong token covenant"
    );
    ensure!(
        inputs.entries[0].covenant_id.map(|h| h.as_bytes().to_vec())
            == Some(canonical_stake_id(builder, &current)?.to_vec()),
        "stake canonical genesis differs"
    );
    canonical(
        builder,
        STAKE_ACTOR,
        current.to_state()?,
        &inputs.entries[0],
    )?;
    let locked = locked_token_state(builder, &current)?;
    canonical(builder, TOKEN_ACTOR, locked.clone(), &inputs.entries[1])?;
    let mut next = current.clone();
    if next.birth_daa == 0 {
        next.birth_daa = inputs.entries[0].block_daa_score;
        ensure!(
            next.birth_daa > 0 && inputs.entries[1].block_daa_score == next.birth_daa,
            "initial stake has no shared confirmed birth"
        );
    }
    ensure!(
        next.birth_daa <= i64::MAX as u64 - MATURITY_DAA,
        "stake birth overflow"
    );
    Ok((inputs, current, next, locked))
}
fn withdraw(
    request: &Value,
    key: &Keypair,
    builder: &TxBuilder<'_>,
    node: [u8; 32],
) -> Result<Value> {
    let (mut inputs, current, _next, locked) = read_stake(request, builder, node)?;
    let total = inputs.funding(request, &node)?;
    let target = owned_state(node, current.amount_atoms)?;
    finish(request, key, &inputs, |fee, signatures| {
        let signature = signatures.map_or(vec![0; 65], |s| s[0].clone());
        let context = TxContext::new()
            .actor_input(
                STAKE_ACTOR,
                current.to_state()?,
                EntryCall::new("withdraw").args(args![
                    signature,
                    current.origin_author.txid.to_vec(),
                    current.origin_author.index as i64
                ]),
                inputs.points[0],
                inputs.entries[0].clone(),
                0,
            )
            .actor_input(
                TOKEN_ACTOR,
                locked.clone(),
                EntryCall::new("transfer").args(args![vec![target.clone()], vec![0u8, 0]]),
                inputs.points[1],
                inputs.entries[1].clone(),
                0,
            );
        let context = inputs
            .add_funding(context, signatures)?
            .actor_output(
                TOKEN_ACTOR,
                target.clone(),
                CovenantBinding::new(1, crate::chain::contracts::TOKEN_ID.parse()?),
                inputs.entries[1].amount,
            )
            .output(native::p2pk(&node), None, CARRIER)
            .output(native::p2pk(&node), None, change(total, 0, fee)?);
        Ok(builder.build_unsigned(&context)?)
    })
}
fn adjust(
    request: &Value,
    key: &Keypair,
    builder: &TxBuilder<'_>,
    node: [u8; 32],
    increase: bool,
) -> Result<Value> {
    let (mut inputs, current, _, locked) = read_stake(request, builder, node)?;
    let delta = uint(&request["amount_raw"])?;
    ensure!(delta > 0, "positive quantity required");
    let mut next = current.clone();
    next.birth_daa = 0;
    next.amount_atoms = if increase {
        current
            .amount_atoms
            .checked_add(delta)
            .context("stake amount overflow")?
    } else {
        current
            .amount_atoms
            .checked_sub(delta)
            .filter(|n| *n > 0)
            .context("partial withdrawal must leave a positive stake")?
    };
    let target = locked_token_state(builder, &next)?;
    let mut owned = vec![];
    let mut atoms = current.amount_atoms;
    let mut carrier = inputs.entries[1].amount;
    if increase {
        let tokens=request["token_utxos"].as_array().filter(|v|(1..=2).contains(&v.len())).context("topup requires one or two owned token inputs; consolidate fragmented holdings first")?;
        for token in tokens {
            let n = uint(&token["amount_raw"])?;
            let state = owned_state(node, n)?;
            let i = inputs.push(token)?;
            ensure!(
                inputs.entries[i].covenant_id == Some(crate::chain::contracts::TOKEN_ID.parse()?),
                "wrong token covenant"
            );
            canonical(builder, TOKEN_ACTOR, state.clone(), &inputs.entries[i])?;
            atoms = atoms.checked_add(n).context("token amount overflow")?;
            carrier = carrier
                .checked_add(inputs.entries[i].amount)
                .context("carrier overflow")?;
            owned.push(state);
        }
        ensure!(
            atoms >= next.amount_atoms && atoms <= i64::MAX as u64,
            "insufficient or overflowing tokens"
        );
    }
    let return_atoms = if increase {
        atoms - next.amount_atoms
    } else {
        delta
    };
    let mut targets = vec![target.clone()];
    if return_atoms > 0 {
        targets.push(owned_state(node, return_atoms)?);
    }
    let cash = inputs.funding(request, &node)?;
    let prepared = finish(request, key, &inputs, |fee, signatures| {
        let signature = signatures.map_or(vec![0; 65], |s| s[0].clone());
        let mut context = TxContext::new()
            .actor_input(
                STAKE_ACTOR,
                current.to_state()?,
                EntryCall::new(if increase { "topup" } else { "reduce" }).args(args![
                    signature,
                    current.origin_author.txid.to_vec(),
                    current.origin_author.index as i64,
                    next.amount_atoms as i64
                ]),
                inputs.points[0],
                inputs.entries[0].clone(),
                0,
            )
            .actor_input(
                TOKEN_ACTOR,
                locked.clone(),
                EntryCall::new("transfer").args(args![targets.clone(), vec![0u8, 0]]),
                inputs.points[1],
                inputs.entries[1].clone(),
                0,
            );
        for (j, state) in owned.iter().enumerate() {
            let i = j + 2;
            let signature = signatures.map_or(vec![0; 65], |s| s[i].clone());
            context = context.actor_input(
                TOKEN_ACTOR,
                state.clone(),
                EntryCall::new("transfer_delegator").args(args![signature]),
                inputs.points[i],
                inputs.entries[i].clone(),
                0,
            );
        }
        context = inputs
            .add_funding(context, signatures)?
            .actor_output(
                STAKE_ACTOR,
                next.to_state()?,
                CovenantBinding::new(0, inputs.entries[0].covenant_id.context("stake id")?),
                CARRIER,
            )
            .actor_output(
                TOKEN_ACTOR,
                target.clone(),
                CovenantBinding::new(1, crate::chain::contracts::TOKEN_ID.parse()?),
                carrier,
            );
        if return_atoms > 0 {
            context = context.actor_output(
                TOKEN_ACTOR,
                targets[1].clone(),
                CovenantBinding::new(1, crate::chain::contracts::TOKEN_ID.parse()?),
                CARRIER,
            );
        }
        context = context.output(
            native::p2pk(&node),
            None,
            change(cash, if return_atoms > 0 { CARRIER } else { 0 }, fee)?,
        );
        Ok(builder.build_unsigned(&context)?)
    })?;
    let mut result = prepared;
    descriptor(&mut result, &next)?;
    Ok(result)
}
/// Payload-independent receipt recovery. State is reconstructed against the actual
/// script and canonical origin; no JSON answer-envelope compatibility is required.
fn reclaim(
    request: &Value,
    key: &Keypair,
    builder: &TxBuilder<'_>,
    node: [u8; 32],
) -> Result<Value> {
    let state: State = serde_json::from_value(request["receipt"]["state"].clone())?;
    let mut identity = stake_from_descriptor(&request["stake"])?;
    ensure!(
        identity.node == node && identity.network == bytes32(&request["network_id"])?,
        "receipt owner/network differs"
    );
    let mut inputs = Inputs::new();
    inputs.push(&request["receipt"]["utxo"])?;
    canonical(builder, STAKE_ACTOR, state.clone(), &inputs.entries[0])?;
    let mut expected = identity.to_state()?;
    for field in [
        "receipt",
        "birthDaa",
        "jobId",
        "answerHash",
        "round",
        "totalAtoms",
    ] {
        expected.insert(
            field.into(),
            state.get(field).context("receipt state field")?.clone(),
        );
    }
    ensure!(expected == state, "receipt immutable identity differs");
    ensure!(
        state.get("receipt") == Some(&ArtifactValue::Bool(true)),
        "receipt required"
    );
    identity.birth_daa = 0;
    ensure!(
        inputs.entries[0].amount == RECEIPT_CARRIER
            && inputs.entries[0].covenant_id.map(|h| h.as_bytes())
                == Some(canonical_stake_id(builder, &identity)?),
        "receipt carrier/origin differs"
    );
    let cash = inputs.funding(request, &node)?;
    finish(request, key, &inputs, |fee, signatures| {
        let signature = signatures.map_or(vec![0; 65], |s| s[0].clone());
        let context = TxContext::new().actor_input(
            STAKE_ACTOR,
            state.clone(),
            EntryCall::new("reclaim").args(args![
                signature,
                identity.origin_author.txid.to_vec(),
                identity.origin_author.index as i64,
                0i64
            ]),
            inputs.points[0],
            inputs.entries[0].clone(),
            0,
        );
        let context = inputs
            .add_funding(context, signatures)?
            .output(native::p2pk(&node), None, RECEIPT_CARRIER)
            .output(native::p2pk(&node), None, change(cash, 0, fee)?);
        Ok(builder.build_unsigned(&context)?)
    })
}
fn attest(
    request: &Value,
    key: &Keypair,
    builder: &TxBuilder<'_>,
    node: [u8; 32],
) -> Result<Value> {
    use sha2::{Digest, Sha256};
    let (mut inputs, current, next, locked) = read_stake(request, builder, node)?;
    let job = bytes32(&request["job_id"])?;
    let round = uint(&request["round"])?;
    let payload = hex::decode(
        request["payload_hex"]
            .as_str()
            .context("answer payload required")?,
    )?;
    let mut receipt = next.to_state()?;
    receipt.insert("receipt".into(), ArtifactValue::Bool(true));
    receipt.insert("jobId".into(), ArtifactValue::Bytes(job.to_vec()));
    receipt.insert(
        "answerHash".into(),
        ArtifactValue::Bytes(Sha256::digest(&payload).to_vec()),
    );
    receipt.insert(
        "round".into(),
        ArtifactValue::Bytes(round.to_le_bytes().to_vec()),
    );
    let target = locked_token_state(builder, &next)?;
    let cash = inputs.funding(request, &node)?;
    let p = finish(request, key, &inputs, |fee, signatures| {
        let sig = signatures.map_or(vec![0; 65], |s| s[0].clone());
        let context = TxContext::new()
            .actor_input(
                STAKE_ACTOR,
                current.to_state()?,
                EntryCall::new("attest").args(args![
                    sig,
                    current.origin_author.txid.to_vec(),
                    current.origin_author.index as i64,
                    job.to_vec(),
                    round.to_le_bytes().to_vec()
                ]),
                inputs.points[0],
                inputs.entries[0].clone(),
                0,
            )
            .actor_input(
                TOKEN_ACTOR,
                locked.clone(),
                EntryCall::new("transfer").args(args![vec![target.clone()], vec![0u8, 0]]),
                inputs.points[1],
                inputs.entries[1].clone(),
                0,
            );
        let context = inputs
            .add_funding(context, signatures)?
            .actor_output(
                STAKE_ACTOR,
                next.to_state()?,
                CovenantBinding::new(0, inputs.entries[0].covenant_id.context("stake id")?),
                CARRIER,
            )
            .actor_output(
                TOKEN_ACTOR,
                target.clone(),
                CovenantBinding::new(1, crate::chain::contracts::TOKEN_ID.parse()?),
                inputs.entries[1].amount,
            )
            .actor_output(
                STAKE_ACTOR,
                receipt.clone(),
                CovenantBinding::new(0, inputs.entries[0].covenant_id.context("stake id")?),
                RECEIPT_CARRIER,
            )
            .output(
                native::p2pk(&node),
                None,
                change(cash, RECEIPT_CARRIER, fee)?,
            )
            .payload(payload.clone());
        Ok(builder.build_unsigned(&context)?)
    })?;
    let mut p = p;
    descriptor(&mut p, &next)?;
    let tx: Transaction =
        crate::chain::rpc::to_native_transaction(&p["transaction"])?.try_into()?;
    p["receipt"] = json!({"state":receipt,"utxo":proof_for(&tx,2)});
    Ok(p)
}
fn proof_for(tx: &Transaction, index: usize) -> Value {
    let o = &tx.outputs[index];
    let mut u = json!({"amount":o.value.to_string(),"scriptPublicKey":{"version":o.script_public_key.version(),"scriptPublicKey":hex::encode(o.script_public_key.script())},"blockDaaScore":"0","isCoinbase":false});
    if let Some(c) = o.covenant {
        u["covenantId"] = json!(c.covenant_id.to_string());
    }
    json!({"outpoint":{"transactionId":tx.id().to_string(),"index":index},"utxoEntry":u})
}
