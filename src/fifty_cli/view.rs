use super::*;

pub(super) fn decimal_text(value: &[u8; 41]) -> Result<String> {
    validate_decimal(value)?;
    if value[0] == 0 {
        return Ok("0".into());
    }
    let exponent = kaspa_txscript::deserialize_i64(&value[1..9], false)?;
    let mut digits = String::new();
    for i in 0..4 {
        digits.push_str(&format!(
            "{:016}",
            kaspa_txscript::deserialize_i64(&value[9 + i * 8..17 + i * 8], false)?
        ));
    }
    let digits = digits.trim_end_matches('0');
    Ok(format!(
        "{}{}{}e{}",
        if value[0] == 2 { "-" } else { "" },
        &digits[..1],
        if digits.len() > 1 {
            format!(".{}", &digits[1..])
        } else {
            String::new()
        },
        exponent
    ))
}
pub(super) fn head(r: &Value) -> Result<Value> {
    use crate::{
        chain::{Chain, rpc},
        config::Config,
        storage::Store,
    };
    let id = protocol::hex32(&r["job_id"])?;
    let path = std::path::Path::new(
        r["config"]
            .as_str()
            .context("trusted node config path required")?,
    );
    let database = Config::database_path(path)?;
    let row = Store::read_fifty_head(&database, id)?;
    if let Some(row) = &row {
        ensure!(
            row["status"] == "ready" || row["status"] == "closed",
            "job origin is quarantined"
        );
    }
    let config = protocol::loads(&crate::config::read_bounded(path, 65536, false)?)?;
    let endpoint = config["rpc_server"].as_str().unwrap_or("127.0.0.1:16110");
    let chain = Chain::new(
        std::sync::Arc::new(rpc::DirectRpc::new(endpoint)?),
        std::path::Path::new("unused-offline-compiler"),
    );
    if let Some(row) = row {
        head_from_row(&row, &chain)
    } else {
        let proof = Store::read_fifty_refund_proof(&database, id)?
            .context("Fifty job is unavailable; no unspent local refund proof retained")?;
        refund_head_from_proof(&proof, &chain)
    }
}
/// A retained local financial input is not a historical job-result archive.
pub(super) fn refund_head_from_proof(proof: &Value, chain: &crate::chain::Chain) -> Result<Value> {
    chain.state()?;
    let anchor = protocol::hex32(&proof["anchor"])?;
    chain.header(anchor, true)?;
    let saved: ChainCell = serde_json::from_value(proof["job"].clone())?;
    let job = chain
        .live_fifty_cell(&saved)?
        .context("refund anchor is no longer live")?;
    let adapter = crate::fifty_v2::embedded()?;
    adapter.validate_job_origin(&job, &serde_json::from_value(proof["job_origin"].clone())?)?;
    let view = adapter.validate_job(&job)?;
    ensure!(
        view.phase >= 3
            && job.utxo.amount == KAS
            && view.network == crate::governance::network_id("kaspa-mainnet"),
        "closed mainnet refund anchor required"
    );
    chain.header(anchor, true)?;
    Ok(
        json!({"financial_proof_only":true,"profile":crate::fifty_manifest::PROFILE_V2,
        "job_txid":proof["genesis_txid"],"job_covenant_id":job.id()?.to_string(),
        "current_outpoint":public_cell(&job)["outpoint"],"manifest_hash":hex::encode(view.manifest_hash),
        "live_anchor":true,"native_cells":{"job":job},"job_origin":proof["job_origin"],"anchor":anchor}),
    )
}
pub(super) fn head_from_row(row: &Value, chain: &crate::chain::Chain) -> Result<Value> {
    chain.state()?;
    let anchor = protocol::hex32(&row["anchor"])?;
    chain.header(anchor, true)?;
    let record = &row["record"];
    let manifest = &record["manifest"];
    crate::fifty_manifest::validate(manifest)?;
    let archived: ChainCell = serde_json::from_value(record["job"].clone())?;
    let reclaimed = !record["anchor_spent"].is_null();
    let job = if reclaimed {
        ensure!(row["status"] == "closed", "reclaimed record must be closed");
        chain.header(protocol::hex32(&record["anchor_spent"]["anchor"])?, true)?;
        archived
    } else {
        chain
            .live_fifty_cell(&archived)?
            .context("job head changed; wait for accepted-chain rescan")?
    };
    let adapter = crate::fifty::adapter_for_cell(&job)?;
    adapter.validate_job_origin(&job, &serde_json::from_value(record["job_origin"].clone())?)?;
    let view = adapter.validate_job(&job)?;
    if reclaimed {
        ensure!(
            view.phase >= 3 && crate::fifty_v2::embedded()?.validate_job(&job).is_ok(),
            "only a closed pinned Fifty2 anchor may be reclaimed"
        );
    }
    ensure!(
        hex::encode(view.manifest_hash) == crate::fifty_manifest::hash(manifest)?
            && view.network == crate::governance::network_id("kaspa-mainnet"),
        "head manifest/network binding differs"
    );
    let mut native = json!({"job":job});
    let mut utxos = if reclaimed {
        vec![]
    } else {
        vec![public_cell(&job)]
    };
    if view.phase < 3 {
        for name in ["pledge", "token"] {
            let archived: ChainCell = serde_json::from_value(record[name].clone())?;
            let live = chain
                .live_fifty_cell(&archived)?
                .context("companion head changed; wait for scan")?;
            utxos.push(public_cell(&live));
            native[name] = serde_json::to_value(live)?;
        }
        adapter.validate_job_companions(
            &job,
            &serde_json::from_value(native["pledge"].clone())?,
            &serde_json::from_value(native["token"].clone())?,
        )?;
    }
    let mut records = vec![];
    for record in &view.records {
        let value: [u8; 41] = record[80..121].try_into()?;
        records.push(json!({"node_key":hex::encode(&record[..32]),
"stake_id":hex::encode(&record[32..64]),
"stake_amount_raw":kaspa_txscript::deserialize_i64(&record[64..72],
false)?.to_string(),
"birth_daa":kaspa_txscript::deserialize_i64(&record[72..80],
false)?.to_string(),
"value":decimal_text(&value)?}));
    }
    // Recheck selected-chain membership after all UTXO reads.
    chain.header(anchor, true)?;
    Ok(json!({"profile":manifest["profile"],
"anchor_spent":record["anchor_spent"],
"live_anchor":!reclaimed,
"job_txid":record["genesis_txid"],
"job_covenant_id":job.id()?.to_string(),
"current_outpoint":public_cell(&job)["outpoint"],
"manifest":manifest,
"phase":view.phase,
"count":view.count,
"median":if view.count==0{None}else{Some(decimal_text(&view.median)?)},
"records":records,
"utxos":utxos,
"native_cells":native,
"job_origin":record["job_origin"],
"state":job.state,
"anchor":anchor}))
}
pub(super) fn public_cell(cell: &ChainCell) -> Value {
    json!({"outpoint":{"transactionId":cell.outpoint.transaction_id.to_string(),
"index":cell.outpoint.index},
"utxoEntry":{"amount":cell.utxo.amount.to_string(),
"scriptPublicKey":{"version":cell.utxo.script_public_key.version(),
"scriptPublicKey":hex::encode(cell.utxo.script_public_key.script())},
"blockDaaScore":cell.utxo.block_daa_score.to_string(),
"isCoinbase":cell.utxo.is_coinbase,
"covenantId":cell.utxo.covenant_id.map(|c|c.to_string())}})
}

pub(super) fn capabilities(r: &Value) -> Result<Value> {
    let profile = r
        .get("profile")
        .map(|value| value.as_str().context("profile must be text"))
        .transpose()?
        .unwrap_or(crate::fifty_manifest::PROFILE);
    ensure!(
        profile == crate::fifty_manifest::PROFILE,
        "unsupported pinned profile"
    );
    let mut operations = vec![
        "fifty-make-manifest",
        "fifty-prepare-create",
        "fifty-prepare-finalize",
        "fifty-finalize",
        "fifty-head",
    ];
    if profile == crate::fifty_manifest::PROFILE_V2 {
        operations.push("fifty-prepare-anchor-reclaim");
    }
    let mut output = json!({"profile":profile,
"supported_profiles":[crate::fifty_manifest::PROFILE],
"stake_protocol":5,
"ready":true,
"operations":operations,
"source_policy":crate::fifty_manifest::SOURCE_POLICY,
"broadcast":false});
    if r["require_live_head"] == true {
        let check = (|| -> Result<()> {
            let path = std::path::Path::new(
                r["config"]
                    .as_str()
                    .context("observer configuration required")?,
            );
            let config = protocol::loads(&crate::config::read_bounded(path, 65536, false)?)?;
            ensure!(
                config["network"].as_str().unwrap_or("kaspa-mainnet") == "kaspa-mainnet",
                "observer network differs"
            );
            let database = crate::config::Config::database_path(path)?;
            crate::storage::Store::read_fifty_head(&database, &"00".repeat(32))?;
            let status = crate::storage::Store::read_status(&database)?;
            let cursor = protocol::hex32(&status["cursor"])?;
            let rpc = crate::chain::rpc::DirectRpc::new(
                config["rpc_server"].as_str().unwrap_or("127.0.0.1:16110"),
            )?;
            let chain =
                crate::chain::Chain::new(std::sync::Arc::new(rpc), std::path::Path::new("unused"));
            chain.state()?;
            let anchor = chain.header(cursor, true)?;
            let stamp = crate::config::uint(&anchor["accepted_at_ms"])?;
            let delta = crate::config::now() as i128 * 1000 - stamp as i128;
            ensure!(
                (-120000..=120000).contains(&delta),
                "observer checkpoint is stale"
            );
            Ok(())
        })();
        output["head_ready"] = json!(check.is_ok());
        if check.is_err() {
            output["reason"] = json!("observer checkpoint or synchronized RPC unavailable");
        }
    }
    Ok(output)
}
