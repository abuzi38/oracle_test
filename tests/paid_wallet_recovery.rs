//! Stake and proof carriers remain locked; ordinary change can fund the next answer.
use anyhow::{Result, bail};
use oracle_node::{
    chain::{Chain, rpc::Rpc},
    storage::Store,
    wallet::state::WalletState,
};
use serde_json::{Value, json};
use std::{collections::BTreeSet, path::Path, sync::Arc};
#[path = "support/attested_fixture.rs"]
mod fixture;
struct MockRpc(Vec<Value>);
impl Rpc for MockRpc {
    fn call(&self, method: &str, _: &Value) -> Result<Value> {
        match method {
            "getInfo" => Ok(json!({"isSynced":true,"isUtxoIndexed":true})),
            "getBlockDagInfo" => Ok(
                json!({"networkName":"kaspa-mainnet","pastMedianTime":oracle_node::config::now()*1000}),
            ),
            "getUtxosByAddresses" => Ok(json!({"entries":self.0})),
            _ => bail!("unexpected synthetic RPC {method}"),
        }
    }
}
#[test]
fn answer_change_recovers_and_funds_next_answer_without_treating_stake_or_receipt_as_cash()
-> Result<()> {
    let fixture = fixture::Fixture::new()?;
    let first = &fixture.publication;
    let live = (0..4)
        .map(|i| fixture::proof(first, i, fixture::BIRTH + 1))
        .collect();
    let chain = Chain::new(Arc::new(MockRpc(live)), Path::new("unused"));
    let store = Store::open(Path::new(":memory:"), None)?;
    let state = WalletState::new(&fixture.wallet)?;
    let event = json!({"txid":first["txid"],"transaction":first["transaction"]});
    let delta = state.deltas(&chain, &store, &[event])?;
    assert_eq!(delta["hints"].as_array().unwrap().len(), 1);
    assert_eq!(delta["hints"][0]["outpoint"]["index"], 3);
    store.import_wallet_cells(delta["upserts"].as_array().unwrap())?;
    let recovered = state.current(&chain, &store, &BTreeSet::new())?;
    assert_eq!(recovered.len(), 1);
    assert!(recovered[0]["utxoEntry"]["covenantId"].is_null());
    let mut request = fixture.request(9);
    request["funding_utxos"] = json!(recovered);
    request["stake"] = fixture::descriptor(first, fixture::BIRTH + 1);
    request["job_id"] = json!("99".repeat(32));
    request["answer"] = json!({"round":0,"observed_at":2000000001,"values":["1.23000"]});
    let next = fixture.wallet.call("attested-answer", request)?;
    assert_eq!(next["inputs"][2]["txid"], first["txid"]);
    assert_eq!(next["inputs"][2]["index"], 3);
    assert_eq!(next["stake_state"]["birth_daa"], fixture::BIRTH.to_string());
    assert_eq!(
        next["transaction"]["outputs"][2]["amount"],
        oracle_node::attested::RECEIPT_CARRIER.to_string()
    );
    Ok(())
}
