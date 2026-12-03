use super::*;
use crate::fifty::{FinalizeRequest, FundingInput, GenesisRequest, KAS};
use anyhow::bail;
use argent_runtime::{EntryCall, TxContext, args, state};
use kaspa_consensus_core::tx::{CovenantBinding, TransactionOutpoint, UtxoEntry};
use std::path::Path;
fn h(n: u64) -> String {
    format!("{n:064x}")
}
fn owner() -> [u8; 32] {
    hex::decode("79be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798")
        .unwrap()
        .try_into()
        .unwrap()
}
fn funding(n: u8) -> FundingInput {
    let script = crate::wallet::native::p2pk(&owner());
    FundingInput {
        outpoint: TransactionOutpoint::new([n; 32].into(), 0),
        utxo: UtxoEntry::new(200 * KAS, script.clone(), 100, false, None),
        change_script: script,
        fee: 1_000_000,
    }
}
struct NoRpc;
impl rpc::Rpc for NoRpc {
    fn call(&self, _: &str, _: &Value) -> Result<Value> {
        bail!("accepted snapshot discovery must not read live state")
    }
}
fn event(tx: &Transaction, anchor: u64) -> Value {
    json!({
    "txid":tx.id().to_string(),
    "transaction":crate::wallet::native::rpc(tx),
    "accepting_block":h(anchor),
    "acceptance_daa_score":500_000_000+anchor,
    "creation_daa_score":400_000_000+anchor
    })
}
fn commit(store: &Store, anchor: u64, updates: Vec<Value>, tx: Option<&Transaction>) -> Result<()> {
    store.apply_scan(&json!({
    "cursor":h(anchor),
    "scan_anchors":[
    h(anchor)
    ],
    "accepted_txids":tx.map(|t|vec![
    t.id().to_string()
    ]).unwrap_or_default(),
    "fifty_updates":updates
    }))
}
#[test]
fn finalized_jobs_rewind_within_history_then_retire_without_rediscovery() -> Result<()> {
    for local_owner in [false, true] {
        let profile = crate::fifty_manifest::PROFILE_V2;
        let adapter = crate::fifty_v2::embedded()?;
        let manifest = crate::fifty_manifest::make_manifest(
            &json!({
            "profile":profile,
            "name":"profile fixture",
            "query_at":1_900_000_000,
            "sources":[
            {
            "url":"https://api.example.com/value",
            "select":{
            "kind":"pointer",
            "path":"/value"
            },
            "as":"json",
            "stamp":null
            }
            ]
            }),
            &hex::encode(owner()),
            &h(999),
        )?;
        let token_state = state! {amount:crate::fifty::PLEDGE_ATOMS,owner:owner().to_vec(),owner_scheme:0u8,borrow_scheme:0u8,borrow_guard:vec![0;32],extension_commitment:vec![0;32]};
        let token = ChainCell {
            actor: crate::fifty::TOKEN_ACTOR.into(),
            state: token_state.clone(),
            outpoint: TransactionOutpoint::new([6; 32].into(), 0),
            utxo: adapter.builder()?.covenant_utxo(
                crate::fifty::TOKEN_ACTOR,
                token_state,
                KAS,
                100,
                false,
                Some(crate::fifty::TOKEN.parse()?),
            )?,
        };
        let genesis = adapter.prepare_genesis(&GenesisRequest {
            network: crate::governance::network_id("kaspa-mainnet"),
            manifest: crate::protocol::canonical(&manifest)?,
            query_at: 1_900_000_000_000,
            wallet_owner: owner(),
            caller_id: [0; 32],
            source_count: 1,
            token: token.clone(),
            funding: funding(7),
        })?;
        let cells = genesis
            .next_states
            .iter()
            .map(|(i, a, s)| {
                ChainCell::from_tx(&genesis.transaction, *i, 500_000_001, a.clone(), s.clone())
            })
            .collect::<Result<Vec<_>>>()?;
        let chain = Chain::new(Arc::new(NoRpc), Path::new("/unused"));
        let store = Store::open(Path::new(":memory:"), None)?;
        if local_owner {
            store.set_fifty_refund_owner(&hex::encode(owner()))?;
        }
        let updates = chain.fifty_updates(&store, &[event(&genesis.transaction, 1)])?;
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0]["record"]["profile"], profile);
        let id = text(&updates[0]["job_id"])?.to_owned();
        commit(&store, 1, updates, Some(&genesis.transaction))?;
        let node_key = hex::encode(owner());
        let observation = json!({"selected_index":0,"answer":"42"});
        store.save_fifty_observation(&id, &node_key, &observation)?;
        let close = adapter.prepare_finalize(&FinalizeRequest {
            job: cells[0].clone(),
            pledge: cells[1].clone(),
            token: cells[2].clone(),
            job_origin: funding(7).outpoint,
            consumer: None,
            funding: funding(8),
        })?;
        let updates = chain.fifty_updates(&store, &[event(&close.transaction, 2)])?;
        assert_eq!(updates[0]["status"], "closed");
        commit(&store, 2, updates, Some(&close.transaction))?;
        let closed = store.fifty_job(&id)?.unwrap();
        let job: ChainCell = serde_json::from_value(closed["record"]["job"].clone())?;
        assert_eq!(job.utxo.block_daa_score, 500_000_002);
        assert!(!store.fifty_job_retired(&id)?);
        // Recent closure remains fully reversible, with its accepted genesis
        // and companions intact until the retained recovery window expires.
        let snapshot = store.recovery_snapshot()?;
        store.recover_reorg_verified(&h(2), &[h(2)], &h(1), &snapshot, &[], &[])?;
        let restored = store.fifty_job(&id)?.unwrap();
        assert_eq!(restored["status"], "ready");
        assert_eq!(restored["record"]["job"], serde_json::to_value(&cells[0])?);
        assert_eq!(store.fifty_observation(&id, &node_key)?, Some(observation));
        assert!(!store.fifty_job_retired(&id)?);
        let updates = chain.fifty_updates(&store, &[event(&close.transaction, 2)])?;
        commit(&store, 2, updates, Some(&close.transaction))?;
        for anchor in 3..=258 {
            commit(&store, anchor, vec![], None)?;
        }
        let genesis_id = genesis.transaction.id().to_string();
        assert!(store.fifty_jobs()?.is_empty());
        assert!(store.fifty_job(&id)?.is_none());
        assert!(store.fifty_job(&genesis_id)?.is_none());
        assert!(store.fifty_observation(&id, &node_key)?.is_none());
        assert!(store.fifty_job_retired(&id)?);
        assert!(store.fifty_job_retired(&genesis_id)?);
        // Even a fully authenticated genesis replay cannot re-create a ready
        // record or make this retired job eligible for fresh source sampling.
        let replay = chain.fifty_updates(&store, &[event(&genesis.transaction, 259)])?;
        assert!(replay.is_empty());
        if local_owner {
            local_refund_successor_and_reclaim_rewind_without_public_result(
                &chain, &store, &adapter, &id, &job, &manifest, &token,
            )?;
            continue;
        }
        assert!(store.fifty_refund_proof(&id)?.is_none());
        let reclaim = crate::fifty_v2::prepare_anchor_reclaim(
            &adapter,
            &crate::fifty_v2::AnchorReclaimRequest {
                job,
                job_origin: funding(7).outpoint,
                consumer: None,
                funding: funding(9),
            },
        )?;
        // The native terminal anchor can still be spent on chain; forgetting
        // its public result intentionally stops local terminal-head tracking.
        let updates = chain.fifty_updates(&store, &[event(&reclaim.transaction, 259)])?;
        assert!(updates.is_empty());
        commit(&store, 259, updates, Some(&reclaim.transaction))?;
        let snapshot = store.recovery_snapshot()?;
        store.recover_reorg_verified(&h(259), &[h(259)], &h(258), &snapshot, &[], &[])?;
        assert!(store.fifty_job(&id)?.is_none());
        assert!(store.fifty_job_retired(&id)?);
        assert!(
            chain
                .fifty_updates(&store, &[event(&genesis.transaction, 259)])?
                .is_empty()
        );
    }
    Ok(())
}

fn local_refund_successor_and_reclaim_rewind_without_public_result(
    chain: &Chain,
    store: &Store,
    adapter: &crate::fifty::FiftyAdapter,
    id: &str,
    job: &ChainCell,
    manifest: &Value,
    token: &ChainCell,
) -> Result<()> {
    let original = store.fifty_refund_proof(id)?.unwrap();
    assert_eq!(original["job"], serde_json::to_value(job)?);
    assert!(original.get("manifest").is_none());
    let origin = funding(7).outpoint;
    let inspect = adapter.builder()?.build_unsigned(
        &TxContext::new()
            .actor_input(
                crate::fifty::JOB,
                job.state.clone(),
                EntryCall::new("inspect").args(args![
                    origin.transaction_id.as_bytes().to_vec(),
                    origin.index as i64
                ]),
                job.outpoint,
                job.utxo.clone(),
                0,
            )
            .actor_output(
                crate::fifty::JOB,
                job.state.clone(),
                CovenantBinding::new(0, job.id()?),
                KAS,
            ),
    )?;
    // Failure injection: an accepted body whose successor cannot be rebuilt
    // quarantines only this claim; another authentic genesis still advances.
    let mut unrecognized = inspect.clone();
    unrecognized.outputs[0].script_public_key = crate::wallet::native::p2pk(&owner());
    unrecognized.finalize();
    let mut other_token = token.clone();
    other_token.outpoint = TransactionOutpoint::new([76; 32].into(), 0);
    let other = adapter.prepare_genesis(&GenesisRequest {
        network: crate::governance::network_id("kaspa-mainnet"),
        manifest: crate::protocol::canonical(manifest)?,
        query_at: 1_900_000_000_000,
        wallet_owner: owner(),
        caller_id: [0; 32],
        source_count: 1,
        token: other_token,
        funding: funding(77),
    })?;
    let other_id = other.transaction.outputs[0]
        .covenant
        .unwrap()
        .covenant_id
        .to_string();
    let updates = chain.fifty_updates(
        store,
        &[event(&unrecognized, 259), event(&other.transaction, 259)],
    )?;
    assert_eq!(updates.len(), 2);
    assert_eq!(updates[0]["record"]["job"], serde_json::to_value(job)?);
    assert!(!updates[0]["record"]["refund_unresolved"].is_null());
    assert!(updates[0]["record"]["anchor_spent"].is_null());
    store.apply_scan(&json!({"cursor":h(259),"scan_anchors":[h(259)],
        "accepted_txids":[unrecognized.id().to_string(),other.transaction.id().to_string()],
        "fifty_updates":updates}))?;
    assert_eq!(store.get_cursor()?, Some(h(259)));
    assert_eq!(store.fifty_job(&other_id)?.unwrap()["status"], "ready");
    assert!(store.fifty_refund_proof(id)?.is_none());
    let snapshot = store.recovery_snapshot()?;
    store.recover_reorg_verified(&h(259), &[h(259)], &h(258), &snapshot, &[], &[])?;
    assert_eq!(store.fifty_refund_proof(id)?, Some(original.clone()));
    let updates = chain.fifty_updates(store, &[event(&inspect, 259)])?;
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0]["record"]["refund_proof"], true);
    assert_eq!(updates[0]["status"], "closed");
    assert!(updates[0]["record"].get("manifest").is_none());
    commit(store, 259, updates, Some(&inspect))?;
    let continued = store.fifty_refund_proof(id)?.unwrap();
    let successor: ChainCell = serde_json::from_value(continued["job"].clone())?;
    assert_eq!(
        successor.outpoint,
        TransactionOutpoint::new(inspect.id(), 0)
    );
    assert!(store.fifty_job(id)?.is_none());
    let snapshot = store.recovery_snapshot()?;
    store.recover_reorg_verified(&h(259), &[h(259)], &h(258), &snapshot, &[], &[])?;
    assert_eq!(store.fifty_refund_proof(id)?, Some(original));
    assert!(store.fifty_job(id)?.is_none());
    let updates = chain.fifty_updates(store, &[event(&inspect, 259)])?;
    commit(store, 259, updates, Some(&inspect))?;
    let reclaim = crate::fifty_v2::prepare_anchor_reclaim(
        adapter,
        &crate::fifty_v2::AnchorReclaimRequest {
            job: successor,
            job_origin: origin,
            consumer: None,
            funding: funding(9),
        },
    )?;
    let updates = chain.fifty_updates(store, &[event(&reclaim.transaction, 260)])?;
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0]["record"]["refund_proof"], true);
    assert!(!updates[0]["record"]["anchor_spent"].is_null());
    commit(store, 260, updates, Some(&reclaim.transaction))?;
    assert!(store.fifty_refund_proof(id)?.is_none());
    let snapshot = store.recovery_snapshot()?;
    store.recover_reorg_verified(&h(260), &[h(260)], &h(259), &snapshot, &[], &[])?;
    assert_eq!(store.fifty_refund_proof(id)?, Some(continued));
    assert!(store.fifty_job(id)?.is_none());
    assert!(
        store
            .fifty_observation(id, &hex::encode(owner()))?
            .is_none()
    );
    assert!(store.fifty_job_retired(id)?);
    Ok(())
}
#[test]
fn live_cells_use_exact_pinned_v5_script_and_never_reinterpret_state() -> Result<()> {
    struct RowRpc(Value);
    impl rpc::Rpc for RowRpc {
        fn call(&self, method: &str, _: &Value) -> Result<Value> {
            ensure!(method == "getUtxosByAddresses", "unexpected RPC");
            Ok(json!({"entries":[self.0]}))
        }
    }
    let origin = crate::covenant_common::Outpoint {
        txid: [7; 32],
        index: 0,
    };
    let new = crate::stake_v5::StakeState::new(
        crate::governance::network_id("kaspa-mainnet"),
        owner(),
        1,
        origin,
    )?
    .to_state()?;
    let mut malformed = new.clone();
    malformed.remove("genesisAtoms");
    {
        let (adapter, state, other) = (crate::fifty_v2::embedded()?, new, malformed);
        let output = adapter
            .builder()?
            .genesis_output(crate::fifty::STAKE, state.clone(), KAS)?;
        let cell = ChainCell {
            actor: crate::fifty::STAKE.into(),
            state,
            outpoint: TransactionOutpoint::new([3; 32].into(), 0),
            utxo: UtxoEntry::new(
                KAS,
                output.script_public_key,
                500_000_000,
                false,
                Some([4; 32].into()),
            ),
        };
        let row = json!({
        "outpoint":cell.outpoint,
        "utxoEntry":{
        "amount":cell.utxo.amount.to_string(),
        "scriptPublicKey":{
        "version":0,
        "scriptPublicKey":hex::encode(cell.utxo.script_public_key.script())
        },
        "blockDaaScore":"500000000",
        "isCoinbase":false,
        "covenantId":cell.id()?.to_string()
        }
        });
        let chain = Chain::new(Arc::new(RowRpc(row)), Path::new("/unused"));
        assert!(chain.live_fifty_cell(&cell)?.is_some());
        let mut forged = cell;
        forged.state = other;
        assert!(chain.live_fifty_cell(&forged).is_err());
    }
    Ok(())
}
