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

#[test]
fn ambiguous_activation_does_not_block_independent_job_or_release_its_inputs() -> Result<()> {
    executor_profile_with(Some(|e, node, api, genesis| {
        let first = e.store.fifty_transactions()?[0].clone();
        let reserved = e.store.reserved_inputs()?;
        let second = independent_genesis(e, node, genesis)?;
        // The first submission reaches RPC but times out before a disposition.
        node.ledger.lock().unwrap().ambiguous = true;
        e.step()?;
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
        assert_eq!(*api.0.lock().unwrap(), 0);
        assert_eq!(node.ledger.lock().unwrap().sent.len(), 1);
        Ok(())
    }))
}

#[test]
fn pending_job_batch_cursor_advances_past_all_owned_activations() -> Result<()> {
    executor_profile_with(Some(|e, node, _api, genesis| {
        let second = independent_genesis(e, node, genesis)?;
        e.step()?;
        assert!(
            e.store
                .fifty_transactions()?
                .iter()
                .any(|row| row["job_id"] == second)
        );
        // Both jobs now own durable activations. Repeated turns skip both,
        // advance the keyset cursor and keep the same two financial intents.
        e.step()?;
        assert!(e.after.is_some());
        assert_eq!(e.store.fifty_transactions()?.len(), 2);
        Ok(())
    }))
}

#[test]
fn activation_window_honors_worker_setting_without_dropping_discovered_jobs() -> Result<()> {
    executor_profile_with(Some(|e, node, api, genesis| {
        let second = independent_genesis(e, node, genesis)?;
        e.config.workers = 1;
        e.step()?;
        assert_eq!(e.store.fifty_transactions()?.len(), 1);
        assert!(e.store.fifty_job(&second)?.is_some());
        assert_eq!(*api.0.lock().unwrap(), 0);
        assert_eq!(node.ledger.lock().unwrap().sent.len(), 1);
        Ok(())
    }))
}
