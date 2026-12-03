use super::*;
use crate::fifty::{FinalizeRequest, FundingInput, GenesisRequest, KAS};
use anyhow::bail;
use argent_runtime::state;
use kaspa_consensus_core::tx::{TransactionOutpoint, UtxoEntry};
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
fn profile_specific_genesis_and_reclaimed_terminal_result_survive_archive_and_reorg() -> Result<()>
{
    for profile in [crate::fifty_manifest::PROFILE_V2] {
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
            token,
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
        let updates = chain.fifty_updates(&store, &[event(&genesis.transaction, 1)])?;
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0]["record"]["profile"], profile);
        let id = text(&updates[0]["job_id"])?.to_owned();
        commit(&store, 1, updates, Some(&genesis.transaction))?;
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
        for anchor in 3..=258 {
            commit(&store, anchor, vec![], None)?;
        }
        assert!(store.fifty_jobs()?.is_empty());
        let historical = store.fifty_job(&id)?.unwrap();
        let job: ChainCell = serde_json::from_value(historical["record"]["job"].clone())?;
        assert_eq!(job.utxo.block_daa_score, 500_000_002);
        assert_eq!(
            store
                .fifty_job(&genesis.transaction.id().to_string())?
                .unwrap(),
            historical
        );
        let reclaim = crate::fifty_v2::prepare_anchor_reclaim(
            &adapter,
            &crate::fifty_v2::AnchorReclaimRequest {
                job: job.clone(),
                job_origin: funding(7).outpoint,
                consumer: None,
                funding: funding(9),
            },
        );
        let reclaim = reclaim?;
        let updates = chain.fifty_updates(&store, &[event(&reclaim.transaction, 259)])?;
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0]["status"], "closed");
        assert_eq!(updates[0]["record"]["job"], historical["record"]["job"]);
        assert_eq!(
            updates[0]["record"]["anchor_spent"]["txid"],
            reclaim.transaction.id().to_string()
        );
        commit(&store, 259, updates, Some(&reclaim.transaction))?;
        let snapshot = store.recovery_snapshot()?;
        store.recover_reorg_verified(&h(259), &[h(259)], &h(258), &snapshot, &[], &[])?;
        assert_eq!(
            store.fifty_job(&id)?.unwrap()["record"],
            historical["record"]
        );
        let updates = chain.fifty_updates(&store, &[event(&reclaim.transaction, 259)])?;
        commit(&store, 259, updates, Some(&reclaim.transaction))?;
        for anchor in 260..=515 {
            commit(&store, anchor, vec![], None)?;
        }
        assert!(store.fifty_jobs()?.is_empty());
        assert_eq!(
            store
                .fifty_job(&genesis.transaction.id().to_string())?
                .unwrap()["record"]["anchor_spent"]["txid"],
            reclaim.transaction.id().to_string()
        );
    }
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
