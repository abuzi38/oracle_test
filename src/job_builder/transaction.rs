use argent_runtime::{EntryCall, TxContext, args, state};
use kaspa_consensus_core::{
    config::params::MAINNET_PARAMS,
    hashing::{
        sighash::{SigHashReusedValuesUnsync, calc_schnorr_signature_hash},
        sighash_type::SIG_HASH_ALL,
    },
    mass::{ComputeBudget, Mass, MassCalculator},
    tx::{
        CovenantBinding, PopulatedTransaction, ScriptPublicKey, Transaction, TransactionOutpoint,
        UtxoEntry,
    },
};
use kaspa_txscript::{
    EngineFlags, pay_to_script_hash_script, pay_to_script_hash_signature_script_with_flags,
    script_builder::ScriptBuilder,
};
use secp256k1::{Message, SECP256K1, XOnlyPublicKey, schnorr::Signature};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
const TOKEN_ID: &str = "bc25bca8b5a69315aac8513a8d44cf61fb8a91fe6b87d20be718e38fed42039e";
const TOKEN_AMOUNT: i64 = 210_000_000_000;
const TOKEN_CARRIER: u64 = 100_000_000;
const GATE_CARRIER: u64 = 100_000_000;
const FEE_FLOOR: u64 = 1_000_000;
const FEE_CEILING: u64 = 100_000_000;
fn fail<T>(message: &str) -> Result<T> {
    Err(message.into())
}
fn text(v: &Value) -> Result<&str> {
    v.as_str().ok_or_else(|| "string required".into())
}
fn uint(v: &Value) -> Result<u64> {
    let s = text(v)?;
    if s.is_empty() || (s.len() > 1 && s.starts_with('0')) || !s.bytes().all(|b| b.is_ascii_digit())
    {
        return fail("invalid unsigned integer");
    }
    Ok(s.parse()?)
}
fn bytes(v: &Value) -> Result<Vec<u8>> {
    Ok(hex::decode(text(v)?)?)
}
fn pk(v: &Value) -> Result<Vec<u8>> {
    let p = bytes(v)?;
    XOnlyPublicKey::from_slice(&p)?;
    Ok(p)
}
fn p2pk(key: &[u8]) -> ScriptPublicKey {
    let mut s = vec![32];
    s.extend(key);
    s.push(0xac);
    ScriptPublicKey::new(0, s.into())
}
fn encoded(spk: &ScriptPublicKey) -> String {
    let mut x = spk.version().to_le_bytes().to_vec();
    x.extend(spk.script());
    hex::encode(x)
}
fn state(amount: i64, owner: &[u8], scheme: u8) -> BTreeMap<String, argent_runtime::ArtifactValue> {
    state! {amount:amount,owner:owner.to_vec(),owner_scheme:scheme,borrow_scheme:0u8,borrow_guard:vec![0u8;32],extension_commitment:vec![0u8;32]}
}
fn push(s: &[u8]) -> Result<Vec<u8>> {
    Ok(ScriptBuilder::new().add_data(s)?.drain())
}
fn gate_unlock(
    code: &[u8],
    signature: &[u8],
    disclosed: &[u8],
    function_signature: &str,
) -> Result<Vec<u8>> {
    // Pinned SilverScript compiler ABI: typed data pushes followed by BLAKE3 dispatch.
    let tag = blake3::hash(function_signature.as_bytes());
    let args = ScriptBuilder::with_flags(EngineFlags {
        covenants_enabled: true,
        ..Default::default()
    })
    .add_data(signature)?
    .add_data(disclosed)?
    .add_data(&tag.as_bytes()[..4])?
    .drain();
    Ok(pay_to_script_hash_signature_script_with_flags(
        code.to_vec(),
        args,
        EngineFlags {
            covenants_enabled: true,
            ..Default::default()
        },
    )?)
}
pub(crate) fn masses(tx: &mut Transaction, entries: &[UtxoEntry]) -> Result<u64> {
    let calc = MassCalculator::new_with_consensus_params(&MAINNET_PARAMS);
    let non = calc.calc_non_contextual_masses(tx);
    let populated = PopulatedTransaction::new(tx, entries.to_vec());
    let contextual = calc
        .calc_contextual_masses(&populated)
        .ok_or("invalid storage mass")?;
    let m = Mass::new(non, contextual)
        .normalized_max(&MAINNET_PARAMS.mempool_block_mass_cofactors().after());
    if m > MAINNET_PARAMS
        .mempool_block_mass_limits()
        .after()
        .reference()
    {
        return fail("transaction exceeds mainnet mass limit");
    }
    tx.set_storage_mass(contextual.storage_mass);
    tx.finalize();
    Ok(m)
}
fn sum_entries(entries: &[UtxoEntry]) -> Result<u64> {
    entries.iter().try_fold(0u64, |sum, u| {
        sum.checked_add(u.amount)
            .ok_or_else(|| "input amount overflow".into())
    })
}
fn sdk_normalize(raw: &str) -> Result<Value> {
    let tx = kaspa_consensus_client::Transaction::deserialize_from_safe_json(raw)?;
    Ok(serde_json::from_str(&tx.serialize_to_json_safe()?)?)
}
pub(crate) fn safe(tx: &Transaction, entries: &[UtxoEntry]) -> Result<Value> {
    let v = json!({"id":tx.id().to_string(),"version":tx.version,"inputs":tx.inputs.iter().zip(entries).map(|(i,u)|json!({"transactionId":i.previous_outpoint.transaction_id.to_string(),"index":i.previous_outpoint.index,"sequence":i.sequence.to_string(),"sigOpCount":0,"computeBudget":i.compute_commit.compute_budget().unwrap_or_default(),"signatureScript":hex::encode(&i.signature_script),"utxo":{"address":null,"amount":u.amount.to_string(),"scriptPublicKey":encoded(&u.script_public_key),"blockDaaScore":u.block_daa_score.to_string(),"isCoinbase":u.is_coinbase,"covenantId":u.covenant_id.map(|c|c.to_string())}})).collect::<Vec<_>>(),"outputs":tx.outputs.iter().map(|o|json!({"value":o.value.to_string(),"scriptPublicKey":encoded(&o.script_public_key),"covenant":o.covenant.map(|c|json!({"authorizingInput":c.authorizing_input,"covenantId":c.covenant_id.to_string()}))})).collect::<Vec<_>>(),"subnetworkId":tx.subnetwork_id.to_string(),"lockTime":tx.lock_time.to_string(),"gas":tx.gas.to_string(),"storageMass":tx.storage_mass().to_string(),"payload":hex::encode(&tx.payload)});
    // The pinned Kaspa SDK determines the wallet wire format.
    sdk_normalize(&serde_json::to_string(&v)?)
}
pub(crate) fn rpc(tx: &Transaction) -> Value {
    json!({"version":tx.version,"inputs":tx.inputs.iter().map(|i|json!({"previousOutpoint":{"transactionId":i.previous_outpoint.transaction_id.to_string(),"index":i.previous_outpoint.index},"signatureScript":hex::encode(&i.signature_script),"sequence":i.sequence.to_string(),"sigOpCount":0,"computeBudget":i.compute_commit.compute_budget().unwrap_or_default()})).collect::<Vec<_>>(),"outputs":tx.outputs.iter().map(|o|{let mut v=json!({"amount":o.value.to_string(),"scriptPublicKey":{"version":o.script_public_key.version(),"scriptPublicKey":hex::encode(o.script_public_key.script())}});if let Some(b)=o.covenant{v["covenant"]=json!({"authorizingInput":b.authorizing_input,"covenantId":b.covenant_id.to_string()})}v}).collect::<Vec<_>>(),"lockTime":tx.lock_time.to_string(),"subnetworkId":tx.subnetwork_id.to_string(),"gas":tx.gas.to_string(),"payload":hex::encode(&tx.payload),"mass":tx.storage_mass().to_string()})
}
pub(crate) fn cell(v: &Value) -> Result<(TransactionOutpoint, UtxoEntry)> {
    let o = &v["outpoint"];
    let u = &v["utxoEntry"];
    let index = o["index"]
        .as_u64()
        .filter(|n| *n <= u32::MAX as u64)
        .ok_or("invalid output index")? as u32;
    let point = TransactionOutpoint::new(text(&o["transactionId"])?.parse()?, index);
    if u["scriptPublicKey"]["version"] != 0 || u["isCoinbase"] != false {
        return fail("unsupported input script or coinbase");
    }
    let spk = ScriptPublicKey::new(0, bytes(&u["scriptPublicKey"]["scriptPublicKey"])?.into());
    let cid = if u["covenantId"].is_null() {
        None
    } else {
        Some(text(&u["covenantId"])?.parse()?)
    };
    Ok((
        point,
        UtxoEntry::new(
            uint(&u["amount"])?,
            spk,
            uint(&u["blockDaaScore"])?,
            false,
            cid,
        ),
    ))
}
struct Built {
    tx: Transaction,
    entries: Vec<UtxoEntry>,
    roles: Vec<&'static str>,
    mass: u64,
    fee: u64,
    token_count: usize,
}
fn assemble(r: &Value, sigs: Option<&[Vec<u8>]>, fee: u64) -> Result<Built> {
    let action = text(&r["action"])?;
    let key = pk(&r["public_key"])?;
    let expected = kaspa_addresses::Address::new(
        kaspa_addresses::Prefix::Mainnet,
        kaspa_addresses::Version::PubKey,
        &key,
    )
    .to_string();
    if text(&r["address"])? != expected {
        return fail("wallet address does not encode public key");
    }
    let artifacts = crate::governance::artifacts().map_err(|e| e.to_string())?;
    let builder = artifacts.builder().map_err(|e| e.to_string())?;
    let cid = TOKEN_ID.parse()?;
    let job = bytes(&r["programs"]["job"])?;
    let pledge = bytes(&r["programs"]["pledge"])?;
    let pledge_hash = pay_to_script_hash_script(&pledge).script()[2..34].to_vec();
    let funding = r["funding_utxos"]
        .as_array()
        .ok_or("funding array required")?;
    if funding.is_empty() || funding.len() > 20 {
        return fail("one to twenty funding inputs required");
    }
    let mut entries = vec![];
    let mut roles = vec![];
    let mut seen = BTreeSet::new();
    let mut context = TxContext::new();
    let mut total_token = 0i64;
    let mut token_count = 0;
    let dummy = vec![0u8; 65];
    let sig = |i: usize| sigs.map_or(dummy.clone(), |s| s[i].clone());
    if action == "create" {
        let tokens = r["token_utxos"].as_array().ok_or("token inputs required")?;
        if tokens.is_empty() || tokens.len() > 3 {
            return fail("one to three token inputs required");
        }
        for t in tokens {
            let amount = uint(&t["amount_raw"])?;
            if amount == 0 || amount > i64::MAX as u64 {
                return fail("invalid token amount");
            };
            total_token = total_token
                .checked_add(amount as i64)
                .ok_or("token total overflow")?;
        }
        if total_token < TOKEN_AMOUNT {
            return fail("insufficient Soluni504E");
        }
        let mut next = vec![state(TOKEN_AMOUNT, &pledge_hash, 3)];
        if total_token > TOKEN_AMOUNT {
            next.push(state(total_token - TOKEN_AMOUNT, &key, 0))
        }
        for (index, t) in tokens.iter().enumerate() {
            let (point, entry) = cell(t)?;
            if !seen.insert(point.to_string()) {
                return fail("duplicate input");
            }
            if entry.covenant_id != Some(cid) {
                return fail("foreign token covenant");
            }
            let st = state(uint(&t["amount_raw"])? as i64, &key, 0);
            let reconstructed = builder.covenant_utxo(
                crate::governance::TOKEN_ACTOR,
                st.clone(),
                entry.amount,
                entry.block_daa_score,
                false,
                Some(cid),
            )?;
            if reconstructed.script_public_key != entry.script_public_key {
                return fail("token state/script does not match original deployed Soluni504E");
            }
            let mut witness = vec![0];
            witness.extend(sig(index));
            let call = if index == 0 {
                EntryCall::new("transfer").args(args![next.as_slice(), witness])
            } else {
                EntryCall::new("transfer_delegator").args(args![sig(index)])
            };
            context = context.actor_input(
                crate::governance::TOKEN_ACTOR,
                st,
                call,
                point,
                entry.clone(),
                0,
            );
            entries.push(entry);
            roles.push("token");
        }
        token_count = tokens.len();
        context = context
            .output(pay_to_script_hash_script(&job), None, GATE_CARRIER)
            .output(pay_to_script_hash_script(&pledge), None, GATE_CARRIER)
            .actor_output(
                crate::governance::TOKEN_ACTOR,
                state(TOKEN_AMOUNT, &pledge_hash, 3),
                CovenantBinding::new(0, cid),
                TOKEN_CARRIER,
            );
        let manifest = &r["manifest"];
        let owner: [u8; 32] = key.clone().try_into().map_err(|_| "owner key length")?;
        let network = crate::governance::network_id(text(&manifest["net"])?);
        let job_id: [u8; 32] = bytes(&r["manifest_hash"])?
            .try_into()
            .map_err(|_| "job id length")?;
        let payment = crate::governance::payment_state(
            network,
            job_id,
            owner,
            uint(&r["end_at_ms"])?,
            super::BUDGET,
            super::RESERVE,
        )
        .map_err(|e| e.to_string())?;
        context = context.actor_genesis_output(
            0,
            "launch::job_payment",
            crate::governance::PAYMENT_ACTOR,
            payment,
            super::BUDGET + super::RESERVE,
        );
        if total_token > TOKEN_AMOUNT {
            context = context.actor_output(
                crate::governance::TOKEN_ACTOR,
                state(total_token - TOKEN_AMOUNT, &key, 0),
                CovenantBinding::new(0, cid),
                TOKEN_CARRIER,
            )
        }
        context = context.payload(bytes(&r["publication_hex"])?);
    } else if action == "refund" {
        let genesis = r["genesis_utxos"]
            .as_array()
            .ok_or("genesis inputs required")?;
        if genesis.len() != 3 {
            return fail("exact three genesis inputs required");
        }
        let origin = text(&r["genesis_transaction_id"])?;
        let mut native = 0u64;
        for (index, g) in genesis.iter().enumerate() {
            let (point, entry) = cell(g)?;
            if point.transaction_id.to_string() != origin || point.index != index as u32 {
                return fail("refund inputs must be exact original outputs 0/1/2");
            }
            if !seen.insert(point.to_string()) {
                return fail("duplicate input");
            }
            if index < 2 {
                if entry.covenant_id.is_some() {
                    return fail("unexpected gate covenant binding");
                }
                let code = if index == 0 { &job } else { &pledge };
                if entry.script_public_key != pay_to_script_hash_script(code) {
                    return fail("genesis gate script mismatch");
                }
                native = native
                    .checked_add(entry.amount)
                    .ok_or("native refund overflow")?;
                let disclosed = if index == 0 {
                    bytes(&r["manifest_hex"])?
                } else {
                    bytes(&r["manifest_hash"])?
                };
                let abi = if index == 0 {
                    "refund(sig,byte[])"
                } else {
                    "refund(sig,byte[32])"
                };
                context = context.input(
                    point,
                    entry.clone(),
                    gate_unlock(code, &sig(index), &disclosed, abi)?,
                    0,
                );
                roles.push(if index == 0 { "job" } else { "pledge" });
            } else {
                if entry.covenant_id != Some(cid) {
                    return fail("refund token covenant mismatch");
                }
                let locked = state(TOKEN_AMOUNT, &pledge_hash, 3);
                let reconstructed = builder.covenant_utxo(
                    crate::governance::TOKEN_ACTOR,
                    locked.clone(),
                    entry.amount,
                    entry.block_daa_score,
                    false,
                    Some(cid),
                )?;
                if entry.script_public_key != reconstructed.script_public_key {
                    return fail("refund locked token script mismatch");
                }
                let next = vec![state(TOKEN_AMOUNT, &key, 0)];
                context = context.actor_input(
                    crate::governance::TOKEN_ACTOR,
                    locked,
                    EntryCall::new("transfer").args(args![next.as_slice(), vec![0u8, 1]]),
                    point,
                    entry.clone(),
                    0,
                );
                roles.push("token-gate");
            }
            entries.push(entry);
        }
        if native > i64::MAX as u64 {
            return fail("native refund exceeds signed range");
        }
        context = context
            .actor_output(
                crate::governance::TOKEN_ACTOR,
                state(TOKEN_AMOUNT, &key, 0),
                CovenantBinding::new(2, cid),
                entries[2].amount,
            )
            .output(p2pk(&key), None, native)
            .lock_time(uint(&r["end_at_ms"])?);
        let (point, payment_entry) = cell(&r["payment_utxo"])?;
        if !seen.insert(point.to_string()) {
            return fail("duplicate payment input");
        }
        let paid: crate::governance::PaymentState =
            serde_json::from_value(r["payment_state"].clone())?;
        let payment = paid.to_state().map_err(|e| e.to_string())?;
        let network = crate::governance::network_id(text(&r["manifest"]["net"])?);
        let job_id: [u8; 32] = bytes(&r["manifest_hash"])?
            .try_into()
            .map_err(|_| "job id length")?;
        if paid.network != network
            || paid.job_id != job_id
            || paid.owner.as_slice() != key
            || paid.refund_after != uint(&r["end_at_ms"])?
            || paid.reserve != super::RESERVE
            || paid.value().map_err(|e| e.to_string())? != payment_entry.amount
        {
            return fail("payment identity differs");
        }
        let reconstructed = builder.covenant_utxo(
            crate::governance::PAYMENT_ACTOR,
            payment.clone(),
            payment_entry.amount,
            payment_entry.block_daa_score,
            false,
            payment_entry.covenant_id,
        )?;
        if payment_entry
            .covenant_id
            .map(|id| id.to_string())
            .as_deref()
            != Some(text(&r["payment_covenant_id"])?)
            || reconstructed.script_public_key != payment_entry.script_public_key
        {
            return fail("payment cell differs");
        }
        context = context
            .actor_input(
                crate::governance::PAYMENT_ACTOR,
                payment,
                EntryCall::new("refund").args(args![sig(3), 2i64]),
                point,
                payment_entry.clone(),
                0,
            )
            .output(p2pk(&key), None, payment_entry.amount);
        entries.push(payment_entry);
        roles.push("payment");
    } else {
        return fail("unknown action");
    }
    let funding_start = entries.len();
    let mut funding_total = 0u64;
    for (offset, f) in funding.iter().enumerate() {
        let (point, entry) = cell(f)?;
        if !seen.insert(point.to_string()) {
            return fail("duplicate input");
        }
        if entry.covenant_id.is_some() || entry.script_public_key != p2pk(&key) {
            return fail("funding input is not wallet-owned ordinary P2PK");
        }
        funding_total = funding_total
            .checked_add(entry.amount)
            .ok_or("funding overflow")?;
        context = context.input(point, entry.clone(), push(&sig(funding_start + offset))?, 0);
        entries.push(entry);
        roles.push("funding");
    }
    // Conservative native carriers are explicitly refundable, never service fees.
    let cost = if action == "create" {
        GATE_CARRIER * 2
            + TOKEN_CARRIER * (if total_token > TOKEN_AMOUNT { 2 } else { 1 })
            + super::BUDGET
            + super::RESERVE
    } else {
        entries[..4].iter().map(|u| u.amount).sum()
    };
    let total = sum_entries(&entries)?;
    let change = total
        .checked_sub(cost)
        .and_then(|n| n.checked_sub(fee))
        .ok_or("insufficient KAS for carriers and network fee")?;
    if change < 10_000 {
        return fail("KAS change below minimum; add funding");
    }
    if action == "refund" && funding_total < fee + 10_000 {
        return fail("refund needs separate ordinary fee funding");
    }
    context = context.output(p2pk(&key), None, change);
    let mut tx = builder.build_unsigned(&context)?;
    for (index, input) in tx.inputs.iter_mut().enumerate() {
        input.compute_commit = ComputeBudget(match roles[index] {
            "token" => 50,
            "job" => 25,
            "pledge" => 100,
            "payment" => 100,
            "token-gate" => 50,
            _ => 10,
        })
        .into()
    }
    let mass = masses(&mut tx, &entries)?;
    Ok(Built {
        tx,
        entries,
        roles,
        mass,
        fee,
        token_count,
    })
}
pub(crate) fn rate(r: &Value) -> Result<(u64, u64)> {
    let s = text(&r["fee_rate"])?;
    if s.len() > 25 {
        return fail("invalid fee rate");
    };
    let parts = s.split('.').collect::<Vec<_>>();
    if parts.len() > 2
        || parts[0].is_empty()
        || !parts.iter().all(|s| s.bytes().all(|b| b.is_ascii_digit()))
    {
        return fail("invalid fee rate");
    };
    let decimals = if parts.len() == 2 { parts[1].len() } else { 0 };
    if decimals > 6 {
        return fail("fee rate precision too high");
    };
    let denominator = 10u64.pow(decimals as u32);
    let numerator = parts.concat().parse::<u64>()?;
    if numerator == 0 || numerator > 100_000 * denominator {
        return fail("fee rate out of bounds");
    };
    Ok((numerator, denominator))
}
fn prepare(r: &Value) -> Result<Built> {
    let (n, d) = rate(r)?;
    let mut fee = FEE_FLOOR;
    for _ in 0..32 {
        let built = assemble(r, None, fee)?;
        let required = built
            .mass
            .checked_mul(n)
            .ok_or("fee overflow")?
            .div_ceil(d)
            .max(FEE_FLOOR);
        if required > FEE_CEILING {
            return fail("network fee exceeds configured ceiling");
        };
        if required <= fee {
            return Ok(built);
        }
        fee = required
    }
    fail("fee convergence failed")
}
fn signatures(r: &Value, b: &Built, expected: &Value) -> Result<Vec<Vec<u8>>> {
    let signed = text(&r["signed_tx_json"])?;

    let mut candidate: Value = serde_json::from_str(signed)?;
    if candidate != sdk_normalize(signed)? {
        return fail("wallet SafeJSON is noncanonical or has unsupported fields");
    }

    let mut original = expected.clone();
    let cis = candidate["inputs"]
        .as_array_mut()
        .ok_or("wallet inputs missing")?;
    let eis = original["inputs"]
        .as_array_mut()
        .ok_or("intent inputs missing")?;
    if cis.len() != eis.len() {
        return fail("wallet changed input count");
    }
    let key = XOnlyPublicKey::from_slice(&pk(&r["public_key"])?)?;
    let populated = PopulatedTransaction::new(&b.tx, b.entries.clone());
    let mut out = vec![];
    for (index, (c, e)) in cis.iter_mut().zip(eis.iter_mut()).enumerate() {
        let needed = b.roles[index] != "token-gate";
        let script = bytes(&c["signatureScript"])?;
        if needed {
            if script.len() != 66 || script[0] != 65 || script[65] != 1 {
                return fail("wallet signature must be canonical P2PK Schnorr ALL");
            }
            let hash = calc_schnorr_signature_hash(
                &populated,
                index,
                SIG_HASH_ALL,
                &SigHashReusedValuesUnsync::new(),
            );
            SECP256K1.verify_schnorr(
                &Signature::from_slice(&script[1..65])?,
                &Message::from_digest_slice(&hash.as_bytes())?,
                &key,
            )?;
            out.push(script[1..].to_vec());
        } else {
            if !script.is_empty() {
                return fail("wallet changed unsigned gate-token input");
            };
            out.push(vec![])
        }
        c["signatureScript"] = json!("");
        e["signatureScript"] = json!("");
    }
    if candidate != original {
        return fail("wallet changed non-signature transaction fields");
    };
    Ok(out)
}
pub(super) fn run(r: &Value) -> Result<Value> {
    if r["operation"] == "token-address" {
        let key = pk(&r["public_key"])?;
        let amount = uint(&r["amount_raw"])?;
        if amount == 0 || amount > i64::MAX as u64 {
            return fail("invalid token amount");
        }
        let artifacts = crate::governance::artifacts().map_err(|e| e.to_string())?;
        let builder = artifacts.builder().map_err(|e| e.to_string())?;
        let output = builder.genesis_output(
            crate::governance::TOKEN_ACTOR,
            state(amount as i64, &key, 0),
            TOKEN_CARRIER,
        )?;
        let address = kaspa_txscript::extract_script_pub_key_address(
            &output.script_public_key,
            kaspa_addresses::Prefix::Mainnet,
        )?;
        return Ok(
            json!({"address":address.to_string(),"token_id":TOKEN_ID,"script_public_key":{"version":0,"scriptPublicKey":hex::encode(output.script_public_key.script())}}),
        );
    }
    let built = prepare(r)?;
    let mut wallet = safe(&built.tx, &built.entries)?;
    for input in wallet["inputs"].as_array_mut().ok_or("wallet inputs")? {
        input["signatureScript"] = json!("")
    }
    let wallet_json = serde_json::to_string(&wallet)?;
    let review = hex::encode(Sha256::digest(wallet_json.as_bytes()));
    let sign_inputs = built
        .roles
        .iter()
        .enumerate()
        .filter(|(_, role)| **role != "token-gate")
        .map(|(index, _)| json!({"index":index,"sighashType":1}))
        .collect::<Vec<_>>();
    let mut result = json!({"status":"unsigned","action":r["action"],"transaction_id":built.tx.id().to_string(),"wallet_transaction_json":wallet_json,"sign_inputs":sign_inputs,"review_hash":review,"total_fee_sompi":built.fee.to_string(),"extra_network_fee_sompi":built.fee.saturating_sub(FEE_FLOOR).to_string(),"fee_floor_sompi":FEE_FLOOR.to_string(),"mass":built.mass.to_string(),"storage_mass":built.tx.storage_mass().to_string(),"input_total_sompi":sum_entries(&built.entries)?.to_string(),"vm_verified":false,"token_input_count":built.token_count,"gate_carrier_sompi":GATE_CARRIER.to_string(),"token_carrier_sompi":TOKEN_CARRIER.to_string(),"transaction":rpc(&built.tx)});
    if r["operation"] == "finalize" {
        if r["review_hash"] != review {
            return fail("review commitment changed");
        }
        let sigs = signatures(r, &built, &wallet)?;
        let finalized = assemble(r, Some(&sigs), built.fee)?;
        if finalized.mass != built.mass {
            return fail("signed transaction mass changed");
        }
        let mut measured = finalized.tx.clone();
        argent_runtime::execute_transaction_with_covenants(
            &mut measured,
            finalized.entries.clone(),
        )?;
        for (a, b) in finalized.tx.inputs.iter().zip(&measured.inputs) {
            if a.compute_commit.compute_budget().unwrap()
                < b.compute_commit.compute_budget().unwrap()
            {
                return fail("committed compute budget too low");
            }
        }
        let mut mass_check = finalized.tx.clone();
        if masses(&mut mass_check, &finalized.entries)? != finalized.mass
            || mass_check.storage_mass() != finalized.tx.storage_mass()
        {
            return fail("mass commitment mismatch");
        }
        result["status"] = json!("vm_verified");
        result["vm_verified"] = json!(true);
        result["transaction"] = rpc(&finalized.tx);
        result["transaction_id"] = json!(finalized.tx.id().to_string());
    } else if r["operation"] != "prepare" {
        return fail("unsupported operation");
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sign(prepared: &Value) -> Value {
        let request = &prepared["internal_state"];
        let built = prepare(request).unwrap();
        let mut wallet = safe(&built.tx, &built.entries).unwrap();
        let key = secp256k1::Keypair::from_seckey_slice(SECP256K1, &[1; 32]).unwrap();
        let populated = PopulatedTransaction::new(&built.tx, built.entries.clone());
        for (index, input) in wallet["inputs"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .enumerate()
        {
            input["signatureScript"] = json!("");
            if built.roles[index] == "token-gate" {
                continue;
            }
            let hash = calc_schnorr_signature_hash(
                &populated,
                index,
                SIG_HASH_ALL,
                &SigHashReusedValuesUnsync::new(),
            );
            let s = SECP256K1.sign_schnorr_no_aux_rand(
                &Message::from_digest_slice(&hash.as_bytes()).unwrap(),
                &key,
            );
            input["signatureScript"] = json!(format!("41{}01", hex::encode(s.as_ref())));
        }
        wallet
    }
    fn cell(txid: &str, index: usize, amount: u64, script: &ScriptPublicKey, cid: Value) -> Value {
        json!({"outpoint":{"transactionId":txid,"index":index},"utxoEntry":{"amount":amount.to_string(),"scriptPublicKey":{"version":0,"scriptPublicKey":hex::encode(script.script())},"blockDaaScore":"500000000","isCoinbase":false,"covenantId":cid}})
    }
    #[test]
    fn paid_job_combines_token_cells_without_losing_change() {
        // Public synthetic key only. Each case signs the production wallet intent,
        // executes the original token leader/delegators and runs consensus checks.
        let compiler = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("bin/silverc");
        let key = secp256k1::Keypair::from_seckey_slice(SECP256K1, &[1; 32]).unwrap();
        let public = key.x_only_public_key().0.serialize();
        let artifacts = crate::governance::artifacts().unwrap();
        let builder = artifacts.builder().unwrap();
        let manifest = super::super::make_manifest(
            &json!({"name":"fragmented synthetic pledge","sources":[{"url":"https://example.com/api","select":{"kind":"pointer","path":"/value"},"as":"json","stamp":null}],"query_at":1800001000}),
            &hex::encode(public),
            1800000000,
            &"99".repeat(32),
        ).unwrap();
        for amounts in [
            vec![2000, 1000],
            vec![1050, 1050],
            vec![700, 700, 700],
            vec![500, 800, 1000],
        ] {
            let tokens = amounts
                .iter()
                .enumerate()
                .map(|(index, amount)| {
                    let amount = amount * 100_000_000i64;
                    let token = builder
                        .genesis_output(
                            crate::governance::TOKEN_ACTOR,
                            state(amount, &public, 0),
                            TOKEN_CARRIER,
                        )
                        .unwrap();
                    let mut value = cell(
                        &format!("{:02x}", index + 1).repeat(32),
                        0,
                        TOKEN_CARRIER,
                        &token.script_public_key,
                        json!(TOKEN_ID),
                    );
                    value["amount_raw"] = json!(amount.to_string());
                    value
                })
                .collect::<Vec<_>>();
            let request = json!({"operation":"prepare-create","manifest":manifest,"public_key":hex::encode(public),"address":kaspa_addresses::Address::new(kaspa_addresses::Prefix::Mainnet,kaspa_addresses::Version::PubKey,&public).to_string(),"token_utxos":tokens,"funding_utxos":[cell(&"55".repeat(32),0,1000*TOKEN_CARRIER,&p2pk(&public),Value::Null)],"fee_rate":"1"});
            let prepared = super::super::run(&request, &compiler).unwrap();
            let finalized = super::super::run(&json!({"operation":"finalize","prepared":prepared,"signed_tx_json":serde_json::to_string(&sign(&prepared)).unwrap()}), &compiler).unwrap();
            let tx: Transaction =
                crate::chain::rpc::to_native_transaction(&finalized["transaction"])
                    .unwrap()
                    .try_into()
                    .unwrap();
            let built = prepare(&prepared["internal_state"]).unwrap();
            governance_consensus_adapter::validate(
                &tx,
                &built.entries,
                500_864_001,
                2_000_000_000_001,
            )
            .unwrap();
            assert_eq!(built.token_count, amounts.len());
            assert_eq!(finalized["vm_verified"], true);
            let pledge = hex::decode(
                prepared["internal_state"]["programs"]["pledge"]
                    .as_str()
                    .unwrap(),
            )
            .unwrap();
            let pledge_hash = pay_to_script_hash_script(&pledge).script()[2..34].to_vec();
            let expected_locked = builder
                .genesis_output(
                    crate::governance::TOKEN_ACTOR,
                    state(TOKEN_AMOUNT, &pledge_hash, 3),
                    TOKEN_CARRIER,
                )
                .unwrap();
            assert_eq!(
                tx.outputs[2].script_public_key,
                expected_locked.script_public_key
            );
            let remainder = amounts.iter().sum::<i64>() * 100_000_000 - TOKEN_AMOUNT;
            if remainder > 0 {
                let expected_change = builder
                    .genesis_output(
                        crate::governance::TOKEN_ACTOR,
                        state(remainder, &public, 0),
                        TOKEN_CARRIER,
                    )
                    .unwrap();
                assert_eq!(
                    tx.outputs[4].script_public_key,
                    expected_change.script_public_key
                );
            }
            assert_eq!(tx.outputs.len(), if remainder > 0 { 6 } else { 5 });
            assert_eq!(
                sum_entries(&built.entries).unwrap()
                    - tx.outputs.iter().map(|o| o.value).sum::<u64>(),
                built.fee
            );
            assert_eq!(tx.inputs.len(), amounts.len() + 1);

            let mut duplicate = request.clone();
            duplicate["token_utxos"][1] = duplicate["token_utxos"][0].clone();
            assert!(super::super::run(&duplicate, &compiler).is_err());
            let mut fabricated = request.clone();
            fabricated["token_utxos"][1]["amount_raw"] = json!("999999999999");
            assert!(super::super::run(&fabricated, &compiler).is_err());
        }
    }
    #[test]
    fn paid_job_real_token_create_refund_and_external_wallet_mutations() {
        verify_paid_job_flow(
            json!({"name":"paid synthetic","sources":[{"url":"https://example.com/api","select":{"kind":"pointer","path":"/value"},"as":"json","stamp":null}],"query_at":1800001000}),
        );
    }
    #[test]
    fn single_query_real_token_creation_and_refund_preserve_time_lock() {
        for query_at in [1_799_999_900, 1_800_000_600] {
            verify_paid_job_flow(
                json!({"name":"one-shot synthetic","sources":[{"url":"https://example.com/api","select":{"kind":"pointer","path":"/value"},"as":"json","stamp":null}],"query_at":query_at}),
            );
        }
    }
    fn verify_paid_job_flow(settings: Value) {
        let compiler = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("bin/silverc");
        let k = secp256k1::Keypair::from_seckey_slice(SECP256K1, &[1; 32]).unwrap();
        let pk = k.x_only_public_key().0.serialize();
        let public = hex::encode(pk);
        let manifest =
            super::super::make_manifest(&settings, &public, 1800000000, &"11".repeat(32)).unwrap();
        let art = crate::governance::artifacts().unwrap();
        let builder = art.builder().unwrap();
        let first = builder
            .genesis_output(
                crate::governance::TOKEN_ACTOR,
                state(100_000_000_000, &pk, 0),
                TOKEN_CARRIER,
            )
            .unwrap();
        let second = builder
            .genesis_output(
                crate::governance::TOKEN_ACTOR,
                state(120_000_000_000, &pk, 0),
                TOKEN_CARRIER,
            )
            .unwrap();
        let mut a = cell(
            &"11".repeat(32),
            0,
            TOKEN_CARRIER,
            &first.script_public_key,
            json!(TOKEN_ID),
        );
        a["amount_raw"] = json!("100000000000");
        let mut b = cell(
            &"22".repeat(32),
            0,
            TOKEN_CARRIER,
            &second.script_public_key,
            json!(TOKEN_ID),
        );
        b["amount_raw"] = json!("120000000000");
        let funding = cell(
            &"33".repeat(32),
            0,
            1000 * 100_000_000,
            &p2pk(&pk),
            Value::Null,
        );
        let create = json!({"operation":"prepare-create","manifest":manifest,"public_key":public,"address":kaspa_addresses::Address::new(kaspa_addresses::Prefix::Mainnet,kaspa_addresses::Version::PubKey,&pk).to_string(),"token_utxos":[a,b],"funding_utxos":[funding.clone()],"fee_rate":"1"});
        let prepared = super::super::run(&create, &compiler).unwrap();
        let signed = sign(&prepared);
        let finish = |prepared: &Value, signed: &Value| {
            super::super::run(
                &json!({"operation":"finalize","prepared":prepared,"signed_tx_json":serde_json::to_string(signed).unwrap()}),
                &compiler,
            )
        };
        let finalized = finish(&prepared, &signed)
            .expect("real KCC20 leader/delegator and native funding execute");
        assert_eq!(finalized["vm_verified"], true);
        let created: Transaction =
            crate::chain::rpc::to_native_transaction(&finalized["transaction"])
                .unwrap()
                .try_into()
                .unwrap();
        governance_consensus_adapter::validate(
            &created,
            &prepare(&prepared["internal_state"]).unwrap().entries,
            500_864_001,
            2_000_000_000_001,
        )
        .expect("original mainnet transaction validators accept paid creation");
        let head = crate::governance::genesis_head(
            &manifest,
            finalized["transaction_id"].as_str().unwrap(),
            &finalized["transaction"],
        )
        .expect("canonical discovery accepts funded paid job");
        assert_eq!(
            finalized["transaction"]["outputs"][3]["amount"],
            json!((super::super::BUDGET + super::super::RESERVE).to_string())
        );
        let mut bad = signed.clone();
        bad["outputs"][3]["value"] = json!("500000000");
        assert!(finish(&prepared, &bad).is_err());
        bad = signed.clone();
        bad["inputs"][0]["signatureScript"] = json!(format!("41{}02", "00".repeat(64)));
        assert!(finish(&prepared, &bad).is_err());
        let origin = finalized["transaction_id"].as_str().unwrap();
        let genesis = (0..3)
            .map(|i| {
                let o = &finalized["transaction"]["outputs"][i];
                let spk = ScriptPublicKey::new(
                    0,
                    hex::decode(o["scriptPublicKey"]["scriptPublicKey"].as_str().unwrap())
                        .unwrap()
                        .into(),
                );
                cell(
                    origin,
                    i,
                    o["amount"].as_str().unwrap().parse().unwrap(),
                    &spk,
                    o["covenant"]["covenantId"].clone(),
                )
            })
            .collect::<Vec<_>>();
        let output = &finalized["transaction"]["outputs"][3];
        let payment_spk = ScriptPublicKey::new(
            0,
            hex::decode(
                output["scriptPublicKey"]["scriptPublicKey"]
                    .as_str()
                    .unwrap(),
            )
            .unwrap()
            .into(),
        );
        let pay = cell(
            origin,
            3,
            super::super::BUDGET + super::super::RESERVE,
            &payment_spk,
            output["covenant"]["covenantId"].clone(),
        );
        let payment = crate::governance::PaymentState::new(
            crate::governance::network_id("kaspa-mainnet"),
            hex::decode(crate::protocol::job_hash(&manifest).unwrap())
                .unwrap()
                .try_into()
                .unwrap(),
            pk,
            manifest["time"]["end"].as_u64().unwrap() * 1000,
            super::super::BUDGET,
            super::super::RESERVE,
        )
        .unwrap();
        let request = json!({"operation":"prepare-refund","public_key":public,"address":create["address"],"record":finalized,"genesis_utxos":genesis,"payment_utxo":pay,"payment_state":payment,"funding_utxos":[funding],"fee_rate":"1"});
        let refund = super::super::run(&request, &compiler).unwrap();
        let returned = finish(&refund, &sign(&refund))
            .expect("job/pledge/token and attested payment refund execute together");
        assert_eq!(returned["vm_verified"], true);
        let refunded: Transaction =
            crate::chain::rpc::to_native_transaction(&returned["transaction"])
                .unwrap()
                .try_into()
                .unwrap();
        assert_eq!(
            refunded.lock_time,
            manifest["time"]["end"].as_u64().unwrap() * 1000
        );
        governance_consensus_adapter::validate(
            &refunded,
            &prepare(&refund["internal_state"]).unwrap().entries,
            500_864_001,
            2_000_000_000_001,
        )
        .expect("original mainnet transaction validators accept composed refund");
        let closed = crate::governance::advance_head(&head, &returned["transaction"])
            .expect("refund closes canonical payment head");
        assert_eq!(closed["closed"], true);
        assert_eq!(
            returned["transaction"]["outputs"][2]["amount"],
            json!((super::super::BUDGET + super::super::RESERVE).to_string())
        );
        let mut mismatched_origin = request.clone();
        mismatched_origin["record"]["transaction_id"] = json!("66".repeat(32));
        assert!(
            super::super::run(&mismatched_origin, &compiler).is_err(),
            "receipt transaction ID must match original canonical paid genesis"
        );
        let mut bad = request.clone();
        bad["payment_utxo"]["utxoEntry"]["covenantId"] = json!("44".repeat(32));
        assert!(super::super::run(&bad, &compiler).is_err());
        bad = request.clone();
        bad["genesis_utxos"][1]["outpoint"]["transactionId"] = json!("55".repeat(32));
        assert!(super::super::run(&bad, &compiler).is_err());
    }
}
