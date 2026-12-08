//! Shared native transaction wire/proof helpers; no legacy transaction builder.
use kaspa_consensus_core::{
    config::params::MAINNET_PARAMS,
    mass::{Mass, MassCalculator},
    tx::{PopulatedTransaction, ScriptPublicKey, Transaction, TransactionOutpoint, UtxoEntry},
};
use serde_json::{Value, json};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
fn fail<T>(message: &str) -> Result<T> {
    Err(message.into())
}
fn text(v: &Value) -> Result<&str> {
    v.as_str().ok_or_else(|| "string required".into())
}
fn uint(v: &Value) -> Result<u64> {
    let s = text(v)?;
    if s.is_empty() || (s.len() > 1 && s.starts_with('0')) || !s.bytes().all(|b| b.is_ascii_digit())
    {
        return fail("invalid unsigned integer");
    }
    Ok(s.parse()?)
}
fn bytes(v: &Value) -> Result<Vec<u8>> {
    Ok(hex::decode(text(v)?)?)
}
fn encoded(spk: &ScriptPublicKey) -> String {
    let mut x = spk.version().to_le_bytes().to_vec();
    x.extend(spk.script());
    hex::encode(x)
}
pub(crate) fn masses(tx: &mut Transaction, entries: &[UtxoEntry]) -> Result<u64> {
    let calc = MassCalculator::new_with_consensus_params(&MAINNET_PARAMS);
    let non = calc.calc_non_contextual_masses(tx);
    let populated = PopulatedTransaction::new(tx, entries.to_vec());
    let contextual = calc
        .calc_contextual_masses(&populated)
        .ok_or("invalid storage mass")?;
    let m = Mass::new(non, contextual)
        .normalized_max(&MAINNET_PARAMS.mempool_block_mass_cofactors().after());
    if m > MAINNET_PARAMS
        .mempool_block_mass_limits()
        .after()
        .reference()
    {
        return fail("transaction exceeds mainnet mass limit");
    }
    tx.set_storage_mass(contextual.storage_mass);
    tx.finalize();
    Ok(m)
}
fn sdk_normalize(raw: &str) -> Result<Value> {
    let tx = kaspa_consensus_client::Transaction::deserialize_from_safe_json(raw)?;
    Ok(serde_json::from_str(&tx.serialize_to_json_safe()?)?)
}
pub(crate) fn safe(tx: &Transaction, entries: &[UtxoEntry]) -> Result<Value> {
    let v = json!({
    "id":tx.id().to_string(),
    "version":tx.version,
    "inputs":tx.inputs.iter().zip(entries).map(|(i,
    u)|json!({
    "transactionId":i.previous_outpoint.transaction_id.to_string(),
    "index":i.previous_outpoint.index,
    "sequence":i.sequence.to_string(),
    "sigOpCount":0,
    "computeBudget":i.compute_commit.compute_budget().unwrap_or_default(),
    "signatureScript":hex::encode(&i.signature_script),
    "utxo":{
    "address":null,
    "amount":u.amount.to_string(),
    "scriptPublicKey":encoded(&u.script_public_key),
    "blockDaaScore":u.block_daa_score.to_string(),
    "isCoinbase":u.is_coinbase,
    "covenantId":u.covenant_id.map(|c|c.to_string())
    }
    })).collect::<Vec<_>>(),
    "outputs":tx.outputs.iter().map(|o|json!({
    "value":o.value.to_string(),
    "scriptPublicKey":encoded(&o.script_public_key),
    "covenant":o.covenant.map(|c|json!({
    "authorizingInput":c.authorizing_input,
    "covenantId":c.covenant_id.to_string()
    }))
    })).collect::<Vec<_>>(),
    "subnetworkId":tx.subnetwork_id.to_string(),
    "lockTime":tx.lock_time.to_string(),
    "gas":tx.gas.to_string(),
    "storageMass":tx.storage_mass().to_string(),
    "payload":hex::encode(&tx.payload)
    });
    // The pinned Kaspa SDK determines the wallet wire format.
    sdk_normalize(&serde_json::to_string(&v)?)
}
pub(crate) fn rpc(tx: &Transaction) -> Value {
    json!({
    "version":tx.version,
    "inputs":tx.inputs.iter().map(|i|json!({
    "previousOutpoint":{
    "transactionId":i.previous_outpoint.transaction_id.to_string(),
    "index":i.previous_outpoint.index
    },
    "signatureScript":hex::encode(&i.signature_script),
    "sequence":i.sequence.to_string(),
    "sigOpCount":0,
    "computeBudget":i.compute_commit.compute_budget().unwrap_or_default()
    })).collect::<Vec<_>>(),
    "outputs":tx.outputs.iter().map(|o|{
    let mut v=json!({
    "amount":o.value.to_string(),
    "scriptPublicKey":{
    "version":o.script_public_key.version(),
    "scriptPublicKey":hex::encode(o.script_public_key.script())
    }
    });if let Some(b)=o.covenant{
    v[
    "covenant"
    ]=json!({
    "authorizingInput":b.authorizing_input,
    "covenantId":b.covenant_id.to_string()
    })
    }v
    }).collect::<Vec<_>>(),
    "lockTime":tx.lock_time.to_string(),
    "subnetworkId":tx.subnetwork_id.to_string(),
    "gas":tx.gas.to_string(),
    "payload":hex::encode(&tx.payload),
    "mass":tx.storage_mass().to_string()
    })
}
pub(crate) fn cell(v: &Value) -> Result<(TransactionOutpoint, UtxoEntry)> {
    let o = &v["outpoint"];
    let u = &v["utxoEntry"];
    let index = o["index"]
        .as_u64()
        .filter(|n| *n <= u32::MAX as u64)
        .ok_or("invalid output index")? as u32;
    let point = TransactionOutpoint::new(text(&o["transactionId"])?.parse()?, index);
    if u["scriptPublicKey"]["version"] != 0 || u["isCoinbase"] != false {
        return fail("unsupported input script or coinbase");
    }
    let spk = ScriptPublicKey::new(0, bytes(&u["scriptPublicKey"]["scriptPublicKey"])?.into());
    let cid = if u["covenantId"].is_null() {
        None
    } else {
        Some(text(&u["covenantId"])?.parse()?)
    };
    Ok((
        point,
        UtxoEntry::new(
            uint(&u["amount"])?,
            spk,
            uint(&u["blockDaaScore"])?,
            false,
            cid,
        ),
    ))
}
pub(crate) fn rate(r: &Value) -> Result<(u64, u64)> {
    let s = text(&r["fee_rate"])?;
    if s.len() > 25 {
        return fail("invalid fee rate");
    };
    let parts = s.split('.').collect::<Vec<_>>();
    if parts.len() > 2
        || parts[0].is_empty()
        || !parts.iter().all(|s| s.bytes().all(|b| b.is_ascii_digit()))
    {
        return fail("invalid fee rate");
    };
    let decimals = if parts.len() == 2 { parts[1].len() } else { 0 };
    if decimals > 6 {
        return fail("fee rate precision too high");
    };
    let denominator = 10u64.pow(decimals as u32);
    let numerator = parts.concat().parse::<u64>()?;
    if numerator == 0 || numerator > 100_000 * denominator {
        return fail("fee rate out of bounds");
    };
    Ok((numerator, denominator))
}
