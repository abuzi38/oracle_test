//! Live proof refresh preserves exact frozen financial identities.
use crate::{
    config::{text, uint},
    kaspa::Chain,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
/// Only native DAA observation fields may differ. Output identity, assets and
/// exact financial outpoints remain frozen; unavailable inputs fail closed.
pub(crate) fn refresh_report_inputs(chain: &Chain, frozen: &Value) -> Result<Value> {
    chain.state()?;
    crate::wallet::operator::validate_prepared(frozen)?;
    let proofs = frozen["input_utxos"]
        .as_array()
        .context("stake_repair_missing_inputs")?;
    let mut addresses = std::collections::BTreeSet::new();
    for proof in proofs {
        addresses.insert(crate::chain::contracts::address(&hex::decode(text(
            &proof["utxoEntry"]["scriptPublicKey"]["scriptPublicKey"],
        )?)?)?);
    }
    let response = chain
        .rpc
        .call("getUtxosByAddresses", &json!({"addresses":addresses}))?;
    let rows = response["entries"]
        .as_array()
        .context("stake_repair_invalid_utxo_response")?;
    ensure!(rows.len() <= 10000, "stake_repair_utxo_response_limit");
    let point = |row: &Value| -> Result<(String, u64)> {
        Ok((
            crate::config::hex32(&row["outpoint"]["transactionId"])?.to_owned(),
            uint(&row["outpoint"]["index"])?,
        ))
    };
    let mut found = std::collections::BTreeMap::new();
    for row in rows {
        ensure!(
            found.insert(point(row)?, row).is_none(),
            "stake_repair_duplicate_live_outpoint"
        );
    }
    let mut refreshed = proofs.clone();
    for (old, new) in proofs.iter().zip(&mut refreshed) {
        let actual = found
            .get(&point(old)?)
            .context("stake_repair_input_not_live")?;
        let before = &old["utxoEntry"];
        let now = &actual["utxoEntry"];
        ensure!(
            uint(&before["amount"])? == uint(&now["amount"])?
                && before["scriptPublicKey"] == now["scriptPublicKey"]
                && before["covenantId"] == now["covenantId"]
                && before["isCoinbase"] == false
                && now["isCoinbase"] == false,
            "stake_repair_input_identity_changed"
        );
        if uint(&before["blockDaaScore"])? != uint(&now["blockDaaScore"])? {
            new["utxoEntry"]["blockDaaScore"] = uint(&now["blockDaaScore"])?.to_string().into();
        }
    }
    let mut updated = frozen.clone();
    updated["input_utxos"] = json!(refreshed);
    Ok(updated)
}
