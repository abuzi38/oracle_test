use super::*;

pub(super) fn request(r: &Value, fee: u64) -> Result<(Value, PreparedTransaction)> {
    let k = key(r)?;
    let script = p2pk(&k);
    let profile = r["manifest"]["profile"]
        .as_str()
        .context("manifest profile required")?;
    ensure!(
        crate::fifty_manifest::is_supported(&r["manifest"]["profile"]),
        "unsupported Fifty profile"
    );
    let server_clock = profile == crate::fifty_manifest::PROFILE_V3;
    let four = profile == crate::fifty_manifest::PROFILE_V4;
    let adapter = if four {
        crate::fifty_v4::embedded()?
    } else if server_clock {
        crate::fifty_v3::embedded()?
    } else {
        crate::fifty_v2::embedded()?
    };
    if let Some(selected) = r.get("contract_profile").and_then(Value::as_str) {
        ensure!(
            selected
                == if four {
                    "fifty-v4"
                } else if server_clock {
                    "fifty-v3"
                } else {
                    "fifty-v2"
                },
            "manifest and selected pinned contract differ"
        );
    }
    if let Some(address) = r.get("address") {
        let actual = kaspa_txscript::extract_script_pub_key_address(
            &script,
            kaspa_addresses::Prefix::Mainnet,
        )?
        .to_string();
        ensure!(
            address.as_str() == Some(actual.as_str()),
            "wallet address and public key differ"
        );
    }
    let manifest = &r["manifest"];
    crate::fifty_manifest::validate(manifest)?;
    ensure!(
        manifest["owner"] == r["public_key"],
        "wallet differs from manifest owner"
    );
    let operation = r["operation"].as_str().context("operation")?;
    let funding = r["funding_utxos"].as_array().context("funding required")?;
    ensure!(
        !funding.is_empty() && funding.len() <= 20,
        "funding input limit"
    );
    let select_funding = |cost: u64| -> Result<(FundingInput, Vec<FundingInput>)> {
        let mut selected = Vec::new();
        let mut total = 0u64;
        for input in funding {
            let (point, entry) = boxed(wire::cell(input))?;
            ensure!(
                entry.covenant_id.is_none()
                    && !entry.is_coinbase
                    && entry.script_public_key == script
                    && entry.amount > 0,
                "funding must be positive ordinary same-owner KAS"
            );
            total = total
                .checked_add(entry.amount)
                .context("funding total overflow")?;
            selected.push(FundingInput {
                outpoint: point,
                utxo: entry,
                change_script: script.clone(),
                fee: 0,
            });
            if total > cost.checked_add(fee).context("funding target overflow")? {
                break;
            }
        }
        ensure!(
            total > cost + fee && !selected.is_empty(),
            "insufficient combined ordinary KAS funding"
        );
        let mut funding = selected.remove(0);
        funding.fee = fee;
        Ok((funding, selected))
    };
    if operation == "fifty-prepare-create" {
        let tokens = r["token_utxos"]
            .as_array()
            .context("token inputs required")?;
        ensure!(
            !tokens.is_empty() && tokens.len() <= 20,
            "token input limit"
        );
        let mut verified = Vec::new();
        for input in tokens {
            let (point, entry) = boxed(wire::cell(input))?;
            let amount = protocol::money(&input["amount_raw"])?;
            ensure!(
                amount > 0 && amount <= i64::MAX as u64,
                "invalid token amount"
            );
            let token = ChainCell {
                actor: TOKEN_ACTOR.into(),
                outpoint: point,
                utxo: entry,
                state: argent_runtime::state! {amount:amount as i64,owner:k.to_vec(),owner_scheme:0u8,borrow_scheme:0u8,borrow_guard:vec![0;32],extension_commitment:vec![0;32]},
            };
            adapter.validate_cell(&token)?;
            ensure!(token.id()?.to_string() == TOKEN, "wrong pledge token ID");
            verified.push(token);
        }
        verified.sort_by_key(|t| {
            std::cmp::Reverse(match t.state.get("amount") {
                Some(argent_runtime::ArtifactValue::Int(n)) => *n,
                _ => 0,
            })
        });
        let mut selected = Vec::new();
        let mut atoms = 0i64;
        for token in verified.into_iter().take(3) {
            atoms = atoms
                .checked_add(match token.state.get("amount") {
                    Some(argent_runtime::ArtifactValue::Int(n)) => *n,
                    _ => 0,
                })
                .context("token amount overflow")?;
            selected.push(token);
            if atoms >= PLEDGE_ATOMS {
                break;
            }
        }
        ensure!(
            atoms >= PLEDGE_ATOMS,
            "insufficient tokens in three inputs; consolidate fragmented token UTXOs first (KCC rule)"
        );
        let carrier = selected
            .iter()
            .try_fold(0u64, |sum, t| sum.checked_add(t.utxo.amount))
            .context("token carrier overflow")?;
        let cost = (103 * KAS + if atoms > PLEDGE_ATOMS { KAS } else { 0 }).saturating_sub(carrier);
        let (funding, extra_funding) = select_funding(cost)?;
        let token = selected.remove(0);
        let extra_tokens = selected;
        let req = GenesisRequest {
            network: crate::governance::network_id("kaspa-mainnet"),
            manifest: protocol::canonical(manifest)?,
            query_at: i64::try_from(
                manifest["query_at"]
                    .as_u64()
                    .context("query_at")?
                    .checked_mul(1000)
                    .context("query overflow")?,
            )?,
            wallet_owner: k,
            caller_id: [0; 32],
            source_count: manifest["sources"].as_array().context("sources")?.len() as i64,
            token,
            funding,
        };
        Ok((
            serde_json::to_value(&req)?,
            adapter.prepare_genesis_inputs(&req, &extra_tokens, &extra_funding)?,
        ))
    } else if operation == "fifty-prepare-anchor-reclaim" {
        let (funding, extra_funding) = select_funding(10_000)?;
        let head = &r["head"];
        let job: ChainCell = serde_json::from_value(head["native_cells"]["job"].clone())?;
        ensure!(
            job.state.get("walletOwner") == Some(&argent_runtime::ArtifactValue::Bytes(k.to_vec())),
            "anchor owner differs"
        );
        ensure!(
            job.state.get("manifestHash")
                == Some(&argent_runtime::ArtifactValue::Bytes(hex::decode(
                    crate::fifty_manifest::hash(manifest)?
                )?)),
            "head manifest differs"
        );
        let req = crate::fifty_v2::AnchorReclaimRequest {
            job,
            job_origin: serde_json::from_value(head["job_origin"].clone())?,
            consumer: None,
            funding,
        };
        Ok((
            serde_json::to_value(&req)?,
            adapter.prepare_anchor_reclaim_funded(&req, &extra_funding)?,
        ))
    } else if operation == "fifty-prepare-finalize" {
        let (funding, extra_funding) = select_funding(0)?;
        let head = &r["head"];
        let cells = head["native_cells"]
            .as_object()
            .context("head cells required")?;
        let parse = |name: &str| -> Result<ChainCell> {
            Ok(serde_json::from_value(
                cells.get(name).context("head cell missing")?.clone(),
            )?)
        };
        let job = parse("job")?;
        let pledge = parse("pledge")?;
        let token = parse("token")?;
        ensure!(
            job.state.get("walletOwner") == Some(&argent_runtime::ArtifactValue::Bytes(k.to_vec())),
            "head owner differs"
        );
        ensure!(
            job.state.get("manifestHash")
                == Some(&argent_runtime::ArtifactValue::Bytes(hex::decode(
                    crate::fifty_manifest::hash(manifest)?
                )?)),
            "head manifest differs"
        );
        let origin =
            serde_json::from_value(head["job_origin"].clone()).context("job origin required")?;
        let req = FinalizeRequest {
            job,
            pledge,
            token,
            job_origin: origin,
            consumer: None,
            funding,
        };
        Ok((
            serde_json::to_value(&req)?,
            adapter.prepare_finalize_funded(&req, &extra_funding)?,
        ))
    } else {
        bail!("unsupported wallet operation")
    }
}
pub(super) fn prepare(r: &Value) -> Result<(Value, PreparedTransaction, u64, u64)> {
    let (rate, denom) = boxed(wire::rate(r))?;
    let ceiling = r
        .get("max_fee_sompi")
        .map(protocol::money)
        .transpose()?
        .unwrap_or(50_000_000);
    ensure!(
        ceiling > 0 && ceiling <= i64::MAX as u64,
        "invalid fee ceiling"
    );
    let mut fee = 1_000_000u64.min(ceiling);
    for _ in 0..32 {
        let (native, mut p) = request(r, fee)?;
        p.prepare_for_signing()?;
        let mass = boxed(wire::masses(&mut p.transaction, &p.entries))?;
        let milli = rate
            .checked_mul(1000)
            .context("fee rate overflow")?
            .div_ceil(denom);
        let policy = boxed(crate::transactions::native::FeePolicy::from_request(
            &json!({"fee_rate_milli":milli.to_string()}),
        ))?;
        let required = boxed(policy.required(mass, &p.transaction))?.max(1_000_000);
        ensure!(
            required <= ceiling,
            "measured fee exceeds configured ceiling"
        );
        if required <= fee {
            return Ok((native, p, fee, mass));
        }
        fee = required;
    }
    bail!("fee convergence failed")
}
