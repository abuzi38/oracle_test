//! Genuine native VM and pinned local validators; public fixtures, no RPC or wallet IO.
#[path = "support/job_governance/mod.rs"]
mod fixture;
#[path = "fifty_v2_support/transaction.rs"]
mod transaction;
use anyhow::Result;
use argent_runtime::{ArtifactValue, state};
use fixture::{KAS, key, p2pk, public};
use kaspa_consensus_core::tx::{TransactionOutpoint, UtxoEntry};
use oracle_node::fifty::*;
use transaction::signed;

const DAA: u64 = 500_000_100;
fn funding(tag: u8, amount: u64) -> Result<FundingInput> {
    Ok(FundingInput {
        outpoint: TransactionOutpoint::new(format!("{tag:02x}").repeat(32).parse()?, 0),
        utxo: UtxoEntry::new(amount, p2pk(&public(&key(7))), DAA - 10, false, None),
        change_script: p2pk(&public(&key(7))),
        fee: 1_000_000,
    })
}
fn activation(adapter: &FiftyAdapter, profile: &str, query_at: u64) -> Result<ActivationRequest> {
    let owner = public(&key(7));
    let token_state = state! {amount:PLEDGE_ATOMS,owner:owner.clone(),owner_scheme:0u8,borrow_scheme:0u8,borrow_guard:vec![0u8;32],extension_commitment:vec![0u8;32]};
    let token = ChainCell {
        actor: TOKEN_ACTOR.into(),
        state: token_state.clone(),
        outpoint: TransactionOutpoint::new("11".repeat(32).parse()?, 0),
        utxo: adapter.builder()?.covenant_utxo(
            TOKEN_ACTOR,
            token_state,
            KAS,
            DAA - 10,
            false,
            Some(TOKEN.parse()?),
        )?,
    };
    // Build the complete established shape without depending on the default
    // profile while the test-first /3 loader is still the old-script stub.
    let mut manifest = oracle_node::fifty_manifest::make_manifest(
        &serde_json::json!({"profile":"oracle-fifty-atomic/2","name":"Server clock native fixture","query_at":query_at/1000,
            "sources":[{"url":"https://api.example.com/value","select":{"kind":"pointer","path":"/value"},"as":"json","stamp":null}]}),
        &hex::encode(&owner),
        &"22".repeat(32),
    )?;
    manifest["profile"] = profile.into();
    let manifest = oracle_node::protocol::canonical(&manifest)?;
    let request = GenesisRequest {
        network: oracle_node::governance::network_id("kaspa-mainnet"),
        manifest: manifest.clone(),
        query_at: i64::try_from(query_at)?,
        wallet_owner: owner.as_slice().try_into()?,
        caller_id: [0; 32],
        source_count: 1,
        token,
        funding: funding(12, 400 * KAS)?,
    };
    let origin = request.funding.outpoint;
    let (mut tx, entries, states) = signed(adapter.prepare_genesis(&request)?, None)?;
    fixture::execute_at_daa(&mut tx, &entries, DAA)?;
    let mut cells = states
        .into_iter()
        .map(|(index, actor, state)| ChainCell::from_tx(&tx, index, DAA, actor, state))
        .collect::<Result<Vec<_>>>()?;
    Ok(ActivationRequest {
        job: cells.remove(0),
        pledge: cells.remove(0),
        token: cells.remove(0),
        job_origin: origin,
        consumer: None,
        manifest,
        funding: funding(13, 20 * KAS)?,
    })
}

fn assert_server_clock_activation(query_at: u64) -> Result<()> {
    let adapter = oracle_node::fifty_v3::embedded()?;
    let request = activation(&adapter, "oracle-fifty-atomic/3", query_at)?;
    let mut prepared = adapter.prepare_activation(&request)?;
    let default_lock = prepared.transaction.lock_time;
    // Force the transaction we intend to support before preparation/signing.
    // Against the old-script stub this fails in the actual covenant VM, rather
    // than merely noticing a changed builder constant or stale signature.
    prepared.transaction.lock_time = 0;
    let (mut tx, entries, states) = signed(prepared, None)?;
    fixture::execute(&mut tx, &entries)?;
    let fee = governance_consensus_adapter::validate(&tx, &entries, DAA + 1, query_at - 120_000)?;
    assert!(fee > 0);
    assert_eq!(
        default_lock, 0,
        "server-clock builder must emit an immediately final activation"
    );
    assert_eq!(tx.lock_time, 0);
    let (_, actor, state) = states.iter().find(|(_, actor, _)| actor == JOB).unwrap();
    assert_eq!(actor, JOB);
    assert_eq!(
        state.get("queryAt"),
        Some(&ArtifactValue::Int(i64::try_from(query_at)?))
    );
    assert_eq!(request.job.state.get("queryAt"), state.get("queryAt"));
    assert_eq!(tx.payload, request.manifest);
    Ok(())
}

#[test]
fn server_clock_activation_passes_native_vm_and_local_consensus_with_lagging_median() -> Result<()>
{
    assert_server_clock_activation(oracle_node::config::now() * 1000)
}

#[test]
fn future_timestamp_is_metadata_at_vm_layer_under_explicit_server_clock_trust() -> Result<()> {
    // Worker/signer tests independently enforce wall time. This test makes the
    // contract's trust boundary explicit: chain validation alone accepts future
    // timestamp metadata, without pretending that it attests API sampling time.
    assert_server_clock_activation((oracle_node::config::now() + 60) * 1000)
}

#[test]
fn legacy_timestamp_contract_still_rejects_forced_zero_lock_in_native_vm() -> Result<()> {
    let adapter = oracle_node::fifty_v2::embedded()?;
    let request = activation(
        &adapter,
        "oracle-fifty-atomic/2",
        oracle_node::config::now() * 1000,
    )?;
    let mut prepared = adapter.prepare_activation(&request)?;
    prepared.transaction.lock_time = 0;
    assert!(
        signed(prepared, None).is_err(),
        "legacy timestamp CLTV must remain enforced"
    );
    Ok(())
}

#[test]
fn server_clock_profile_still_rejects_pledge_diversion_and_wrong_funding_signature() -> Result<()> {
    let adapter = oracle_node::fifty_v3::embedded()?;
    let request = activation(
        &adapter,
        "oracle-fifty-atomic/3",
        oracle_node::config::now() * 1000,
    )?;
    let mut diverted = adapter.prepare_activation(&request)?;
    diverted.transaction.outputs[1].value -= 1;
    let last = diverted.transaction.outputs.len() - 1;
    diverted.transaction.outputs[last].value += 1;
    assert!(
        signed(diverted, None).is_err(),
        "pledge continuation must preserve its carrier"
    );
    let mut prepared = adapter.prepare_activation(&request)?;
    prepared.prepare_for_signing()?;
    let signatures = prepared
        .signature_slots
        .iter()
        .map(|&index| {
            (
                index,
                fixture::signature(&prepared.transaction, &prepared.entries, index, &key(8)),
            )
        })
        .collect();
    let mut wrong_signature = prepared.complete_signatures(&signatures)?;
    assert!(
        fixture::execute(&mut wrong_signature, &prepared.entries).is_err(),
        "funding still requires its real owner signature"
    );
    Ok(())
}
