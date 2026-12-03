//! Offline public synthetic inputs only; no RPC or transaction broadcast.
use anyhow::Result;
use oracle_node::wallet::{
    FeeCeilingExceeded, Wallet,
    operator::{attach_input_proofs, validate_prepared},
};
use serde_json::json;

#[test]
fn measured_fee_above_example_ceiling_requires_explicit_operator_budget() -> Result<()> {
    let root = tempfile::tempdir()?;
    let wallet = Wallet::new(&root.path().join("synthetic-wallet.json"));
    let info = wallet.init()?;
    let node = info["node_key"].as_str().unwrap();
    let mut request = json!({
        "node_key": node,
        "recipient": info["address"],
        "amount_raw": "10000000",
        "funding_utxos": [{
            "outpoint": {"transactionId":"11".repeat(32), "index":0},
            "utxoEntry": {
                "amount":"100000000000", "blockDaaScore":"500000000", "isCoinbase":false,
                "scriptPublicKey":{"version":0,"scriptPublicKey":format!("20{node}ac")}
            }
        }],
        "fee_rate_milli":"100000000",
        "max_fee_sompi":"50000000"
    });
    let rejected = wallet.call("send-kas", request.clone()).unwrap_err();
    let quote = *rejected
        .downcast_ref::<FeeCeilingExceeded>()
        .expect("measured public fee quote");
    assert!(quote.required > 50_000_000);
    assert_eq!(quote.ceiling, 50_000_000);
    // The test explicitly raises its synthetic budget; production never does so.
    let explicit = quote.required.checked_mul(2).unwrap();
    request["max_fee_sompi"] = json!(explicit.to_string());
    let mut prepared = wallet.call("send-kas", request.clone())?;
    attach_input_proofs(&mut prepared, &request)?;
    validate_prepared(&prepared)?;
    let fee: u64 = prepared["fee_sompi"].as_str().unwrap().parse()?;
    assert!(fee > 50_000_000 && fee <= explicit);
    let details = oracle_node::wallet::prepared_fee_requirements(&prepared, 100_000)?;
    let mass = details["mass"].as_u64().unwrap();
    assert!(fee >= mass.checked_mul(100_000_000).unwrap().div_ceil(1000));
    assert_eq!(request["max_fee_sompi"], explicit.to_string());
    Ok(())
}
