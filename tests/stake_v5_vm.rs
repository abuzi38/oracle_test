//! Public deterministic fixture key and synthetic UTXOs only. No live wallet,
//! RPC, broadcast, contract replacement or actual funds are involved.
use anyhow::{Context, Result, ensure};
use argent_runtime::state;
use kaspa_consensus_core::{
    config::params::MAINNET_PARAMS,
    mass::{Mass, MassCalculator},
    tx::{PopulatedTransaction, ScriptPublicKey, Transaction, TransactionOutpoint, UtxoEntry},
};
use oracle_node::{chain::contracts::TOKEN_ID, stake_v5 as attested};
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
fn register(amount: u64) -> Result<Value> {
    let mut r = request(1);
    r["amount_raw"] = json!(amount.to_string());
    r["token_utxos"] = json!([token(amount, CURRENT_CARRIER, 20)?]);
    let p = attested::builder::build("stake-v5-register", &r, &key())?;
    checked(&p, BIRTH_DAA)?;
    Ok(p)
}
fn adjust(stake: &Value, amount: u64, increase: bool, daa: u64) -> Result<Value> {
    let mut r = request(2);
    r["stake"] = stake.clone();
    r["amount_raw"] = json!(amount.to_string());
    if increase {
        r["token_utxos"] = json!([token(amount, 10_000_000, 21)?]);
    }
    let p = attested::builder::build(
        if increase {
            "stake-v5-topup"
        } else {
            "stake-v5-withdraw-partial"
        },
        &r,
        &key(),
    )?;
    checked(&p, daa)?;
    assert_eq!(p["stake_state"]["birth_daa"], "0");
    assert_eq!(p["stake_state"]["genesis_atoms"], stake["genesis_atoms"]);
    assert_eq!(
        p["stake_state"]["gate"]["utxoEntry"]["covenantId"],
        stake["gate"]["utxoEntry"]["covenantId"]
    );
    Ok(p)
}
fn withdraw(stake: &Value, daa: u64) -> Result<Value> {
    let mut r = request(3);
    r["stake"] = stake.clone();
    let p = attested::builder::build("stake-v5-withdraw", &r, &key())?;
    checked(&p, daa)?;
    Ok(p)
}
#[test]
fn positive_installments_partial_withdraw_reset_whole_birth_and_full_refund() -> Result<()> {
    let p = register(3500 * 100_000_000)?;
    let p = adjust(
        &confirmed(&p, BIRTH_DAA),
        1000 * 100_000_000,
        true,
        BIRTH_DAA + 1,
    )?;
    assert_eq!(p["stake_state"]["amount_raw"], "450000000000");
    let p = adjust(
        &confirmed(&p, BIRTH_DAA + 1),
        2500 * 100_000_000,
        true,
        BIRTH_DAA + 2,
    )?;
    assert_eq!(p["stake_state"]["amount_raw"], "700000000000");
    let p = adjust(&confirmed(&p, BIRTH_DAA + 2), 1, false, BIRTH_DAA + 3)?;
    assert_eq!(p["stake_state"]["amount_raw"], "699999999999");
    let p = withdraw(&confirmed(&p, BIRTH_DAA + 3), BIRTH_DAA + 4)?;
    let tx: Transaction =
        oracle_node::chain::rpc::to_native_transaction(&p["transaction"])?.try_into()?;
    assert_eq!(tx.outputs[0].value, CURRENT_CARRIER + 20_000_000);
    assert_eq!(tx.outputs[1].value, attested::CARRIER);
    Ok(())
}
#[test]
fn single_atom_initial_stake_and_strict_owned_adjustment_limits() -> Result<()> {
    let p = register(1)?;
    let stake = confirmed(&p, BIRTH_DAA);
    withdraw(&stake, BIRTH_DAA + 1)?;
    let mut r = request(3);
    r["stake"] = stake;
    r["amount_raw"] = json!("1");
    assert!(attested::builder::build("stake-v5-withdraw-partial", &r, &key()).is_err());
    r["amount_raw"] = json!("0");
    assert!(attested::builder::build("stake-v5-topup", &r, &key()).is_err());
    r["amount_raw"] = json!("1");
    r["token_utxos"] = json!([
        token(1, 10_000_000, 21)?,
        token(1, 10_000_000, 22)?,
        token(1, 10_000_000, 23)?
    ]);
    assert!(attested::builder::build("stake-v5-topup", &r, &key()).is_err());
    r["stake"]["genesis_atoms"] = json!("2");
    assert!(attested::builder::build("stake-v5-withdraw", &r, &key()).is_err());
    Ok(())
}
#[test]
fn receipt_recovery_requires_no_json_answer_and_survives_amount_change_and_full_withdraw()
-> Result<()> {
    let p = register(7000 * 100_000_000)?;
    let mut r = request(4);
    r["stake"] = confirmed(&p, BIRTH_DAA);
    r["job_id"] = json!(hex::encode([9; 32]));
    r["round"] = json!("0");
    let mut payload = b"ORAKEL-JOB-ANSWER\0v2\0".to_vec();
    payload.extend(oracle_node::governance::network_id("kaspa-mainnet"));
    payload.extend([9; 32]);
    payload.extend(node());
    payload.extend(0u64.to_le_bytes());
    payload.extend(b"EXACT64opaque-non-JSON-result");
    r["payload_hex"] = json!(hex::encode(payload));
    let answer = attested::builder::build("stake-v5-attest", &r, &key())?;
    checked(&answer, BIRTH_DAA + 1)?;
    assert_eq!(answer["stake_state"]["birth_daa"], BIRTH_DAA.to_string());
    let changed = adjust(&confirmed(&answer, BIRTH_DAA + 1), 1, true, BIRTH_DAA + 2)?;
    withdraw(&confirmed(&changed, BIRTH_DAA + 2), BIRTH_DAA + 3)?;
    let mut reclaim = request(5);
    reclaim["stake"] = answer["stake_state"].clone();
    reclaim["receipt"] = answer["receipt"].clone();
    reclaim["receipt"]["utxo"]["utxoEntry"]["blockDaaScore"] = json!((BIRTH_DAA + 1).to_string());
    oracle_node::wallet::receipts::validate_v5_reclaim(&reclaim, &hex::encode(node()))?;
    let mut stale = reclaim.clone();
    stale["stake"] = changed["stake_state"].clone();
    assert!(
        oracle_node::wallet::receipts::validate_v5_reclaim(&stale, &hex::encode(node())).is_err()
    );
    let recovered = attested::builder::build("stake-v5-reclaim", &reclaim, &key())?;
    let tx = checked(&recovered, BIRTH_DAA + 4)?;
    assert_eq!(tx.outputs[0].value, attested::RECEIPT_CARRIER);
    reclaim["receipt"]["state"]["genesisAtoms"] = json!({"Int":1});
    assert!(attested::builder::build("stake-v5-reclaim", &reclaim, &key()).is_err());
    Ok(())
}
#[test]
fn two_topup_inputs_preserve_token_change_and_all_native_carriers() -> Result<()> {
    let p = register(1)?;
    let mut r = request(7);
    r["stake"] = confirmed(&p, BIRTH_DAA);
    r["amount_raw"] = json!("12");
    r["token_utxos"] = json!([token(5, 5_000_000, 25)?, token(10, 10_000_000, 26)?]);
    let p = attested::builder::build("stake-v5-topup", &r, &key())?;
    let tx = checked(&p, BIRTH_DAA + 1)?;
    assert_eq!(p["stake_state"]["amount_raw"], "13");
    assert_eq!(p["stake_state"]["genesis_atoms"], "1");
    assert_eq!(tx.outputs[1].value, CURRENT_CARRIER + 15_000_000);
    assert_eq!(tx.outputs[2].value, attested::CARRIER);
    let b = attested::artifacts()?;
    let b = b.builder()?;
    let returned = state! {amount:3i64,owner:node(),owner_scheme:0u8,borrow_scheme:0u8,borrow_guard:vec![0;32],extension_commitment:vec![0;32]};
    assert_eq!(
        tx.outputs[2].script_public_key,
        b.genesis_output(attested::TOKEN_ACTOR, returned, attested::CARRIER)?
            .script_public_key
    );
    withdraw(&confirmed(&p, BIRTH_DAA + 1), BIRTH_DAA + 2)?;
    Ok(())
}
