//! Real native signatures, protected prepared policy, and independently serialized SDK proofs.
use super::*;
use crate::{chain::rpc::Rpc, wallet::native};
use kaspa_consensus_core::tx::{TransactionOutpoint, UtxoEntry};
use serde_json::json;
use std::{path::Path, sync::Arc};

struct SdkFunding(Value);
impl Rpc for SdkFunding {
    fn call(&self, method: &str, _: &Value) -> Result<Value> {
        match method {
            "getInfo" => Ok(json!({"isSynced":true,"isUtxoIndexed":true})),
            "getBlockDagInfo" => Ok(json!({"networkName":"kaspa-mainnet",
                "pastMedianTime":crate::config::now()*1000})),
            "getUtxosByAddresses" => Ok(json!({"entries":[self.0]})),
            _ => anyhow::bail!("protected-policy fixture must never broadcast"),
        }
    }
}
fn signed() -> Result<(Value, Value, Value)> {
    let pair = secp256k1::Keypair::from_seckey_slice(secp256k1::SECP256K1, &[1; 32])?;
    let key = pair.x_only_public_key().0.serialize();
    let point = TransactionOutpoint::new("11".repeat(32).parse()?, 0);
    let entry = UtxoEntry::new(1_000_000_000, native::p2pk(&key), 100, false, None);
    let mut funding = native::fifty::proof(&point, &entry);
    funding["utxoEntry"]
        .as_object_mut()
        .unwrap()
        .remove("covenantId");
    let sdk = crate::wallet::utxo_null_tests::sdk_proof(point, &entry)?;
    let recipient = kaspa_addresses::Address::new(
        kaspa_addresses::Prefix::Mainnet,
        kaspa_addresses::Version::PubKey,
        &key,
    )
    .to_string();
    let request = json!({"operation":"send-kas","node_key":hex::encode(key),
        "recipient":recipient,"amount_raw":"100000000","funding_utxos":[funding],
        "fee_rate_milli":"100000","max_fee_sompi":"10000000"});
    let mut signed = native::run_with_key(&request, &pair)
        .map_err(|error| anyhow::anyhow!("synthetic native builder failed: {error}"))?;
    operator::attach_input_proofs(&mut signed, &request)?;
    operator::validate_prepared(&signed)?;
    Ok((request, signed, sdk))
}
#[test]
fn protected_policy_accepts_retained_missing_id_against_actual_sdk_null() -> Result<()> {
    let (request, signed, sdk) = signed()?;
    assert!(
        signed["input_utxos"][0]["utxoEntry"]
            .get("covenantId")
            .is_none()
    );
    assert_eq!(sdk["utxoEntry"].get("covenantId"), Some(&Value::Null));
    let frozen = serde_json::to_vec(&signed)?;
    let chain = Chain::new(Arc::new(SdkFunding(sdk)), Path::new("/unused"));
    let mut checked = signed.clone();
    super::prepared(&chain, &request, &mut checked, 10_000_000)?;
    assert_eq!(serde_json::to_vec(&checked)?, frozen);
    Ok(())
}
#[test]
fn protected_policy_still_rejects_changed_inputs_and_output_signatures() -> Result<()> {
    let (request, signed, sdk) = signed()?;
    for field in [
        "amount", "covenant", "daa", "coinbase", "script", "outpoint", "extra",
    ] {
        let mut bad = sdk.clone();
        match field {
            "amount" => bad["utxoEntry"]["amount"] = "1000000001".into(),
            "covenant" => bad["utxoEntry"]["covenantId"] = "44".repeat(32).into(),
            "daa" => bad["utxoEntry"]["blockDaaScore"] = "101".into(),
            "coinbase" => bad["utxoEntry"]["isCoinbase"] = true.into(),
            "script" => bad["utxoEntry"]["scriptPublicKey"]["scriptPublicKey"] = "20".into(),
            "outpoint" => bad["outpoint"]["index"] = 1.into(),
            "extra" => bad["utxoEntry"]["unexpected"] = true.into(),
            _ => unreachable!(),
        }
        let chain = Chain::new(Arc::new(SdkFunding(bad)), Path::new("/unused"));
        assert!(
            super::prepared(&chain, &request, &mut signed.clone(), 10_000_000).is_err(),
            "protected signer accepted changed {field}"
        );
    }
    let chain = Chain::new(Arc::new(SdkFunding(sdk)), Path::new("/unused"));
    let mut tampered = signed;
    tampered["transaction"]["outputs"][0]["amount"] = "1".into();
    assert!(super::prepared(&chain, &request, &mut tampered, 10_000_000).is_err());
    Ok(())
}
