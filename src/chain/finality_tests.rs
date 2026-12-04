//! Offline finality boundaries from the pinned header-context rules.
use super::*;
use crate::chain::rpc::{Rpc, to_native_transaction};
use kaspa_consensus_core::tx::Transaction;
use std::sync::Mutex;

fn prepared(lock: u64, sequences: &[u64]) -> Value {
    json!({"transaction":{
        "version":0,
        "inputs":sequences.iter().enumerate().map(|(index, sequence)| json!({
            "previousOutpoint":{"transactionId":"11".repeat(32),"index":index},
            "signatureScript":"", "sequence":sequence.to_string(), "sigOpCount":1,
            "computeBudget":0
        })).collect::<Vec<_>>(),
        "outputs":[{"amount":"1000","scriptPublicKey":{"version":0,"scriptPublicKey":"51"}}],
        "lockTime":lock.to_string(), "subnetworkId":"00".repeat(20),
        "gas":"0", "payload":"", "mass":"0"
    }})
}
fn native(lock: u64, sequences: &[u64]) -> Result<Transaction> {
    Ok(to_native_transaction(&prepared(lock, sequences)["transaction"])?.try_into()?)
}

#[test]
fn timestamp_and_daa_locks_require_strictly_greater_context() -> Result<()> {
    let timestamp = native(500_000_000_000, &[0])?;
    for (median, want) in [
        (499_999_999_999, false),
        (500_000_000_000, false),
        (500_000_000_001, true),
    ] {
        assert_eq!(finality::is_finalized(&timestamp, u64::MAX, median), want);
    }
    let daa = native(499_999_999_999, &[0])?;
    for (score, want) in [
        (499_999_999_998, false),
        (499_999_999_999, false),
        (500_000_000_000, true),
    ] {
        assert_eq!(finality::is_finalized(&daa, score, u64::MAX), want);
    }
    Ok(())
}

#[test]
fn zero_lock_and_all_max_sequences_are_final_but_mixed_sequences_wait() -> Result<()> {
    assert!(finality::is_finalized(&native(0, &[0])?, 0, 0));
    assert!(finality::is_finalized(
        &native(u64::MAX, &[u64::MAX, u64::MAX])?,
        0,
        0
    ));
    assert!(!finality::is_finalized(
        &native(u64::MAX, &[u64::MAX, 0])?,
        u64::MAX,
        u64::MAX
    ));
    // Header finality itself leaves empty-input rejection to isolation validation.
    assert!(finality::is_finalized(&native(u64::MAX, &[])?, 0, 0));
    Ok(())
}

struct View {
    snapshots: Mutex<Vec<Value>>,
    synced: bool,
}
impl Rpc for View {
    fn call(&self, method: &str, _: &Value) -> Result<Value> {
        match method {
            "getInfo" => Ok(json!({"isSynced":self.synced,"isUtxoIndexed":true})),
            "getBlockDagInfo" => {
                let mut views = self.snapshots.lock().unwrap();
                ensure!(!views.is_empty(), "unexpected extra snapshot read");
                Ok(views.remove(0))
            }
            _ => anyhow::bail!("finality fixture must not call {method}"),
        }
    }
}
fn dag(median: u64, daa: u64) -> Value {
    json!({"networkName":"kaspa-mainnet", "pastMedianTime":median.to_string(), "virtualDaaScore":daa.to_string()})
}
fn chain_with(snapshots: Vec<Value>, synced: bool) -> Chain {
    Chain::new(
        Arc::new(View {
            snapshots: Mutex::new(snapshots),
            synced,
        }),
        std::path::Path::new("/unused"),
    )
}

#[test]
fn prepared_finality_uses_a_fresh_authenticated_chain_view() -> Result<()> {
    let lock = now() * 1000;
    let chain = chain_with(
        vec![dag(lock - 1, 100), dag(lock, 100), dag(lock + 1, 100)],
        true,
    );
    let transaction = prepared(lock, &[0]);
    assert!(!chain.transaction_is_finalized(&transaction)?);
    assert!(!chain.transaction_is_finalized(&transaction)?);
    assert!(chain.transaction_is_finalized(&transaction)?);
    Ok(())
}

#[test]
fn prepared_finality_uses_virtual_daa_for_daa_locks() -> Result<()> {
    let chain = chain_with(vec![dag(now() * 1000, 100), dag(now() * 1000, 101)], true);
    let transaction = prepared(100, &[0]);
    assert!(!chain.transaction_is_finalized(&transaction)?);
    assert!(chain.transaction_is_finalized(&transaction)?);
    Ok(())
}

#[test]
fn malformed_transaction_or_chain_coordinates_never_authorize_submission() {
    let median = now() * 1000;
    let base = prepared(median, &[0]);
    let mut invalid = vec![
        json!({}),
        json!({"transaction":null}),
        prepared(median, &[]),
    ];
    for (field, value) in [
        ("lockTime", json!(null)),
        ("lockTime", json!("-1")),
        ("lockTime", json!("18446744073709551616")),
        ("inputs", json!(null)),
    ] {
        let mut transaction = base.clone();
        transaction["transaction"][field] = value;
        invalid.push(transaction);
    }
    for sequence in [json!(null), json!("-1"), json!("18446744073709551616")] {
        let mut transaction = base.clone();
        transaction["transaction"]["inputs"][0]["sequence"] = sequence;
        invalid.push(transaction);
    }
    for transaction in invalid {
        assert!(
            chain_with(vec![dag(median, 100)], true)
                .transaction_is_finalized(&transaction)
                .is_err()
        );
    }
    let mut views = vec![dag(median - 700_000, 100)];
    let mut wrong_network = dag(median, 100);
    wrong_network["networkName"] = json!("kaspa-testnet-10");
    views.push(wrong_network);
    for field in ["pastMedianTime", "virtualDaaScore"] {
        let mut malformed = dag(median, 100);
        malformed[field] = Value::Null;
        views.push(malformed);
    }
    for view in views {
        assert!(
            chain_with(vec![view], true)
                .transaction_is_finalized(&base)
                .is_err()
        );
    }
    assert!(
        chain_with(vec![dag(median, 100)], false)
            .transaction_is_finalized(&base)
            .is_err()
    );
}

#[test]
fn final_sequence_exemptions_still_require_valid_prepared_inputs_and_chain_state() -> Result<()> {
    let median = now() * 1000;
    for transaction in [prepared(0, &[0]), prepared(u64::MAX, &[u64::MAX])] {
        assert!(chain_with(vec![dag(median, 100)], true).transaction_is_finalized(&transaction)?);
        assert!(
            chain_with(vec![dag(median, 100)], false)
                .transaction_is_finalized(&transaction)
                .is_err()
        );
        let mut malformed = dag(median, 100);
        malformed["virtualDaaScore"] = json!("invalid");
        assert!(
            chain_with(vec![malformed], true)
                .transaction_is_finalized(&transaction)
                .is_err()
        );
    }
    let mut missing_lock = prepared(0, &[u64::MAX]);
    missing_lock["transaction"]
        .as_object_mut()
        .unwrap()
        .remove("lockTime");
    assert!(
        chain_with(vec![dag(median, 100)], true)
            .transaction_is_finalized(&missing_lock)
            .is_err()
    );
    let mut missing_sequence = prepared(0, &[u64::MAX]);
    missing_sequence["transaction"]["inputs"][0]
        .as_object_mut()
        .unwrap()
        .remove("sequence");
    assert!(
        chain_with(vec![dag(median, 100)], true)
            .transaction_is_finalized(&missing_sequence)
            .is_err()
    );
    Ok(())
}
