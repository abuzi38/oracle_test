use super::*;
use std::sync::Mutex;

#[derive(Default)]
struct BatchRpc {
    calls: Mutex<Vec<Value>>,
    entries: Mutex<Vec<Value>>,
}

impl Rpc for BatchRpc {
    fn call(&self, method: &str, request: &Value) -> Result<Value> {
        assert_eq!(method, "getUtxosByAddresses");
        self.calls
            .lock()
            .unwrap()
            .push(request["addresses"].clone());
        Ok(json!({"entries": *self.entries.lock().unwrap()}))
    }
}

fn proof(index: u32, key: &str) -> Value {
    json!({
        "outpoint": {"transactionId":"ab".repeat(32), "index":index},
        "utxoEntry": {
            "scriptPublicKey":{"version":0, "scriptPublicKey":format!("20{}ac",key.repeat(32))},
            "amount":"123", "blockDaaScore":"1234", "isCoinbase":false,
            "covenantId":"cd".repeat(32)
        }
    })
}

fn fixture() -> (Arc<BatchRpc>, Vec<ChainCell>) {
    let rows = vec![proof(0, "11"), proof(1, "22"), proof(2, "11")];
    let inputs = crate::stake::prepared_inputs(&json!({"input_utxos":rows})).unwrap();
    let rpc = Arc::new(BatchRpc::default());
    *rpc.entries.lock().unwrap() = rows;
    (rpc, inputs)
}

#[test]
fn one_deduplicated_request_per_pass_and_no_reuse_after_reservation() {
    let (rpc, inputs) = fixture();
    let chain = ChainVerifier::new(rpc.clone());
    rpc.entries.lock().unwrap().reverse();
    chain.validate_inputs(&inputs).unwrap();
    let expected = json!([
        address(inputs[0].utxo.script_public_key.script()).unwrap(),
        address(inputs[1].utxo.script_public_key.script()).unwrap(),
    ]);
    assert_eq!(
        rpc.calls.lock().unwrap().as_slice(),
        std::slice::from_ref(&expected)
    );
    rpc.entries.lock().unwrap().pop();
    assert!(
        chain
            .validate_inputs(&inputs)
            .unwrap_err()
            .to_string()
            .contains("spent or changed")
    );
    assert_eq!(
        rpc.calls.lock().unwrap().as_slice(),
        &[expected.clone(), expected]
    );
}

#[test]
fn rejects_empty_duplicate_prepared_and_duplicate_target_proofs() {
    let (rpc, mut inputs) = fixture();
    let chain = ChainVerifier::new(rpc.clone());
    assert!(chain.validate_inputs(&[]).is_err());
    inputs.push(inputs[0].clone());
    assert!(
        chain
            .validate_inputs(&inputs)
            .unwrap_err()
            .to_string()
            .contains("duplicate prepared")
    );
    inputs.pop();
    rpc.entries.lock().unwrap().push(proof(1, "22"));
    assert!(
        chain
            .validate_inputs(&inputs)
            .unwrap_err()
            .to_string()
            .contains("duplicate live")
    );
}

#[test]
fn exact_identity_is_required_for_every_target() {
    for (field, changed) in [
        ("amount", json!("456")),
        ("blockDaaScore", json!("5678")),
        ("isCoinbase", json!(true)),
        ("covenantId", Value::Null),
        (
            "scriptPublicKey",
            proof(0, "11")["utxoEntry"]["scriptPublicKey"].clone(),
        ),
    ] {
        let (rpc, inputs) = fixture();
        rpc.entries.lock().unwrap()[1]["utxoEntry"][field] = changed;
        assert!(
            ChainVerifier::new(rpc).validate_inputs(&inputs).is_err(),
            "{field}"
        );
    }
}

#[test]
fn preserves_per_address_limit_across_batch() {
    let (rpc, inputs) = fixture();
    let chain = ChainVerifier::new(rpc.clone());
    let extra = proof(99, "11");
    rpc.entries
        .lock()
        .unwrap()
        .resize(MAX_UTXOS_PER_ADDRESS + 1, extra.clone());
    chain.validate_inputs(&inputs).unwrap();
    rpc.entries.lock().unwrap().push(extra);
    assert!(
        chain
            .validate_inputs(&inputs)
            .unwrap_err()
            .to_string()
            .contains("capacity")
    );
}
