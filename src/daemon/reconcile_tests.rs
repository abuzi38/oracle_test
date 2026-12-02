//! Synthetic accepted-context fixtures. Native emitting lifecycles are covered
//! separately; these tests exercise outbox observation repair and atomic state.
use super::super::rewards::attested_fixture as fixture;
use super::*;
use crate::chain::{
    contracts::{address, spk},
    rpc::Rpc,
};
use std::sync::{Arc, Mutex};
struct Mock {
    rows: Mutex<Vec<Value>>,
}
impl Rpc for Mock {
    fn call(&self, method: &str, request: &Value) -> Result<Value> {
        match method {
            "getInfo" => Ok(json!({"isSynced":true,"isUtxoIndexed":true})),
            "getBlockDagInfo" => Ok(
                json!({"networkName":"kaspa-mainnet","pastMedianTime":now()*1000,"virtualDaaScore":"600000000"}),
            ),
            "getMempoolEntry" => anyhow::bail!("synthetic mempool lookup miss"),
            "getUtxosByAddresses" => Ok(
                json!({"entries":self.rows.lock().unwrap().iter().filter(|row|{
                let code=hex::decode(row["utxoEntry"]["scriptPublicKey"]["scriptPublicKey"].as_str().unwrap()).unwrap();
                request["addresses"].as_array().unwrap().contains(&json!(address(&code).unwrap()))
            }).cloned().collect::<Vec<_>>()}),
            ),
            _ => anyhow::bail!("unexpected RPC; these tests must never broadcast"),
        }
    }
}
fn envelope(prepared: &Value) -> crate::attested::ProofEnvelope {
    serde_json::from_value(prepared["envelope"].clone()).unwrap()
}
fn setup(f: &fixture::Fixture, mut prepared: Value) -> Result<(Store, Chain, Arc<Mock>, Value)> {
    let compiler = std::path::Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/bin/silverc"));
    let id = hex::encode(envelope(&prepared).answer.job);
    let anchor = "21".repeat(32);
    let manifest = crate::job_builder::make_manifest(
        &json!({"name":"DAA repair", "query_at":now(),"sources":[{"url":"https://api.example.com/value","profile":"get-json/1","select":{"kind":"pointer","path":"/value"},"as":"json","stamp":null}]}),
        &f.key,
        now(),
        &"22".repeat(32),
    )?;
    let store = Store::open(std::path::Path::new(":memory:"), None)?;
    let mut head = f.payment_head.clone();
    head["payment_id"] = id.clone().into();
    head["job_txid"] = id.clone().into();
    store.apply_scan(&json!({"cursor":anchor,"scan_anchors":[anchor],"accepted_txids":[id],"jobs":[{"job_id":id,"manifest":manifest,"discovered_txid":id,"discovered_anchor":anchor}],"reward_updates":[{"payment_id":id,"txid":id,"anchor":anchor,"previous":null,"next":head}]}))?;
    let e = envelope(&prepared);
    prepared["reward_answer"] =
        json!({"round":e.answer.round,"observed_at":e.answer.observed_at,"values":e.answer.values});
    prepared["reward_payment_id"] = id.clone().into();
    prepared["reward_node_key"] = f.key.clone().into();
    prepared["fee_rate_milli"] = json!("100000");
    let record = store.jobs()?.remove(0);
    store.prepare_paid_report(&id, 0, &record, &prepared)?;
    let mut rows = prepared["input_utxos"].as_array().unwrap().clone();
    let contracts = crate::chain::contracts::Contracts::new(compiler);
    let programs = contracts.job_programs(&manifest)?;
    for (index, program) in programs.iter().enumerate() {
        rows.push(json!({"outpoint":{"transactionId":id,"index":index},"utxoEntry":{"amount":"100000000","blockDaaScore":"500000000","isCoinbase":false,"covenantId":if index==programs.len()-1{json!(crate::chain::contracts::TOKEN_ID)}else{Value::Null},"scriptPublicKey":{"version":0,"scriptPublicKey":hex::encode(spk(program))}}}));
    }
    let rpc = Arc::new(Mock {
        rows: Mutex::new(rows),
    });
    let chain = Chain::new(rpc.clone(), compiler);
    let row = store.get_report(&id, 0)?.unwrap();
    Ok((store, chain, rpc, row))
}
fn change_birth(rpc: &Mock, score: u64) {
    for row in rpc.rows.lock().unwrap().iter_mut().take(2) {
        row["utxoEntry"]["blockDaaScore"] = score.to_string().into();
    }
}
#[test]
fn first_native_birth_change_rebuilds_same_inputs_and_can_return_to_previous_daa() -> Result<()> {
    let f = fixture::Fixture::new()?;
    let (store, chain, rpc, old) = setup(&f, f.publication.clone())?;
    let cancel = Cancellation::default();
    let publisher = Publication {
        store: &store,
        chain: &chain,
        broadcast_allowed: false,
        fee_ceiling: 100000000,
        cancellation: &cancel,
        repair_wallet: Some(&f.wallet),
    };
    change_birth(&rpc, fixture::BIRTH + 5);
    let changed = publisher.prepare_report_retry(&old, now())?.unwrap();
    assert_ne!(changed["payload"]["txid"], old["payload"]["txid"]);
    assert_eq!(changed["payload"]["inputs"], old["payload"]["inputs"]);
    assert_eq!(
        envelope(&changed["payload"]).stake.origin_daa,
        fixture::BIRTH + 5
    );
    assert_eq!(
        changed["payload"]["daa_repair_history"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(store.reserved_inputs()?.len(), 3);
    assert_eq!(
        store.reward_claims()?[0]["answer"]["payload_hex"],
        changed["payload"]["transaction"]["payload"]
    );
    change_birth(&rpc, fixture::BIRTH);
    let returned = publisher.prepare_report_retry(&changed, now())?.unwrap();
    assert_eq!(returned["payload"]["txid"], old["payload"]["txid"]);
    assert_eq!(returned["status"], "prepared");
    assert_eq!(
        returned["payload"]["daa_repair_history"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    Ok(())
}
#[test]
fn carried_origin_only_refreshes_public_metadata_without_a_new_signature() -> Result<()> {
    let f = fixture::Fixture::new()?;
    let mut request = f.request(14);
    request["stake"] = fixture::descriptor(&f.publication, fixture::BIRTH + 1);
    request["job_id"] = f.payment_head["job_txid"].clone();
    request["answer"] = json!({"round":0,"observed_at":2000000001,"values":["1.2300"]});
    let second = f.wallet.call("attested-answer", request)?;
    let (store, chain, rpc, old) = setup(&f, second)?;
    let cancel = Cancellation::default();
    let publisher = Publication {
        store: &store,
        chain: &chain,
        broadcast_allowed: false,
        fee_ceiling: 100000000,
        cancellation: &cancel,
        repair_wallet: None,
    };
    change_birth(&rpc, fixture::BIRTH + 10);
    let changed = publisher.prepare_report_retry(&old, now())?.unwrap();
    assert_eq!(
        changed["payload"]["transaction"],
        old["payload"]["transaction"]
    );
    assert_eq!(changed["payload"]["txid"], old["payload"]["txid"]);
    assert_eq!(
        envelope(&changed["payload"]).stake.origin_daa,
        fixture::BIRTH
    );
    assert_eq!(
        changed["payload"]["input_utxos"][0]["utxoEntry"]["blockDaaScore"],
        (fixture::BIRTH + 10).to_string()
    );
    Ok(())
}
#[test]
fn changed_identity_missing_inputs_and_claim_frozen_all_fail_closed() -> Result<()> {
    for mutation in 0..5 {
        let f = fixture::Fixture::new()?;
        let (store, chain, rpc, old) = setup(&f, f.publication.clone())?;
        let cancel = Cancellation::default();
        change_birth(&rpc, fixture::BIRTH + 5);
        match mutation {
            0 => rpc.rows.lock().unwrap()[0]["utxoEntry"]["amount"] = json!("1"),
            1 => rpc.rows.lock().unwrap()[0]["utxoEntry"]["covenantId"] = json!("00".repeat(32)),
            2 => {
                rpc.rows.lock().unwrap().remove(0);
            }
            3 => {
                rpc.rows.lock().unwrap()[2]["utxoEntry"]["scriptPublicKey"]["scriptPublicKey"] =
                    json!(format!("20{}ac", "11".repeat(32)))
            }
            _ => {
                let id = old["job_id"].as_str().unwrap();
                let head = store.reward_head(id)?.unwrap();
                store.freeze_reward_claim(
                    id,
                    &f.key,
                    &head,
                    &json!({"txid":"99".repeat(32),"inputs":[{"txid":"98".repeat(32),"index":0}]}),
                )?;
            }
        }
        let before = store.recovery_snapshot()?;
        let publisher = Publication {
            store: &store,
            chain: &chain,
            broadcast_allowed: false,
            fee_ceiling: 100000000,
            cancellation: &cancel,
            repair_wallet: Some(&f.wallet),
        };
        assert!(
            publisher.prepare_report_retry(&old, now()).is_err(),
            "mutation {mutation}"
        );
        assert_eq!(store.recovery_snapshot()?, before);
    }
    Ok(())
}
#[test]
fn accepted_archived_variant_is_adopted_without_resigning_or_releasing_reservations() -> Result<()>
{
    let f = fixture::Fixture::new()?;
    let (store, chain, rpc, old) = setup(&f, f.publication.clone())?;
    let cancel = Cancellation::default();
    let publisher = Publication {
        store: &store,
        chain: &chain,
        broadcast_allowed: false,
        fee_ceiling: 100000000,
        cancellation: &cancel,
        repair_wallet: Some(&f.wallet),
    };
    change_birth(&rpc, fixture::BIRTH + 5);
    let changed = publisher.prepare_report_retry(&old, now())?.unwrap();
    *rpc.rows.lock().unwrap() = (0..4)
        .map(|i| fixture::proof(&old["payload"], i, fixture::BIRTH + 10))
        .collect();
    assert!(publisher.prepare_report_retry(&changed, now())?.is_none());
    let accepted = store
        .get_report(old["job_id"].as_str().unwrap(), 0)?
        .unwrap();
    assert_eq!(accepted["status"], "confirmed");
    assert_eq!(accepted["payload"]["txid"], old["payload"]["txid"]);
    assert_eq!(
        store.reward_claims()?[0]["answer"]["envelope"],
        old["payload"]["envelope"]
    );
    Ok(())
}

#[test]
fn accepted_history_does_not_block_scan_when_claim_is_already_frozen() -> Result<()> {
    let f = fixture::Fixture::new()?;
    let (store, chain, rpc, old) = setup(&f, f.publication.clone())?;
    let cancel = Cancellation::default();
    let publisher = Publication {
        store: &store,
        chain: &chain,
        broadcast_allowed: false,
        fee_ceiling: 100000000,
        cancellation: &cancel,
        repair_wallet: Some(&f.wallet),
    };
    change_birth(&rpc, fixture::BIRTH + 5);
    publisher.prepare_report_retry(&old, now())?.unwrap();
    let id = old["job_id"].as_str().unwrap();
    let claim = f.claim()?;
    store.freeze_reward_claim(id, &f.key, &store.reward_head(id)?.unwrap(), &claim)?;
    let frozen = store.reward_claims()?[0].clone();
    store.apply_scan(&json!({"cursor":"23".repeat(32),"scan_anchors":["23".repeat(32)],"accepted_txids":[old["payload"]["txid"]]}))?;
    let current = store.get_report(id, 0)?.unwrap();
    assert_eq!(current["status"], "confirmed");
    assert_eq!(current["txid"], old["txid"]);
    assert_eq!(store.reward_claims()?[0], frozen);
    assert_eq!(store.get_cursor()?, Some("23".repeat(32)));
    Ok(())
}

#[test]
fn automatic_claim_daa_refresh_preserves_signature_and_attempt_coherence() -> Result<()> {
    let f = fixture::Fixture::new()?;
    let (store, chain, rpc, old) = setup(&f, f.publication.clone())?;
    let id = old["job_id"].as_str().unwrap();
    let claim = f.claim()?;
    store.freeze_reward_claim(id, &f.key, &store.reward_head(id)?.unwrap(), &claim)?;
    let wallet = store.wallet_transactions(None)?.remove(0);
    let mut rows = claim["input_utxos"].as_array().unwrap().clone();
    for row in &mut rows {
        row["utxoEntry"]["blockDaaScore"] =
            (crate::config::uint(&row["utxoEntry"]["blockDaaScore"])? + 7)
                .to_string()
                .into();
    }
    *rpc.rows.lock().unwrap() = rows;
    let cancel = Cancellation::default();
    let publisher = Publication {
        store: &store,
        chain: &chain,
        broadcast_allowed: true,
        fee_ceiling: 100000000,
        cancellation: &cancel,
        repair_wallet: None,
    };
    // The test transport deliberately rejects broadcasting, after the safe CAS.
    assert!(publisher.reconcile_wallet(&wallet).is_err());
    let refreshed = store.wallet_transactions(None)?.remove(0);
    assert_eq!(refreshed["payload"]["transaction"], claim["transaction"]);
    assert_eq!(refreshed["payload"]["inputs"], claim["inputs"]);
    assert_eq!(refreshed["txid"], claim["txid"]);
    assert_ne!(refreshed["payload"]["input_utxos"], claim["input_utxos"]);
    assert_eq!(
        store.recoverable_wallet_transactions()?[0]["payload"],
        refreshed["payload"]
    );
    let mut foreign = refreshed["payload"].clone();
    foreign["input_utxos"][0]["utxoEntry"]["amount"] = json!("2");
    assert!(
        store
            .refresh_automatic_claim_observation(&refreshed, &foreign)
            .is_err()
    );
    // Explicit one-shot delivery ownership prohibits even metadata replacement.
    store.begin_wallet_submission(claim["txid"].as_str().unwrap())?;
    assert!(
        store
            .refresh_automatic_claim_observation(&refreshed, &refreshed["payload"])
            .is_err()
    );
    Ok(())
}

#[test]
fn accepted_history_recovers_an_expired_report_without_resigning() -> Result<()> {
    let f = fixture::Fixture::new()?;
    let (store, chain, rpc, old) = setup(&f, f.publication.clone())?;
    let cancel = Cancellation::default();
    let publisher = Publication {
        store: &store,
        chain: &chain,
        broadcast_allowed: false,
        fee_ceiling: 100000000,
        cancellation: &cancel,
        repair_wallet: Some(&f.wallet),
    };
    change_birth(&rpc, fixture::BIRTH + 5);
    publisher.prepare_report_retry(&old, now())?.unwrap();
    let id = old["job_id"].as_str().unwrap();
    store.mark_expired(id, 0)?;
    store.apply_scan(&json!({"cursor":"24".repeat(32),"scan_anchors":["24".repeat(32)],"accepted_txids":[old["payload"]["txid"]]}))?;
    let accepted = store.get_report(id, 0)?.unwrap();
    assert_eq!(accepted["status"], "confirmed");
    assert_eq!(accepted["txid"], old["txid"]);
    assert_eq!(store.get_cursor()?, Some("24".repeat(32)));
    Ok(())
}
