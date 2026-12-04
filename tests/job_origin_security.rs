//! Public synthetic UTXOs and fixture keys; no wallet files or network requests.
#[path = "support/job_governance/mod.rs"]
mod fixture;
use anyhow::Result;
use argent_runtime::state;
use fixture::{KAS, key, p2pk, public, signature};
use kaspa_consensus_core::tx::{
    GenesisCovenantGroup, Transaction, TransactionInput, TransactionOutpoint, UtxoEntry,
};
use kaspa_txscript::script_builder::ScriptBuilder;
use oracle_node::fifty::*;
use serde_json::{Value, json};

const DAA: u64 = 500_000_000;

fn funding(tag: u8) -> FundingInput {
    let script = p2pk(&public(&key(7)));
    FundingInput {
        outpoint: TransactionOutpoint::new([tag; 32].into(), 0),
        utxo: UtxoEntry::new(200 * KAS, script.clone(), DAA - 1, false, None),
        change_script: script,
        fee: 1_000_000,
    }
}

fn genesis(adapter: &FiftyAdapter) -> Result<(Value, PreparedTransaction)> {
    let owner = public(&key(7));
    let manifest = oracle_node::fifty_manifest::make_manifest(
        &json!({"profile":"oracle-fifty-atomic/2","name":"origin security", "query_at":1_800_000_000,
            "sources":[{"url":"https://api.example.com/value", "as":"json",
                "select":{"kind":"pointer", "path":"/value"}, "stamp":null}]}),
        &hex::encode(&owner),
        &"22".repeat(32),
    )?;
    let tokens = state! {
        amount: PLEDGE_ATOMS, owner: owner.clone(), owner_scheme: 0u8,
        borrow_scheme: 0u8, borrow_guard: vec![0;32], extension_commitment: vec![0;32]
    };
    let token = ChainCell {
        actor: TOKEN_ACTOR.into(),
        state: tokens.clone(),
        outpoint: TransactionOutpoint::new([3; 32].into(), 0),
        utxo: adapter.builder()?.covenant_utxo(
            TOKEN_ACTOR,
            tokens,
            KAS,
            DAA - 1,
            false,
            Some(TOKEN.parse()?),
        )?,
    };
    let prepared = adapter.prepare_genesis(&GenesisRequest {
        network: oracle_node::governance::network_id("kaspa-mainnet"),
        manifest: oracle_node::protocol::canonical(&manifest)?,
        query_at: 1_800_000_000_000,
        wallet_owner: owner.try_into().unwrap(),
        caller_id: [0; 32],
        source_count: 1,
        token,
        funding: funding(4),
    })?;
    Ok((manifest, prepared))
}

fn signed_vm(prepared: &mut PreparedTransaction, daa: u64) -> Result<Transaction> {
    prepared.prepare_for_signing()?;
    let signatures = prepared
        .signature_slots
        .iter()
        .map(|&index| {
            (
                index,
                signature(&prepared.transaction, &prepared.entries, index, &key(7)),
            )
        })
        .collect();
    let mut tx = prepared.complete_signatures(&signatures)?;
    fixture::execute_at_daa(&mut tx, &prepared.entries, daa)?;
    Ok(tx)
}

#[test]
fn native_valid_genesis_with_unspendable_pledge_is_not_an_executable_job() -> Result<()> {
    let adapter = oracle_node::fifty_v2::embedded()?;
    let (manifest, mut prepared) = genesis(&adapter)?;
    let tx = signed_vm(&mut prepared, DAA)?;
    let job = adapter.discover_jobs(&manifest, &tx, DAA)?.remove(0).0;
    let (pledge, token) = adapter.discover_job_companions(&job, &tx, DAA)?;
    adapter.validate_job_companions(&job, &pledge, &token)?;

    // Genesis only executes the ordinary funding and KCC transfer inputs. A
    // native-valid sender can create the exact Pledge program with a wrong value.
    let (_, mut poisoned) = genesis(&adapter)?;
    poisoned.transaction.outputs[1].value += KAS;
    poisoned.transaction.outputs.last_mut().unwrap().value -= KAS;
    poisoned.transaction.outputs[1].covenant = None;
    poisoned
        .transaction
        .populate_genesis_covenants(&[GenesisCovenantGroup::new(0, vec![1])])?;
    let poisoned_tx = signed_vm(&mut poisoned, DAA)?;
    let advertised = adapter.discover_jobs(&manifest, &poisoned_tx, DAA)?;
    assert_eq!(advertised.len(), 1, "job origin itself remains genuine");
    assert!(
        adapter
            .discover_job_companions(&advertised[0].0, &poisoned_tx, DAA)
            .is_err()
    );

    // Additional native group members are permitted by the Pledge program;
    // provenance verification must preserve that valid contract behavior.
    let (_, mut grouped) = genesis(&adapter)?;
    let mut extra = grouped.transaction.outputs[1].clone();
    extra.covenant = None;
    grouped.transaction.outputs.last_mut().unwrap().value -= KAS;
    grouped.transaction.outputs.insert(3, extra);
    grouped.transaction.outputs[1].covenant = None;
    grouped
        .transaction
        .populate_genesis_covenants(&[GenesisCovenantGroup::new(0, vec![1, 3])])?;
    let grouped_tx = signed_vm(&mut grouped, DAA)?;
    let grouped_job = adapter
        .discover_jobs(&manifest, &grouped_tx, DAA)?
        .remove(0)
        .0;
    let (grouped_pledge, grouped_token) =
        adapter.discover_job_companions(&grouped_job, &grouped_tx, DAA)?;
    let mut grouped_activation = adapter.prepare_activation(&ActivationRequest {
        job: grouped_job,
        pledge: grouped_pledge,
        token: grouped_token,
        job_origin: funding(4).outpoint,
        consumer: None,
        manifest: oracle_node::protocol::canonical(&manifest)?,
        funding: funding(6),
    })?;
    signed_vm(&mut grouped_activation, DAA + 1)?;

    let mut unrelated = token.clone();
    unrelated.outpoint.transaction_id = [99; 32].into();
    assert!(
        adapter
            .validate_job_companions(&job, &pledge, &unrelated)
            .is_err()
    );
    unrelated = token.clone();
    unrelated.utxo.block_daa_score += 1;
    assert!(
        adapter
            .validate_job_companions(&job, &pledge, &unrelated)
            .is_err()
    );
    unrelated = token;
    unrelated.utxo.covenant_id = Some([98; 32].into());
    assert!(
        adapter
            .validate_job_companions(&job, &pledge, &unrelated)
            .is_err()
    );
    Ok(())
}

#[test]
fn active_job_origin_is_authenticated_among_unrelated_witness_hints() -> Result<()> {
    let adapter = oracle_node::fifty_v2::embedded()?;
    let (manifest, mut prepared) = genesis(&adapter)?;
    let genesis_tx = signed_vm(&mut prepared, DAA)?;
    let (job, origin) = adapter
        .discover_jobs(&manifest, &genesis_tx, DAA)?
        .remove(0);
    let (pledge, token) = adapter.discover_job_companions(&job, &genesis_tx, DAA)?;
    let previous = job.clone();
    let mut activation = adapter.prepare_activation(&ActivationRequest {
        job,
        pledge,
        token,
        job_origin: origin,
        consumer: None,
        manifest: oracle_node::protocol::canonical(&manifest)?,
        funding: funding(5),
    })?;
    let tx = signed_vm(&mut activation, DAA + 1)?;
    let successor = adapter
        .derive_job_successor(&previous, &tx, DAA + 1)?
        .unwrap();
    adapter.validate_job_origin(&successor, &origin)?;
    let journal = match successor.state.get("data").unwrap() {
        argent_runtime::ArtifactValue::Bytes(bytes) => bytes,
        _ => panic!("job journal must be bytes"),
    };

    // Candidate discovery must not trust a first arbitrary 32-byte push. This
    // hint-only variant is deliberately not claimed as a native-valid spend.
    let mut decoy = ScriptBuilder::new()
        .add_data(&[77; 32])?
        .add_i64(3)?
        .drain();
    // Encode the public hint directly; ScriptBuilder's ordinary-data helper
    // deliberately limits individual data elements to 520 bytes.
    decoy.push(77);
    decoy.extend_from_slice(&(journal.len() as u16).to_le_bytes());
    decoy.extend_from_slice(journal);
    let mut hint_tx = tx.clone();
    hint_tx.inputs.insert(
        0,
        TransactionInput::new(TransactionOutpoint::new([76; 32].into(), 0), decoy, 0, 0),
    );
    hint_tx.finalize();
    let discovered = adapter.discover_jobs(&manifest, &hint_tx, DAA + 1)?;
    assert_eq!(discovered.len(), 1);
    assert_eq!(discovered[0].1, origin);
    let wrong = TransactionOutpoint::new([77; 32].into(), 3);
    assert!(
        adapter
            .validate_job_origin(&discovered[0].0, &wrong)
            .is_err()
    );
    Ok(())
}
