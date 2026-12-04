use super::*;
use argent_runtime::state;
use kaspa_consensus_core::tx::TransactionOutpoint;

fn server_clock_adapter() -> Result<FiftyAdapter> {
    crate::fifty_v3::embedded()
}
fn genesis(adapter: &FiftyAdapter, profile: &str) -> Result<GenesisRequest> {
    let key = secp256k1::Keypair::from_seckey_slice(secp256k1::SECP256K1, &[19; 32])?;
    let owner = key.x_only_public_key().0.serialize();
    let script = crate::wallet::native::p2pk(&owner);
    let token_state = state! {amount:PLEDGE_ATOMS,owner:owner.to_vec(),owner_scheme:0u8,borrow_scheme:0u8,borrow_guard:vec![0;32],extension_commitment:vec![0;32]};
    let manifest = serde_json::json!({"profile":profile,"network":"kaspa-mainnet","name":"clock fixture","owner":hex::encode(owner),"nonce":"33".repeat(32),"query_at":1800000000u64,"source_policy":crate::fifty_manifest::SOURCE_POLICY,"sources":[{"url":"https://api.example.com/data","profile":"get-json/1","select":{"kind":"pointer","path":"/price"},"as":"json","stamp":null}]});
    Ok(GenesisRequest {
        network: crate::governance::network_id("kaspa-mainnet"),
        manifest: crate::protocol::canonical(&manifest)?,
        query_at: 1_800_000_000_000,
        wallet_owner: owner,
        caller_id: [0; 32],
        source_count: 1,
        token: ChainCell {
            actor: TOKEN_ACTOR.into(),
            state: token_state.clone(),
            outpoint: TransactionOutpoint::new([2; 32].into(), 0),
            utxo: adapter.builder()?.covenant_utxo(
                TOKEN_ACTOR,
                token_state,
                KAS,
                500_000_000,
                false,
                Some(TOKEN.parse()?),
            )?,
        },
        funding: FundingInput {
            outpoint: TransactionOutpoint::new([3; 32].into(), 0),
            utxo: UtxoEntry::new(200 * KAS, script.clone(), 500_000_000, false, None),
            change_script: script,
            fee: 20_000_000,
        },
    })
}
fn activation(adapter: &FiftyAdapter, r: &GenesisRequest) -> Result<ActivationRequest> {
    let prepared = adapter.prepare_genesis(r)?;
    let mut roots = prepared
        .next_states
        .into_iter()
        .map(|(i, a, s)| ChainCell::from_tx(&prepared.transaction, i, 500_000_010, a, s))
        .collect::<Result<Vec<_>>>()?;
    let mut funding = r.funding.clone();
    funding.outpoint = TransactionOutpoint::new([4; 32].into(), 0);
    Ok(ActivationRequest {
        job: roots.remove(0),
        pledge: roots.remove(0),
        token: roots.remove(0),
        job_origin: r.funding.outpoint,
        consumer: None,
        manifest: r.manifest.clone(),
        funding,
    })
}
#[test]
fn server_clock_activation_has_zero_lock_and_preserves_query_metadata() -> Result<()> {
    let adapter = server_clock_adapter()?;
    let r = genesis(&adapter, "oracle-fifty-atomic/3")?;
    let request = activation(&adapter, &r)?;
    let prepared = adapter.prepare_activation(&request)?;
    assert_eq!(
        prepared.transaction.lock_time, 0,
        "server-clock activation must not wait for past median time"
    );
    assert_eq!(int(&prepared.next_states[0].2, "queryAt")?, r.query_at);
    let legacy = crate::fifty_v2::embedded()?;
    let old = genesis(&legacy, "oracle-fifty-atomic/2")?;
    assert_eq!(
        legacy
            .prepare_activation(&activation(&legacy, &old)?)?
            .transaction
            .lock_time,
        old.query_at as u64
    );
    Ok(())
}
#[test]
fn legacy_adapter_rejects_server_clock_manifest_relabeling() -> Result<()> {
    let legacy = crate::fifty_v2::embedded()?;
    let r = genesis(&legacy, "oracle-fifty-atomic/3")?;
    assert!(
        legacy.prepare_genesis(&r).is_err(),
        "legacy bytecode must not create a job claiming server-clock policy"
    );
    Ok(())
}

#[test]
fn server_clock_genesis_binds_metadata_and_cannot_use_legacy_profile() -> Result<()> {
    let adapter = server_clock_adapter()?;
    assert!(adapter.uses_server_clock());
    let legacy = crate::fifty_v2::embedded()?;
    assert!(!legacy.uses_server_clock());
    let mut request = genesis(&adapter, "oracle-fifty-atomic/2")?;
    assert!(adapter.prepare_genesis(&request).is_err());
    request = genesis(&adapter, "oracle-fifty-atomic/3")?;
    request.query_at += 1000;
    assert!(adapter.prepare_genesis(&request).is_err());
    request = genesis(&adapter, "oracle-fifty-atomic/3")?;
    let prepared = adapter.prepare_genesis(&request)?;
    let job = &prepared.next_states[0];
    let cell = ChainCell::from_tx(
        &prepared.transaction,
        job.0,
        500_000_010,
        &job.1,
        job.2.clone(),
    )?;
    assert!(legacy.validate_job(&cell).is_err());
    assert!(adapter.validate_job(&cell).is_ok());
    let manifest: serde_json::Value = serde_json::from_slice(&request.manifest)?;
    assert_eq!(
        adapter
            .discover_jobs(&manifest, &prepared.transaction, 500_000_010)?
            .len(),
        1
    );
    assert!(
        legacy
            .discover_jobs(&manifest, &prepared.transaction, 500_000_010)?
            .is_empty()
    );
    Ok(())
}
