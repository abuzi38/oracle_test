use super::*;
use super::{builder::request, view::public_cell};
use kaspa_consensus_core::tx::{TransactionOutpoint, UtxoEntry};
use secp256k1::Keypair;
fn cell(point: TransactionOutpoint, u: &UtxoEntry) -> Value {
    json!({"outpoint":{"transactionId":point.transaction_id.to_string(),
"index":point.index},
"utxoEntry":{"amount":u.amount.to_string(),
"scriptPublicKey":{"version":u.script_public_key.version(),
"scriptPublicKey":hex::encode(u.script_public_key.script())},
"blockDaaScore":u.block_daa_score.to_string(),
"isCoinbase":u.is_coinbase,
"covenantId":u.covenant_id.map(|c|c.to_string())}})
}
fn create(amount: i64) -> Result<(Value, Keypair)> {
    let k = Keypair::from_seckey_slice(SECP256K1, &[37; 32])?;
    let pk = k.x_only_public_key().0.serialize();
    let a = FiftyAdapter::embedded()?;
    let state = argent_runtime::state! {amount:amount,owner:pk.to_vec(),owner_scheme:0u8,borrow_scheme:0u8,borrow_guard:vec![0;32],extension_commitment:vec![0;32]};
    let output = a.builder()?.genesis_output(TOKEN_ACTOR, state, KAS)?;
    let token = UtxoEntry::new(
        KAS,
        output.script_public_key,
        400_000_000,
        false,
        Some(TOKEN.parse()?),
    );
    let fund = UtxoEntry::new(200 * KAS, p2pk(&pk), 400_000_000, false, None);
    let manifest = crate::fifty_manifest::make_manifest(
        &json!({"name":"native wallet bridge fixture",
"query_at":1800000000,
"sources":[{"url":"https://api.example.com/data",
"profile":"get-json/1",
"select":{"kind":"pointer",
"path":"/price"},
"as":"json",
"stamp":null}]}),
        &hex::encode(pk),
        &"33".repeat(32),
    )?;
    let mut token = cell(TransactionOutpoint::new([2; 32].into(), 0), &token);
    token["amount_raw"] = json!(amount.to_string());
    Ok((
        json!({"operation":"fifty-prepare-create",
"public_key":hex::encode(pk),
"manifest":manifest,
"token_utxos":[token],
"funding_utxos":[cell(TransactionOutpoint::new([3;32].into(),
0),
&fund)],
"fee_rate":"1"}),
        k,
    ))
}
fn sign(r: &Value, k: &Keypair) -> Result<Value> {
    let (_, p, _, _) = prepare(r)?;
    let mut w = wallet(&p)?;
    let populated = PopulatedTransaction::new(&p.transaction, p.entries.clone());
    for (i, input) in w["inputs"]
        .as_array_mut()
        .context("inputs")?
        .iter_mut()
        .enumerate()
    {
        if p.signature_slots.contains(&i) {
            let h = calc_schnorr_signature_hash(
                &populated,
                i,
                SIG_HASH_ALL,
                &SigHashReusedValuesUnsync::new(),
            );
            let sig =
                SECP256K1.sign_schnorr_no_aux_rand(&Message::from_digest_slice(&h.as_bytes())?, k);
            input["signatureScript"] = json!(format!("41{}01", hex::encode(sig.as_ref())));
        }
    }
    Ok(w)
}
#[test]
fn actual_wallet_genesis_signature_and_mutation_checks() -> Result<()> {
    for amount in [PLEDGE_ATOMS, PLEDGE_ATOMS + 100_000_000] {
        let (r, k) = create(amount)?;
        let prepared = run(&r)?;
        assert_eq!(
            prepared["internal_state"]["input_utxos"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        let signed = sign(&r, &k)?;
        let finalize = json!({"operation":"fifty-finalize","prepared":prepared,"signed_tx_json":serde_json::to_string(&signed)?});
        let result = run(&finalize)?;
        assert_eq!(result["vm_verified"], true);
        let mut changed = signed.clone();
        changed["outputs"][0]["value"] = json!("10000000000");
        let mut forged = finalize.clone();
        forged["signed_tx_json"] = json!(serde_json::to_string(&changed)?);
        assert!(run(&forged).is_err());
        let mut changed = finalize.clone();
        changed["prepared"]["wallet_transaction_json"] = json!("{}");
        assert!(run(&changed).is_err());
    }
    Ok(())
}
#[test]
fn exact_public_decimal_display_has_no_float_conversion() -> Result<()> {
    for (input, expected) in [
        ("-123.450000", "-1.2345e2"),
        ("1e1000000", "1e1000000"),
        ("-1e-1000000", "-1e-1000000"),
        ("0", "0"),
    ] {
        assert_eq!(decimal_text(&parse_decimal(input)?)?, expected);
    }
    Ok(())
}
#[test]
fn public_head_checks_live_cells_and_canonical_origin() -> Result<()> {
    use crate::chain::{Chain, rpc::Rpc};
    struct Snapshot {
        cells: Vec<Value>,
        anchor: String,
    }
    impl Rpc for Snapshot {
        fn call(&self, method: &str, _: &Value) -> Result<Value> {
            match method {
                "getInfo" => Ok(json!({"isSynced":true,"isUtxoIndexed":true})),
                "getBlockDagInfo" => Ok(
                    json!({"networkName":"kaspa-mainnet","pastMedianTime":crate::config::now()*1000,"virtualDaaScore":500000000}),
                ),
                "getBlock" => Ok(
                    json!({"block":{"header":{"timestamp":crate::config::now()*1000,"blueScore":500000000},"verboseData":{"hash":self.anchor,"selectedParentHash":"44".repeat(32),"isChainBlock":true}}}),
                ),
                "getUtxosByAddresses" => Ok(json!({"entries":self.cells})),
                _ => bail!("unexpected RPC"),
            }
        }
    }
    let (r, k) = create(PLEDGE_ATOMS)?;
    let (_, p, _, _) = prepare(&r)?;
    let signed = sign(&r, &k)?;
    let sigs = signatures(
        &json!({"signed_tx_json":serde_json::to_string(&signed)?}),
        &p,
        &wallet(&p)?,
        &key(&r)?,
    )?;
    let tx = p.complete_signatures(&sigs)?;
    let cells: Vec<_> = p
        .next_states
        .iter()
        .map(|(i, a, s)| ChainCell::from_tx(&tx, *i, 500000000, a.clone(), s.clone()))
        .collect::<Result<_>>()?;
    let origin = serde_json::from_value::<GenesisRequest>(request(&r, 1000000)?.0)?
        .funding
        .outpoint;
    let record = json!({"manifest":r["manifest"],"job":cells[0],"pledge":cells[1],"token":cells[2],"job_origin":origin,"genesis_txid":tx.id().to_string()});
    let row = json!({"status":"ready","anchor":"33".repeat(32),"record":record});
    let chain = Chain::new(
        std::sync::Arc::new(Snapshot {
            cells: cells.iter().map(public_cell).collect(),
            anchor: "33".repeat(32),
        }),
        std::path::Path::new("unused"),
    );
    let head = head_from_row(&row, &chain)?;
    assert_eq!(head["count"], 0);
    assert!(head["median"].is_null());
    assert_eq!(head["utxos"].as_array().unwrap().len(), 3);
    let mut bad = row.clone();
    bad["record"]["job_origin"] =
        serde_json::to_value(TransactionOutpoint::new([7; 32].into(), 0))?;
    assert!(head_from_row(&bad, &chain).is_err());
    let empty = Chain::new(
        std::sync::Arc::new(Snapshot {
            cells: vec![],
            anchor: "33".repeat(32),
        }),
        std::path::Path::new("unused"),
    );
    assert!(head_from_row(&row, &empty).is_err());
    Ok(())
}
#[test]
fn wallet_bridge_finalizes_unactivated_job_atomically() -> Result<()> {
    let (create_request, k) = create(PLEDGE_ATOMS)?;
    let (native, p, _, _) = prepare(&create_request)?;
    let signed = sign(&create_request, &k)?;
    let signatures = signatures(
        &json!({"signed_tx_json":serde_json::to_string(&signed)?}),
        &p,
        &wallet(&p)?,
        &key(&create_request)?,
    )?;
    let tx = p.complete_signatures(&signatures)?;
    let cells: Vec<_> = p
        .next_states
        .iter()
        .map(|(i, a, s)| ChainCell::from_tx(&tx, *i, 500000000, a.clone(), s.clone()))
        .collect::<Result<_>>()?;
    let native: GenesisRequest = serde_json::from_value(native)?;
    let fund = UtxoEntry::new(
        5 * KAS,
        p2pk(&key(&create_request)?),
        500000000,
        false,
        None,
    );
    let refund = json!({"operation":"fifty-prepare-finalize",
"public_key":create_request["public_key"],
"manifest":create_request["manifest"],
"head":{"native_cells":{"job":cells[0],
"pledge":cells[1],
"token":cells[2]},
"job_origin":native.funding.outpoint},
"funding_utxos":[cell(TransactionOutpoint::new([8;32].into(),
0),
&fund)],
"fee_rate":"1"});
    let prepared = run(&refund)?;
    let signed = sign(&refund, &k)?;
    let result = run(
        &json!({"operation":"fifty-finalize","prepared":prepared,"signed_tx_json":serde_json::to_string(&signed)?}),
    )?;
    assert_eq!(result["vm_verified"], true);
    assert_eq!(
        result["transaction"]["outputs"][1]["amount"],
        (101 * KAS).to_string()
    );
    assert_eq!(
        result["transaction"]["outputs"][2]["amount"],
        KAS.to_string()
    );
    let states: Vec<(u32, String, State)> = serde_json::from_value(result["next_states"].clone())?;
    let data = match &states[1].2["data"] {
        argent_runtime::ArtifactValue::Bytes(v) => v,
        _ => bail!("data"),
    };
    assert_eq!(data[0], 3);
    assert_eq!(data[1..9], [0; 8]);

    // Public observers have neither the wallet's prepared next_states nor a
    // local signed-transaction archive. Reconstruct the direct phase-0 close
    // from accepted transaction bytes alone, including its original anchors.
    let close: Transaction =
        crate::chain::rpc::to_native_transaction(&result["transaction"])?.try_into()?;
    assert!(close.outputs[1].covenant.is_none());
    let adapter = FiftyAdapter::embedded()?;
    let derived = adapter
        .derive_job_successor(&cells[0], &close, 500000010)?
        .context("public scanner lost unactivated job close")?;
    assert_eq!(derived.outpoint, TransactionOutpoint::new(close.id(), 2));
    assert_eq!(derived.state, states[1].2);
    adapter.validate_job_origin(&derived, &native.funding.outpoint)?;
    let mut wrong_birth = cells[0].clone();
    wrong_birth.utxo.block_daa_score += 1;
    assert!(
        adapter
            .derive_job_successor(&wrong_birth, &close, 500000010)?
            .is_none()
    );

    struct NoRpc;
    impl crate::chain::rpc::Rpc for NoRpc {
        fn call(&self, method: &str, _: &Value) -> Result<Value> {
            if method == "getUtxosByAddresses" {
                // Historical replay: genesis was already spent before scanning.
                return Ok(json!({"entries":[]}));
            }
            bail!("tracked accepted close must not need external reconstruction")
        }
    }
    let store = crate::storage::Store::open(std::path::Path::new(":memory:"), None)?;
    let id = cells[0].id()?.to_string();
    let genesis_anchor = "41".repeat(32);
    let close_anchor = "42".repeat(32);
    let chain =
        crate::chain::Chain::new(std::sync::Arc::new(NoRpc), std::path::Path::new("/unused"));
    // Containing-block DAA differs from the accepted UTXO birth. With no live
    // genesis left, only the authoritative acceptance event supplies that birth.
    let genesis_event = json!({"txid":tx.id().to_string(),"transaction":crate::wallet::native::rpc(&tx),"accepting_block":genesis_anchor,"creation_daa_score":499999998,"acceptance_daa_score":500000000});
    let genesis_updates = chain.fifty_updates(&store, &[genesis_event])?;
    assert_eq!(genesis_updates.len(), 1);
    let historical: ChainCell =
        serde_json::from_value(genesis_updates[0]["record"]["job"].clone())?;
    assert_eq!(historical.utxo.block_daa_score, 500000000);
    store.apply_scan(&json!({"cursor":genesis_anchor,"scan_anchors":[genesis_anchor],"accepted_txids":[tx.id().to_string()],"fifty_updates":genesis_updates}))?;
    let event = json!({"txid":close.id().to_string(),"transaction":result["transaction"],"accepting_block":close_anchor,"creation_daa_score":500000008,"acceptance_daa_score":500000010});
    let updates = chain.fifty_updates(&store, &[event])?;
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0]["status"], "closed");
    let tracked: ChainCell = serde_json::from_value(updates[0]["record"]["job"].clone())?;
    assert_eq!(tracked.state, derived.state);
    store.apply_scan(&json!({"cursor":close_anchor,"scan_anchors":[close_anchor],"accepted_txids":[close.id().to_string()],"fifty_updates":updates}))?;
    assert_eq!(
        store.fifty_job(&id)?.context("closed head")?["status"],
        "closed"
    );
    Ok(())
}

#[test]
fn wallet_bridge_combines_three_token_and_three_kas_inputs() -> Result<()> {
    for profile in [crate::fifty_manifest::PROFILE] {
        let (mut r, k) = create(PLEDGE_ATOMS / 3)?;
        r["manifest"]["profile"] = json!(profile);
        let mut tokens = vec![];
        let mut funding = vec![];
        for tag in 10..13 {
            let mut t = r["token_utxos"][0].clone();
            t["outpoint"]["transactionId"] = json!(format!("{tag:02x}").repeat(32));
            tokens.push(t);
            let mut f = r["funding_utxos"][0].clone();
            f["outpoint"]["transactionId"] = json!(format!("{:02x}", tag + 10).repeat(32));
            f["utxoEntry"]["amount"] = json!((35 * KAS).to_string());
            funding.push(f);
        }
        r["token_utxos"] = json!(tokens);
        r["funding_utxos"] = json!(funding);
        let prepared = run(&r)?;
        assert_eq!(prepared["sign_inputs"].as_array().unwrap().len(), 6);
        let signed = sign(&r, &k)?;
        let result = run(
            &json!({"operation":"fifty-finalize","prepared":prepared,"signed_tx_json":serde_json::to_string(&signed)?}),
        )?;
        assert_eq!(result["vm_verified"], true);
        assert_eq!(result["profile"], profile);
        let mut duplicate = r.clone();
        duplicate["token_utxos"][1] = duplicate["token_utxos"][0].clone();
        assert!(run(&duplicate).is_err());
        let mut foreign = r.clone();
        foreign["funding_utxos"][1]["utxoEntry"]["isCoinbase"] = json!(true);
        assert!(run(&foreign).is_err());
        let mut wrong_id = r.clone();
        wrong_id["token_utxos"][1]["utxoEntry"]["covenantId"] = json!("aa".repeat(32));
        assert!(run(&wrong_id).is_err());
        let mut short = r.clone();
        short["token_utxos"] = json!([tokens[0], tokens[1]]);
        assert!(run(&short).is_err());
    }
    Ok(())
}

#[test]
fn new_wallet_job_returns_full_terminal_anchor() -> Result<()> {
    let (mut r, k) = create(PLEDGE_ATOMS)?;
    r["manifest"]["profile"] = json!(crate::fifty_manifest::PROFILE_V2);
    let (_, p, _, _) = prepare(&r)?;
    let signed = sign(&r, &k)?;
    let tx = p.complete_signatures(&signatures(
        &json!({"signed_tx_json":serde_json::to_string(&signed)?}),
        &p,
        &wallet(&p)?,
        &key(&r)?,
    )?)?;
    let cells: Vec<_> = p
        .next_states
        .iter()
        .map(|(i, a, s)| ChainCell::from_tx(&tx, *i, 500000000, a.clone(), s.clone()))
        .collect::<Result<_>>()?;
    let native: GenesisRequest = serde_json::from_value(request(&r, 1000000)?.0)?;
    let mut close = r.clone();
    close["operation"] = json!("fifty-prepare-finalize");
    close["head"] = json!({"native_cells":{"job":cells[0],"pledge":cells[1],"token":cells[2]},"job_origin":native.funding.outpoint});
    let prepared = run(&close)?;
    let signed = sign(&close, &k)?;
    let result = run(
        &json!({"operation":"fifty-finalize","prepared":prepared,"signed_tx_json":serde_json::to_string(&signed)?}),
    )?;
    let tx: Transaction =
        crate::chain::rpc::to_native_transaction(&result["transaction"])?.try_into()?;
    let states: Vec<(u32, String, State)> = serde_json::from_value(result["next_states"].clone())?;
    let (index, actor, state) = states
        .into_iter()
        .find(|(_, a, _)| a == JOB)
        .context("closed job")?;
    let job = ChainCell::from_tx(&tx, index, 500000010, actor, state)?;
    refund_tests::check_retained_refund_without_manifest(&r, &k, &job, native.funding.outpoint)?;
    let mut reclaim = r.clone();
    reclaim["operation"] = json!("fifty-prepare-anchor-reclaim");
    reclaim["head"] = json!({"native_cells":{"job":job},"job_origin":native.funding.outpoint});
    let prepared = run(&reclaim)?;
    let signed = sign(&reclaim, &k)?;
    let refund = run(
        &json!({"operation":"fifty-finalize","prepared":prepared,"signed_tx_json":serde_json::to_string(&signed)?}),
    )?;
    assert_eq!(refund["vm_verified"], true);
    assert_eq!(
        refund["transaction"]["outputs"][0]["amount"],
        KAS.to_string()
    );
    assert!(refund["transaction"]["outputs"][0]["covenant"].is_null());
    struct ReclaimedRpc;
    impl crate::chain::rpc::Rpc for ReclaimedRpc {
        fn call(&self, method: &str, request: &Value) -> Result<Value> {
            match method {
                "getInfo" => Ok(json!({"isSynced":true,"isUtxoIndexed":true})),
                "getBlockDagInfo" => Ok(
                    json!({"networkName":"kaspa-mainnet","pastMedianTime":crate::config::now()*1000,"virtualDaaScore":500000020}),
                ),
                "getBlock" => Ok(
                    json!({"block":{"header":{"timestamp":crate::config::now()*1000,"blueScore":500000020},"verboseData":{"hash":request["hash"],"selectedParentHash":"44".repeat(32),"isChainBlock":true}}}),
                ),
                _ => bail!("reclaimed result must not claim or request a live anchor"),
            }
        }
    }
    let row = json!({"status":"closed",
"anchor":"33".repeat(32),
"record":{"manifest":r["manifest"],
"job":job,
"job_origin":native.funding.outpoint,
"anchor_spent":{"anchor":"33".repeat(32),
"txid":refund["transaction_id"]}}});
    let chain = crate::chain::Chain::new(
        std::sync::Arc::new(ReclaimedRpc),
        std::path::Path::new("unused"),
    );
    let head = head_from_row(&row, &chain)?;
    assert_eq!(head["live_anchor"], false);
    assert_eq!(head["utxos"], json!([]));
    assert_eq!(head["count"], 0);
    assert!(head["anchor_spent"].is_object());
    Ok(())
}

#[test]
fn wallet_bridge_carrier_shortfall_selects_next_cash_input() -> Result<()> {
    let (mut r, k) = create(PLEDGE_ATOMS + 1)?;
    r["token_utxos"][0]["utxoEntry"]["amount"] = json!("70040020");
    let mut first = r["funding_utxos"][0].clone();
    first["utxoEntry"]["amount"] = json!((102 * KAS + 10_000_000).to_string());
    let mut second = first.clone();
    second["outpoint"]["transactionId"] = json!("ab".repeat(32));
    second["utxoEntry"]["amount"] = json!((2 * KAS).to_string());
    r["funding_utxos"] = json!([first, second]);
    let prepared = run(&r)?;
    assert_eq!(prepared["sign_inputs"].as_array().unwrap().len(), 3);
    let signed = sign(&r, &k)?;
    let result = run(
        &json!({"operation":"fifty-finalize","prepared":prepared,"signed_tx_json":serde_json::to_string(&signed)?}),
    )?;
    assert_eq!(result["vm_verified"], true);
    Ok(())
}

#[test]
fn only_pinned_fifty2_is_available() -> Result<()> {
    let capabilities = run(&json!({"operation":"fifty-capabilities"}))?;
    assert_eq!(capabilities["profile"], crate::fifty_manifest::PROFILE);
    assert_eq!(
        capabilities["supported_profiles"],
        json!(["oracle-fifty-atomic/2"])
    );
    assert_eq!(capabilities["stake_protocol"], 5);
    assert!(
        run(&json!({"operation":"fifty-capabilities","profile":"oracle-fifty-atomic/1"})).is_err()
    );
    let (mut request, _) = create(PLEDGE_ATOMS)?;
    request["manifest"]["profile"] = json!("oracle-fifty-atomic/1");
    assert!(run(&request).is_err());
    request["manifest"]["profile"] = json!(crate::fifty_manifest::PROFILE);
    request["contract_profile"] = json!("fifty-v1");
    assert!(run(&request).is_err());
    Ok(())
}

#[path = "fifty_cli_refund_tests.rs"]
mod refund_tests;
