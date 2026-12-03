use super::*;
struct FailedSource;
impl Transport for FailedSource {
    fn fetch(&self, _: Request, _: Instant) -> std::result::Result<Response, FetchError> {
        Err(FetchError("http_status"))
    }
}
fn activate(e: &mut Executor, node: &Node) -> Result<()> {
    e.step()?;
    node.accept_last(1_000_011)?;
    scan(e)
}
#[test]
fn no_valid_sources_rejects_job_durably_and_restart_never_recollects() -> Result<()> {
    executor_profile_with(Some(|e, node, api, _genesis| {
        activate(e, node)?;
        let id = e.store.fifty_jobs()?[0]["job_id"]
            .as_str()
            .unwrap()
            .to_owned();
        e.http = HttpWorker::with_transport(json!({}), Arc::new(FailedSource))?;
        e.step()?;
        let deadline = Instant::now() + Duration::from_secs(5);
        while e
            .store
            .fifty_job_rejection(&id, &e.identity.node_key)?
            .is_none()
        {
            ensure!(Instant::now() < deadline, "terminal rejection missing");
            thread::sleep(Duration::from_millis(5));
            e.flush_collections()?;
        }
        assert!(
            e.store
                .fifty_observation(&id, &e.identity.node_key)?
                .is_none()
        );
        assert!(e.store.fifty_pending_transactions()?.is_empty());
        let mut restarted = executor(&e.config, node.clone(), api.clone())?;
        restarted.step()?;
        assert!(!restarted.collections_busy());
        assert_eq!(*api.0.lock().unwrap(), 0);
        assert!(
            restarted
                .store
                .fifty_job_rejection(&id, &restarted.identity.node_key)?
                .is_some()
        );
        Ok(())
    }))
}

#[test]
fn unhealthy_scanner_blocks_new_signatures_but_completion_still_freezes() -> Result<()> {
    executor_profile_with(Some(|e, node, api, _genesis| {
        activate(e, node)?;
        let id = e.store.fifty_jobs()?[0]["job_id"]
            .as_str()
            .unwrap()
            .to_owned();
        e.step()?;
        e.chain_healthy.store(false, Ordering::Release);
        let deadline = Instant::now() + Duration::from_secs(5);
        while e
            .store
            .fifty_observation(&id, &e.identity.node_key)?
            .is_none()
        {
            ensure!(Instant::now() < deadline, "completed choice was not frozen");
            thread::sleep(Duration::from_millis(5));
            e.flush_collections()?;
        }
        e.step()?;
        assert!(e.store.fifty_pending_transactions()?.is_empty());
        assert_eq!(*api.0.lock().unwrap(), 1);
        e.chain_healthy.store(true, Ordering::Release);
        e.step()?;
        assert_eq!(e.store.fifty_pending_transactions()?.len(), 1);
        assert_eq!(*api.0.lock().unwrap(), 1);
        Ok(())
    }))
}

struct FailedReadiness;
impl Rpc for FailedReadiness {
    fn call(&self, _: &str, _: &Value) -> Result<Value> {
        anyhow::bail!("readiness infrastructure failed")
    }
}
#[test]
fn global_rpc_failure_does_not_cooldown_previous_cursor_job() -> Result<()> {
    executor_profile_with(Some(|e, _node, _api, _genesis| {
        assert!(e.after.is_some());
        e.chain.rpc = Arc::new(FailedReadiness);
        assert!(e.step().is_err());
        assert!(e.cooldown.is_empty());
        Ok(())
    }))
}

#[test]
fn pending_shared_stake_receipt_does_not_block_independent_activation() -> Result<()> {
    executor_profile_with(Some(|e, node, api, genesis| {
        activate(e, node)?;
        let id = e.store.fifty_jobs()?[0]["job_id"]
            .as_str()
            .unwrap()
            .to_owned();
        e.step()?;
        let deadline = Instant::now() + Duration::from_secs(5);
        while e
            .store
            .fifty_observation(&id, &e.identity.node_key)?
            .is_none()
        {
            ensure!(Instant::now() < deadline, "collection completion missing");
            thread::sleep(Duration::from_millis(5));
            e.flush_collections()?;
        }
        e.step()?;
        assert_eq!(e.store.fifty_pending_summary()?, (0, true));
        let second = super::runtime_tests::independent_genesis(e, node, genesis)?;
        e.config.workers = 1;
        e.step()?;
        assert!(
            e.store
                .fifty_pending_transactions()?
                .iter()
                .any(|row| row["job_id"] == second
                    && row["payload"]["fifty_activation_request"].is_object())
        );
        assert_eq!(e.store.fifty_pending_summary()?, (1, true));
        assert_eq!(*api.0.lock().unwrap(), 1);
        Ok(())
    }))
}

struct PauseOnFeeEstimate {
    node: Arc<Node>,
    health: Arc<AtomicBool>,
}
impl Rpc for PauseOnFeeEstimate {
    fn call(&self, method: &str, request: &Value) -> Result<Value> {
        let response = self.node.call(method, request)?;
        if method == "getFeeEstimate" {
            self.health.store(false, Ordering::Release);
        }
        Ok(response)
    }
}
#[test]
fn scanner_pause_during_preparation_does_not_penalize_current_job() -> Result<()> {
    executor_profile_with(Some(|e, node, _api, genesis| {
        super::runtime_tests::independent_genesis(e, node, genesis)?;
        e.chain.rpc = Arc::new(PauseOnFeeEstimate {
            node: node.clone(),
            health: e.chain_healthy.clone(),
        });
        let paused = e.step().unwrap_err();
        assert!(paused.to_string().contains("scan is not healthy"));
        assert!(e.cooldown.is_empty());
        assert_eq!(e.store.fifty_pending_transactions()?.len(), 1);
        Ok(())
    }))
}

#[test]
fn empty_executor_does_not_probe_rpc_or_reconcile_without_work() -> Result<()> {
    executor_profile_with(Some(|e, _node, _api, _genesis| {
        let empty = tempfile::tempdir()?;
        e.store = Store::open(&empty.path().join("empty.sqlite3"), None)?;
        e.chain.rpc = Arc::new(FailedReadiness);
        assert!(!e.store.has_executor_work(now())?);
        e.step()?;
        assert!(e.cooldown.is_empty());
        assert!(!e.collections_busy());
        Ok(())
    }))
}

#[test]
fn failed_completion_commit_retains_result_and_retries_without_recollection() -> Result<()> {
    executor_profile_with(Some(|e, node, api, _genesis| {
        activate(e, node)?;
        let id = e.store.fifty_jobs()?[0]["job_id"]
            .as_str()
            .unwrap()
            .to_owned();
        e.step()?;
        e.store = Store::open(&e.config.database, Some(json!({"max_report_bytes":1})))?;
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if e.flush_collections().is_err() {
                break;
            }
            ensure!(
                Instant::now() < deadline,
                "completion did not reach failing commit"
            );
            thread::sleep(Duration::from_millis(5));
        }
        assert!(e.collections_commit_pending());
        assert!(e.collections_busy());
        assert!(
            e.store
                .fifty_observation(&id, &e.identity.node_key)?
                .is_none()
        );
        assert!(e.flush_collections().is_err());
        assert_eq!(*api.0.lock().unwrap(), 1);
        e.store = Store::open(&e.config.database, None)?;
        e.flush_collections()?;
        assert!(!e.collections_commit_pending());
        assert!(!e.collections_busy());
        assert!(
            e.store
                .fifty_observation(&id, &e.identity.node_key)?
                .is_some()
        );
        assert_eq!(*api.0.lock().unwrap(), 1);
        Ok(())
    }))
}

#[test]
fn late_completion_retries_missing_job_until_explicit_retirement() -> Result<()> {
    executor_profile_with(Some(|e, node, api, _genesis| {
        activate(e, node)?;
        let head = e.store.fifty_jobs()?[0].clone();
        let id = head["job_id"].as_str().unwrap();
        e.step()?;
        // A missing head alone may be an unresolved reorganization, not retirement.
        let database = rusqlite::Connection::open(&e.config.database)?;
        database.execute("DELETE FROM fifty_heads WHERE job_id=?", [id])?;
        assert!(!e.store.fifty_job_retired(id)?);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if e.flush_collections().is_err() {
                break;
            }
            ensure!(Instant::now() < deadline, "late completion did not arrive");
            thread::sleep(Duration::from_millis(5));
        }
        assert!(e.collections_commit_pending());
        assert!(e.collections_busy());
        assert!(e.flush_collections().is_err());
        // Storage owns finality decisions. Model its explicit durable marker here.
        database.execute(
            "INSERT INTO fifty_retired(job_id,genesis_txid,head_txid,head_index,anchor) VALUES(?,?,?,?,?)",
            rusqlite::params![id, head["record"]["genesis_txid"].as_str(),
                head["record"]["job"]["outpoint"]["transactionId"].as_str(),
                head["record"]["job"]["outpoint"]["index"].as_u64(),head["anchor"].as_str()],
        )?;
        assert!(e.store.fifty_job_retired(id)?);
        e.flush_collections()?;
        assert!(!e.collections_commit_pending());
        assert!(!e.collections_busy());
        assert!(
            e.store
                .fifty_observation(id, &e.identity.node_key)?
                .is_none()
        );
        assert_eq!(*api.0.lock().unwrap(), 1);
        Ok(())
    }))
}
