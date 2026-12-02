//! Active claims need prompt accepted-head discovery; immature unsigned intents
//! retain the idle scan interval and do not poll rapidly for their full maturity.
use anyhow::Result;
use oracle_node::{
    chain::{Chain, rpc::Rpc},
    config::Config,
    daemon::Daemon,
};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};
fn h(n: u8) -> String {
    hex::encode([n; 32])
}
struct NoNetwork;
impl Rpc for NoNetwork {
    fn call(&self, _: &str, _: &Value) -> Result<Value> {
        anyhow::bail!("scan scheduling must not use RPC")
    }
}
#[test]
fn only_frozen_claims_accelerate_accepted_head_scans() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let compiler = dir.path().join("unused-compiler");
    let config = Config::from_value(
        &json!({"network":"kaspa-mainnet","database":dir.path().join("state.sqlite3"),"wallet":dir.path().join("wallet.json"),"compiler":compiler,"poll_seconds":5}),
        dir.path(),
    )?;
    let chain = Chain::new(Arc::new(NoNetwork), &compiler);
    let mut daemon = Daemon::new(config, chain, true)?;
    let head = json!({"payment_id":h(1),"job_txid":h(1),"paid_keys":[],"closed":false,"utxo":{"outpoint":{"transactionId":h(1),"index":3}}});
    daemon.store.set_cursor(&h(10))?;
    daemon.store.apply_scan(&json!({"cursor":h(11),"scan_anchors":[h(11)],"accepted_txids":[h(1)],"reward_updates":[{"payment_id":h(1),"txid":h(1),"anchor":h(11),"previous":null,"next":head}]}))?;
    daemon
        .store
        .enqueue_reward_claim(&h(1), &h(2), &json!({"value":"1.2300"}))?;
    assert_eq!(daemon.next_scan_delay()?, Duration::from_secs(5));
    daemon.store.freeze_reward_claim(
        &h(1),
        &h(2),
        &head,
        &json!({"txid":h(3),"inputs":[{"txid":h(1),"index":3}]}),
    )?;
    assert_eq!(daemon.next_scan_delay()?, Duration::from_secs(1));
    let mut next = head.clone();
    next["paid_keys"] = json!([h(2)]);
    daemon.store.apply_scan(&json!({"cursor":h(12),"scan_anchors":[h(12)],"accepted_txids":[h(3)],"reward_updates":[{"payment_id":h(1),"txid":h(3),"anchor":h(12),"previous":head,"next":next}]}))?;
    assert_eq!(daemon.next_scan_delay()?, Duration::from_secs(5));
    daemon.shutdown(Duration::from_secs(1));
    Ok(())
}
