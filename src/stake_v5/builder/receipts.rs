use super::*;

/// Payload-independent receipt recovery. State is reconstructed against the actual
/// script and canonical origin; no JSON answer-envelope compatibility is required.
pub(super) fn reclaim(
    request: &Value,
    key: &Keypair,
    builder: &TxBuilder<'_>,
    node: [u8; 32],
) -> Result<Value> {
    let state: State = serde_json::from_value(request["receipt"]["state"].clone())?;
    let mut identity = stake_from_descriptor(&request["stake"])?;
    ensure!(
        identity.node == node && identity.network == bytes32(&request["network_id"])?,
        "receipt owner/network differs"
    );
    let mut inputs = Inputs::new();
    inputs.push(&request["receipt"]["utxo"])?;
    canonical(builder, STAKE_ACTOR, state.clone(), &inputs.entries[0])?;
    let mut expected = identity.to_state()?;
    for field in [
        "receipt",
        "birthDaa",
        "jobId",
        "answerHash",
        "round",
        "totalAtoms",
    ] {
        expected.insert(
            field.into(),
            state.get(field).context("receipt state field")?.clone(),
        );
    }
    ensure!(expected == state, "receipt immutable identity differs");
    ensure!(
        state.get("receipt") == Some(&ArtifactValue::Bool(true)),
        "receipt required"
    );
    identity.birth_daa = 0;
    ensure!(
        inputs.entries[0].amount == RECEIPT_CARRIER
            && inputs.entries[0].covenant_id.map(|h| h.as_bytes())
                == Some(canonical_stake_id(builder, &identity)?),
        "receipt carrier/origin differs"
    );
    let cash = inputs.funding(request, &node)?;
    finish(request, key, &inputs, |fee, signatures| {
        let signature = signatures.map_or(vec![0; 65], |s| s[0].clone());
        let context = TxContext::new().actor_input(
            STAKE_ACTOR,
            state.clone(),
            EntryCall::new("reclaim").args(args![
                signature,
                identity.origin_author.txid.to_vec(),
                identity.origin_author.index as i64,
                0i64
            ]),
            inputs.points[0],
            inputs.entries[0].clone(),
            0,
        );
        let context = inputs
            .add_funding(context, signatures)?
            .output(native::p2pk(&node), None, RECEIPT_CARRIER)
            .output(native::p2pk(&node), None, change(cash, 0, fee)?);
        Ok(builder.build_unsigned(&context)?)
    })
}
pub(super) fn attest(
    request: &Value,
    key: &Keypair,
    builder: &TxBuilder<'_>,
    node: [u8; 32],
) -> Result<Value> {
    use sha2::{Digest, Sha256};
    let (mut inputs, current, next, locked) = read_stake(request, builder, node)?;
    let job = bytes32(&request["job_id"])?;
    let round = uint(&request["round"])?;
    let payload = hex::decode(
        request["payload_hex"]
            .as_str()
            .context("answer payload required")?,
    )?;
    let mut receipt = next.to_state()?;
    receipt.insert("receipt".into(), ArtifactValue::Bool(true));
    receipt.insert("jobId".into(), ArtifactValue::Bytes(job.to_vec()));
    receipt.insert(
        "answerHash".into(),
        ArtifactValue::Bytes(Sha256::digest(&payload).to_vec()),
    );
    receipt.insert(
        "round".into(),
        ArtifactValue::Bytes(round.to_le_bytes().to_vec()),
    );
    let target = locked_token_state(builder, &next)?;
    let cash = inputs.funding(request, &node)?;
    let p = finish(request, key, &inputs, |fee, signatures| {
        let sig = signatures.map_or(vec![0; 65], |s| s[0].clone());
        let context = TxContext::new()
            .actor_input(
                STAKE_ACTOR,
                current.to_state()?,
                EntryCall::new("attest").args(args![
                    sig,
                    current.origin_author.txid.to_vec(),
                    current.origin_author.index as i64,
                    job.to_vec(),
                    round.to_le_bytes().to_vec()
                ]),
                inputs.points[0],
                inputs.entries[0].clone(),
                0,
            )
            .actor_input(
                TOKEN_ACTOR,
                locked.clone(),
                EntryCall::new("transfer").args(args![vec![target.clone()], vec![0u8, 0]]),
                inputs.points[1],
                inputs.entries[1].clone(),
                0,
            );
        let context = inputs
            .add_funding(context, signatures)?
            .actor_output(
                STAKE_ACTOR,
                next.to_state()?,
                CovenantBinding::new(0, inputs.entries[0].covenant_id.context("stake id")?),
                CARRIER,
            )
            .actor_output(
                TOKEN_ACTOR,
                target.clone(),
                CovenantBinding::new(1, crate::chain::contracts::TOKEN_ID.parse()?),
                inputs.entries[1].amount,
            )
            .actor_output(
                STAKE_ACTOR,
                receipt.clone(),
                CovenantBinding::new(0, inputs.entries[0].covenant_id.context("stake id")?),
                RECEIPT_CARRIER,
            )
            .output(
                native::p2pk(&node),
                None,
                change(cash, RECEIPT_CARRIER, fee)?,
            )
            .payload(payload.clone());
        Ok(builder.build_unsigned(&context)?)
    })?;
    let mut p = p;
    descriptor(&mut p, &next)?;
    let tx: Transaction =
        crate::chain::rpc::to_native_transaction(&p["transaction"])?.try_into()?;
    p["receipt"] = json!({"state":receipt,"utxo":proof_for(&tx,2)});
    Ok(p)
}
