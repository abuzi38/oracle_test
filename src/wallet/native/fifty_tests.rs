use super::*;
use crate::fifty::{self, FiftyAdapter, GenesisRequest, PreparedTransaction, State};
use anyhow::Context;
use argent_runtime::{TxContext, state};
const BIRTH: u64 = 500_000_000;
type SignedFixture = (Transaction, Vec<(u32, String, State)>);
fn point(tag: u8) -> TransactionOutpoint {
    TransactionOutpoint::new(kaspa_consensus_core::Hash::from_bytes([tag; 32]), 0)
}
fn funding(tag: u8, key: &Keypair) -> FundingInput {
    let script = p2pk(&key.x_only_public_key().0.serialize());
    FundingInput {
        outpoint: point(tag),
        utxo: UtxoEntry::new(400 * fifty::KAS, script.clone(), BIRTH - 1, false, None),
        change_script: script,
        fee: 20_000_000,
    }
}
fn sign(mut prepared: PreparedTransaction, key: &Keypair) -> anyhow::Result<SignedFixture> {
    prepared.prepare_for_signing()?;
    let populated = PopulatedTransaction::new(&prepared.transaction, prepared.entries.clone());
    let mut signatures = BTreeMap::new();
    for &index in &prepared.signature_slots {
        let hash = calc_schnorr_signature_hash(
            &populated,
            index,
            SIG_HASH_ALL,
            &SigHashReusedValuesUnsync::new(),
        );
        let mut bytes = SECP256K1
            .sign_schnorr_no_aux_rand(&Message::from_digest_slice(&hash.as_bytes())?, key)
            .as_ref()
            .to_vec();
        bytes.push(1);
        signatures.insert(index, bytes);
    }
    let tx = prepared.complete_signatures(&signatures)?;
    let mut executed = tx.clone();
    argent_runtime::execute_transaction_with_covenants(&mut executed, prepared.entries)?;
    anyhow::ensure!(
        tx.inputs
            .iter()
            .zip(&executed.inputs)
            .all(
                |(signed, actual)| signed.compute_commit.compute_budget().unwrap_or_default()
                    >= actual.compute_commit.compute_budget().unwrap_or_default()
            ),
        "fixture frozen budget exceeded"
    );
    Ok((tx, prepared.next_states))
}
fn cells(
    tx: &Transaction,
    states: Vec<(u32, String, State)>,
    daa: u64,
) -> anyhow::Result<Vec<ChainCell>> {
    states
        .into_iter()
        .map(|(i, a, s)| ChainCell::from_tx(tx, i, daa, a, s))
        .collect()
}
fn unpack(value: &Value, daa: u64) -> anyhow::Result<Vec<ChainCell>> {
    let native = crate::chain::rpc::to_native_transaction(&value["transaction"])?;
    let tx: Transaction = native.try_into()?;
    cells(
        &tx,
        serde_json::from_value(value["next_states"].clone())?,
        daa,
    )
}
fn validate_public_input_api(prepared: &Value) -> anyhow::Result<()> {
    struct PublicInputs(Value);
    impl crate::chain::rpc::Rpc for PublicInputs {
        fn call(&self, method: &str, _: &Value) -> anyhow::Result<Value> {
            match method {
                "getInfo" => Ok(json!({"isSynced":true,"isUtxoIndexed":true})),
                "getBlockDagInfo" => Ok(json!({
                "networkName":"kaspa-mainnet",
                "pastMedianTime":(crate::config::now()*1000).to_string(),
                "virtualDaaScore":(BIRTH+fifty::WAIT+3).to_string()
                })),
                "getUtxosByAddresses" => Ok(json!({"entries":self.0})),
                _ => anyhow::bail!("unexpected public-input RPC"),
            }
        }
    }
    let chain = crate::chain::Chain::new(
        std::sync::Arc::new(PublicInputs(prepared["input_utxos"].clone())),
        std::path::Path::new("/unused"),
    );
    crate::wallet::operator::validate_inputs(&chain, prepared)
}
fn reject_cached_before_rpc(payload: &Value) -> anyhow::Result<()> {
    struct NoRpc;
    impl crate::chain::rpc::Rpc for NoRpc {
        fn call(&self, _method: &str, _params: &Value) -> anyhow::Result<Value> {
            panic!("unsupported frozen profile must stop before any RPC")
        }
    }
    let chain =
        crate::chain::Chain::new(std::sync::Arc::new(NoRpc), std::path::Path::new("/unused"));
    let store = crate::storage::Store::open(std::path::Path::new(":memory:"), None)?;
    store.save_wallet_transaction(payload, "prepared")?;
    let reservations = store.reserved_inputs()?;
    let rows = store.wallet_transactions(None)?;
    assert!(
        crate::wallet::submission::submit_once(&chain, &store, payload, 50_000_000)
            .unwrap_err()
            .to_string()
            .contains("only V5")
    );
    assert_eq!(store.reserved_inputs()?, reservations);
    assert_eq!(store.wallet_transactions(None)?, rows);
    Ok(())
}
fn split_funding(request: &Value, key: &Keypair, field: &str, tag: u8) -> anyhow::Result<()> {
    let mut request = request.clone();
    let mut primary: FundingInput = serde_json::from_value(request[field]["funding"].clone())?;
    primary.utxo.amount = 10_000;
    request[field]["funding"] = serde_json::to_value(&primary)?;
    let mut extra = funding(tag, key);
    extra.fee = 0;
    request["fifty_extra_funding"] = json!([extra]);
    let signed = build(&request, key).map_err(|e| anyhow::anyhow!(e.to_string()))?;
    validate_public_input_api(&signed)?;
    crate::wallet::operator::validate_prepared(&signed)?;
    let inputs = signed["input_utxos"]
        .as_array()
        .context("split funding proofs")?;
    assert_eq!(
        crate::config::uint(&inputs[inputs.len() - 2]["utxoEntry"]["amount"])?,
        10_000
    );
    assert_eq!(
        inputs.last().unwrap()["outpoint"]["transactionId"],
        extra.outpoint.transaction_id.to_string()
    );
    for kind in 0..5 {
        let mut bad = request.clone();
        let mut e = extra.clone();
        match kind {
            0 => e.outpoint = primary.outpoint,
            1 => {
                e.utxo.script_public_key = p2pk(&[2; 32]);
                e.change_script = p2pk(&[2; 32]);
            }
            2 => e.utxo.covenant_id = Some(kaspa_consensus_core::Hash::from_bytes([7; 32])),
            3 => e.fee = 1,
            _ => bad["max_fee_sompi"] = json!("1"),
        }
        bad["fifty_extra_funding"] = json!([e]);
        assert!(
            build(&bad, key).is_err(),
            "split funding rejection {field}/{kind}"
        );
    }
    Ok(())
}
#[test]
fn protected_wallet_builds_receipt_admission_reward_and_rejects_redirects() -> anyhow::Result<()> {
    let key = Keypair::from_seckey_slice(SECP256K1, &[19; 32])?;
    let node = key.x_only_public_key().0.serialize();
    let adapter = FiftyAdapter::embedded()?;
    let network = crate::governance::network_id("kaspa-mainnet");
    // Synthetic public chain cells. No credential files, RPC or broadcasts.
    let stake_origin = point(90);
    let stake_state = crate::stake_v5::StakeState::new(
        network,
        node,
        fifty::STAKE_ATOMS as u64,
        crate::covenant_common::Outpoint::from_native(stake_origin),
    )?
    .to_state()?;
    let gate = adapter
        .builder()?
        .genesis_output(fifty::STAKE, stake_state.clone(), fifty::KAS)?;
    let locked = state! {amount:fifty::STAKE_ATOMS,owner:gate.script_public_key.script()[2..34].to_vec(),owner_scheme:3u8,borrow_scheme:0u8,borrow_guard:vec![0;32],extension_commitment:vec![0;32]};
    let f = funding(90, &key);
    let tx = adapter.builder()?.build_unsigned(
        &TxContext::new()
            .input(stake_origin, f.utxo.clone(), vec![], 0)
            .actor_genesis_output(
                0,
                "launch::stake",
                fifty::STAKE,
                stake_state.clone(),
                fifty::KAS,
            )
            .actor_output(
                fifty::TOKEN_ACTOR,
                locked.clone(),
                CovenantBinding::new(0, fifty::TOKEN.parse()?),
                fifty::KAS,
            ),
    )?;
    let stake = ChainCell::from_tx(&tx, 0, BIRTH, fifty::STAKE, stake_state)?;
    let stake_token = ChainCell::from_tx(&tx, 1, BIRTH, fifty::TOKEN_ACTOR, locked)?;
    let pledge_tokens = state! {amount:fifty::PLEDGE_ATOMS,owner:node.to_vec(),owner_scheme:0u8,borrow_scheme:0u8,borrow_guard:vec![0;32],extension_commitment:vec![0;32]};
    let token = ChainCell {
        actor: fifty::TOKEN_ACTOR.into(),
        state: pledge_tokens.clone(),
        outpoint: point(91),
        utxo: adapter.builder()?.covenant_utxo(
            fifty::TOKEN_ACTOR,
            pledge_tokens,
            fifty::KAS,
            BIRTH,
            false,
            Some(fifty::TOKEN.parse()?),
        )?,
    };
    let manifest = br#"{"sources":[{"url":"https://example.test/price"}]}"#.to_vec();
    let genesis = GenesisRequest {
        network,
        manifest: manifest.clone(),
        query_at: 1_800_000_000_000,
        wallet_owner: node,
        caller_id: [0; 32],
        source_count: 1,
        token,
        funding: funding(92, &key),
    };
    let (tx, states) = sign(adapter.prepare_genesis(&genesis)?, &key).context("genesis signing")?;
    let mut roots = cells(&tx, states, BIRTH + 10)?;
    let activation = ActivationRequest {
        job: roots.remove(0),
        pledge: roots.remove(0),
        token: roots.remove(0),
        job_origin: genesis.funding.outpoint,
        consumer: None,
        manifest,
        funding: funding(93, &key),
    };
    let activated = build(
        &json!({
        "operation":"fifty-activate",
        "activation":activation,
        "node_key":hex::encode(node),
        "max_fee_sompi":"50000000"
        }),
        &key,
    )
    .map_err(|e| anyhow::anyhow!(e.to_string()))
    .context("activation signing")?;
    assert!(
        !activated["input_addresses"]
            .as_array()
            .context("activation addresses")?
            .is_empty()
    );
    validate_public_input_api(&activated)?;
    assert!(crate::wallet::operator::fifty_payload_supported(&activated));
    assert!(!crate::wallet::operator::legacy_financial_payload(
        &activated
    ));
    let mut stale_activation = activated.clone();
    let mut stale_request: ActivationRequest =
        serde_json::from_value(stale_activation["fifty_activation_request"].clone())?;
    stale_request.job.utxo.script_public_key = p2pk(&node);
    stale_activation["fifty_activation_request"] = serde_json::to_value(stale_request)?;
    stale_activation["profile"] = json!("oracle-fifty-atomic/2");
    assert!(!crate::wallet::operator::fifty_payload_supported(
        &stale_activation
    ));
    reject_cached_before_rpc(&stale_activation)?;
    let mut stale_output = activated.clone();
    stale_output["transaction"]["outputs"][0]["scriptPublicKey"]["scriptPublicKey"] =
        json!(hex::encode(p2pk(&node).script()));
    assert!(!crate::wallet::operator::fifty_payload_supported(
        &stale_output
    ));
    reject_cached_before_rpc(&stale_output)?;
    for mode in 0..3 {
        let mut omitted = activated.clone();
        let states = omitted["next_states"].as_array_mut().unwrap();
        if mode == 0 {
            states.retain(|row| row[1] != fifty::JOB);
        } else if mode == 1 {
            states.push(states[0].clone());
        } else {
            let mut r: ActivationRequest =
                serde_json::from_value(omitted["fifty_activation_request"].clone())?;
            r.job.outpoint.index += 1;
            omitted["fifty_activation_request"] = serde_json::to_value(r)?;
        }
        assert!(!crate::wallet::operator::fifty_payload_supported(&omitted));
        reject_cached_before_rpc(&omitted)?;
    }

    assert!(activated["fifty_activation_request"].is_object());
    split_funding(
        &json!({"operation":"fifty-activate","activation":activation,"node_key":hex::encode(node),"max_fee_sompi":"50000000"}),
        &key,
        "activation",
        98,
    )?;
    let mut reaccepted_activation = activation.clone();
    reaccepted_activation.job.utxo.block_daa_score = BIRTH + 9;
    reaccepted_activation.pledge.utxo.block_daa_score = BIRTH + 9;
    reaccepted_activation.token.utxo.block_daa_score = BIRTH + 9;
    let changed_activation = build(
        &json!({
        "operation":"fifty-activate",
        "activation":reaccepted_activation,
        "node_key":hex::encode(node),
        "max_fee_sompi":"50000000"
        }),
        &key,
    )
    .map_err(|e| anyhow::anyhow!(e.to_string()))
    .context("activation reacceptance signing")?;
    validate_public_input_api(&changed_activation)?;
    assert_ne!(changed_activation["txid"], activated["txid"]);
    let restored_activation = build(
        &json!({
        "operation":"fifty-activate",
        "activation":activation,
        "node_key":hex::encode(node),
        "max_fee_sompi":"50000000"
        }),
        &key,
    )
    .map_err(|e| anyhow::anyhow!(e.to_string()))
    .context("restored activation signing")?;
    assert_eq!(restored_activation["transaction"], activated["transaction"]);
    let mut active = unpack(&activated, BIRTH + 11)?;
    let job = active.remove(0);
    let receipt = ReceiptRequest {
        job: job.clone(),
        job_origin: genesis.funding.outpoint,
        stake,
        token: stake_token,
        stake_origin,
        value: fifty::parse_decimal("-123.4567890123456789")?,
        funding: funding(94, &key),
    };
    let request = json!({"operation":"fifty-receipt","receipt":receipt,"node_key":hex::encode(node),"max_fee_sompi":"50000000"});
    let mut redirect = request.clone();
    let mut changed = receipt.clone();
    changed.funding.change_script = p2pk(&[2; 32]);
    redirect["receipt"] = serde_json::to_value(changed)?;
    assert!(build(&redirect, &key).is_err());
    let published = build(&request, &key)
        .map_err(|e| anyhow::anyhow!(e.to_string()))
        .context("receipt signing")?;
    assert!(
        !published["input_addresses"]
            .as_array()
            .context("receipt addresses")?
            .is_empty()
    );
    validate_public_input_api(&published)?;
    split_funding(&request, &key, "receipt", 99)?;
    assert_eq!(published["fifty_origin"]["gate_birth_daa"], 0);
    assert_eq!(published["fifty_origin"]["origin_daa"], BIRTH);
    let mut changed_birth = receipt.clone();
    changed_birth.stake.utxo.block_daa_score = BIRTH + 1;
    changed_birth.token.utxo.block_daa_score = BIRTH + 1;
    let mut repair_request = request.clone();
    repair_request["receipt"] = serde_json::to_value(changed_birth)?;
    let repaired = build(&repair_request, &key)
        .map_err(|e| anyhow::anyhow!(e.to_string()))
        .context("first-birth repair signing")?;
    validate_public_input_api(&repaired)?;
    assert_ne!(repaired["txid"], published["txid"]);
    assert_eq!(repaired["fifty_origin"]["origin_daa"], BIRTH + 1);
    let restored = build(&request, &key)
        .map_err(|e| anyhow::anyhow!(e.to_string()))
        .context("restored birth signing")?;
    assert_eq!(restored["transaction"], published["transaction"]);
    let mut new_stake = unpack(&published, BIRTH + 12)?;
    let admission = AdmissionRequest {
        job,
        stake: new_stake.remove(0),
        token: new_stake.remove(0),
        receipt: new_stake.remove(0),
        job_origin: genesis.funding.outpoint,
        stake_origin,
        value: receipt.value,
        funding: funding(95, &key),
        current_daa: BIRTH + fifty::WAIT + 2,
    };
    let admission_request = json!({"operation":"fifty-admit","admission":admission,"node_key":hex::encode(node),"max_fee_sompi":"50000000"});
    let paid = build(&admission_request, &key)
        .map_err(|e| anyhow::anyhow!(e.to_string()))
        .context("admission signing")?;
    split_funding(&admission_request, &key, "admission", 100)?;
    assert_eq!(
        paid["transaction"]["outputs"][4]["amount"],
        fifty::REWARD.to_string()
    );
    assert_eq!(
        paid["transaction"]["outputs"][4]["scriptPublicKey"]["scriptPublicKey"],
        hex::encode(p2pk(&node).script())
    );
    assert_eq!(paid["vm_checked"], true);
    validate_public_input_api(&paid)?;
    // Admission preserves the proof at its current successor. EXACT64 has no
    // legacy JSON ProofEnvelope; reclaim reconstructs its actual contract state.
    let paid_cells = unpack(&paid, BIRTH + fifty::WAIT + 3)?;
    let kept_receipt = paid_cells
        .iter()
        .find(|c| {
            c.actor == fifty::STAKE
                && c.state.get("receipt") == Some(&argent_runtime::ArtifactValue::Bool(true))
        })
        .context("preserved receipt")?;
    for current in [&published, &paid] {
        assert!(crate::wallet::operator::fifty_payload_supported(current));
        assert!(!crate::wallet::operator::legacy_financial_payload(current));
        let mut stale = current.clone();
        stale["transaction"]["outputs"][0]["scriptPublicKey"]["scriptPublicKey"] =
            json!(hex::encode(p2pk(&node).script()));
        assert!(!crate::wallet::operator::fifty_payload_supported(&stale));
        reject_cached_before_rpc(&stale)?;
    }
    let mut mixed_request = published.clone();
    mixed_request["fifty_activation_request"] =
        stale_activation["fifty_activation_request"].clone();
    assert!(!crate::wallet::operator::fifty_payload_supported(
        &mixed_request
    ));
    reject_cached_before_rpc(&mixed_request)?;
    let mut descriptor = crate::wallet::receipts::from_fifty(&published, &kept_receipt.state)?;
    descriptor["utxo"] = proof(&kept_receipt.outpoint, &kept_receipt.utxo);
    let identity = descriptor
        .as_object_mut()
        .unwrap()
        .remove("stake_identity")
        .unwrap();
    let funding = funding(97, &key);
    let reclaim_request = json!({
    "operation":"stake-v5-reclaim",
    "node_key":hex::encode(node),
    "network_id":hex::encode(network),
    "receipt":descriptor,
    "stake":identity,
    "funding_utxos":[
    proof(&funding.outpoint,
    &funding.utxo)
    ],
    "fee_rate_milli":"100000",
    "max_fee_sompi":"50000000"
    });
    let mut reclaimed =
        crate::stake_v5::builder::build("stake-v5-reclaim", &reclaim_request, &key)?;
    crate::wallet::operator::attach_input_proofs(&mut reclaimed, &reclaim_request)?;
    crate::wallet::operator::validate_prepared(&reclaimed)?;
    validate_public_input_api(&reclaimed)?;
    let tx: Transaction =
        crate::chain::rpc::to_native_transaction(&reclaimed["transaction"])?.try_into()?;
    assert_eq!(tx.outputs[0].value, crate::stake_v5::RECEIPT_CARRIER);
    assert_eq!(tx.outputs[0].script_public_key, p2pk(&node));
    assert!(tx.outputs.iter().all(|o| o.covenant.is_none()));
    assert_eq!(
        tx.outputs[1].value,
        funding.utxo.amount - crate::config::uint(&reclaimed["fee_sompi"])?
    );
    for mut bad in [
        reclaim_request.clone(),
        reclaim_request.clone(),
        reclaim_request.clone(),
        reclaim_request.clone(),
        reclaim_request.clone(),
    ]
    .into_iter()
    .enumerate()
    {
        match bad.0 {
            0 => bad.1["stake"]["node_key"] = json!("00".repeat(32)),
            1 => bad.1["stake"]["genesis_author"]["index"] = json!(999),
            2 => bad.1["receipt"]["utxo"]["utxoEntry"]["covenantId"] = json!(hex::encode([3; 32])),
            3 => {
                bad.1["receipt"]["state"]["answerHash"] =
                    serde_json::to_value(argent_runtime::ArtifactValue::Bytes(vec![4; 32]))?
            }
            _ => bad.1["max_fee_sompi"] = json!("1"),
        }
        assert!(
            crate::stake_v5::builder::build("stake-v5-reclaim", &bad.1, &key).is_err(),
            "reclaim rejection {}",
            bad.0
        );
    }
    assert!(
        !paid["input_addresses"]
            .as_array()
            .context("admission addresses")?
            .is_empty()
    );
    let mut too_expensive = request;
    too_expensive["max_fee_sompi"] = json!("1");
    assert!(build(&too_expensive, &key).is_err());
    Ok(())
}
