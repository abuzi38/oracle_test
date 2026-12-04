//! Public synthetic Fifty2 genesis, without keys, signatures or live network.
use anyhow::Result;
use argent_runtime::state;
use kaspa_consensus_core::tx::{Transaction, TransactionOutpoint, UtxoEntry};
use kaspa_txscript::script_builder::ScriptBuilder;
use oracle_node::fifty::{ChainCell, FundingInput, GenesisRequest, KAS, TOKEN_ACTOR};
use serde_json::{Value, json};
pub fn job(time: u64, n: u8) -> Result<(Value, String)> {
    let owner = hex::decode("79be667ef9dcbbac55a06295ce870b07029bfcdb2dce28d959f2815b16f81798")?;
    let key: [u8; 32] = owner.clone().try_into().unwrap();
    let script = ScriptBuilder::new().add_data(&owner)?.add_op(0xac)?.drain();
    let script = kaspa_consensus_core::tx::ScriptPublicKey::new(0, script.into());
    let funding = FundingInput {
        outpoint: TransactionOutpoint::new([n; 32].into(), 0),
        utxo: UtxoEntry::new(200 * KAS, script.clone(), 100, false, None),
        change_script: script,
        fee: 1_000_000,
    };
    let adapter = oracle_node::fifty_v2::embedded()?;
    let manifest = oracle_node::fifty_manifest::make_manifest(
        &json!({"profile":"oracle-fifty-atomic/2","name":"Fifty2 discovery fixture","query_at":time,"sources":[{"url":"https://api.example.com/value","select":{"kind":"pointer","path":"/value"},"as":"json","stamp":null}]}),
        &hex::encode(key),
        &hex::encode([n; 32]),
    )?;
    let ts = state! {amount:oracle_node::fifty::PLEDGE_ATOMS,owner:owner,owner_scheme:0u8,borrow_scheme:0u8,borrow_guard:vec![0;32],extension_commitment:vec![0;32]};
    let token = ChainCell {
        actor: TOKEN_ACTOR.into(),
        state: ts.clone(),
        outpoint: TransactionOutpoint::new([n.wrapping_add(100); 32].into(), 0),
        utxo: adapter.builder()?.covenant_utxo(
            TOKEN_ACTOR,
            ts,
            KAS,
            100,
            false,
            Some(oracle_node::fifty::TOKEN.parse()?),
        )?,
    };
    let p = adapter.prepare_genesis(&GenesisRequest {
        network: oracle_node::governance::network_id("kaspa-mainnet"),
        manifest: oracle_node::protocol::canonical(&manifest)?,
        query_at: i64::try_from(time * 1000)?,
        wallet_owner: key,
        caller_id: [0; 32],
        source_count: 1,
        token,
        funding,
    })?;
    let id = p.transaction.id().to_string();
    let mut body = rpc(&p.transaction);
    body["verboseData"] = json!({"transactionId":id,"hash":id,"computeMass":0,"blockHash":format!("{:064x}",2),"blockTime":time*1000});
    Ok((body, id))
}

fn rpc(tx: &Transaction) -> Value {
    json!({"version":tx.version,"inputs":tx.inputs.iter().map(|i|json!({"previousOutpoint":{"transactionId":i.previous_outpoint.transaction_id.to_string(),"index":i.previous_outpoint.index},"signatureScript":hex::encode(&i.signature_script),"sequence":i.sequence.to_string(),"sigOpCount":0,"computeBudget":i.compute_commit.compute_budget().unwrap_or_default()})).collect::<Vec<_>>(),"outputs":tx.outputs.iter().map(|o|{let mut v=json!({"amount":o.value.to_string(),"scriptPublicKey":{"version":o.script_public_key.version(),"scriptPublicKey":hex::encode(o.script_public_key.script())}});if let Some(b)=o.covenant{v["covenant"]=json!({"authorizingInput":b.authorizing_input,"covenantId":b.covenant_id.to_string()})}v}).collect::<Vec<_>>(),"lockTime":tx.lock_time.to_string(),"subnetworkId":tx.subnetwork_id.to_string(),"gas":tx.gas.to_string(),"payload":hex::encode(&tx.payload),"mass":tx.storage_mass().to_string()})
}
