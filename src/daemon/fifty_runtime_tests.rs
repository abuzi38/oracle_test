use super::*;

pub(super) fn independent_genesis(
    e: &mut Executor,
    node: &Node,
    genesis: &crate::fifty::GenesisRequest,
) -> Result<String> {
    let mut next = genesis.clone();
    next.token.outpoint = TransactionOutpoint::new(hash(74).parse()?, 0);
    next.funding.outpoint = TransactionOutpoint::new(hash(75).parse()?, 0);
    let tx = sign(
        crate::fifty_v2::embedded()?.prepare_genesis(&next)?,
        &e.wallet.path,
    )?;
    node.accept(&tx, 1_000_001)?;
    scan(e)?;
    e.store
        .fifty_jobs()?
        .into_iter()
        .find(|row| row["record"]["job"]["outpoint"]["transactionId"] == tx.id().to_string())
        .and_then(|row| row["job_id"].as_str().map(str::to_owned))
        .context("second genesis missing")
}

fn advance_until(
    e: &mut Executor,
    description: &str,
    ready: impl Fn(&Executor) -> Result<bool>,
) -> Result<()> {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !ready(e)? {
        ensure!(Instant::now() < deadline, "{description}");
        // Follow durable progress immediately. Give asynchronous source workers
        // a turn only when the executor has no further immediate work.
        if !e.step()? {
            thread::sleep(Duration::from_millis(1));
        }
    }
    Ok(())
}
fn prepare_job_activation(e: &mut Executor, id: &str) -> Result<()> {
    advance_until(e, "independent activation preparation stalled", |e| {
        Ok(e.store.fifty_transactions()?.iter().any(|row| {
            row["job_id"] == id
                && row["status"] == "prepared"
                && row["payload"]["fifty_activation_request"].is_object()
        }))
    })
}

#[test]
fn ambiguous_activation_does_not_block_independent_job_or_release_its_inputs() -> Result<()> {
    executor_profile_with(Some(|e, node, api, genesis| {
        let first = e.store.fifty_transactions()?[0].clone();
        let reserved = e.store.reserved_inputs()?;
        let second = independent_genesis(e, node, genesis)?;
        // The first submission reaches RPC but times out before a disposition.
        node.ledger.lock().unwrap().ambiguous = true;
        prepare_job_activation(e, &second)?;
        let attempts = e.store.fifty_transactions()?;
        assert_eq!(attempts.len(), 2);
        assert!(
            attempts
                .iter()
                .any(|row| row["job_id"] == second && row["status"] == "prepared")
        );
        let retained = attempts
            .iter()
            .find(|row| row["txid"] == first["txid"])
            .unwrap();
        assert_eq!(retained["status"], "submitted");
        assert_eq!(retained["payload"], first["payload"]);
        assert!(
            reserved
                .iter()
                .all(|input| e.store.reserved_inputs().unwrap().contains(input))
        );
        // Each accepted due job freezes its own API draw before activation;
        // the first uncertain send does not suppress the independent draw.
        assert_eq!(*api.0.lock().unwrap(), 2);
        assert_eq!(node.ledger.lock().unwrap().sent.len(), 1);
        Ok(())
    }))
}

#[test]
fn pending_job_batch_cursor_advances_past_all_owned_activations() -> Result<()> {
    executor_profile_with(Some(|e, node, _api, genesis| {
        let second = independent_genesis(e, node, genesis)?;
        prepare_job_activation(e, &second)?;
        let attempts = e.store.fifty_transactions()?;
        let expected = attempts
            .iter()
            .map(|row| text(&row["txid"]).map(str::to_owned))
            .collect::<Result<std::collections::BTreeSet<_>>>()?;
        assert_eq!(expected.len(), 2);
        let reserved = e.store.reserved_inputs()?;
        // Visit both owned intents, including the newly prepared second one.
        // Isolate cursor coverage from elapsed VM signing time: the mock reports
        // every submitted transaction absent from the mempool, so expiry would
        // legitimately resend an older intent on a slow debug runner.
        let mut visited = std::collections::BTreeSet::new();
        for _ in 0..2 {
            for row in e.store.fifty_pending_transactions()? {
                if row["status"] == "submitted" {
                    e.cooldown.insert(
                        format!("pending:{}", text(&row["txid"])?),
                        Instant::now() + Duration::from_secs(60),
                    );
                }
            }
            // Prepared intents retain their normal first-send eligibility.
            e.step()?;
            visited.insert(e.pending_after.clone().context("pending cursor missing")?);
        }
        assert_eq!(visited, expected);
        let retained = e.store.fifty_transactions()?;
        assert_eq!(retained.len(), 2);
        for original in &attempts {
            let current = retained
                .iter()
                .find(|row| row["txid"] == original["txid"])
                .context("cursor traversal lost a durable intent")?;
            assert_eq!(current["payload"], original["payload"]);
        }
        assert_eq!(e.store.reserved_inputs()?, reserved);
        let ledger = node.ledger.lock().unwrap();
        assert_eq!(ledger.sent.len(), 2);
        for original in &attempts {
            assert!(ledger.sent.contains(&original["payload"]["transaction"]));
        }
        Ok(())
    }))
}

#[test]
fn activation_window_honors_worker_setting_without_dropping_discovered_jobs() -> Result<()> {
    executor_profile_with(Some(|e, node, api, genesis| {
        let second = independent_genesis(e, node, genesis)?;
        e.config.workers = 1;
        advance_until(e, "window-blocked job did not freeze its API result", |e| {
            Ok(e.store
                .fifty_observation(&second, &e.identity.node_key)?
                .is_some())
        })?;
        assert_eq!(e.store.fifty_transactions()?.len(), 1);
        assert!(e.store.fifty_job(&second)?.is_some());
        assert_eq!(*api.0.lock().unwrap(), 2);
        assert_eq!(node.ledger.lock().unwrap().sent.len(), 1);
        Ok(())
    }))
}
