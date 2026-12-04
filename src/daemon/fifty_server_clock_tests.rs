//! Authenticated server-clock jobs collect once and never use early frozen data.
use super::*;

#[test]
fn server_clock_due_job_prepares_while_chain_median_lags() -> Result<()> {
    executor_profile_v3_hooks(
        Some(|e, node, query_at| {
            node.ledger.lock().unwrap().median = Some(query_at - 120_000);
            prepare_activation(e)?;
            let pending = e.store.fifty_pending_transactions()?;
            assert_eq!(pending.len(), 1);
            assert_eq!(uint(&pending[0]["payload"]["transaction"]["lockTime"])?, 0);
            assert!(node.ledger.lock().unwrap().sent.is_empty());
            Ok(())
        }),
        None,
    )
}

fn reject_frozen(mut observation: Value, e: &mut Executor, node: &Arc<Node>) -> Result<()> {
    let id = text(&e.store.fifty_jobs()?[0]["job_id"])?.to_owned();
    observation["selected_value"] = "123".into();
    e.store
        .save_fifty_observation(&id, &e.identity.node_key, &observation)?;
    for _ in 0..3 {
        let _ = e.step();
    }
    assert!(
        e.store.fifty_pending_transactions()?.is_empty(),
        "invalid frozen observation authorized signing"
    );
    assert!(e.store.reserved_inputs()?.is_empty());
    assert!(node.ledger.lock().unwrap().sent.is_empty());
    assert_eq!(
        e.store.fifty_observation(&id, &e.identity.node_key)?,
        Some(observation)
    );
    Ok(())
}

#[test]
fn server_clock_rejects_observation_collected_before_query() -> Result<()> {
    executor_profile_v3_hooks(
        Some(|e, node, query_at| {
            node.ledger.lock().unwrap().median = Some(query_at + 1);
            let row = e.store.fifty_jobs()?[0].clone();
            let manifest = &row["record"]["manifest"];
            let mut observation = e.http.collect_fifty(manifest, Some(now()), &e.token)?;
            observation["collected_at"] = json!(query_at / 1000 - 1);
            reject_frozen(observation, e, node)
        }),
        None,
    )
}

#[test]
fn server_clock_rejects_observation_from_another_manifest() -> Result<()> {
    executor_profile_v3_hooks(
        Some(|e, node, query_at| {
            node.ledger.lock().unwrap().median = Some(query_at + 1);
            let row = e.store.fifty_jobs()?[0].clone();
            let mut observation =
                e.http
                    .collect_fifty(&row["record"]["manifest"], Some(now()), &e.token)?;
            observation["manifest_hash"] = json!("00".repeat(32));
            reject_frozen(observation, e, node)
        }),
        None,
    )
}

#[test]
fn server_clock_future_frozen_intent_is_retained_without_send_repair_or_cooldown() -> Result<()> {
    executor_profile_v3_query(now() + 60, |e, node, _| {
        let row = e.store.fifty_jobs()?[0].clone();
        let record = &row["record"];
        let cells = e
            .identity
            .current(&e.chain, &e.store, &e.store.reserved_inputs()?)?;
        let cell = cells
            .iter()
            .find(|cell| cell["asset"] == "kas")
            .context("synthetic activation funding")?;
        let (outpoint, utxo) = crate::wallet::native::entry(cell)
            .map_err(|error| anyhow::anyhow!(error.to_string()))?;
        let funding = crate::fifty::FundingInput {
            outpoint,
            change_script: utxo.script_public_key.clone(),
            utxo,
            fee: 1_000_000,
        };
        let activation = crate::fifty::ActivationRequest {
            job: serde_json::from_value(record["job"].clone())?,
            pledge: serde_json::from_value(record["pledge"].clone())?,
            token: serde_json::from_value(record["token"].clone())?,
            job_origin: serde_json::from_value(record["job_origin"].clone())?,
            consumer: None,
            manifest: crate::protocol::canonical(&record["manifest"])?,
            funding,
        };
        // Construct a formerly prepared intent without changing the host clock.
        let prepared = e.wallet.call(
            "fifty-activate",
            json!({
                "activation":activation,
                "node_key":e.identity.node_key,
                "max_fee_sompi":e.config.max_fee_sompi.to_string(),"fee_rate_milli":"1000"
            }),
        )?;
        e.store.prepare_fifty_activation(
            text(&row["job_id"])?,
            &e.identity.node_key,
            &record["job"]["outpoint"],
            &prepared,
        )?;
        let frozen = e.store.fifty_pending_transactions()?[0].clone();
        let reservations = e.store.reserved_inputs()?;
        for _ in 0..3 {
            assert!(!e.retry_pending(&frozen)?);
        }
        assert!(node.ledger.lock().unwrap().sent.is_empty());
        assert_eq!(e.store.fifty_pending_transactions()?, vec![frozen]);
        assert_eq!(e.store.reserved_inputs()?, reservations);
        assert!(
            e.next_retry_deadline().is_none(),
            "future server clock created retry cooldown"
        );
        Ok(())
    })
}

#[test]
fn server_clock_full_executor_lifecycle_preserves_financial_invariants() -> Result<()> {
    // Run the same real VM lifecycle as /2, including DAA repairs, restarts,
    // competing rewards, receipt/admission and durable input reservations.
    executor_profile_v3_hooks(None, None)
}

#[test]
fn server_clock_ten_hour_future_job_waits_without_api_or_financial_work() -> Result<()> {
    executor_profile_v3_query(now() + 36_000, |e, node, query_at| {
        let api = Arc::new(Api(Mutex::new(0)));
        e.http = HttpWorker::with_transport(json!({}), api.clone())?;
        let expected = Some(query_at / 1000);
        assert_eq!(e.store.next_fifty_query(now())?, expected);
        for _ in 0..4 {
            assert!(!e.step()?);
        }
        assert_eq!(*api.0.lock().unwrap(), 0);
        assert!(e.store.fifty_pending_transactions()?.is_empty());
        assert!(e.store.reserved_inputs()?.is_empty());
        assert!(node.ledger.lock().unwrap().sent.is_empty());
        assert!(e.next_retry_deadline().is_none());
        assert_eq!(e.store.next_fifty_query(now())?, expected);
        Ok(())
    })
}
