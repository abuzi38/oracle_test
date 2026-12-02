//! Atomic-profile wallet bridge and public RPC head reader. No private keys or broadcasts.
use crate::{fifty::*, job_builder::transaction as wire, protocol};
use anyhow::{Context, Result, bail, ensure};
use kaspa_consensus_core::{
    hashing::{
        sighash::{SigHashReusedValuesUnsync, calc_schnorr_signature_hash},
        sighash_type::SIG_HASH_ALL,
    },
    tx::{PopulatedTransaction, Transaction},
};
use secp256k1::{Message, SECP256K1, XOnlyPublicKey, schnorr::Signature};
use serde_json::{Value, json};
use std::collections::BTreeMap;
fn boxed<T>(v: std::result::Result<T, Box<dyn std::error::Error>>) -> Result<T> {
    v.map_err(|e| anyhow::anyhow!(e.to_string()))
}
fn key(r: &Value) -> Result<[u8; 32]> {
    let bytes = hex::decode(protocol::hex32(&r["public_key"])?)?;
    XOnlyPublicKey::from_slice(&bytes)?;
    bytes.try_into().map_err(|_| anyhow::anyhow!("key length"))
}
fn p2pk(k: &[u8; 32]) -> kaspa_consensus_core::tx::ScriptPublicKey {
    let mut b = vec![32];
    b.extend(k);
    b.push(0xac);
    kaspa_consensus_core::tx::ScriptPublicKey::new(0, b.into())
}
fn request(r: &Value, fee: u64) -> Result<(Value, PreparedTransaction)> {
    let k = key(r)?;
    let script = p2pk(&k);
    let profile = r["manifest"]["profile"]
        .as_str()
        .context("manifest profile required")?;
    let adapter = if profile == crate::fifty_manifest::PROFILE_V2 {
        crate::fifty_v2::embedded()?
    } else {
        FiftyAdapter::embedded()?
    };
    if let Some(selected) = r.get("contract_profile").and_then(Value::as_str) {
        ensure!(
            selected
                == if profile == crate::fifty_manifest::PROFILE_V2 {
                    "fifty-v2"
                } else {
                    "fifty-v1"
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
        ensure!(
            profile == crate::fifty_manifest::PROFILE_V2,
            "old immutable job anchors cannot be reclaimed"
        );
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
fn prepare(r: &Value) -> Result<(Value, PreparedTransaction, u64, u64)> {
    let (rate, denom) = boxed(wire::rate(r))?;
    let ceiling = r
        .get("max_fee_sompi")
        .map(protocol::money)
        .transpose()?
        .unwrap_or(
            if r["manifest"]["profile"] == crate::fifty_manifest::PROFILE_V2 {
                50_000_000
            } else {
                25_000_000
            },
        );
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
        let policy = boxed(crate::wallet::native::FeePolicy::from_request(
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
fn wallet(p: &PreparedTransaction) -> Result<Value> {
    let mut safe = boxed(wire::safe(&p.transaction, &p.entries))?;
    for input in safe["inputs"].as_array_mut().context("wallet inputs")? {
        input["signatureScript"] = json!("");
    }
    Ok(safe)
}
fn signatures(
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
pub fn run(r: &Value) -> Result<Value> {
    match r["operation"].as_str().context("operation required")? {
        "make-manifest" | "fifty-make-manifest" => crate::fifty_manifest::make_manifest(
            &r["settings"],
            protocol::hex32(&r["public_key"])?,
            protocol::hex32(&r["nonce"])?,
        ),
        "manifest-info" => {
            let m = &r["manifest"];
            Ok(
                json!({"manifest":m,"manifest_hash":crate::fifty_manifest::hash(m)?,"activation_payload_hex":hex::encode(protocol::canonical(m)?),"reward_sompi":"200000000","max_answers":50,"pool_sompi":"10000000000","job_anchor_sompi":"100000000","pledge_token_atomic":"21000000000","source_policy":crate::fifty_manifest::SOURCE_POLICY,"broadcast":false}),
            )
        }
        "fifty-head" => head(r),
        "fifty-capabilities" => capabilities(r),
        "fifty-prepare-create" | "fifty-prepare-finalize" | "fifty-prepare-anchor-reclaim" => {
            let (native, p, fee, mass) = prepare(r)?;
            let w = wallet(&p)?;
            Ok(
                json!({"profile":r["manifest"]["profile"],"manifest":r["manifest"],"manifest_hash":crate::fifty_manifest::hash(&r["manifest"])?,"wallet_transaction_json":serde_json::to_string(&w)?,"transaction":wire::rpc(&p.transaction),"sign_inputs":p.signature_slots.iter().map(|i|json!({"index":i,"sighashType":1})).collect::<Vec<_>>(),"total_fee_sompi":fee.to_string(),"mass":mass.to_string(),"internal_state":{"request":r,"native":native,"input_utxos":input_cells(&p)?,"manifest":r["manifest"],"action":if r["operation"]=="fifty-prepare-create"{"create"}else{"refund"}},"vm_verified":false,"broadcast":false}),
            )
        }
        "fifty-finalize" => {
            let original = &r["prepared"]["internal_state"]["request"];
            let (_, p, fee, mass) = prepare(original)?;
            let expected = wallet(&p)?;
            ensure!(
                r["prepared"]["wallet_transaction_json"] == serde_json::to_string(&expected)?,
                "prepared wallet intent changed"
            );
            let sigs = signatures(r, &p, &expected, &key(original)?)?;
            let tx = p.complete_signatures(&sigs)?;
            validate_signed(&tx, &p)?;
            let mut check = tx.clone();
            ensure!(
                boxed(wire::masses(&mut check, &p.entries))? == mass
                    && check.storage_mass() == tx.storage_mass(),
                "signed mass changed"
            );
            Ok(
                json!({"profile":original["manifest"]["profile"],"vm_verified":true,"transaction_id":tx.id().to_string(),"transaction":wire::rpc(&tx),"total_fee_sompi":fee.to_string(),"next_states":p.next_states,"broadcast":false}),
            )
        }
        _ => bail!("unknown fifty operation"),
    }
}
fn validate_signed(tx: &Transaction, p: &PreparedTransaction) -> Result<()> {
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

fn input_cells(p: &PreparedTransaction) -> Result<Vec<Value>> {
    Ok(p.transaction.inputs.iter().zip(&p.entries).map(|(i,u)|json!({"outpoint":{"transactionId":i.previous_outpoint.transaction_id.to_string(),"index":i.previous_outpoint.index},"utxoEntry":{"amount":u.amount.to_string(),"scriptPublicKey":{"version":u.script_public_key.version(),"scriptPublicKey":hex::encode(u.script_public_key.script())},"blockDaaScore":u.block_daa_score.to_string(),"isCoinbase":u.is_coinbase,"covenantId":u.covenant_id.map(|c|c.to_string())}})).collect())
}
#[cfg(test)]
#[path = "fifty_cli_tests.rs"]
mod tests;

fn decimal_text(value: &[u8; 41]) -> Result<String> {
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
fn head(r: &Value) -> Result<Value> {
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
    let row = Store::read_fifty_head(&Config::database_path(path)?, id)?
        .context("Fifty job has not been discovered")?;
    ensure!(
        row["status"] == "ready" || row["status"] == "closed",
        "job origin is quarantined"
    );
    let config = protocol::loads(&crate::config::read_bounded(path, 65536, false)?)?;
    let endpoint = config["rpc_server"].as_str().unwrap_or("127.0.0.1:16110");
    let chain = Chain::new(
        std::sync::Arc::new(rpc::DirectRpc::new(endpoint)?),
        std::path::Path::new("unused-offline-compiler"),
    );
    head_from_row(&row, &chain)
}
fn head_from_row(row: &Value, chain: &crate::chain::Chain) -> Result<Value> {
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
    }
    let mut records = vec![];
    for record in &view.records {
        let value: [u8; 41] = record[80..121].try_into()?;
        records.push(json!({"node_key":hex::encode(&record[..32]),"stake_id":hex::encode(&record[32..64]),"stake_amount_raw":kaspa_txscript::deserialize_i64(&record[64..72],false)?.to_string(),"birth_daa":kaspa_txscript::deserialize_i64(&record[72..80],false)?.to_string(),"value":decimal_text(&value)?}));
    }
    // Recheck selected-chain membership after all UTXO reads.
    chain.header(anchor, true)?;
    Ok(
        json!({"profile":manifest["profile"],"anchor_spent":record["anchor_spent"],"live_anchor":!reclaimed,"job_txid":record["genesis_txid"],"job_covenant_id":job.id()?.to_string(),"current_outpoint":public_cell(&job)["outpoint"],"manifest":manifest,"phase":view.phase,"count":view.count,"median":if view.count==0{None}else{Some(decimal_text(&view.median)?)},"records":records,"utxos":utxos,"native_cells":native,"job_origin":record["job_origin"],"state":job.state,"anchor":anchor}),
    )
}
fn public_cell(cell: &ChainCell) -> Value {
    json!({"outpoint":{"transactionId":cell.outpoint.transaction_id.to_string(),"index":cell.outpoint.index},"utxoEntry":{"amount":cell.utxo.amount.to_string(),"scriptPublicKey":{"version":cell.utxo.script_public_key.version(),"scriptPublicKey":hex::encode(cell.utxo.script_public_key.script())},"blockDaaScore":cell.utxo.block_daa_score.to_string(),"isCoinbase":cell.utxo.is_coinbase,"covenantId":cell.utxo.covenant_id.map(|c|c.to_string())}})
}

fn capabilities(r: &Value) -> Result<Value> {
    let profile = r
        .get("profile")
        .and_then(Value::as_str)
        .unwrap_or(crate::fifty_manifest::PROFILE);
    ensure!(
        profile == crate::fifty_manifest::PROFILE || profile == crate::fifty_manifest::PROFILE_V2,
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
    let mut output = json!({"profile":profile,"supported_profiles":[crate::fifty_manifest::PROFILE,crate::fifty_manifest::PROFILE_V2],"stake_protocol":if profile==crate::fifty_manifest::PROFILE_V2{5}else{4},"ready":true,"operations":operations,"source_policy":crate::fifty_manifest::SOURCE_POLICY,"broadcast":false});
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
