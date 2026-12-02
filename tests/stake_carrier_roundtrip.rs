//! Public deterministic fixture key and synthetic UTXOs only. No live wallet,
//! RPC, broadcast, contract replacement or actual funds are involved.
use anyhow::{Context, Result, ensure};
use argent_runtime::state;
use kaspa_consensus_core::{
    config::params::MAINNET_PARAMS,
    mass::{Mass, MassCalculator},
    tx::{PopulatedTransaction, ScriptPublicKey, Transaction, TransactionOutpoint, UtxoEntry},
};
use oracle_node::{attested, chain::contracts::TOKEN_ID};
use secp256k1::{Keypair, SECP256K1};
use serde_json::{Value, json};

const CURRENT_CARRIER: u64 = 70_040_020;
const INPUT_DAA: u64 = 500_000_000;
const BIRTH_DAA: u64 = INPUT_DAA + 1;
const FUNDING: u64 = 10 * attested::CARRIER;
const FEE_CEILING: u64 = 25_000_000;

fn key() -> Keypair {
    Keypair::from_seckey_slice(SECP256K1, &[41; 32]).unwrap()
}
fn node() -> [u8; 32] {
    key().x_only_public_key().0.serialize()
}
fn p2pk() -> ScriptPublicKey {
    let mut script = vec![32];
    script.extend(node());
    script.push(0xac);
    ScriptPublicKey::new(0, script.into())
}
fn proof(point: TransactionOutpoint, entry: &UtxoEntry) -> Value {
    let mut value = json!({"outpoint":{"transactionId":point.transaction_id.to_string(),"index":point.index},"utxoEntry":{"amount":entry.amount.to_string(),"scriptPublicKey":{"version":entry.script_public_key.version(),"scriptPublicKey":hex::encode(entry.script_public_key.script())},"blockDaaScore":entry.block_daa_score.to_string(),"isCoinbase":entry.is_coinbase}});
    if let Some(id) = entry.covenant_id {
        value["utxoEntry"]["covenantId"] = json!(id.to_string());
    }
    value
}
fn funding(tag: u8) -> Value {
    proof(
        TransactionOutpoint::new([tag; 32].into(), 0),
        &UtxoEntry::new(FUNDING, p2pk(), INPUT_DAA, false, None),
    )
}
fn request(tag: u8) -> Value {
    json!({"node_key":hex::encode(node()),"network_id":hex::encode(oracle_node::governance::network_id("kaspa-mainnet")),"funding_utxos":[funding(tag)],"fee_rate_milli":"1000","max_fee_sompi":FEE_CEILING.to_string()})
}
fn token(amount: u64, carrier: u64, tag: u8) -> Result<Value> {
    let artifacts = attested::artifacts()?;
    let builder = artifacts.builder()?;
    let state = state! {amount:amount as i64,owner:node(),owner_scheme:0u8,borrow_scheme:0u8,borrow_guard:vec![0;32],extension_commitment:vec![0;32]};
    let entry = builder.covenant_utxo(
        attested::TOKEN_ACTOR,
        state,
        carrier,
        INPUT_DAA,
        false,
        Some(TOKEN_ID.parse()?),
    )?;
    let mut value = proof(TransactionOutpoint::new([tag; 32].into(), 0), &entry);
    value["amount_raw"] = json!(amount.to_string());
    Ok(value)
}
fn entries(prepared: &Value) -> Result<Vec<UtxoEntry>> {
    prepared["input_utxos"]
        .as_array()
        .context("input proofs")?
        .iter()
        .map(|p| {
            let u = &p["utxoEntry"];
            Ok(UtxoEntry::new(
                u["amount"].as_str().context("amount")?.parse()?,
                ScriptPublicKey::new(
                    u["scriptPublicKey"]["version"].as_u64().unwrap() as u16,
                    hex::decode(u["scriptPublicKey"]["scriptPublicKey"].as_str().unwrap())?.into(),
                ),
                u["blockDaaScore"].as_str().unwrap().parse()?,
                u["isCoinbase"].as_bool().unwrap(),
                u["covenantId"].as_str().map(str::parse).transpose()?,
            ))
        })
        .collect()
}
fn checked(prepared: &Value, daa: u64) -> Result<Transaction> {
    let tx: Transaction =
        oracle_node::chain::rpc::to_native_transaction(&prepared["transaction"])?.try_into()?;
    let entries = entries(prepared)?;
    // Verifies the frozen signed transaction, actual native scripts, compute
    // coverage and committed contextual mass without rewriting the transaction.
    oracle_node::wallet::operator::validate_prepared(prepared)?;
    governance_consensus_adapter::validate(&tx, &entries, daa, 2_000_000_000_001)?;
    let calculator = MassCalculator::new_with_consensus_params(&MAINNET_PARAMS);
    let n = calculator.calc_non_contextual_masses(&tx);
    let c = calculator
        .calc_contextual_masses(&PopulatedTransaction::new(&tx, entries.clone()))
        .context("contextual mass")?;
    ensure!(tx.storage_mass() == c.storage_mass, "storage commitment");
    let mass =
        Mass::new(n, c).normalized_max(&MAINNET_PARAMS.mempool_block_mass_cofactors().after());
    let relay_mass = n.normalized_max(&MAINNET_PARAMS.mempool_block_mass_cofactors().raw_post());
    let fee: u64 = prepared["fee_sompi"].as_str().unwrap().parse()?;
    assert_eq!(mass, prepared["mass"].as_u64().unwrap());
    assert!(fee >= mass && fee >= relay_mass * 100 && fee <= FEE_CEILING);
    assert_eq!(
        entries.iter().map(|e| e.amount).sum::<u64>()
            - tx.outputs.iter().map(|o| o.value).sum::<u64>(),
        fee
    );
    println!("carrier roundtrip: daa={daa} mass={mass} relay_mass={relay_mass} fee_sompi={fee}");
    Ok(tx)
}
fn confirmed(prepared: &Value, daa: u64) -> Value {
    let mut stake = prepared["stake_state"].clone();
    for field in ["gate", "token"] {
        stake[field]["utxoEntry"]["blockDaaScore"] = json!(daa.to_string());
    }
    stake
}
fn deposit(pieces: &[(u64, u64)]) -> Result<Value> {
    let mut r = request(1);
    r["amount_raw"] = json!(attested::MIN_STAKE.to_string());
    r["token_utxos"] = json!(
        pieces
            .iter()
            .enumerate()
            .map(|(i, (amount, carrier))| token(*amount, *carrier, 20 + i as u8))
            .collect::<Result<Vec<_>>>()?
    );
    let prepared = attested::builder::build("attested-register", &r, &key())?;
    let tx = checked(&prepared, BIRTH_DAA)?;
    assert_eq!(tx.outputs[0].value, attested::CARRIER);
    assert_eq!(tx.outputs[1].value, CURRENT_CARRIER);
    assert_eq!(prepared["stake_state"]["birth_daa"], "0");
    let extra_token_carrier = if pieces.iter().map(|p| p.0).sum::<u64>() > attested::MIN_STAKE {
        attested::CARRIER
    } else {
        0
    };
    let fee: u64 = prepared["fee_sompi"].as_str().unwrap().parse()?;
    assert_eq!(
        tx.outputs.last().unwrap().value,
        FUNDING - attested::CARRIER - extra_token_carrier - fee
    );
    Ok(prepared)
}
fn withdraw(stake: &Value, daa: u64) -> Result<()> {
    let mut r = request(3);
    r["stake"] = stake.clone();
    let prepared = attested::builder::build("attested-withdraw", &r, &key())?;
    let tx = checked(&prepared, daa)?;
    assert_eq!(tx.outputs[0].value, CURRENT_CARRIER);
    assert_eq!(tx.outputs[1].value, attested::CARRIER);
    assert_eq!(tx.outputs[1].script_public_key, p2pk());
    assert_eq!(
        tx.outputs[0].covenant.unwrap().covenant_id.to_string(),
        TOKEN_ID
    );
    let artifacts = attested::artifacts()?;
    let builder = artifacts.builder()?;
    let returned = state! {amount:attested::MIN_STAKE as i64,owner:node(),owner_scheme:0u8,borrow_scheme:0u8,borrow_guard:vec![0;32],extension_commitment:vec![0;32]};
    assert_eq!(
        tx.outputs[0].script_public_key,
        builder
            .genesis_output(attested::TOKEN_ACTOR, returned, CURRENT_CARRIER)?
            .script_public_key
    );
    let fee: u64 = prepared["fee_sompi"].as_str().unwrap().parse()?;
    assert_eq!(tx.outputs[2].value, FUNDING - fee);
    r["max_fee_sompi"] = json!((fee - 1).to_string());
    assert!(attested::builder::build("attested-withdraw", &r, &key()).is_err());
    Ok(())
}
#[test]
fn exact_70040020_sompi_carrier_is_refundable_without_redeposit() -> Result<()> {
    let prepared = deposit(&[(attested::MIN_STAKE, CURRENT_CARRIER)])?;
    withdraw(&confirmed(&prepared, BIRTH_DAA), BIRTH_DAA + 1)
}
#[test]
fn sub_kas_carrier_remains_refundable_after_answer_with_original_birth() -> Result<()> {
    // Includes token change: separate ordinary funding pays both that carrier
    // and the Gate; neither the locked token carrier nor its tokens pay fees.
    let prepared = deposit(&[(13_000 * 100_000_000, CURRENT_CARRIER)])?;
    let stake = confirmed(&prepared, BIRTH_DAA);
    let mut r = request(2);
    r["stake"] = stake.clone();
    r["job_id"] = json!(hex::encode([7; 32]));
    r["answer"] = json!({"round":0,"observed_at":2000000000,"values":[{"status":"ok","value_json":"52.5235"}]});
    let answered = attested::builder::build("attested-answer", &r, &key())?;
    let tx = checked(&answered, BIRTH_DAA + 1)?;
    assert_eq!(tx.outputs[0].value, attested::CARRIER);
    assert_eq!(tx.outputs[1].value, CURRENT_CARRIER);
    assert_eq!(tx.outputs[2].value, attested::RECEIPT_CARRIER);
    assert_eq!(answered["stake_state"]["birth_daa"], BIRTH_DAA.to_string());
    assert_eq!(
        answered["stake_state"]["genesis_author"],
        stake["genesis_author"]
    );
    assert_eq!(
        tx.outputs[0].covenant.unwrap().covenant_id.to_string(),
        stake["gate"]["utxoEntry"]["covenantId"]
    );
    withdraw(&confirmed(&answered, BIRTH_DAA + 1), BIRTH_DAA + 2)
}
#[test]
fn fragmented_sub_kas_input_carriers_are_conserved_and_refundable() -> Result<()> {
    let prepared = deposit(&[
        (5_000 * 100_000_000, CURRENT_CARRIER / 2),
        (2_000 * 100_000_000, CURRENT_CARRIER / 2),
    ])?;
    withdraw(&confirmed(&prepared, BIRTH_DAA), BIRTH_DAA + 1)
}
