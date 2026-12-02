//! Frozen wallet JSON must survive the official RPC/consensus conversion unchanged.
use kaspa_consensus_core::{
    subnets::SUBNETWORK_ID_NATIVE,
    tx::{
        CovenantBinding, ScriptPublicKey, Transaction, TransactionInput, TransactionOutpoint,
        TransactionOutput,
    },
};
use oracle_node::chain::rpc::to_native_transaction;
use serde_json::{Value, json};
fn fixture() -> Value {
    json!({"version":0,"inputs":[{"previousOutpoint":{"transactionId":"11".repeat(32),"index":7},"signatureScript":"010203","sequence":u64::MAX.to_string(),"sigOpCount":1,"computeBudget":0}],"outputs":[{"amount":"123456789","scriptPublicKey":{"version":4660,"scriptPublicKey":"51ac"},"covenant":{"authorizingInput":0,"covenantId":"33".repeat(32)}}],"lockTime":"987654321","subnetworkId":"00".repeat(20),"gas":"0","payload":"4f52455302010203","mass":"123"})
}
#[test]
fn frozen_amount_script_version_covenant_and_integer_strings_preserve_identity() {
    let v = fixture();
    let before = v.clone();
    let wire = to_native_transaction(&v).unwrap();
    let actual: Transaction = wire.try_into().unwrap();
    let input = TransactionInput::new(
        TransactionOutpoint::new("11".repeat(32).parse().unwrap(), 7),
        vec![1, 2, 3],
        u64::MAX,
        1,
    );
    let output = TransactionOutput::with_covenant(
        123456789,
        ScriptPublicKey::new(0x1234, vec![0x51, 0xac].into()),
        Some(CovenantBinding::new(0, "33".repeat(32).parse().unwrap())),
    );
    let expected = Transaction::new(
        0,
        vec![input],
        vec![output],
        987654321,
        SUBNETWORK_ID_NATIVE,
        0,
        hex::decode("4f52455302010203").unwrap(),
    );
    expected.set_storage_mass(123);
    assert_eq!(actual.id(), expected.id());
    assert_eq!(actual.inputs, expected.inputs);
    assert_eq!(actual.outputs, expected.outputs);
    assert_eq!(actual.payload, expected.payload);
    assert_eq!(actual.storage_mass(), 123);
    assert_eq!(v, before, "adapter must not mutate frozen source JSON");
}
#[test]
fn malformed_script_amount_payload_and_covenant_are_rejected() {
    let original = fixture();
    for (path, value) in [
        ("/outputs/0/amount", json!("-1")),
        ("/outputs/0/amount", json!("18446744073709551616")),
        ("/outputs/0/scriptPublicKey/version", json!(65536)),
        (
            "/outputs/0/scriptPublicKey/scriptPublicKey",
            json!("nothex"),
        ),
        ("/outputs/0/covenant/covenantId", json!("00")),
        ("/payload", json!("badhex")),
        ("/inputs/0/sequence", json!("-1")),
    ] {
        let mut bad = original.clone();
        *bad.pointer_mut(path).unwrap() = value;
        assert!(
            to_native_transaction(&bad).is_err(),
            "malformed {path} must fail conversion"
        );
    }
}
#[test]
fn conflicting_compute_budget_variant_is_rejected_before_consensus_use() {
    let mut bad = fixture();
    bad["inputs"][0]["computeBudget"] = json!(1);
    let wire = to_native_transaction(&bad).unwrap();
    let consensus: Result<Transaction, _> = wire.try_into();
    assert!(
        consensus.is_err(),
        "legacy transaction cannot carry compute-budget mass variant"
    );
}
