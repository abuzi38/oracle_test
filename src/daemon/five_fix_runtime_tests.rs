//! Native regressions for atomic final dispatch and truthful worker startup.
use super::*;

#[test]
fn aud02_atomic_final_gate_rolls_back_unsent_receipt_then_real_close_releases_inputs() -> Result<()>
{
    executor_profile_with(Some(|e, node, _api, _g| {
        collect(e, node)?;
        e.step()?;
        let prepared = e.store.fifty_pending_transactions()?[0].clone();
        assert!(!prepared["payload"]["fifty_receipt_request"].is_null());
        let close = close_transaction(e, node)?;
        for input in prepared["payload"]["inputs"].as_array().unwrap() {
            assert!(!close.inputs.iter().any(|i| {
                i.previous_outpoint.transaction_id.to_string() == input["txid"].as_str().unwrap()
                    && u64::from(i.previous_outpoint.index) == input["index"].as_u64().unwrap()
            }));
        }
        let sent = node.ledger.lock().unwrap().sent.len();
        let txid = text(&prepared["txid"])?;
        let job = text(&prepared["job_id"])?;
        let reserved = e.store.reserved_inputs()?;
        let db = rusqlite::Connection::open(&e.config.database)?;
        db.execute_batch(&format!(
            "CREATE TRIGGER aud02_close_after_mark AFTER UPDATE OF status ON wallet_transactions
             WHEN NEW.txid='{txid}' AND OLD.status='prepared' AND NEW.status='submitted'
             BEGIN
               INSERT INTO fifty_events(job_id,anchor,record,status)
                 SELECT job_id,anchor,'{{}}','closed' FROM fifty_heads WHERE job_id='{job}';
               DELETE FROM fifty_heads WHERE job_id='{job}';
             END;"
        ))?;
        let stopped = e.retry_pending(&prepared).unwrap_err();
        assert!(stopped.to_string().contains("job is no longer ready"));
        assert_eq!(node.ledger.lock().unwrap().sent.len(), sent);
        assert_eq!(
            e.store.wallet_transaction(txid)?.unwrap()["status"],
            "prepared"
        );
        assert!(e.store.wallet_delivery(txid)?.is_none());
        assert_eq!(e.store.reserved_inputs()?, reserved);
        // Both the local status write and the injected same-transaction close
        // roll back. A real accepted scanner close commits separately afterward.
        assert_eq!(e.store.fifty_job_execution_state(job)?, "ready");
        accept_close(node, &e.config, &close)?;
        assert_eq!(e.store.fifty_job_execution_state(job)?, "closed");
        assert_eq!(
            e.store.wallet_transaction(txid)?.unwrap()["status"],
            "expired"
        );
        assert!(
            reserved
                .iter()
                .all(|p| !e.store.reserved_inputs().unwrap().contains(p))
        );
        assert_eq!(node.ledger.lock().unwrap().sent.len(), sent);
        Ok(())
    }))
}

#[test]
fn aud02_health_or_shutdown_before_dispatch_restores_only_owned_prepared_state() -> Result<()> {
    executor_profile_with(Some(|e, node, _api, _g| {
        let prepared = e.store.fifty_pending_transactions()?[0].clone();
        let payload = &prepared["payload"];
        let job = text(&prepared["job_id"])?;
        let txid = text(&prepared["txid"])?;
        let reserved = e.store.reserved_inputs()?;
        let paused = e.store.begin_fifty_submission(job, payload, || {
            e.chain_healthy.store(false, Ordering::Release);
            e.ensure_job_active(job)
        });
        assert!(
            paused
                .unwrap_err()
                .to_string()
                .contains("scan is not healthy")
        );
        assert_eq!(
            e.store.wallet_transaction(txid)?.unwrap()["status"],
            "prepared"
        );
        assert!(e.store.wallet_delivery(txid)?.is_none());
        e.chain_healthy.store(true, Ordering::Release);
        let shutdown = e.store.begin_fifty_submission(job, payload, || {
            e.token.cancel();
            e.ensure_job_active(job)
        });
        assert!(
            shutdown
                .unwrap_err()
                .to_string()
                .contains("job is no longer ready")
        );
        assert_eq!(
            e.store.wallet_transaction(txid)?.unwrap()["status"],
            "prepared"
        );
        assert!(e.store.wallet_delivery(txid)?.is_none());
        assert_eq!(e.store.reserved_inputs()?, reserved);
        assert!(node.ledger.lock().unwrap().sent.is_empty());
        Ok(())
    }))
}

#[test]
fn aud02_failed_local_gate_preserves_another_dispatchers_submitted_uncertainty() -> Result<()> {
    executor_profile_with(Some(|e, node, _api, _g| {
        let prepared = e.store.fifty_pending_transactions()?[0].clone();
        let txid = text(&prepared["txid"])?;
        let job = text(&prepared["job_id"])?;
        let other = Store::open(&e.config.database, e.config.storage.clone())?;
        other.begin_wallet_submission(txid)?;
        let reserved = e.store.reserved_inputs()?;
        for status in ["sending", "unknown"] {
            if status == "unknown" {
                other.record_wallet_delivery(
                    txid,
                    status,
                    Some("synthetic prior RPC uncertainty"),
                )?;
            }
            let delivery = e.store.wallet_delivery(txid)?;
            let result = e
                .store
                .begin_fifty_submission(job, &prepared["payload"], || {
                    anyhow::bail!("synthetic local gate failure before this invocation's RPC")
                });
            assert!(result.is_err());
            assert_eq!(
                e.store.wallet_transaction(txid)?.unwrap()["status"],
                "submitted"
            );
            assert_eq!(e.store.wallet_delivery(txid)?, delivery);
            assert_eq!(e.store.reserved_inputs()?, reserved);
        }
        assert!(node.ledger.lock().unwrap().sent.is_empty());
        Ok(())
    }))
}

struct StartupRpc(std::sync::atomic::AtomicUsize);
impl Rpc for StartupRpc {
    fn call(&self, _: &str, _: &Value) -> Result<Value> {
        self.0.fetch_add(1, Ordering::SeqCst);
        anyhow::bail!("startup fixture has no network")
    }
}

#[test]
fn aud03_initialization_failure_is_synchronous_and_recovered_startup_is_alive() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let wallet = Wallet::new(&tmp.path().join("wallet.json"));
    wallet.init()?;
    let config = Config::from_value(
        &json!({"database":"temporarily-blocked.sqlite3","wallet":"wallet.json"}),
        tmp.path(),
    )?;
    let rpc = Arc::new(StartupRpc(std::sync::atomic::AtomicUsize::new(0)));
    let chain = Chain::new(rpc.clone(), &config.compiler);
    std::fs::create_dir(&config.database)?;
    assert!(FiftyWorker::new(&config, &chain, false).is_err());
    std::fs::remove_dir(&config.database)?;
    let mut worker = FiftyWorker::new(&config, &chain, false)?;
    worker.set_chain_healthy(true);
    worker.pulse();
    let deadline = Instant::now() + Duration::from_secs(5);
    while !worker.idle() {
        ensure!(
            Instant::now() < deadline,
            "recovered worker did not consume wake"
        );
        thread::sleep(Duration::from_millis(5));
    }
    assert!(worker.enabled());
    assert!(!worker.handle.as_ref().unwrap().is_finished());
    assert_eq!(rpc.0.load(Ordering::SeqCst), 0);
    worker.cancel();
    while !worker.join_if_finished() {
        ensure!(Instant::now() < deadline, "recovered worker did not stop");
        thread::sleep(Duration::from_millis(5));
    }
    Ok(())
}

#[test]
fn aud03_invalid_wallet_initialization_fails_before_successful_worker_startup() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let config = Config::from_value(
        &json!({"database":"state.sqlite3","wallet":"wallet.json"}),
        tmp.path(),
    )?;
    std::fs::write(&config.wallet, b"invalid synthetic wallet")?;
    let chain = Chain::new(
        Arc::new(StartupRpc(std::sync::atomic::AtomicUsize::new(0))),
        &config.compiler,
    );
    assert!(FiftyWorker::new(&config, &chain, false).is_err());
    Ok(())
}

#[test]
fn aud03_observer_disabled_and_missing_wallet_do_not_initialize_worker_resources() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let mut config = Config::from_value(
        &json!({"database":"blocked.sqlite3","wallet":"wallet.json"}),
        tmp.path(),
    )?;
    std::fs::create_dir(&config.database)?;
    std::fs::write(&config.wallet, b"unused invalid synthetic wallet")?;
    let rpc = Arc::new(StartupRpc(std::sync::atomic::AtomicUsize::new(0)));
    let chain = Chain::new(rpc.clone(), &config.compiler);
    let observer = FiftyWorker::new(&config, &chain, true)?;
    assert!(!observer.enabled() && observer.idle());
    config.fifty = Some(json!({"enabled":false}));
    let disabled = FiftyWorker::new(&config, &chain, false)?;
    assert!(!disabled.enabled() && disabled.idle());
    config.fifty = None;
    std::fs::remove_file(&config.wallet)?;
    let missing = FiftyWorker::new(&config, &chain, false)?;
    assert!(!missing.enabled() && missing.idle());
    assert_eq!(rpc.0.load(Ordering::SeqCst), 0);
    assert!(config.database.is_dir());
    Ok(())
}
