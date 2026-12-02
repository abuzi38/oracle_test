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
    tx::{CovenantBinding, PopulatedTransaction, Transaction, UtxoEntry},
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
                !entry.is_coinbase
                    && entry.covenant_id.is_none()
                    && entry.script_public_key == native::p2pk(node),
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
fn descriptor(prepared: &mut Value, stake: &StakeState) -> Result<()> {
    let mut value = json!({"protocol":PROTOCOL,"network_id":hex::encode(stake.network),"node_key":hex::encode(stake.node),"amount_raw":stake.amount_atoms.to_string(),"birth_daa":stake.birth_daa.to_string(),"genesis_author":{"transactionId":hex::encode(stake.origin_author.txid),"index":stake.origin_author.index}});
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
        "attested-register" => register(request, key, &builder, node),
        "attested-answer" => answer(request, key, &builder, node),
        "attested-withdraw" => withdraw(request, key, &builder, node),
        "attested-claim" => claim(request, key, &builder, node),
        "attested-reclaim" => reclaim(request, key, &builder, node),
        _ => bail!("unknown attested operation"),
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
fn answer(
    request: &Value,
    key: &Keypair,
    builder: &TxBuilder<'_>,
    node: [u8; 32],
) -> Result<Value> {
    let (mut inputs, current, next, locked) = read_stake(request, builder, node)?;
    let inner = &request["answer"];
    crate::protocol::fields(inner, &["round", "observed_at", "values"], &[])?;
    let envelope = ProofEnvelope {
        protocol: PROTOCOL,
        answer: Answer {
            network: current.network,
            job: bytes32(&request["job_id"])?,
            node,
            round: inner["round"].as_u64().context("answer round required")?,
            observed_at: inner["observed_at"]
                .as_u64()
                .context("answer observation time required")?,
            values: inner["values"]
                .as_array()
                .context("source values required")?
                .clone(),
        },
        stake: StakeAttestation {
            token: hex::decode(crate::chain::contracts::TOKEN_ID)?
                .try_into()
                .expect("pinned token length"),
            amount_atoms: current.amount_atoms,
            origin_daa: next.birth_daa,
            gate_birth_daa: current.birth_daa,
            origin_author: current.origin_author,
            gate_input: Outpoint::from_native(inputs.points[0]),
            token_input: Outpoint::from_native(inputs.points[1]),
            stake_id: canonical_stake_id(builder, &current)?,
        },
    };
    let payload = envelope.encode()?;
    let receipt = next.receipt_state(&envelope)?;
    let target = locked_token_state(builder, &next)?;
    let total = inputs.funding(request, &node)?;
    let mut prepared = finish(request, key, &inputs, |fee, signatures| {
        let signature = signatures.map_or(vec![0; 65], |s| s[0].clone());
        let mut context = TxContext::new()
            .payload(payload.clone())
            .actor_input(
                STAKE_ACTOR,
                current.to_state()?,
                EntryCall::new("attest").args(args![
                    signature,
                    current.origin_author.txid.to_vec(),
                    current.origin_author.index as i64,
                    envelope.answer.job,
                    envelope.answer.round.to_le_bytes().to_vec()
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
        context = inputs
            .add_funding(context, signatures)?
            .actor_output(
                STAKE_ACTOR,
                next.to_state()?,
                CovenantBinding::new(
                    0,
                    inputs.entries[0]
                        .covenant_id
                        .context("stake covenant missing")?,
                ),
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
                CovenantBinding::new(
                    0,
                    inputs.entries[0]
                        .covenant_id
                        .context("stake covenant missing")?,
                ),
                RECEIPT_CARRIER,
            )
            .output(
                native::p2pk(&node),
                None,
                change(total, RECEIPT_CARRIER, fee)?,
            );
        Ok(builder.build_unsigned(&context)?)
    })?;
    descriptor(&mut prepared, &next)?;
    prepared["envelope"] = serde_json::to_value(&envelope)?;
    prepared["answer_hash"] = json!(hex::encode(envelope.digest()?));
    prepared["covenant_output_index"] = json!(2);
    prepared["covenant_id"] = json!(hex::encode(envelope.stake.stake_id));
    Ok(prepared)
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
/// The already published statement is reused byte-for-byte; current stake
/// outpoints belong to this transaction, never silently rewritten into it.
fn claim(request: &Value, key: &Keypair, builder: &TxBuilder<'_>, node: [u8; 32]) -> Result<Value> {
    let (mut inputs, current, next, locked) = read_stake(request, builder, node)?;
    ensure!(
        current.birth_daa > 0,
        "an attested answer must initialize the stake before claiming"
    );
    let deadline = current
        .birth_daa
        .checked_add(MATURITY_DAA)
        .context("stake maturity overflow")?;
    ensure!(
        uint(&request["observed_daa_score"])? > deadline,
        "stake maturity requires a later accepted DAA score"
    );
    let mut payment: crate::governance::PaymentState =
        serde_json::from_value(request["payment"]["state"].clone())?;
    inputs.push(&request["payment"]["utxo"])?;
    canonical(
        builder,
        "attested_payment::Payment",
        payment.to_state()?,
        &inputs.entries[2],
    )?;
    ensure!(
        inputs.entries[2].amount == payment.value()?,
        "payment carrier value differs"
    );
    let raw = hex::decode(
        request["answer_hex"]
            .as_str()
            .context("published answer payload required")?,
    )?;
    let envelope = ProofEnvelope::decode(&raw)?;
    let source_job = if payment.original_job_txid == [0; 32] {
        inputs.points[2].transaction_id.as_bytes()
    } else {
        payment.original_job_txid
    };
    ensure!(
        envelope.answer.node == node
            && envelope.answer.network == payment.network
            && envelope.answer.job == source_job,
        "published answer identity differs from payment"
    );
    let proof = hex::decode(
        request["proof_hex"]
            .as_str()
            .context("Merkle proof required")?,
    )?;
    let claim_key = crate::governance::claim_key(&payment.network, &payment.job_id, &node);
    ensure!(
        crate::governance::root_from_proof(claim_key, false, &proof) == Some(payment.paid_root),
        "already paid or stale Merkle proof"
    );
    let previous_payment = payment.clone();
    payment.original_job_txid = source_job;
    payment.remaining = payment
        .remaining
        .checked_sub(CARRIER)
        .context("payment budget exhausted")?;
    payment.paid_root = crate::governance::root_from_proof(claim_key, true, &proof)
        .context("invalid Merkle proof")?;
    payment.last_answer_hash = envelope.digest()?;
    let receipt_stake = StakeState {
        network: envelope.answer.network,
        node,
        amount_atoms: envelope.stake.amount_atoms,
        origin_author: envelope.stake.origin_author,
        birth_daa: envelope.stake.origin_daa,
    };
    ensure!(
        serde_json::to_value(&envelope)? == request["receipt"]["envelope"]
            && receipt_stake.amount_atoms == current.amount_atoms
            && receipt_stake.birth_daa == current.birth_daa
            && receipt_stake.origin_author == current.origin_author,
        "claim receipt stake differs"
    );
    let receipt = receipt_stake.receipt_state(&envelope)?;
    inputs.push(&request["receipt"]["utxo"])?;
    ensure!(
        inputs.entries[3].amount == RECEIPT_CARRIER
            && inputs.entries[3].covenant_id == inputs.entries[0].covenant_id,
        "claim receipt identity differs"
    );
    canonical(builder, STAKE_ACTOR, receipt.clone(), &inputs.entries[3])?;
    let target = locked_token_state(builder, &next)?;
    let total = inputs.funding(request, &node)?;
    let mut prepared = finish(request, key, &inputs, |fee, signatures| {
        let signature = |index: usize| signatures.map_or(vec![0; 65], |s| s[index].clone());
        let context = TxContext::new()
            .lock_time(deadline)
            .payload(raw.clone())
            .actor_input(
                STAKE_ACTOR,
                current.to_state()?,
                EntryCall::new("advance").args(args![
                    signature(0),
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
            )
            .actor_input(
                "attested_payment::Payment",
                previous_payment.to_state()?,
                EntryCall::new("claim").args(args![
                    node,
                    signature(2),
                    inputs.entries[0]
                        .covenant_id
                        .context("stake covenant missing")?,
                    proof.clone()
                ]),
                inputs.points[2],
                inputs.entries[2].clone(),
                0,
            )
            .actor_input(
                STAKE_ACTOR,
                receipt.clone(),
                EntryCall::new("consume").args(args![
                    current.origin_author.txid.to_vec(),
                    current.origin_author.index as i64,
                    node,
                    current.network,
                    envelope.answer.job,
                    envelope.digest()?,
                    envelope.answer.round.to_le_bytes().to_vec(),
                    current.birth_daa.to_le_bytes().to_vec(),
                    current.amount_atoms as i64,
                    4i64
                ]),
                inputs.points[3],
                inputs.entries[3].clone(),
                0,
            );
        let context = inputs
            .add_funding(context, signatures)?
            .actor_output(
                STAKE_ACTOR,
                next.to_state()?,
                CovenantBinding::new(
                    0,
                    inputs.entries[0]
                        .covenant_id
                        .context("stake covenant missing")?,
                ),
                CARRIER,
            )
            .actor_output(
                TOKEN_ACTOR,
                target.clone(),
                CovenantBinding::new(1, crate::chain::contracts::TOKEN_ID.parse()?),
                inputs.entries[1].amount,
            )
            .actor_output(
                "attested_payment::Payment",
                payment.to_state()?,
                CovenantBinding::new(
                    2,
                    inputs.entries[2]
                        .covenant_id
                        .context("payment covenant missing")?,
                ),
                payment.value()?,
            )
            .output(native::p2pk(&node), None, CARRIER)
            .actor_output(
                STAKE_ACTOR,
                receipt.clone(),
                CovenantBinding::new(
                    3,
                    inputs.entries[3]
                        .covenant_id
                        .context("receipt covenant missing")?,
                ),
                RECEIPT_CARRIER,
            )
            .output(native::p2pk(&node), None, change(total, 0, fee)?);
        Ok(builder.build_unsigned(&context)?)
    })?;
    descriptor(&mut prepared, &next)?;
    prepared["payment_state"] = serde_json::to_value(payment)?;
    Ok(prepared)
}
/// Return the receipt carrier to its owner. The historical transaction and
/// answer proof remain verifiable after this output is spent.
/// A receipt can bind an opaque EXACT64 answer. Reclaim needs only the public
/// contract state and canonical genesis, never interpretation of that answer.
pub fn reclaim_state(request: &Value, node: [u8; 32]) -> Result<(StakeState, State)> {
    let value = &request["receipt"];
    if !value["envelope"].is_null() {
        crate::protocol::fields(value, &["envelope", "utxo"], &[])?;
        let envelope: ProofEnvelope = serde_json::from_value(value["envelope"].clone())?;
        envelope.validate()?;
        ensure!(
            envelope.answer.node == node
                && envelope.answer.network == bytes32(&request["network_id"])?,
            "receipt owner or network differs"
        );
        let stake = StakeState {
            network: envelope.answer.network,
            node,
            amount_atoms: envelope.stake.amount_atoms,
            origin_author: envelope.stake.origin_author,
            birth_daa: envelope.stake.origin_daa,
        };
        let state = stake.receipt_state(&envelope)?;
        return Ok((stake, state));
    }
    crate::protocol::fields(
        value,
        &["stake", "job_id", "answer_hash", "round", "utxo"],
        &[],
    )?;
    let stake: StakeState = serde_json::from_value(value["stake"].clone())?;
    ensure!(
        stake.node == node && stake.network == bytes32(&request["network_id"])?,
        "receipt owner or network differs"
    );
    ensure!(
        stake.birth_daa > 0 && stake.birth_daa <= i64::MAX as u64,
        "receipt birth differs"
    );
    let round = uint(&value["round"])?;
    ensure!(round <= i64::MAX as u64, "receipt round differs");
    let state = stake.fields(
        true,
        bytes32(&value["job_id"])?,
        bytes32(&value["answer_hash"])?,
        round,
    )?;
    Ok((stake, state))
}
pub fn validate_reclaim(request: &Value, node: [u8; 32]) -> Result<()> {
    let (stake, receipt) = reclaim_state(request, node)?;
    let artifacts = artifacts()?;
    let builder = artifacts.builder()?;
    let (_, entry) = boxed(native::entry(&request["receipt"]["utxo"]))?;
    ensure!(
        !entry.is_coinbase && entry.block_daa_score > 0 && entry.amount == RECEIPT_CARRIER,
        "receipt carrier identity differs"
    );
    ensure!(
        entry.covenant_id.map(|h| h.as_bytes()) == Some(canonical_stake_id(&builder, &stake)?),
        "receipt canonical genesis differs"
    );
    canonical(&builder, STAKE_ACTOR, receipt, &entry)
}
fn reclaim(
    request: &Value,
    key: &Keypair,
    builder: &TxBuilder<'_>,
    node: [u8; 32],
) -> Result<Value> {
    validate_reclaim(request, node)?;
    let (stake, receipt) = reclaim_state(request, node)?;
    let mut inputs = Inputs::new();
    inputs.push(&request["receipt"]["utxo"])?;
    ensure!(
        inputs.entries[0].amount == RECEIPT_CARRIER,
        "receipt carrier identity differs"
    );
    ensure!(
        inputs.entries[0].covenant_id.map(|h| h.as_bytes())
            == Some(canonical_stake_id(builder, &stake)?),
        "receipt canonical genesis differs"
    );
    canonical(builder, STAKE_ACTOR, receipt.clone(), &inputs.entries[0])?;
    let total = inputs.funding(request, &node)?;
    let mut prepared = finish(request, key, &inputs, |fee, signatures| {
        let signature = signatures.map_or(vec![0; 65], |s| s[0].clone());
        let context = TxContext::new().actor_input(
            STAKE_ACTOR,
            receipt.clone(),
            EntryCall::new("reclaim").args(args![
                signature,
                stake.origin_author.txid.to_vec(),
                stake.origin_author.index as i64,
                0i64
            ]),
            inputs.points[0],
            inputs.entries[0].clone(),
            0,
        );
        let context = inputs
            .add_funding(context, signatures)?
            .output(native::p2pk(&node), None, RECEIPT_CARRIER)
            .output(native::p2pk(&node), None, change(total, 0, fee)?);
        Ok(builder.build_unsigned(&context)?)
    })?;
    prepared["receipt_reclaim"] = json!(format!(
        "{}:{}",
        inputs.points[0].transaction_id, inputs.points[0].index
    ));
    Ok(prepared)
}
