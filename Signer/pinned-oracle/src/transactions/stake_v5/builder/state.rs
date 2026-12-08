use super::*;

pub(crate) fn descriptor(prepared: &mut Value, stake: &StakeState) -> Result<()> {
    let mut value = json!({
        "protocol": PROTOCOL,
        "network_id": hex::encode(stake.network),
        "node_key": hex::encode(stake.node),
        "amount_raw": stake.amount_atoms.to_string(),
        "birth_daa": stake.birth_daa.to_string(),
        "genesis_atoms": stake.genesis_atoms.to_string(),
        "genesis_author": {"transactionId":hex::encode(stake.origin_author.txid),"index":stake.origin_author.index}
    });
    for (field, index) in [("gate", 0usize), ("token", 1usize)] {
        let output = &prepared["transaction"]["outputs"][index];
        value[field] = json!({
            "outpoint": {"transactionId":prepared["txid"],"index":index},
            "utxoEntry": {"amount":output["amount"],"scriptPublicKey":output["scriptPublicKey"],"blockDaaScore":"0","isCoinbase":false,"covenantId":output["covenant"]["covenantId"]}
        });
    }
    prepared["stake_state"] = value;
    Ok(())
}
pub fn stake_from_descriptor(value: &Value) -> Result<StakeState> {
    ensure!(value["protocol"] == PROTOCOL, "stake protocol differs");
    let state = StakeState {
        network: bytes32(&value["network_id"])?,
        node: bytes32(&value["node_key"])?,
        amount_atoms: uint(&value["amount_raw"])?,
        birth_daa: uint(&value["birth_daa"])?,
        genesis_atoms: uint(&value["genesis_atoms"])?,
        origin_author: Outpoint {
            txid: bytes32(&value["genesis_author"]["transactionId"])?,
            index: value["genesis_author"]["index"]
                .as_u64()
                .filter(|n| *n <= u32::MAX as u64)
                .context("invalid genesis author index")? as u32,
        },
    };
    state.to_state()?;
    Ok(state)
}
/// Native CovenantID is reconstructed from the one-output uninitialized Gate
/// genesis, not taken on faith from a node-provided state descriptor.
pub fn canonical_stake_id(builder: &TxBuilder<'_>, stake: &StakeState) -> Result<[u8; 32]> {
    let mut initial = stake.clone();
    initial.birth_daa = 0;
    initial.amount_atoms = initial.genesis_atoms;
    let tx = builder.build_unsigned(
        &TxContext::new()
            .input(
                stake.origin_author.native()?,
                UtxoEntry::new(CARRIER, native::p2pk(&stake.node), 0, false, None),
                vec![],
                0,
            )
            .actor_genesis_output(
                0,
                "launch::stake",
                STAKE_ACTOR,
                initial.to_state()?,
                CARRIER,
            ),
    )?;
    Ok(tx.outputs[0]
        .covenant
        .context("missing genesis covenant")?
        .covenant_id
        .as_bytes())
}
pub(super) fn read_stake(
    request: &Value,
    builder: &TxBuilder<'_>,
    node: [u8; 32],
) -> Result<(Inputs, StakeState, StakeState, State)> {
    let current = stake_from_descriptor(&request["stake"])?;
    ensure!(
        current.node == node && current.network == bytes32(&request["network_id"])?,
        "stake ownership or network differs"
    );
    let mut inputs = Inputs::new();
    inputs.push(&request["stake"]["gate"])?;
    inputs.push(&request["stake"]["token"])?;
    ensure!(
        inputs.points[0].index == 0
            && inputs.points[1].index == 1
            && inputs.points[0].transaction_id == inputs.points[1].transaction_id,
        "stake pair identity differs"
    );
    ensure!(
        inputs.entries[0].amount == CARRIER,
        "stake Gate carrier differs"
    );
    ensure!(
        inputs.entries[1].covenant_id == Some(crate::chain::contracts::TOKEN_ID.parse()?),
        "wrong token covenant"
    );
    ensure!(
        inputs.entries[0].covenant_id.map(|h| h.as_bytes().to_vec())
            == Some(canonical_stake_id(builder, &current)?.to_vec()),
        "stake canonical genesis differs"
    );
    canonical(
        builder,
        STAKE_ACTOR,
        current.to_state()?,
        &inputs.entries[0],
    )?;
    let locked = locked_token_state(builder, &current)?;
    canonical(builder, TOKEN_ACTOR, locked.clone(), &inputs.entries[1])?;
    let mut next = current.clone();
    if next.birth_daa == 0 {
        next.birth_daa = inputs.entries[0].block_daa_score;
        ensure!(
            next.birth_daa > 0 && inputs.entries[1].block_daa_score == next.birth_daa,
            "initial stake has no shared confirmed birth"
        );
    }
    ensure!(
        next.birth_daa <= i64::MAX as u64 - MATURITY_DAA,
        "stake birth overflow"
    );
    Ok((inputs, current, next, locked))
}
