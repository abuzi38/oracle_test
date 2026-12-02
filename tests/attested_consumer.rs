//! Synthetic UTXO lifecycle and adversarial consumer checks. Not live-chain proof.
use anyhow::{Context, Result};
use kaspa_consensus_core::tx::{Transaction, UtxoEntry};
use oracle_node::{
    attested,
    attested_consumer::{ExpectedAnswer, verify_answer},
};
use secp256k1::{Keypair, SECP256K1};
use serde_json::{Value, json};
const BIRTH: u64 = 500_000_000;
const KAS: u64 = 100_000_000;
fn key(seed: u8) -> Keypair {
    Keypair::from_seckey_slice(SECP256K1, &[seed; 32]).unwrap()
}
fn public(key: &Keypair) -> Vec<u8> {
    key.x_only_public_key().0.serialize().to_vec()
}
fn native(value: &Value) -> Result<Transaction> {
    Ok(oracle_node::chain::rpc::to_native_transaction(value)?.try_into()?)
}
fn entries(prepared: &Value) -> Result<Vec<UtxoEntry>> {
    prepared["input_utxos"]
        .as_array()
        .context("proofs")?
        .iter()
        .map(|p| {
            let e = &p["utxoEntry"];
            let script = hex::decode(
                e["scriptPublicKey"]["scriptPublicKey"]
                    .as_str()
                    .context("script")?,
            )?;
            Ok(UtxoEntry::new(
                e["amount"].as_str().context("amount")?.parse()?,
                kaspa_consensus_core::tx::ScriptPublicKey::new(0, script.into()),
                e["blockDaaScore"].as_str().context("daa")?.parse()?,
                false,
                e["covenantId"].as_str().map(str::parse).transpose()?,
            ))
        })
        .collect()
}
fn ordinary(seed: u8) -> Value {
    json!({"outpoint":{"transactionId":format!("{seed:02x}").repeat(32),"index":0},"utxoEntry":{"amount":(20*KAS).to_string(),"scriptPublicKey":{"version":0,"scriptPublicKey":format!("20{}ac",hex::encode(public(&key(1))))},"blockDaaScore":(BIRTH-1).to_string(),"isCoinbase":false},"asset":"kas"})
}
fn initial_token() -> Result<Value> {
    let node = public(&key(1));
    let program = oracle_node::chain::contracts::token_program(1_400_000_000_000, &node, 0)?;
    Ok(
        json!({"outpoint":{"transactionId":"b2".repeat(32),"index":0},"utxoEntry":{"amount":KAS.to_string(),"scriptPublicKey":{"version":0,"scriptPublicKey":hex::encode(oracle_node::chain::contracts::spk(&program))},"blockDaaScore":(BIRTH-1).to_string(),"isCoinbase":false,"covenantId":oracle_node::chain::contracts::TOKEN_ID},"asset":"soluni504e","amount_raw":"1400000000000"}),
    )
}
fn answer(stake: Value, funding: u8) -> Result<Value> {
    attested::builder::build("attested-answer",&json!({"node_key":hex::encode(public(&key(1))),"network_id":hex::encode([9u8;32]),"job_id":hex::encode([7u8;32]),"answer":{"round":0,"observed_at":1796130000u64,"values":[{"status":"ok","value":"52.5235"}]},"stake":stake,"funding_utxos":[ordinary(funding)],"fee_rate_milli":"1000","max_fee_sompi":"10000000"}),&key(1)).context("build stake-backed answer")
}
fn fixture() -> Result<Value> {
    let registered=attested::builder::build("attested-register",&json!({"node_key":hex::encode(public(&key(1))),"network_id":hex::encode([9u8;32]),"amount_raw":"1400000000000","funding_utxos":[ordinary(0xa1)],"token_utxos":[initial_token()?],"fee_rate_milli":"1000","max_fee_sompi":"10000000"}),&key(1)).context("build new stake registration")?;
    let mut stake = registered["stake_state"].clone();
    for kind in ["gate", "token"] {
        stake[kind]["utxoEntry"]["blockDaaScore"] = json!(BIRTH.to_string());
    }
    answer(stake, 0xa2)
}
fn expected() -> ExpectedAnswer {
    ExpectedAnswer {
        network: [9; 32],
        job: [7; 32],
        round: 0,
        publication_daa: BIRTH + 10,
    }
}

#[test]
fn authentic_initial_and_continued_answers_preserve_historical_stake() -> Result<()> {
    let prepared = fixture()?;
    let verified = verify_answer(
        &native(&prepared["transaction"])?,
        &entries(&prepared)?,
        &expected(),
    )?;
    assert_eq!(verified.envelope().stake.amount_atoms, 1_400_000_000_000);
    assert_eq!(verified.envelope().stake.origin_daa, BIRTH);
    assert_eq!(
        verified.vote_key(),
        ([7; 32], 0, public(&key(1)).try_into().unwrap())
    );
    let mut successor = prepared["stake_state"].clone();
    for kind in ["gate", "token"] {
        successor[kind]["utxoEntry"]["blockDaaScore"] = json!((BIRTH + 10).to_string());
    }
    let next = answer(successor, 0xa3)?;
    let mut ctx = expected();
    ctx.publication_daa = BIRTH + 20;
    let next_verified = verify_answer(&native(&next["transaction"])?, &entries(&next)?, &ctx)?;
    assert_eq!(next_verified.envelope().stake.origin_daa, BIRTH);
    assert_eq!(next_verified.vote_key(), verified.vote_key());
    Ok(())
}

#[test]
fn altered_claims_and_foreign_receipts_never_become_votes() -> Result<()> {
    let prepared = fixture()?;
    let original = native(&prepared["transaction"])?;
    let original_entries = entries(&prepared)?;
    let envelope = attested::ProofEnvelope::decode(&original.payload)?;
    for mutation in 0..10 {
        let mut bad = envelope.clone();
        match mutation {
            0 => bad.answer.node = public(&key(2)).try_into().unwrap(),
            1 => bad.stake.amount_atoms += 1,
            2 => bad.stake.origin_daa -= 1,
            3 => bad.stake.origin_author.txid[0] ^= 1,
            4 => bad.answer.network[0] ^= 1,
            5 => bad.answer.job[0] ^= 1,
            6 => bad.answer.round += 1,
            7 => bad.answer.values[0] = json!({"value":"999"}),
            8 => bad.stake.stake_id[0] ^= 1,
            _ => bad.stake.token[0] ^= 1,
        }
        if let Ok(payload) = bad.encode() {
            let mut tx = original.clone();
            tx.payload = payload;
            tx.finalize();
            assert!(
                verify_answer(&tx, &original_entries, &expected()).is_err(),
                "mutation {mutation}"
            );
        }
    }
    for mutation in 0..7 {
        let mut tx = original.clone();
        let mut es = original_entries.clone();
        match mutation {
            0 => {
                es[0].covenant_id = Some("ff".repeat(32).parse()?);
            }
            1 => {
                es[0].block_daa_score -= 1;
            }
            2 => {
                tx.outputs[1].value = 0;
            }
            3 => {
                tx.outputs[2].covenant.as_mut().unwrap().covenant_id = "ee".repeat(32).parse()?;
            }
            4 => {
                tx.outputs[2].covenant.as_mut().unwrap().authorizing_input = 2;
            }
            5 => {
                tx.inputs[1].previous_outpoint = tx.inputs[0].previous_outpoint;
            }
            _ => {
                tx.inputs[0].signature_script[5] ^= 1;
            }
        }
        tx.finalize();
        assert!(
            verify_answer(&tx, &es, &expected()).is_err(),
            "native mutation {mutation}"
        );
    }
    assert!(verify_answer(&original, &original_entries[1..], &expected()).is_err());
    let mut old = original;
    old.payload = b"ORAKEL-JOB-ANSWER\0v1\0".to_vec();
    assert!(verify_answer(&old, &original_entries, &expected()).is_err());
    Ok(())
}
