//! Verification of stake-backed answers. Chain acceptance and the authentic
//! input UTXO entries come from the caller's canonical scanner, never payloads.
//! The returned stake is historical evidence at publication, not today's balance.
use crate::attested::{self, ProofEnvelope, StakeState};
use anyhow::{Context, Result, ensure};
use argent_runtime::state;
use kaspa_consensus_core::hashing::covenant_id::covenant_id;
use kaspa_consensus_core::tx::{Transaction, UtxoEntry};
use std::collections::BTreeSet;

/// Context selected from the consumer's independently verified concrete job.
/// Publication DAA must come from its accepted-chain scanner, not this envelope.
pub struct ExpectedAnswer {
    pub network: [u8; 32],
    pub job: [u8; 32],
    pub round: u64,
    pub publication_daa: u64,
}

/// Constructible only after native execution and identity checks. This proves
/// stake at publication; it deliberately makes no current-unspentness assertion.
#[derive(Debug, Clone)]
pub struct VerifiedAnswer {
    envelope: ProofEnvelope,
    transaction_id: String,
    publication_daa: u64,
}
impl VerifiedAnswer {
    pub fn envelope(&self) -> &ProofEnvelope {
        &self.envelope
    }
    pub fn transaction_id(&self) -> &str {
        &self.transaction_id
    }
    pub fn publication_daa(&self) -> u64 {
        self.publication_daa
    }
    /// One vote per concrete job, round and node; callers must enforce uniqueness
    /// in their own canonical, reorg-aware storage.
    pub fn vote_key(&self) -> ([u8; 32], u64, [u8; 32]) {
        (
            self.envelope.answer.job,
            self.envelope.answer.round,
            self.envelope.answer.node,
        )
    }
}

/// Verify an accepted publication against original native entries. The caller
/// remains responsible for proving acceptance and these entries' chain origin.
/// Merely executing a caller-invented UTXO fixture is not chain evidence.
pub fn verify_answer(
    transaction: &Transaction,
    entries: &[UtxoEntry],
    expected: &ExpectedAnswer,
) -> Result<VerifiedAnswer> {
    let envelope = verify_structure(transaction, entries, expected, true)?;
    verify_input_execution(transaction, entries)?;
    Ok(VerifiedAnswer {
        envelope,
        transaction_id: transaction.id().to_string(),
        publication_daa: expected.publication_daa,
    })
}

/// Inspect the exact new protocol structure of a transaction whose actual native
/// execution has ALREADY been established by an independent canonical scanner.
/// Unlike `verify_answer`, this does not execute scripts or authenticate input
/// birth metadata. Its return value is deliberately only an envelope, not a
/// `VerifiedAnswer`. Never call this on an explorer claim or arbitrary JSON.
/// Input bodies still must match actual previous-outpoint transaction IDs.
pub fn inspect_chain_executed_structure(
    transaction: &Transaction,
    entries: &[UtxoEntry],
    expected: &ExpectedAnswer,
) -> Result<ProofEnvelope> {
    verify_structure(transaction, entries, expected, false)
}

fn verify_structure(
    transaction: &Transaction,
    entries: &[UtxoEntry],
    expected: &ExpectedAnswer,
    require_native_birth: bool,
) -> Result<ProofEnvelope> {
    let envelope = ProofEnvelope::decode(&transaction.payload)?;
    ensure!(
        envelope.answer.network == expected.network,
        "answer network differs"
    );
    ensure!(
        envelope.answer.job == expected.job,
        "answer job instance differs"
    );
    ensure!(
        envelope.answer.round == expected.round,
        "answer round differs"
    );
    ensure!(
        expected.publication_daa > 0 && envelope.stake.origin_daa <= expected.publication_daa,
        "stake origin exceeds publication"
    );
    ensure!(
        transaction.inputs.len() == entries.len()
            && entries.len() >= 2
            && transaction.outputs.len() >= 3,
        "stake-answer transaction shape differs"
    );
    ensure!(
        transaction.inputs[0].previous_outpoint == envelope.stake.gate_input.native()?
            && transaction.inputs[1].previous_outpoint == envelope.stake.token_input.native()?,
        "stake input references differ"
    );
    if require_native_birth {
        ensure!(
            entries[0].block_daa_score > 0
                && entries[0].block_daa_score <= expected.publication_daa
                && entries[1].block_daa_score == entries[0].block_daa_score,
            "stake input confirmation metadata differs"
        );
        if envelope.stake.gate_birth_daa == 0 {
            ensure!(
                entries[0].block_daa_score == envelope.stake.origin_daa,
                "initial stake birth differs from native input"
            );
        } else {
            ensure!(
                envelope.stake.origin_daa <= entries[0].block_daa_score,
                "carried stake birth exceeds native input"
            );
        }
    }
    let artifacts = attested::artifacts()?;
    let builder = artifacts.builder()?;
    let mut gate = StakeState::new(
        envelope.answer.network,
        envelope.answer.node,
        envelope.stake.amount_atoms,
        envelope.stake.origin_author,
    )?;
    let genesis =
        builder.genesis_output(attested::STAKE_ACTOR, gate.to_state()?, attested::CARRIER)?;
    let stake_id = covenant_id(
        envelope.stake.origin_author.native()?,
        std::iter::once((0, &genesis)),
    );
    ensure!(
        stake_id.as_bytes().as_slice() == envelope.stake.stake_id,
        "stake genesis identity differs"
    );
    ensure!(
        entries[0].covenant_id == Some(stake_id) && entries[0].amount == attested::CARRIER,
        "stake gate covenant identity differs"
    );
    gate.birth_daa = envelope.stake.gate_birth_daa;
    let input_gate =
        builder.genesis_output(attested::STAKE_ACTOR, gate.to_state()?, attested::CARRIER)?;
    ensure!(
        entries[0].script_public_key == input_gate.script_public_key,
        "stake gate node/profile/state differs"
    );
    let token_id = hex::encode(envelope.stake.token).parse()?;
    let token_state = |owner: Vec<u8>| {
        state! {
            amount: envelope.stake.amount_atoms as i64, owner: owner, owner_scheme: 3u8,
            borrow_scheme: 0u8, borrow_guard: vec![0;32], extension_commitment: vec![0;32]
        }
    };
    let input_token = builder.genesis_output(
        attested::TOKEN_ACTOR,
        token_state(input_gate.script_public_key.script()[2..34].to_vec()),
        entries[1].amount,
    )?;
    ensure!(
        entries[1].covenant_id == Some(token_id)
            && entries[1].script_public_key == input_token.script_public_key,
        "stake token identity/amount/owner differs"
    );
    gate.birth_daa = envelope.stake.origin_daa;
    let next_gate =
        builder.genesis_output(attested::STAKE_ACTOR, gate.to_state()?, attested::CARRIER)?;
    let next_token = builder.genesis_output(
        attested::TOKEN_ACTOR,
        token_state(next_gate.script_public_key.script()[2..34].to_vec()),
        entries[1].amount,
    )?;
    let receipt = builder.genesis_output(
        attested::STAKE_ACTOR,
        gate.receipt_state(&envelope)?,
        attested::RECEIPT_CARRIER,
    )?;
    ensure!(
        transaction.outputs[0].script_public_key == next_gate.script_public_key
            && transaction.outputs[0].value == attested::CARRIER,
        "stake gate continuation differs"
    );
    ensure!(
        transaction.outputs[1].script_public_key == next_token.script_public_key
            && transaction.outputs[1].value >= entries[1].amount,
        "stake token continuation differs"
    );
    ensure!(
        transaction.outputs[2].script_public_key == receipt.script_public_key
            && transaction.outputs[2].value == attested::RECEIPT_CARRIER,
        "answer receipt state differs"
    );
    for (index, id, author) in [(0, stake_id, 0), (1, token_id, 1), (2, stake_id, 0)] {
        let binding = transaction.outputs[index]
            .covenant
            .context("answer covenant binding missing")?;
        ensure!(
            binding.covenant_id == id && binding.authorizing_input == author,
            "answer covenant binding differs"
        );
    }
    ensure!(
        entries
            .iter()
            .filter(|e| e.covenant_id == Some(stake_id))
            .count()
            == 1
            && entries
                .iter()
                .filter(|e| e.covenant_id == Some(token_id))
                .count()
                == 1
            && transaction
                .outputs
                .iter()
                .filter(|o| o.covenant.is_some_and(|c| c.covenant_id == stake_id))
                .count()
                == 2
            && transaction
                .outputs
                .iter()
                .filter(|o| o.covenant.is_some_and(|c| c.covenant_id == token_id))
                .count()
                == 1,
        "unexpected stake/token covenant multiplicity"
    );
    Ok(envelope)
}

/// Verify all native input scripts without modifying the transaction or trusting
/// precomputed JSON verification flags. This also rejects duplicate inputs and
/// native value creation before any caller can count an answer.
pub fn verify_input_execution(transaction: &Transaction, entries: &[UtxoEntry]) -> Result<()> {
    ensure!(
        transaction.inputs.len() == entries.len() && !entries.is_empty(),
        "answer input evidence incomplete"
    );
    let mut seen = BTreeSet::new();
    for input in &transaction.inputs {
        ensure!(
            seen.insert((
                input.previous_outpoint.transaction_id,
                input.previous_outpoint.index
            )),
            "duplicate answer input"
        );
    }
    let total_in = entries.iter().try_fold(0u64, |sum, entry| {
        sum.checked_add(entry.amount)
            .context("answer input value overflow")
    })?;
    let total_out = transaction.outputs.iter().try_fold(0u64, |sum, output| {
        sum.checked_add(output.value)
            .context("answer output value overflow")
    })?;
    ensure!(total_in >= total_out, "answer creates native value");
    for index in 0..transaction.inputs.len() {
        argent_runtime::execute_input_with_covenants(transaction, entries.to_vec(), index)
            .with_context(|| format!("answer input {index} execution failed"))?;
    }
    Ok(())
}
