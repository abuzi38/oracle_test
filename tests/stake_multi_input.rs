//! Offline production-wallet regression for fragmented SOLUNI pledge balances.
use anyhow::{Context, Result};
use argent_runtime::state;
use kaspa_consensus_core::tx::{ScriptPublicKey, Transaction, UtxoEntry};
use oracle_node::{stake_v5 as gov, wallet::Wallet};
use serde_json::{Value, json};

fn token(key: [u8; 32], amount: u64, tag: u8) -> Result<Value> {
    let arts = gov::artifacts()?;
    let builder = arts.builder()?;
    let owned = state! {amount:amount as i64,owner:key,owner_scheme:0u8,borrow_scheme:0u8,borrow_guard:vec![0;32],extension_commitment:vec![0;32]};
    let entry = builder.covenant_utxo(
        gov::TOKEN_ACTOR,
        owned,
        gov::CARRIER,
        500_000_000,
        false,
        Some(oracle_node::chain::contracts::TOKEN_ID.parse()?),
    )?;
    Ok(
        json!({"amount_raw":amount.to_string(),"outpoint":{"transactionId":format!("{tag:02x}").repeat(32),"index":0},"utxoEntry":{"amount":entry.amount.to_string(),"scriptPublicKey":{"version":0,"scriptPublicKey":hex::encode(entry.script_public_key.script())},"blockDaaScore":"500000000","isCoinbase":false,"covenantId":oracle_node::chain::contracts::TOKEN_ID}}),
    )
}
fn check(prepared: &Value) -> Result<Transaction> {
    let tx: Transaction =
        oracle_node::chain::rpc::to_native_transaction(&prepared["transaction"])?.try_into()?;
    let entries = prepared["input_utxos"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| {
            let u = &v["utxoEntry"];
            Ok(UtxoEntry::new(
                u["amount"].as_str().unwrap().parse()?,
                ScriptPublicKey::new(
                    0,
                    hex::decode(u["scriptPublicKey"]["scriptPublicKey"].as_str().unwrap())?.into(),
                ),
                u["blockDaaScore"].as_str().unwrap().parse()?,
                false,
                u["covenantId"].as_str().map(str::parse).transpose()?,
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    governance_consensus_adapter::validate(&tx, &entries, 500_000_001, 2_000_000_000_001)?;
    oracle_node::wallet::operator::validate_prepared(prepared)?;
    assert_eq!(
        entries.iter().map(|u| u.amount).sum::<u64>()
            - tx.outputs.iter().map(|o| o.value).sum::<u64>(),
        prepared["fee_sompi"].as_str().unwrap().parse::<u64>()?
    );
    Ok(tx)
}
#[test]
fn production_stake_combines_two_and_three_inputs_and_preserves_change() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let wallet = Wallet::new(&dir.path().join("synthetic-wallet.json"));
    let info = wallet.init()?;
    let key = info["node_key"].as_str().unwrap();
    let node: [u8; 32] = hex::decode(key)?.try_into().unwrap();
    let funding = json!({"outpoint":{"transactionId":"01".repeat(32),"index":0},"utxoEntry":{"amount":(10*gov::CARRIER).to_string(),"scriptPublicKey":{"version":0,"scriptPublicKey":format!("20{key}ac")},"blockDaaScore":"500000000","isCoinbase":false}});
    for pieces in [vec![5000, 3000], vec![2000, 2500, 3500], vec![5000, 2000]] {
        let tokens = pieces
            .iter()
            .enumerate()
            .map(|(i, n)| token(node, n * 100_000_000, 20 + i as u8))
            .collect::<Result<Vec<_>>>()?;
        let request = json!({"node_key":key,"network_id":hex::encode(oracle_node::governance::network_id("kaspa-mainnet")),"amount_raw":gov::TIER_ATOMS.to_string(),"token_utxos":tokens,"funding_utxos":[funding.clone()],"fee_rate_milli":"1000","max_fee_sompi":"100000000"});
        let prepared = wallet
            .call("stake-v5-register", request)
            .with_context(|| format!("register fragments {pieces:?}"))?;
        let tx = check(&prepared)?;
        assert_eq!(tx.inputs.len(), pieces.len() + 1);
        assert_eq!(
            prepared["stake_state"]["amount_raw"],
            gov::TIER_ATOMS.to_string()
        );
        assert_eq!(tx.outputs[1].value, pieces.len() as u64 * gov::CARRIER);
        let gate_hash = &tx.outputs[0].script_public_key.script()[2..34];
        let locked = state! {amount:gov::TIER_ATOMS as i64,owner:gate_hash.to_vec(),owner_scheme:3u8,borrow_scheme:0u8,borrow_guard:vec![0;32],extension_commitment:vec![0;32]};
        let arts = gov::artifacts()?;
        let builder = arts.builder()?;
        let expected = builder.covenant_utxo(
            gov::TOKEN_ACTOR,
            locked,
            tx.outputs[1].value,
            0,
            false,
            Some(oracle_node::chain::contracts::TOKEN_ID.parse()?),
        )?;
        assert_eq!(tx.outputs[1].script_public_key, expected.script_public_key);
        let change = pieces.iter().sum::<u64>() * 100_000_000 - gov::TIER_ATOMS;
        if change > 0 {
            let owned = state! {amount:change as i64,owner:node,owner_scheme:0u8,borrow_scheme:0u8,borrow_guard:vec![0;32],extension_commitment:vec![0;32]};
            let expected = builder.covenant_utxo(
                gov::TOKEN_ACTOR,
                owned,
                gov::CARRIER,
                0,
                false,
                Some(oracle_node::chain::contracts::TOKEN_ID.parse()?),
            )?;
            assert_eq!(tx.outputs.len(), 4);
            assert_eq!(tx.outputs[2].script_public_key, expected.script_public_key);
            assert_eq!(tx.outputs[2].value, gov::CARRIER);
        } else {
            assert_eq!(tx.outputs.len(), 3);
        }
    }
    for pieces in [
        vec![5000, 1999],
        vec![2000, 2000, 2999],
        vec![2000, 2000, 2000, 2000],
    ] {
        let tokens = pieces
            .iter()
            .enumerate()
            .map(|(i, n)| token(node, n * 100_000_000, 30 + i as u8))
            .collect::<Result<Vec<_>>>()?;
        let request = json!({"node_key":key,"network_id":hex::encode(oracle_node::governance::network_id("kaspa-mainnet")),"amount_raw":gov::TIER_ATOMS.to_string(),"token_utxos":tokens,"funding_utxos":[funding.clone()],"fee_rate_milli":"1000","max_fee_sompi":"100000000"});
        assert!(wallet.call("stake-v5-register", request).is_err());
    }
    Ok(())
}
