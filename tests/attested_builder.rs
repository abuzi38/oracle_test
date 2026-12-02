//! Synthetic public fixtures only; no wallet files, RPC, or financial broadcasts.
use anyhow::{Context, Result};
use argent_runtime::state;
use kaspa_consensus_core::tx::{ScriptPublicKey, Transaction, UtxoEntry};
use oracle_node::attested::{self, Answer, Outpoint, ProofEnvelope, StakeAttestation};
use secp256k1::{Keypair, SECP256K1};
use serde_json::{Value, json};
fn key() -> Keypair {
    Keypair::from_seckey_slice(SECP256K1, &[7; 32]).unwrap()
}
fn node() -> [u8; 32] {
    key().x_only_public_key().0.serialize()
}
fn network() -> [u8; 32] {
    oracle_node::governance::network_id("kaspa-mainnet")
}
fn funding(tag: u8) -> Value {
    json!({"outpoint":{"transactionId":format!("{tag:02x}").repeat(32),"index":0},"utxoEntry":{"amount":"1000000000","scriptPublicKey":{"version":0,"scriptPublicKey":format!("20{}ac",hex::encode(node()))},"blockDaaScore":"500000000","isCoinbase":false}})
}
fn request(tag: u8) -> Value {
    json!({"node_key":hex::encode(node()),"network_id":hex::encode(network()),"funding_utxos":[funding(tag)],"fee_rate_milli":"100000","max_fee_sompi":"100000000"})
}
fn proof(prepared: &Value, index: usize, daa: u64) -> Value {
    let output = &prepared["transaction"]["outputs"][index];
    json!({"outpoint":{"transactionId":prepared["txid"],"index":index},"utxoEntry":{"amount":output["amount"],"scriptPublicKey":output["scriptPublicKey"],"blockDaaScore":daa.to_string(),"isCoinbase":false,"covenantId":output["covenant"]["covenantId"]}})
}
fn stake(prepared: &Value, daa: u64) -> Value {
    let mut value = prepared["stake_state"].clone();
    value["gate"] = proof(prepared, 0, daa);
    value["token"] = proof(prepared, 1, daa);
    value
}
fn check(prepared: &Value, daa: u64) -> Result<()> {
    let tx: Transaction =
        oracle_node::chain::rpc::to_native_transaction(&prepared["transaction"])?.try_into()?;
    let entries = prepared["input_utxos"]
        .as_array()
        .unwrap()
        .iter()
        .map(|value| {
            let u = &value["utxoEntry"];
            Ok(UtxoEntry::new(
                u["amount"].as_str().unwrap().parse()?,
                ScriptPublicKey::new(
                    0,
                    hex::decode(u["scriptPublicKey"]["scriptPublicKey"].as_str().unwrap())?.into(),
                ),
                u["blockDaaScore"].as_str().unwrap().parse()?,
                false,
                u["covenantId"].as_str().map(str::parse).transpose()?,
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    governance_consensus_adapter::validate(&tx, &entries, daa, 2_000_000_000_001)?;
    let input: u64 = entries.iter().map(|e| e.amount).sum();
    let output: u64 = tx.outputs.iter().map(|o| o.value).sum();
    assert_eq!((input - output).to_string(), prepared["fee_sompi"]);
    Ok(())
}
fn registration(parts: &[u64]) -> Result<Value> {
    let artifacts = attested::artifacts()?;
    let builder = artifacts.builder()?;
    let tokens=parts.iter().enumerate().map(|(index,amount)|{let token=builder.covenant_utxo(attested::TOKEN_ACTOR,state!{amount:*amount as i64,owner:node(),owner_scheme:0u8,borrow_scheme:0u8,borrow_guard:vec![0;32],extension_commitment:vec![0;32]},attested::CARRIER,500000000,false,Some(oracle_node::chain::contracts::TOKEN_ID.parse()?))?;Ok(json!({"amount_raw":amount.to_string(),"outpoint":{"transactionId":format!("{:02x}",30+index).repeat(32),"index":0},"utxoEntry":{"amount":token.amount.to_string(),"scriptPublicKey":{"version":0,"scriptPublicKey":hex::encode(token.script_public_key.script())},"blockDaaScore":"500000000","isCoinbase":false,"covenantId":oracle_node::chain::contracts::TOKEN_ID}}))}).collect::<Result<Vec<_>>>()?;
    let mut r = request(1);
    r["token_utxos"] = json!(tokens);
    r["amount_raw"] = json!(attested::MIN_STAKE.to_string());
    attested::builder::build("attested-register", &r, &key())
}
fn answer_request(stake: Value, tag: u8, job: u8) -> Value {
    let mut r = request(tag);
    r["stake"] = stake;
    r["job_id"] = json!(format!("{job:02x}").repeat(32));
    r["answer"] = json!({"round":0,"observed_at":2000000000,"values":[{"status":"ok","value_json":"52.5235"}]});
    r
}
#[test]
fn actual_builder_deposit_early_answer_next_answer_and_withdraw_preserve_original_birth()
-> Result<()> {
    let registered = registration(&[attested::MIN_STAKE]).context("register")?;
    check(&registered, 500000001).context("register consensus")?;
    let answered = attested::builder::build(
        "attested-answer",
        &answer_request(stake(&registered, 500000001), 2, 44),
        &key(),
    )
    .context("answer build")?;
    check(&answered, 500000002).context("answer consensus")?;
    let envelope: ProofEnvelope = serde_json::from_value(answered["envelope"].clone())?;
    assert_eq!(envelope.stake.origin_daa, 500000001);
    assert_eq!(envelope.stake.gate_birth_daa, 0);
    assert_eq!(envelope.answer.round, 0);
    assert_eq!(ProofEnvelope::decode(&envelope.encode()?)?, envelope);
    let again = attested::builder::build(
        "attested-answer",
        &answer_request(stake(&answered, 500000002), 3, 45),
        &key(),
    )?;
    check(&again, 500000003)?;
    let second: ProofEnvelope = serde_json::from_value(again["envelope"].clone())?;
    assert_eq!(second.stake.origin_daa, 500000001);
    assert_eq!(second.stake.gate_birth_daa, 500000001);
    let mut withdraw = request(4);
    withdraw["stake"] = stake(&again, 500000003);
    let withdrawn = attested::builder::build("attested-withdraw", &withdraw, &key())?;
    check(&withdrawn, 500000004)?;
    let mut reclaim = request(5);
    reclaim["receipt"] =
        json!({"envelope":answered["envelope"],"utxo":proof(&answered,2,500000002)});
    let reclaimed = attested::builder::build("attested-reclaim", &reclaim, &key())?;
    check(&reclaimed, 500000004)?;
    assert_eq!(
        reclaimed["transaction"]["outputs"][0]["amount"],
        attested::RECEIPT_CARRIER.to_string()
    );

    eprintln!(
        "attested actual fees registration={} answer={} next={} withdrawal={} mass={}",
        registered["fee_sompi"],
        answered["fee_sompi"],
        again["fee_sompi"],
        withdrawn["fee_sompi"],
        answered["mass"]
    );
    Ok(())
}
#[test]
fn three_owned_token_inputs_are_aggregated_without_changing_token_quantity() -> Result<()> {
    let registered = registration(&[3000 * 100000000, 2000 * 100000000, 3000 * 100000000])
        .context("3tokenregister")?;
    check(&registered, 500000001)?;
    assert_eq!(
        registered["stake_state"]["amount_raw"],
        attested::MIN_STAKE.to_string()
    );
    let answered = attested::builder::build(
        "attested-answer",
        &answer_request(stake(&registered, 500000001), 8, 55),
        &key(),
    )?;
    check(&answered, 500000002)?;
    Ok(())
}
#[test]
fn strict_envelope_rejects_spoofed_identity_amount_birth_and_noncanonical_payload() -> Result<()> {
    let out = Outpoint {
        txid: [1; 32],
        index: 0,
    };
    let envelope = ProofEnvelope {
        protocol: 4,
        answer: Answer {
            network: network(),
            job: [2; 32],
            node: node(),
            round: 0,
            observed_at: 2000000000,
            values: vec![json!("52.5235")],
        },
        stake: StakeAttestation {
            token: hex::decode(oracle_node::chain::contracts::TOKEN_ID)?
                .try_into()
                .unwrap(),
            amount_atoms: attested::MIN_STAKE,
            origin_daa: 500000001,
            gate_birth_daa: 0,
            origin_author: out,
            gate_input: out,
            token_input: Outpoint {
                txid: [1; 32],
                index: 1,
            },
            stake_id: [3; 32],
        },
    };
    let raw = envelope.encode()?;
    assert_eq!(ProofEnvelope::decode(&raw)?, envelope);
    for mutate in 0..5 {
        let mut changed = envelope.clone();
        match mutate {
            0 => changed.stake.amount_atoms = 1,
            1 => changed.stake.token = [0; 32],
            2 => changed.stake.origin_daa = 0,
            3 => changed.stake.token_input.txid = [9; 32],
            _ => changed.stake.gate_birth_daa = 1,
        };
        assert!(changed.encode().is_err());
    }
    let mut changed = raw.clone();
    changed[attested::ANSWER_DOMAIN.len()] ^= 1;
    assert!(ProofEnvelope::decode(&changed).is_err());
    let mut changed = raw;
    changed.push(b' ');
    assert!(ProofEnvelope::decode(&changed).is_err());
    Ok(())
}
#[test]
fn mature_claim_uses_original_birth_and_original_published_statement_once() -> Result<()> {
    let registered = registration(&[attested::MIN_STAKE])?;
    let arts = attested::artifacts()?;
    let builder = arts.builder()?;
    let payment = oracle_node::governance::PaymentState::new(
        network(),
        [6; 32],
        node(),
        2_000_000_000_000,
        300 * attested::CARRIER,
        attested::CARRIER,
    )?;
    let genesis = builder.build_unsigned(
        &argent_runtime::TxContext::new()
            .input(
                Outpoint {
                    txid: [90; 32],
                    index: 0,
                }
                .native()?,
                UtxoEntry::new(
                    400 * attested::CARRIER,
                    ScriptPublicKey::new(
                        0,
                        hex::decode(format!("20{}ac", hex::encode(node())))?.into(),
                    ),
                    500000000,
                    false,
                    None,
                ),
                vec![],
                0,
            )
            .actor_genesis_output(
                0,
                "launch::payment",
                "attested_payment::Payment",
                payment.to_state()?,
                payment.value()?,
            ),
    )?;
    let mut answer_r = answer_request(stake(&registered, 500000001), 11, 1);
    answer_r["job_id"] = json!(genesis.id().to_string());
    let answered = attested::builder::build("attested-answer", &answer_r, &key())?;
    let payment_output = &genesis.outputs[0];
    let payment_proof = json!({"outpoint":{"transactionId":genesis.id().to_string(),"index":0},"utxoEntry":{"amount":payment_output.value.to_string(),"scriptPublicKey":{"version":0,"scriptPublicKey":hex::encode(payment_output.script_public_key.script())},"blockDaaScore":"500000001","isCoinbase":false,"covenantId":payment_output.covenant.unwrap().covenant_id.to_string()}});
    let tree = oracle_node::governance::Tree::new();
    let claim_key = oracle_node::governance::claim_key(&payment.network, &payment.job_id, &node());
    let mut r = request(12);
    r["stake"] = stake(&answered, 500000002);
    r["payment"] = json!({"state":payment,"utxo":payment_proof});
    r["answer_hex"] = answered["transaction"]["payload"].clone();
    r["receipt"] = json!({"envelope":answered["envelope"],"utxo":proof(&answered,2,500000002)});
    r["proof_hex"] = json!(hex::encode(tree.proof(claim_key)));
    r["observed_daa_score"] = json!((500000001 + attested::MATURITY_DAA).to_string());
    assert!(attested::builder::build("attested-claim", &r, &key()).is_err());
    r["observed_daa_score"] = json!((500000002 + attested::MATURITY_DAA).to_string());
    let claimed =
        attested::builder::build("attested-claim", &r, &key()).context("attested claim")?;
    check(&claimed, 500000002 + attested::MATURITY_DAA)?;
    assert_eq!(
        claimed["transaction"]["payload"],
        answered["transaction"]["payload"]
    );
    assert_eq!(claimed["stake_state"]["birth_daa"], "500000001");
    assert_eq!(
        claimed["payment_state"]["remaining"],
        299 * attested::CARRIER
    );
    assert_eq!(
        claimed["transaction"]["lockTime"],
        (500000001 + attested::MATURITY_DAA).to_string()
    );
    r["stake"] = stake(&claimed, 500000003 + attested::MATURITY_DAA);
    r["payment"]["utxo"] = proof(&claimed, 2, 500000003 + attested::MATURITY_DAA);
    r["payment"]["state"] = claimed["payment_state"].clone();
    r["funding_utxos"] = json!([funding(13)]);
    assert!(attested::builder::build("attested-claim", &r, &key()).is_err());
    Ok(())
}
#[test]
fn builder_rejects_foreign_stake_false_origin_wrong_quantity_and_duplicate_inputs() -> Result<()> {
    let registered = registration(&[attested::MIN_STAKE])?;
    let original = answer_request(stake(&registered, 500000001), 22, 44);
    for mutation in 0..8 {
        let mut r = original.clone();
        match mutation {
            0 => r["stake"]["node_key"] = json!("00".repeat(32)),
            1 => r["stake"]["amount_raw"] = json!((attested::MIN_STAKE + 1).to_string()),
            2 => r["stake"]["birth_daa"] = json!("1"),
            3 => r["stake"]["gate"]["utxoEntry"]["blockDaaScore"] = json!("0"),
            4 => r["stake"]["token"]["utxoEntry"]["blockDaaScore"] = json!("500000002"),
            5 => r["stake"]["token"]["utxoEntry"]["covenantId"] = json!("11".repeat(32)),
            6 => r["stake"]["genesis_author"]["transactionId"] = json!("11".repeat(32)),
            _ => r["funding_utxos"] = json!([funding(22), funding(22)]),
        }
        assert!(
            attested::builder::build("attested-answer", &r, &key()).is_err(),
            "mutation {mutation} accepted"
        );
    }
    Ok(())
}
