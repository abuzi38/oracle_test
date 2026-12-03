use super::*;

pub(super) fn register(
    request: &Value,
    key: &Keypair,
    builder: &TxBuilder<'_>,
    node: [u8; 32],
) -> Result<Value> {
    let amount = uint(&request["amount_raw"])?;
    let network = bytes32(&request["network_id"])?;
    let mut inputs = Inputs::new();
    let total = inputs.funding(request, &node)?;
    let funding_count = inputs.points.len();
    let stake = StakeState::new(
        network,
        node,
        amount,
        Outpoint::from_native(inputs.points[0]),
    )?;
    let target = locked_token_state(builder, &stake)?;
    let token_list = request["token_utxos"]
        .as_array()
        .filter(|v| (1..=3).contains(&v.len()))
        .context("one to three token inputs required")?;
    let mut token_states = vec![];
    let mut total_atoms = 0u64;
    let mut carrier = 0u64;
    for token in token_list {
        let atoms = uint(&token["amount_raw"])?;
        let state = owned_state(node, atoms)?;
        let index = inputs.push(token)?;
        ensure!(
            inputs.entries[index].covenant_id == Some(crate::chain::contracts::TOKEN_ID.parse()?),
            "wrong token covenant"
        );
        canonical(builder, TOKEN_ACTOR, state.clone(), &inputs.entries[index])?;
        total_atoms = total_atoms
            .checked_add(atoms)
            .context("token amount overflow")?;
        carrier = carrier
            .checked_add(inputs.entries[index].amount)
            .context("token carrier overflow")?;
        token_states.push(state);
    }
    ensure!(
        total_atoms >= amount && total_atoms <= i64::MAX as u64,
        "insufficient or overflowing token amount"
    );
    let has_token_change = total_atoms > amount;
    let mut targets = vec![target.clone()];
    if has_token_change {
        targets.push(owned_state(node, total_atoms - amount)?);
    }
    let prepared = finish(request, key, &inputs, |fee, signatures| {
        let mut context = TxContext::new();
        for index in 0..funding_count {
            let dummy = vec![0; 65];
            let signature = signatures.map_or(&dummy, |s| &s[index]);
            context = context.input(
                inputs.points[index],
                inputs.entries[index].clone(),
                ScriptBuilder::new().add_data(signature)?.drain(),
                0,
            );
        }
        for (j, state) in token_states.iter().enumerate() {
            let index = funding_count + j;
            let signature = signatures.map_or(vec![0; 65], |s| s[index].clone());
            let call = if j == 0 {
                let mut witness = vec![0];
                witness.extend(signature);
                EntryCall::new("transfer").args(args![targets.clone(), witness])
            } else {
                EntryCall::new("transfer_delegator").args(args![signature])
            };
            context = context.actor_input(
                TOKEN_ACTOR,
                state.clone(),
                call,
                inputs.points[index],
                inputs.entries[index].clone(),
                0,
            );
        }
        context = context
            .actor_genesis_output(0, "launch::stake", STAKE_ACTOR, stake.to_state()?, CARRIER)
            .actor_output(
                TOKEN_ACTOR,
                target.clone(),
                CovenantBinding::new(
                    funding_count as u16,
                    crate::chain::contracts::TOKEN_ID.parse()?,
                ),
                carrier,
            );
        if has_token_change {
            context = context.actor_output(
                TOKEN_ACTOR,
                targets[1].clone(),
                CovenantBinding::new(
                    funding_count as u16,
                    crate::chain::contracts::TOKEN_ID.parse()?,
                ),
                CARRIER,
            );
        }
        context = context.output(
            native::p2pk(&node),
            None,
            change(
                total,
                CARRIER + if has_token_change { CARRIER } else { 0 },
                fee,
            )?,
        );
        Ok(builder.build_unsigned(&context)?)
    })?;
    let mut prepared = prepared;
    descriptor(&mut prepared, &stake)?;
    Ok(prepared)
}
