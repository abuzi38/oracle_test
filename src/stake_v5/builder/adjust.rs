use super::*;

pub(super) fn withdraw(
    request: &Value,
    key: &Keypair,
    builder: &TxBuilder<'_>,
    node: [u8; 32],
) -> Result<Value> {
    let (mut inputs, current, _next, locked) = read_stake(request, builder, node)?;
    let total = inputs.funding(request, &node)?;
    let target = owned_state(node, current.amount_atoms)?;
    finish(request, key, &inputs, |fee, signatures| {
        let signature = signatures.map_or(vec![0; 65], |s| s[0].clone());
        let context = TxContext::new()
            .actor_input(
                STAKE_ACTOR,
                current.to_state()?,
                EntryCall::new("withdraw").args(args![
                    signature,
                    current.origin_author.txid.to_vec(),
                    current.origin_author.index as i64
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
                TOKEN_ACTOR,
                target.clone(),
                CovenantBinding::new(1, crate::chain::contracts::TOKEN_ID.parse()?),
                inputs.entries[1].amount,
            )
            .output(native::p2pk(&node), None, CARRIER)
            .output(native::p2pk(&node), None, change(total, 0, fee)?);
        Ok(builder.build_unsigned(&context)?)
    })
}
pub(super) fn adjust(
    request: &Value,
    key: &Keypair,
    builder: &TxBuilder<'_>,
    node: [u8; 32],
    increase: bool,
) -> Result<Value> {
    let (mut inputs, current, _, locked) = read_stake(request, builder, node)?;
    let delta = uint(&request["amount_raw"])?;
    ensure!(delta > 0, "positive quantity required");
    let mut next = current.clone();
    next.birth_daa = 0;
    next.amount_atoms = if increase {
        current
            .amount_atoms
            .checked_add(delta)
            .context("stake amount overflow")?
    } else {
        current
            .amount_atoms
            .checked_sub(delta)
            .filter(|n| *n > 0)
            .context("partial withdrawal must leave a positive stake")?
    };
    let target = locked_token_state(builder, &next)?;
    let mut owned = vec![];
    let mut atoms = current.amount_atoms;
    let mut carrier = inputs.entries[1].amount;
    if increase {
        let tokens=request["token_utxos"].as_array().filter(|v|(1..=2).contains(&v.len())).context("topup requires one or two owned token inputs; consolidate fragmented holdings first")?;
        for token in tokens {
            let n = uint(&token["amount_raw"])?;
            let state = owned_state(node, n)?;
            let i = inputs.push(token)?;
            ensure!(
                inputs.entries[i].covenant_id == Some(crate::chain::contracts::TOKEN_ID.parse()?),
                "wrong token covenant"
            );
            canonical(builder, TOKEN_ACTOR, state.clone(), &inputs.entries[i])?;
            atoms = atoms.checked_add(n).context("token amount overflow")?;
            carrier = carrier
                .checked_add(inputs.entries[i].amount)
                .context("carrier overflow")?;
            owned.push(state);
        }
        ensure!(
            atoms >= next.amount_atoms && atoms <= i64::MAX as u64,
            "insufficient or overflowing tokens"
        );
    }
    let return_atoms = if increase {
        atoms - next.amount_atoms
    } else {
        delta
    };
    let mut targets = vec![target.clone()];
    if return_atoms > 0 {
        targets.push(owned_state(node, return_atoms)?);
    }
    let cash = inputs.funding(request, &node)?;
    let prepared = finish(request, key, &inputs, |fee, signatures| {
        let signature = signatures.map_or(vec![0; 65], |s| s[0].clone());
        let mut context = TxContext::new()
            .actor_input(
                STAKE_ACTOR,
                current.to_state()?,
                EntryCall::new(if increase { "topup" } else { "reduce" }).args(args![
                    signature,
                    current.origin_author.txid.to_vec(),
                    current.origin_author.index as i64,
                    next.amount_atoms as i64
                ]),
                inputs.points[0],
                inputs.entries[0].clone(),
                0,
            )
            .actor_input(
                TOKEN_ACTOR,
                locked.clone(),
                EntryCall::new("transfer").args(args![targets.clone(), vec![0u8, 0]]),
                inputs.points[1],
                inputs.entries[1].clone(),
                0,
            );
        for (j, state) in owned.iter().enumerate() {
            let i = j + 2;
            let signature = signatures.map_or(vec![0; 65], |s| s[i].clone());
            context = context.actor_input(
                TOKEN_ACTOR,
                state.clone(),
                EntryCall::new("transfer_delegator").args(args![signature]),
                inputs.points[i],
                inputs.entries[i].clone(),
                0,
            );
        }
        context = inputs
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
                carrier,
            );
        if return_atoms > 0 {
            context = context.actor_output(
                TOKEN_ACTOR,
                targets[1].clone(),
                CovenantBinding::new(1, crate::chain::contracts::TOKEN_ID.parse()?),
                CARRIER,
            );
        }
        context = context.output(
            native::p2pk(&node),
            None,
            change(cash, if return_atoms > 0 { CARRIER } else { 0 }, fee)?,
        );
        Ok(builder.build_unsigned(&context)?)
    })?;
    let mut result = prepared;
    descriptor(&mut result, &next)?;
    Ok(result)
}
