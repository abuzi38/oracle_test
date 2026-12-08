use super::*;

pub(super) fn wallet(p: &PreparedTransaction) -> Result<Value> {
    let mut safe = boxed(wire::safe(&p.transaction, &p.entries))?;
    for input in safe["inputs"].as_array_mut().context("wallet inputs")? {
        input["signatureScript"] = json!("");
    }
    Ok(safe)
}
pub(super) fn signatures(
    r: &Value,
    p: &PreparedTransaction,
    expected: &Value,
    owner: &[u8; 32],
) -> Result<BTreeMap<usize, Vec<u8>>> {
    let raw = r["signed_tx_json"]
        .as_str()
        .context("signed wallet JSON required")?;
    let sdk = kaspa_consensus_client::Transaction::deserialize_from_safe_json(raw)?;
    let normalized: Value = serde_json::from_str(&sdk.serialize_to_json_safe()?)?;
    let mut actual = protocol::loads(raw.as_bytes())?;
    ensure!(actual == normalized, "wallet SafeJSON is noncanonical");
    let inputs = actual["inputs"].as_array_mut().context("wallet inputs")?;
    ensure!(
        inputs.len() == p.transaction.inputs.len(),
        "wallet changed input count"
    );
    let populated = PopulatedTransaction::new(&p.transaction, p.entries.clone());
    let mut signatures = BTreeMap::new();
    for (i, input) in inputs.iter_mut().enumerate() {
        let raw = hex::decode(
            input["signatureScript"]
                .as_str()
                .context("signature script")?,
        )?;
        if p.signature_slots.contains(&i) {
            ensure!(
                raw.len() == 66 && raw[0] == 65 && raw[65] == 1,
                "wallet must return P2PK Schnorr SIGALL"
            );
            let h = calc_schnorr_signature_hash(
                &populated,
                i,
                SIG_HASH_ALL,
                &SigHashReusedValuesUnsync::new(),
            );
            SECP256K1.verify_schnorr(
                &Signature::from_slice(&raw[1..65])?,
                &Message::from_digest_slice(&h.as_bytes())?,
                &XOnlyPublicKey::from_slice(owner)?,
            )?;
            signatures.insert(i, raw[1..].to_vec());
        } else {
            ensure!(raw.is_empty(), "wallet signed a public covenant input");
        }
        input["signatureScript"] = json!("");
    }
    ensure!(actual == *expected, "wallet changed non-signature fields");
    Ok(signatures)
}
pub(super) fn validate_signed(tx: &Transaction, p: &PreparedTransaction) -> Result<()> {
    let mut measured = tx.clone();
    argent_runtime::execute_transaction_with_covenants(&mut measured, p.entries.clone())?;
    for (index, (a, b)) in tx.inputs.iter().zip(&measured.inputs).enumerate() {
        ensure!(
            a.compute_commit
                .compute_budget()
                .context("compute budget missing")?
                >= b.compute_commit
                    .compute_budget()
                    .context("measured compute budget")?,
            "committed compute budget too low at input {index}: committed {:?}, measured {:?}",
            a.compute_commit.compute_budget(),
            b.compute_commit.compute_budget()
        );
    }
    Ok(())
}

pub(super) fn input_cells(p: &PreparedTransaction) -> Result<Vec<Value>> {
    Ok(p.transaction
        .inputs
        .iter()
        .zip(&p.entries)
        .map(|(i, u)| {
            json!({"outpoint":{"transactionId":i.previous_outpoint.transaction_id.to_string(),
"index":i.previous_outpoint.index},
"utxoEntry":{"amount":u.amount.to_string(),
"scriptPublicKey":{"version":u.script_public_key.version(),
"scriptPublicKey":hex::encode(u.script_public_key.script())},
"blockDaaScore":u.block_daa_score.to_string(),
"isCoinbase":u.is_coinbase,
"covenantId":u.covenant_id.map(|c|c.to_string())}})
        })
        .collect())
}
