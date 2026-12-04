use super::*;
use argent_runtime::state;
use kaspa_consensus_core::{
    subnets::SUBNETWORK_ID_NATIVE,
    tx::{GenesisCovenantGroup, TransactionInput, TransactionOutpoint},
};
struct NoRpc;
impl rpc::Rpc for NoRpc {
    fn call(&self, _: &str, _: &Value) -> Result<Value> {
        anyhow::bail!("invalid public candidate must not reach RPC")
    }
}
#[test]
fn invalid_public_job_companions_do_not_hold_the_cursor() -> Result<()> {
    let owner = "79be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798";
    let manifest = crate::fifty_manifest::make_manifest(
        &json!({
        "profile":"oracle-fifty-atomic/2",
        "name":"price",
        "query_at":1_900_000_000,
        "sources":[
        {
        "url":"https://api.example.com/price",
        "profile":"get-json/1",
        "select":{
        "kind":"pointer",
        "path":"/price"
        },
        "as":"json",
        "stamp":null,
        "limit":4096
        }
        ]
        }),
        owner,
        &"11".repeat(32),
    )?;
    let mut data = vec![0u8; 6172];
    data[9..41].copy_from_slice(&hex::decode(
        "e9fbf966ccdff764594a5e199e6aea0cc36034b46c8057cc3df88a088c20101a",
    )?);
    let state = state! {data:data,network:crate::governance::network_id("kaspa-mainnet").to_vec(),manifestHash:hex::decode(crate::fifty_manifest::hash(&manifest)?)?,queryAt:1_900_000_000_000i64,sourceCount:1i64,authorityKind:0i64,walletOwner:hex::decode(owner)?,callerId:vec![0u8;32]};
    let adapter = FiftyAdapter::embedded()?;
    let output =
        adapter
            .builder()?
            .genesis_output(crate::fifty::JOB, state, 101 * crate::fifty::KAS)?;
    let mut tx = Transaction::new(
        1,
        vec![TransactionInput::new(
            TransactionOutpoint::new(kaspa_consensus_core::Hash::from_bytes([7; 32]), 0),
            vec![],
            0,
            0,
        )],
        vec![output],
        0,
        SUBNETWORK_ID_NATIVE,
        0,
        crate::protocol::canonical(&manifest)?,
    );
    tx.populate_genesis_covenants(&[GenesisCovenantGroup::new(0, vec![0])])?;
    tx.finalize();
    assert_eq!(
        adapter.discover_jobs(&manifest, &tx, 1_000_000)?.len(),
        1,
        "fixture must be a genuine job with invalid missing pledge/token"
    );
    let chain = Chain::new(Arc::new(NoRpc), std::path::Path::new("/unused"));
    let store = Store::open(std::path::Path::new(":memory:"), None)?;
    let event = json!({
    "txid":tx.id().to_string(),
    "transaction":crate::wallet::native::rpc(&tx),
    "accepting_block":"33".repeat(32),
    "creation_daa_score":999_998,
    "acceptance_daa_score":1_000_000
    });
    assert!(chain.fifty_updates(&store, &[event])?.is_empty());
    Ok(())
}
