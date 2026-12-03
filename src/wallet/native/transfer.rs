use super::*;

pub(super) fn send(r: &Value, k: &Keypair) -> Result<Value> {
    let key = k.x_only_public_key().0.serialize();
    if r["node_key"] != hex::encode(key) {
        return Err("operator key mismatch".into());
    }
    let recipient = kaspa_addresses::Address::try_from(txt(&r["recipient"])?)?;
    if recipient.prefix != kaspa_addresses::Prefix::Mainnet {
        return Err("recipient network differs".into());
    }
    let token = r["operation"] == "send-token";
    let recipient_script = match recipient.version {
        kaspa_addresses::Version::PubKey => {
            secp256k1::XOnlyPublicKey::from_slice(&recipient.payload)?;
            p2pk(&recipient.payload)
        }
        kaspa_addresses::Version::ScriptHash => {
            let mut s = vec![0xaa, 32];
            s.extend(recipient.payload.iter());
            s.push(0x87);
            ScriptPublicKey::new(0, s.into())
        }
        _ => return Err("recipient address type unsupported".into()),
    };
    if token && recipient.version != kaspa_addresses::Version::PubKey {
        return Err("token recipient must be a Schnorr public-key address".into());
    }
    let amount = uint(&r["amount_raw"])?;
    if amount == 0 || amount > i64::MAX as u64 {
        return Err("positive signed64 transfer amount required".into());
    }
    let art: Artifact = serde_json::from_slice(ART)?;
    let bundle = ArtifactBundle::new(&art)?;
    let builder = TxBuilder::from_bundle(&bundle)?;
    let mut entries = vec![];
    let mut points = vec![];
    let mut states = vec![];
    let mut seen = BTreeSet::new();
    let mut total_tokens = 0i64;
    if token {
        for row in r["token_utxos"]
            .as_array()
            .filter(|v| !v.is_empty() && v.len() <= 3)
            .ok_or("one to three token inputs required")?
        {
            let n = uint(&row["amount_raw"])?;
            if n == 0 || n > i64::MAX as u64 {
                return Err("invalid token amount".into());
            }
            let (point, u) = entry(row)?;
            if !seen.insert(point.to_string()) || u.covenant_id != Some(TOKEN.parse()?) {
                return Err("duplicate or foreign token".into());
            }
            let state = st(n as i64, &key, 0);
            let expected = builder.covenant_utxo(
                "KCC20",
                state.clone(),
                u.amount,
                u.block_daa_score,
                false,
                u.covenant_id,
            )?;
            if expected.script_public_key != u.script_public_key {
                return Err("token owner or amount differs".into());
            }
            total_tokens = total_tokens.checked_add(n as i64).ok_or("token overflow")?;
            states.push(state);
            points.push(point);
            entries.push(u);
        }
    }
    if token && total_tokens < amount as i64 {
        return Err("insufficient tokens".into());
    }
    let token_count = entries.len();
    for row in r["funding_utxos"]
        .as_array()
        .filter(|v| !v.is_empty())
        .ok_or("funding inputs required")?
    {
        let (point, u) = entry(row)?;
        if !seen.insert(point.to_string()) {
            return Err("duplicate KAS input".into());
        }
        if u.covenant_id.is_some() || u.script_public_key != p2pk(&key) {
            return Err("funding must be ordinary same-key KAS".into());
        }
        points.push(point);
        entries.push(u);
    }
    let total = entries
        .iter()
        .try_fold(0u64, |a, u| a.checked_add(u.amount).ok_or("KAS overflow"))?;
    let mut next = if token {
        vec![st(amount as i64, &recipient.payload, 0)]
    } else {
        vec![]
    };
    if token && total_tokens > amount as i64 {
        next.push(st(total_tokens - amount as i64, &key, 0))
    }
    let carrier = 100_000_000u64;
    let cost = if token {
        carrier * next.len() as u64
    } else {
        amount
    };
    let assemble = |fee: u64, sigs: Option<&Vec<Vec<u8>>>| -> Result<Transaction> {
        let dummy = vec![0u8; 65];
        let sig = |i: usize| sigs.map_or(dummy.clone(), |s| s[i].clone());
        let mut ctx = TxContext::new();
        // Delegators do not take the leader's normal-path witness prefix.
        for (i, u) in entries.iter().enumerate() {
            if i < token_count {
                let call = if i == 0 {
                    let mut witness = vec![0];
                    witness.extend(sig(i));
                    EntryCall::new("transfer").args(args![next.as_slice(), witness])
                } else {
                    EntryCall::new("transfer_delegator").args(args![sig(i)])
                };
                ctx = ctx.actor_input("KCC20", states[i].clone(), call, points[i], u.clone(), 0)
            } else {
                ctx = ctx.input(
                    points[i],
                    u.clone(),
                    ScriptBuilder::new().add_data(&sig(i))?.drain(),
                    0,
                )
            }
        }
        if token {
            for state in &next {
                ctx = ctx.actor_output(
                    "KCC20",
                    state.clone(),
                    CovenantBinding::new(0, TOKEN.parse()?),
                    carrier,
                )
            }
        } else {
            ctx = ctx.output(recipient_script.clone(), None, amount)
        }
        let change = total
            .checked_sub(cost)
            .and_then(|v| v.checked_sub(fee))
            .filter(|v| *v >= 10000)
            .ok_or("insufficient KAS for transfer, fee and change")?;
        ctx = ctx.output(p2pk(&key), None, change);
        let mut tx = builder.build_unsigned(&ctx)?;
        for (i, input) in tx.inputs.iter_mut().enumerate() {
            input.compute_commit = ComputeBudget(if i < token_count { 100 } else { 10 }).into()
        }
        mass(&mut tx, &entries)?;
        Ok(tx)
    };
    let fee_policy = FeePolicy::from_request(r)?;
    let ceiling = uint(&r["max_fee_sompi"])?;
    if ceiling == 0 {
        return Err("fee limits invalid".into());
    }
    let mut fee = 10000u64;
    for _ in 0..32 {
        let tx = assemble(fee, None)?;
        let mut measured = tx.clone();
        let m = mass(&mut measured, &entries)?;
        let needed = fee_policy.required(m, &measured)?;
        if needed > ceiling {
            return Err(crate::wallet::FeeCeilingExceeded {
                required: needed,
                ceiling,
            }
            .into());
        }
        if fee < needed {
            fee = needed;
            continue;
        }
        let populated = PopulatedTransaction::new(&tx, entries.clone());
        let mut signatures = vec![];
        for i in 0..entries.len() {
            let h = calc_schnorr_signature_hash(
                &populated,
                i,
                SIG_HASH_ALL,
                &SigHashReusedValuesUnsync::new(),
            );
            let signature =
                SECP256K1.sign_schnorr_no_aux_rand(&Message::from_digest_slice(&h.as_bytes())?, k);
            let mut value = signature.as_ref().to_vec();
            value.push(1);
            signatures.push(value)
        }
        let signed = assemble(fee, Some(&signatures))?;
        let mut executed = signed.clone();
        argent_runtime::execute_transaction_with_covenants(&mut executed, entries.clone())?;
        for (a, b) in signed.inputs.iter().zip(&executed.inputs) {
            if a.compute_commit.compute_budget().unwrap_or_default()
                < b.compute_commit.compute_budget().unwrap_or_default()
            {
                return Err("transfer compute exceeded".into());
            }
        }
        return Ok(json!({
        "txid":signed.id().to_string(),
        "transaction":rpc(&signed),
        "fee_sompi":fee.to_string(),
        "mass":m,
        "inputs":points.iter().map(|p|json!({
        "txid":p.transaction_id.to_string(),
        "index":p.index
        })).collect::<Vec<_>>(),
        "vm_checked":true
        }));
    }
    Err("transfer fee convergence failed".into())
}
