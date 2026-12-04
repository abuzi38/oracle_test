//! Readiness and bounded retry regressions through the real executor and VM.
use super::*;

#[test]
fn activation_waits_for_strict_chain_median_before_signing() -> Result<()> {
    executor_profile_hooks(
        Some(|e, node, query_at| {
            for median in [query_at - 1, query_at] {
                node.ledger.lock().unwrap().median = Some(median);
                for _ in 0..8 {
                    e.step()?;
                }
                assert!(
                    e.store.fifty_transactions()?.is_empty(),
                    "activation signed before chain median exceeded queryAt"
                );
                assert!(e.store.reserved_inputs()?.is_empty());
            }
            node.ledger.lock().unwrap().median = Some(query_at + 1);
            e.step()?;
            assert_eq!(e.store.fifty_transactions()?.len(), 1);
            assert_eq!(e.store.fifty_transactions()?[0]["status"], "prepared");
            Ok(())
        }),
        None,
    )
}

#[test]
fn frozen_activation_waits_without_send_or_replacement_until_final() -> Result<()> {
    executor_profile_with(Some(|e, node, api, genesis| {
        let frozen = e.store.fifty_transactions()?[0].clone();
        let reserved = e.store.reserved_inputs()?;
        node.ledger.lock().unwrap().median = Some(genesis.query_at as u64);
        for _ in 0..32 {
            e.step()?;
        }
        assert!(
            node.ledger.lock().unwrap().sent.is_empty(),
            "nonfinal intent was broadcast"
        );
        assert_eq!(e.store.fifty_transactions()?, vec![frozen.clone()]);
        assert_eq!(e.store.reserved_inputs()?, reserved);
        assert_eq!(*api.0.lock().unwrap(), 1);
        node.ledger.lock().unwrap().median = Some(genesis.query_at as u64 + 1);
        e.step()?;
        assert_eq!(node.ledger.lock().unwrap().sent.len(), 1);
        assert_eq!(
            node.ledger.lock().unwrap().sent[0],
            frozen["payload"]["transaction"]
        );
        Ok(())
    }))
}

#[test]
fn ambiguous_submit_does_not_repeat_on_rapid_pulses() -> Result<()> {
    executor_profile_with(Some(|e, node, api, _| {
        let frozen = e.store.fifty_transactions()?[0].clone();
        let reserved = e.store.reserved_inputs()?;
        node.ledger.lock().unwrap().ambiguous = true;
        for _ in 0..32 {
            e.step()?;
        }
        assert_eq!(
            node.ledger.lock().unwrap().sent.len(),
            1,
            "rapid pulses repeated an uncertain submission"
        );
        let retained = e.store.fifty_transactions()?[0].clone();
        assert_eq!(retained["status"], "submitted");
        assert_eq!(retained["payload"], frozen["payload"]);
        assert_eq!(e.store.reserved_inputs()?, reserved);
        assert_eq!(*api.0.lock().unwrap(), 1);
        Ok(())
    }))
}

struct CountReadinessFailure(Arc<std::sync::atomic::AtomicUsize>);
impl Rpc for CountReadinessFailure {
    fn call(&self, _: &str, _: &Value) -> Result<Value> {
        self.0.fetch_add(1, Ordering::SeqCst);
        anyhow::bail!("fixture RPC transport unavailable")
    }
}
#[test]
fn global_rpc_failure_is_deferred_across_rapid_pulses() -> Result<()> {
    executor_profile_with(Some(|e, node, api, _| {
        let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        e.chain.rpc = Arc::new(CountReadinessFailure(count.clone()));
        for _ in 0..32 {
            let _ = e.step();
        }
        assert_eq!(
            count.load(Ordering::SeqCst),
            1,
            "rapid pulses repeated a failed readiness RPC"
        );
        assert!(node.ledger.lock().unwrap().sent.is_empty());
        assert_eq!(*api.0.lock().unwrap(), 1);
        Ok(())
    }))
}

struct FailedSource;
impl Transport for FailedSource {
    fn fetch(&self, _: Request, _: Instant) -> std::result::Result<Response, FetchError> {
        Err(FetchError("http_status"))
    }
}

#[test]
#[cfg_attr(
    debug_assertions,
    ignore = "Run native VM stress with cargo test --release --lib sequential_128_jobs"
)]
fn sequential_128_jobs_collect_close_restart_and_release_retry_state() -> Result<()> {
    executor_profile_with(Some(|e, node, api, genesis| {
        let started = Instant::now();
        let mut successful_collections = 0;
        let mut submitted_jobs = 0;
        for index in 0..128u64 {
            let failed_source = index % 16 == 15;
            e.http = if failed_source {
                HttpWorker::with_transport(json!({}), Arc::new(FailedSource))?
            } else {
                HttpWorker::with_transport(json!({}), api.clone())?
            };
            if index != 0 {
                let mut next = genesis.clone();
                next.token.outpoint =
                    TransactionOutpoint::new(format!("{:064x}", 10_000 + index * 2).parse()?, 0);
                next.funding.outpoint =
                    TransactionOutpoint::new(format!("{:064x}", 10_001 + index * 2).parse()?, 0);
                let tx = sign(
                    crate::fifty_v2::embedded()?.prepare_genesis(&next)?,
                    &e.wallet.path,
                )?;
                node.accept(&tx, 1_000_000)?;
                scan(e)?;
            }
            let id = e
                .store
                .fifty_jobs()?
                .into_iter()
                .find(|row| row["status"] == "ready")
                .context("active stress job missing")?["job_id"]
                .as_str()
                .unwrap()
                .to_owned();
            if failed_source {
                e.step()?;
                let deadline = Instant::now() + Duration::from_secs(5);
                while e
                    .store
                    .fifty_job_rejection(&id, &e.identity.node_key)?
                    .is_none()
                {
                    ensure!(
                        Instant::now() < deadline,
                        "job {index}: terminal failure stalled"
                    );
                    thread::sleep(Duration::from_millis(1));
                    e.flush_collections()?;
                }
                assert!(
                    e.store.fifty_pending_transactions()?.is_empty(),
                    "job {index}: unusable sources must not spend activation fees"
                );
                assert!(e.store.reserved_inputs()?.is_empty());
            } else {
                prepare_activation(e).with_context(|| format!("job {index}: prepare"))?;
                let sends = node.ledger.lock().unwrap().sent.len();
                node.ledger.lock().unwrap().ambiguous = index % 17 == 0;
                e.step()?;
                for _ in 0..4 {
                    e.step()?;
                }
                assert_eq!(
                    node.ledger.lock().unwrap().sent.len(),
                    sends + 1,
                    "job {index}: repeated pending send"
                );
                node.accept_last(1_000_011)?;
                scan(e)?;
                e.step()?;
                assert!(
                    e.store
                        .fifty_observation(&id, &e.identity.node_key)?
                        .is_some()
                );
                assert_eq!(e.store.fifty_pending_transactions()?.len(), 1);
                successful_collections += 1;
                submitted_jobs += 1;
            }
            if index % 16 == 0 {
                *e = executor(&e.config, node.clone(), api.clone())?;
            }
            let close = close_tests::close_transaction(e, node)?;
            close_tests::accept_close(node, &e.config, &close)?;
            e.step()?;
            assert_eq!(e.store.fifty_job_execution_state(&id)?, "closed");
            assert!(
                e.store.fifty_pending_transactions()?.is_empty(),
                "job {index}: pending queue"
            );
            assert!(
                e.store.reserved_inputs()?.is_empty(),
                "job {index}: reserved inputs"
            );
            assert!(e.cooldown.is_empty(), "job {index}: retained retry state");
            assert!(!e.collections_busy(), "job {index}: retained collection");
        }
        assert_eq!(node.ledger.lock().unwrap().sent.len(), submitted_jobs);
        assert_eq!(submitted_jobs, 120);
        assert_eq!(*api.0.lock().unwrap(), successful_collections);
        assert_eq!(successful_collections, 120);
        eprintln!(
            "128 sequential native executor jobs: {:?}",
            started.elapsed()
        );
        Ok(())
    }))
}

struct MempoolTransportFailure {
    node: Arc<Node>,
    calls: Arc<std::sync::atomic::AtomicUsize>,
}
impl Rpc for MempoolTransportFailure {
    fn call(&self, method: &str, request: &Value) -> Result<Value> {
        if method == "getMempoolEntry" {
            self.calls.fetch_add(1, Ordering::SeqCst);
            anyhow::bail!("fixture mempool transport failed");
        }
        self.node.call(method, request)
    }
}
#[test]
fn mempool_transport_failure_retains_intent_and_does_not_repeat_or_send() -> Result<()> {
    executor_profile_with(Some(|e, node, api, _| {
        let frozen = e.store.fifty_transactions()?[0].clone();
        let reserved = e.store.reserved_inputs()?;
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        e.chain.rpc = Arc::new(MempoolTransportFailure {
            node: node.clone(),
            calls: calls.clone(),
        });
        for _ in 0..32 {
            e.step()?;
        }
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "mempool transport failure repeated on each pulse"
        );
        assert!(
            node.ledger.lock().unwrap().sent.is_empty(),
            "transport failure must not authorize broadcast"
        );
        assert_eq!(e.store.fifty_transactions()?, vec![frozen]);
        assert_eq!(e.store.reserved_inputs()?, reserved);
        assert_eq!(*api.0.lock().unwrap(), 1);
        Ok(())
    }))
}

#[test]
fn ambiguous_repaired_variant_inherits_the_retry_window() -> Result<()> {
    executor_profile_with(Some(|e, node, _api, _| {
        let frozen = e.store.fifty_pending_transactions()?[0].clone();
        let activation: ActivationRequest =
            serde_json::from_value(frozen["payload"]["fifty_activation_request"].clone())?;
        let genesis = activation.job.outpoint.transaction_id.to_string();
        {
            let mut ledger = node.ledger.lock().unwrap();
            for row in &mut ledger.entries {
                if row["outpoint"]["transactionId"] == genesis {
                    row["utxoEntry"]["blockDaaScore"] = json!("1000010");
                }
            }
            ledger.ambiguous = true;
        }
        e.step()?;
        let repaired = e.store.fifty_pending_transactions()?[0].clone();
        assert_ne!(repaired["txid"], frozen["txid"]);
        assert_eq!(repaired["status"], "submitted");
        for _ in 0..16 {
            e.step()?;
        }
        assert_eq!(
            node.ledger.lock().unwrap().sent.len(),
            1,
            "repaired txid bypassed its original attempt's cooldown"
        );
        Ok(())
    }))
}
