//! Differential SDK/native proof coverage; no RPC transport, keys or broadcast.
use super::*;
use crate::chain::{Chain, rpc::Rpc};
use kaspa_consensus_core::tx::{ScriptPublicKey, TransactionOutpoint, UtxoEntry};
use std::sync::Arc;

pub(crate) fn sdk_proof(point: TransactionOutpoint, entry: &UtxoEntry) -> Result<Value> {
    let sdk = kaspa_rpc_core::RpcUtxosByAddressesEntry {
        address: None,
        outpoint: point.into(),
        utxo_entry: entry.clone().into(),
    };
    let mut response = json!({"entries":[sdk]});
    crate::chain::rpc::normalize_sdk_fixture(&mut response)?;
    Ok(response["entries"][0].clone())
}
struct Fixture(Value);
impl Rpc for Fixture {
    fn call(&self, method: &str, _: &Value) -> Result<Value> {
        match method {
            "getInfo" => Ok(json!({"isSynced":true,"isUtxoIndexed":true})),
            "getBlockDagInfo" => Ok(json!({"networkName":"kaspa-mainnet",
                "pastMedianTime":crate::config::now()*1000})),
            "getUtxosByAddresses" => Ok(json!({"entries":[self.0]})),
            _ => anyhow::bail!("comparison fixture must never send or sign"),
        }
    }
}
fn inputs(covenant: bool) -> Result<(Value, Value)> {
    let point = TransactionOutpoint::new("11".repeat(32).parse()?, 0);
    let key = hex::decode("1b84c5567b126440995d3ed5aaba0565d71e1834604819ff9c17f5e9d5dd078f")?;
    let script = if covenant {
        ScriptPublicKey::new(
            0,
            crate::chain::contracts::spk(&crate::chain::contracts::token_program(
                700_000_000_000,
                &key,
                0,
            )?)
            .into(),
        )
    } else {
        native::p2pk(&key)
    };
    let entry = UtxoEntry::new(
        1_000_000_000,
        script,
        100,
        false,
        if covenant {
            Some(crate::chain::contracts::TOKEN_ID.parse()?)
        } else {
            None
        },
    );
    Ok((
        native::fifty::proof(&point, &entry),
        sdk_proof(point, &entry)?,
    ))
}
fn prepared(proof: &Value) -> Value {
    json!({"txid":"33".repeat(32),
        "inputs":[{"txid":proof["outpoint"]["transactionId"],"index":proof["outpoint"]["index"]}],
        "transaction":{"inputs":[{"previousOutpoint":proof["outpoint"]}]},
        "input_utxos":[proof],
        "input_addresses":[crate::chain::contracts::address(
            &hex::decode(proof["utxoEntry"]["scriptPublicKey"]["scriptPublicKey"].as_str().unwrap()).unwrap()
        ).unwrap()]})
}
fn validate(proof: &Value, response: &Value) -> Result<()> {
    let frozen = prepared(proof);
    let bytes = serde_json::to_vec(&frozen)?;
    let chain = Chain::new(Arc::new(Fixture(response.clone())), Path::new("/unused"));
    let result = operator::validate_inputs(&chain, &frozen);
    assert_eq!(
        serde_json::to_vec(&frozen)?,
        bytes,
        "frozen proof was mutated"
    );
    result
}

#[test]
fn retained_missing_id_matches_actual_sdk_none_without_mutation() -> Result<()> {
    let (mut old, sdk) = inputs(false)?;
    // Keep this legacy shape even after new builders start emitting null.
    old["utxoEntry"]
        .as_object_mut()
        .unwrap()
        .remove("covenantId");
    assert_eq!(sdk["utxoEntry"].get("covenantId"), Some(&Value::Null));
    assert_eq!(sdk["utxoEntry"]["amount"], "1000000000");
    assert_eq!(sdk["utxoEntry"]["blockDaaScore"], "100");
    validate(&old, &sdk)
}

#[test]
fn explicit_null_proof_also_accepts_missing_rpc_optional_id() -> Result<()> {
    let (mut proof, mut sdk) = inputs(false)?;
    proof["utxoEntry"]["covenantId"] = Value::Null;
    sdk["utxoEntry"]
        .as_object_mut()
        .unwrap()
        .remove("covenantId");
    validate(&proof, &sdk)
}

#[test]
fn new_native_ordinary_proofs_match_actual_sdk_optional_field_shape() -> Result<()> {
    let (proof, sdk) = inputs(false)?;
    assert_eq!(proof["utxoEntry"].get("covenantId"), Some(&Value::Null));
    validate(&proof, &sdk)
}

#[test]
fn optional_id_compatibility_keeps_every_real_utxo_change_rejected() -> Result<()> {
    for covenant in [false, true] {
        let (mut proof, sdk) = inputs(covenant)?;
        if !covenant {
            proof["utxoEntry"]
                .as_object_mut()
                .unwrap()
                .remove("covenantId");
        }
        validate(&proof, &sdk)?;
        for field in [
            "amount", "script", "daa", "coinbase", "outpoint", "id", "extra", "type",
        ] {
            let mut changed = sdk.clone();
            match field {
                "amount" => changed["utxoEntry"]["amount"] = "1000000001".into(),
                "script" => {
                    changed["utxoEntry"]["scriptPublicKey"]["scriptPublicKey"] = "20".into()
                }
                "daa" => changed["utxoEntry"]["blockDaaScore"] = "101".into(),
                "coinbase" => changed["utxoEntry"]["isCoinbase"] = true.into(),
                "outpoint" => changed["outpoint"]["index"] = 1.into(),
                "id" => changed["utxoEntry"]["covenantId"] = "44".repeat(32).into(),
                "extra" => changed["utxoEntry"]["unexpected"] = true.into(),
                "type" => changed["utxoEntry"]["amount"] = 1_000_000_000u64.into(),
                _ => unreachable!(),
            }
            assert!(
                validate(&proof, &changed).is_err(),
                "accepted changed {field}, covenant={covenant}"
            );
        }
        if covenant {
            for null in [false, true] {
                let mut changed = sdk.clone();
                changed["utxoEntry"]
                    .as_object_mut()
                    .unwrap()
                    .remove("covenantId");
                if null {
                    changed["utxoEntry"]["covenantId"] = Value::Null;
                }
                assert!(
                    validate(&proof, &changed).is_err(),
                    "lost real covenant identity"
                );
            }
        }
    }
    Ok(())
}
