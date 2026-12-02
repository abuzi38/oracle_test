// SQL-only deposits must pass the identical owner/genesis/current-UTXO resolver
// before collection and again before signing. These fixtures never use a network.
struct SchedulerApi(std::sync::atomic::AtomicUsize);
impl crate::http::Transport for SchedulerApi {
    fn fetch(
        &self,
        _: crate::http::Request,
        _: Instant,
    ) -> std::result::Result<crate::http::Response, crate::http::FetchError> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(crate::http::Response {
            bytes: br#"{"price":"123.4500"}"#.to_vec(),
            encoding: "identity".into(),
        })
    }
}
struct SchedulerRpc {
    inner: Fixture,
    utxo_calls: std::sync::atomic::AtomicUsize,
}
impl Rpc for SchedulerRpc {
    fn call(&self, method: &str, params: &Value) -> Result<Value> {
        if method == "getBlockDagInfo" {
            return Ok(
                json!({"networkName":"kaspa-mainnet","pastMedianTime":now()*1000,"virtualDaaScore":"500000100"}),
            );
        }
        if method == "getUtxosByAddresses" {
            self.utxo_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        self.inner.call(method, params)
    }
}
struct SchedulerSetup {
    node: Daemon,
    rpc: Arc<SchedulerRpc>,
    api: Arc<SchedulerApi>,
    id: String,
    deposit: Value,
}
fn sql_scheduler_fixture(
    root: &std::path::Path,
    mode: &str,
    observe: bool,
) -> Result<SchedulerSetup> {
    let wallet = Wallet::new(&root.join("wallet.json"));
    let info = wallet.init()?;
    let key = text(&info["node_key"])?;
    let compiler = PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/bin/silverc"));
    let config = Config::from_value(
        &json!({"network":"kaspa-mainnet","database":root.join("state.sqlite3"),"wallet":wallet.path,"compiler":compiler}),
        root,
    )?;
    assert!(config.governance_registration.is_null());
    let token_program =
        crate::chain::contracts::token_program(governance::MIN_STAKE, &hex::decode(key)?, 0)?;
    let token = json!({"amount_raw":governance::MIN_STAKE.to_string(),"outpoint":{"transactionId":"77".repeat(32),"index":0},"utxoEntry":{"amount":"100000000","scriptPublicKey":{"version":0,"scriptPublicKey":hex::encode(spk(&token_program))},"blockDaaScore":"500000000","isCoinbase":false,"covenantId":TOKEN_ID}});
    let funding = json!({"outpoint":{"transactionId":"78".repeat(32),"index":0},"utxoEntry":{"amount":"1000000000","scriptPublicKey":{"version":0,"scriptPublicKey":format!("20{key}ac")},"blockDaaScore":"500000000","isCoinbase":false}});
    let request = json!({"network_id":hex::encode(governance::network_id("kaspa-mainnet")),"node_key":key,"amount_raw":governance::MIN_STAKE.to_string(),"token_utxos":[token],"funding_utxos":[funding],"fee_rate_milli":"1000","max_fee_sompi":"100000000"});
    let mut deposit = wallet.call("attested-register", request.clone())?;
    operator::attach_input_proofs(&mut deposit, &request)?;
    operator::validate_prepared(&deposit)?;
    let stake = deposit["stake_state"].clone();
    let mut manifest = crate::job_builder::make_manifest(
        &json!({"name":"SQL stake scheduler","sources":[{"url":"https://api.example.com/price","profile":"get-json/1","select":{"kind":"pointer","path":"/price"},"as":"json","stamp":null}],"query_at":now()}),
        key,
        now(),
        &"21".repeat(32),
    )?;
    manifest["time"] =
        json!({"start":now()-1,"end":now()+299,"step":300,"window":300,"deadline":300});
    let id = "01".repeat(32);
    let anchor = "02".repeat(32);
    let programs = Contracts::new(&compiler).job_programs(&manifest)?;
    let mut entries = programs.iter().enumerate().map(|(i,p)| json!({"outpoint":{"transactionId":id,"index":i},"utxoEntry":{"amount":"100000000","scriptPublicKey":{"version":0,"scriptPublicKey":hex::encode(spk(p))},"covenantId":if i==2 {json!(TOKEN_ID)}else{Value::Null},"isCoinbase":false,"blockDaaScore":"500000000"}})).collect::<Vec<_>>();
    if mode != "spent" {
        for field in ["gate", "token"] {
            let mut cell = stake[field].clone();
            cell["utxoEntry"]["blockDaaScore"] = json!("500000000");
            if mode == "forged" && field == "gate" {
                cell["utxoEntry"]["covenantId"] = json!("ff".repeat(32));
            }
            entries.push(cell);
        }
    }
    entries.push(json!({"outpoint":{"transactionId":"10".repeat(32),"index":0},"utxoEntry":{"amount":"1000000000","scriptPublicKey":{"version":0,"scriptPublicKey":format!("20{key}ac")},"isCoinbase":false,"blockDaaScore":"500000000"}}));
    let rpc = Arc::new(SchedulerRpc {
        inner: Fixture {
            entries: Mutex::new(entries),
            sends: Mutex::new(vec![]),
        },
        utxo_calls: std::sync::atomic::AtomicUsize::new(0),
    });
    let chain = Chain::new(rpc.clone(), &compiler);
    if observe {
        std::fs::remove_file(&wallet.path)?;
    }
    let mut node = Daemon::new(config, chain, observe)?;
    let payment = PaymentState::new(
        governance::network_id("kaspa-mainnet"),
        hex::decode(crate::protocol::job_hash(&manifest)?)?
            .try_into()
            .unwrap(),
        hex::decode(key)?.try_into().unwrap(),
        (now() + 120) * 1000,
        governance::MAX_BUDGET,
        governance::REWARD,
    )?;
    let head = json!({"payment_id":id,"job_txid":id,"manifest":manifest,"state":payment,"utxo":{},"paid_keys":[],"closed":false});
    node.store.apply_scan(&json!({"cursor":anchor,"scan_anchors":[anchor],"accepted_txids":[id],"jobs":[{"job_id":id,"manifest":manifest,"discovered_txid":id,"discovered_anchor":anchor}],"reward_updates":[{"payment_id":id,"txid":id,"anchor":anchor,"previous":null,"next":head}]}))?;
    if mode != "missing" {
        node.store.save_wallet_transaction(&deposit, "prepared")?;
        node.store
            .mark_wallet_transaction(text(&deposit["txid"])?, "submitted")?;
        node.store
            .mark_wallet_transaction(text(&deposit["txid"])?, "confirmed")?;
    }
    let api = Arc::new(SchedulerApi(std::sync::atomic::AtomicUsize::new(0)));
    node.worker = Arc::new(HttpWorker::with_transport(json!({}), api.clone())?);
    node.discovery_healthy = true;
    Ok(SchedulerSetup {
        node,
        rpc,
        api,
        id,
        deposit,
    })
}
#[test]
fn sql_only_canonical_deposit_schedules_collects_and_publishes_accepted_answer() -> Result<()> {
    let root = tempfile::tempdir()?;
    let SchedulerSetup {
        mut node,
        rpc,
        api,
        id,
        deposit,
    } = sql_scheduler_fixture(root.path(), "missing", false)?;
    node.publication.pulse();
    let initial_deadline = Instant::now() + Duration::from_secs(2);
    while !node.publication.idle() {
        ensure!(
            Instant::now() < initial_deadline,
            "initial verification stuck"
        );
        thread::sleep(Duration::from_millis(2));
    }
    node.service_ready()?;
    assert!(!node.publication.paid_ready());
    assert_eq!(api.0.load(std::sync::atomic::Ordering::SeqCst), 0);
    // The direct deposit command writes this immutable journal without editing
    // config. Hotload it after the daemon has cached absence, with no restart.
    node.store.save_wallet_transaction(&deposit, "prepared")?;
    node.store
        .mark_wallet_transaction(text(&deposit["txid"])?, "submitted")?;
    node.store
        .mark_wallet_transaction(text(&deposit["txid"])?, "confirmed")?;
    node.publication.pulse();
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        node.service_ready()?;
        // The durable submitted marker precedes the RPC call. Wait for the
        // mock's accepted output evidence rather than racing that write-ahead
        // marker (or the mock's earlier recording of the attempted send).
        if let Some(report) = node.store.get_report(&id, 0)?
            && report["status"] == "submitted"
            && node.chain.is_confirmed(&report["payload"])?
        {
            break;
        }
        ensure!(Instant::now() < until, "SQL-only stake failed to publish");
        thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(api.0.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(rpc.inner.sends.lock().unwrap().len(), 1);
    let report = node.store.get_report(&id, 0)?.unwrap();
    assert!(node.chain.is_confirmed(&report["payload"])?);
    assert_eq!(
        report["payload"]["reward_answer"]["values"][0]["value"],
        "\"123.4500\""
    );
    node.reconcile(now())?;
    assert_eq!(
        node.store.get_report(&id, 0)?.unwrap()["status"],
        "confirmed"
    );
    assert!(node.config.governance_registration.is_null());
    assert!(node.shutdown(Duration::from_secs(2)));
    Ok(())
}
#[test]
fn sql_scheduler_rejects_missing_forged_spent_stake_and_observation_mode() -> Result<()> {
    for (mode, observe) in [
        ("missing", false),
        ("forged", false),
        ("spent", false),
        ("valid", true),
    ] {
        let root = tempfile::tempdir()?;
        let SchedulerSetup {
            mut node,
            rpc,
            api,
            id,
            ..
        } = sql_scheduler_fixture(root.path(), mode, observe)?;
        node.publication.pulse();
        let until = Instant::now() + Duration::from_secs(2);
        while !node.publication.idle() {
            ensure!(Instant::now() < until, "verification pulse stuck");
            thread::sleep(Duration::from_millis(2));
        }
        for _ in 0..3 {
            node.service_ready()?;
        }
        assert!(!node.publication.paid_ready(), "{mode}/{observe}");
        assert_eq!(
            api.0.load(std::sync::atomic::Ordering::SeqCst),
            0,
            "{mode}/{observe}"
        );
        assert!(rpc.inner.sends.lock().unwrap().is_empty());
        assert!(node.store.get_report(&id, 0)?.is_none());
        assert!(node.shutdown(Duration::from_secs(2)));
    }
    Ok(())
}

#[test]
fn scheduler_readiness_hotloads_sql_immediately_but_signing_never_uses_cached_stake() -> Result<()>
{
    let root = tempfile::tempdir()?;
    let SchedulerSetup {
        mut node,
        rpc,
        deposit,
        ..
    } = sql_scheduler_fixture(root.path(), "missing", false)?;
    let rewards = Rewards::new(&node.config, false)?.unwrap();
    assert!(!rewards.scheduler_ready(&node.chain, &node.store)?);
    node.store.save_wallet_transaction(&deposit, "prepared")?;
    node.store
        .mark_wallet_transaction(text(&deposit["txid"])?, "submitted")?;
    node.store
        .mark_wallet_transaction(text(&deposit["txid"])?, "confirmed")?;
    assert!(
        rewards.scheduler_ready(&node.chain, &node.store)?,
        "new SQL deposit bypasses negative cache"
    );
    let queries = rpc.utxo_calls.load(std::sync::atomic::Ordering::SeqCst);
    for _ in 0..20 {
        assert!(rewards.scheduler_ready(&node.chain, &node.store)?);
    }
    assert_eq!(
        rpc.utxo_calls.load(std::sync::atomic::Ordering::SeqCst),
        queries,
        "notification pulses reuse advisory readiness without RPC"
    );
    // A briefly stale collection hint is harmless: signing uses a fresh resolver.
    rpc.inner
        .entries
        .lock()
        .unwrap()
        .retain(|row| row["outpoint"]["transactionId"] != deposit["txid"]);
    assert!(rewards.scheduler_ready(&node.chain, &node.store)?);
    assert!(rewards.current_stake(&node.chain, &node.store)?.is_none());
    assert!(!rewards.scheduler_ready(&node.chain, &node.store)?);
    assert!(rpc.inner.sends.lock().unwrap().is_empty());
    assert!(node.shutdown(Duration::from_secs(2)));
    Ok(())
}
