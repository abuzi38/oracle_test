//! Local-wallet entry into the same paid-job builder used by KasWare.
use super::*;
pub(super) fn build(r: &Value, key: &Keypair) -> Result<Value> {
    let owner = hex::encode(key.x_only_public_key().0.serialize());
    if r["node_key"] != owner {
        return Err("job wallet key differs".into());
    }
    let compiler = r["compiler_path"]
        .as_str()
        .map(std::ffi::OsString::from)
        .or_else(|| std::env::var_os("ORACLE_NODE_COMPILER"))
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            let adjacent = std::env::current_exe()
                .unwrap_or_default()
                .with_file_name("silverc");
            if adjacent.is_file() {
                adjacent
            } else {
                std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("bin/silverc")
            }
        });
    let mut request = r.clone();
    request["public_key"] = json!(owner);
    request["address"] = identity(key)["address"].clone();
    request["operation"] = json!(if r["operation"] == "job-create" {
        "prepare-create"
    } else {
        "prepare-refund"
    });
    let prepared = crate::job_builder::run(&request, &compiler).map_err(|e| e.to_string())?;
    if uint(&prepared["total_fee_sompi"])? > uint(&r["max_fee_sompi"])? {
        return Err("job fee ceiling exceeded".into());
    }
    let native = crate::chain::rpc::to_native_transaction(&prepared["transaction"])
        .map_err(|_| "invalid prepared job transaction")?;
    let tx: Transaction = native
        .try_into()
        .map_err(|_| "invalid job consensus transaction")?;
    let mut safe: Value = serde_json::from_str(txt(&prepared["wallet_transaction_json"])?)?;
    let input_proofs = if r["operation"] == "job-create" {
        request["token_utxos"]
            .as_array()
            .ok_or("job token inputs")?
            .iter()
            .chain(
                request["funding_utxos"]
                    .as_array()
                    .ok_or("job funding inputs")?,
            )
            .collect::<Vec<_>>()
    } else {
        request["genesis_utxos"]
            .as_array()
            .ok_or("job genesis inputs")?
            .iter()
            .chain(std::iter::once(&request["payment_utxo"]))
            .chain(
                request["funding_utxos"]
                    .as_array()
                    .ok_or("job funding inputs")?,
            )
            .collect::<Vec<_>>()
    };
    let entries = input_proofs
        .iter()
        .map(|v| entry(v).map(|(_, u)| u))
        .collect::<Result<Vec<_>>>()?;
    let populated = PopulatedTransaction::new(&tx, entries);
    for input in prepared["sign_inputs"].as_array().ok_or("sign inputs")? {
        let index = input["index"].as_u64().ok_or("sign input index")? as usize;
        let hash = calc_schnorr_signature_hash(
            &populated,
            index,
            SIG_HASH_ALL,
            &SigHashReusedValuesUnsync::new(),
        );
        let signature =
            SECP256K1.sign_schnorr_no_aux_rand(&Message::from_digest_slice(&hash.as_bytes())?, key);
        let mut bytes = signature.as_ref().to_vec();
        bytes.push(1);
        safe["inputs"][index]["signatureScript"] =
            json!(hex::encode(ScriptBuilder::new().add_data(&bytes)?.drain()));
    }
    let finalized=crate::job_builder::run(&json!({"operation":"finalize","prepared":prepared,"signed_tx_json":serde_json::to_string(&safe)?}),&compiler).map_err(|e|e.to_string())?;
    let mut result = finalized;
    result["txid"] = result["transaction_id"].clone();
    result["fee_sompi"] = result["total_fee_sompi"].clone();
    result["vm_checked"] = result["vm_verified"].clone();
    result["mass"] = json!(txt(&result["mass"])?.parse::<u64>()?);
    result["inputs"]=json!(tx.inputs.iter().map(|i|json!({"txid":i.previous_outpoint.transaction_id.to_string(),"index":i.previous_outpoint.index})).collect::<Vec<_>>());
    Ok(result)
}
