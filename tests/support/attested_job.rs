//! Synthetic accepted job body with a genuine native identity and payment genesis.
use anyhow::Result;
use oracle_node::{
    chain::contracts::{Contracts, TOKEN_ID, spk},
    governance, protocol,
};
use serde_json::{Value, json};
use std::path::Path;
pub fn job(time: u64, nonce: u64, compiler: &Path) -> Result<(Value, Value, String, Vec<Value>)> {
    let owner = "1b84c5567b126440995d3ed5aaba0565d71e1834604819ff9c17f5e9d5dd078f";
    let m = oracle_node::job_builder::make_manifest(
        &json!({"name":"Accepted scan fixture","query_at":time+300,"sources":[{"url":"https://api.example.com/value","profile":"get-json/1","select":{"kind":"pointer","path":"/value"},"as":"json","stamp":null}]}),
        owner,
        time,
        &format!("{nonce:064x}"),
    )?;
    let programs = Contracts::new(compiler).job_programs(&m)?;
    let mut outputs = vec![];
    for (index, program) in programs.iter().enumerate() {
        let mut output = json!({"amount":"100000000","scriptPublicKey":{"version":0,"scriptPublicKey":hex::encode(spk(program))}});
        if index == 2 {
            output["covenant"] = json!({"authorizingInput":0,"covenantId":TOKEN_ID});
        }
        outputs.push(output);
    }
    let state = governance::PaymentState::new(
        governance::network_id("kaspa-mainnet"),
        hex::decode(protocol::job_hash(&m)?)?.try_into().unwrap(),
        hex::decode(owner)?.try_into().unwrap(),
        m["time"]["end"].as_u64().unwrap() * 1000,
        governance::MAX_BUDGET,
        governance::REWARD,
    )?;
    let artifact = governance::artifacts()?;
    let output = artifact.builder()?.genesis_output(
        governance::PAYMENT_ACTOR,
        state.to_state()?,
        state.value()?,
    )?;
    outputs.push(json!({"amount":output.value.to_string(),"scriptPublicKey":{"version":0,"scriptPublicKey":hex::encode(output.script_public_key.script())}}));
    let raw = json!({"version":1,"inputs":[{"previousOutpoint":{"transactionId":format!("{:064x}",nonce+1000),"index":0},"signatureScript":"","sequence":"0","sigOpCount":0,"computeBudget":0}],"outputs":outputs,"lockTime":"0","subnetworkId":"00".repeat(20),"gas":"0","payload":hex::encode(protocol::pack_job(&m)?),"mass":"0"});
    let mut native: kaspa_consensus_core::tx::Transaction =
        oracle_node::chain::rpc::to_native_transaction(&raw)?.try_into()?;
    argent_runtime::TxBuilder::populate_genesis_covenants(
        &mut native,
        &[kaspa_consensus_core::tx::GenesisCovenantGroup::new(
            0,
            vec![3],
        )],
    )?;
    let id = native.id().to_string();
    let mut tx = raw;
    tx["outputs"][3]["covenant"] = json!({"authorizingInput":0,"covenantId":native.outputs[3].covenant.unwrap().covenant_id.to_string()});
    tx["verboseData"] = json!({"transactionId":id,"hash":id,"computeMass":0,"blockHash":"02".repeat(32),"blockTime":time*1000});
    governance::genesis_head(&m, &id, &tx)?;
    let entries=tx["outputs"].as_array().unwrap().iter().enumerate().map(|(index,o)|json!({"outpoint":{"transactionId":id,"index":index},"utxoEntry":{"amount":o["amount"],"scriptPublicKey":o["scriptPublicKey"],"isCoinbase":false,"blockDaaScore":"100","covenantId":o["covenant"]["covenantId"]}})).collect();
    Ok((m, tx, id, entries))
}
