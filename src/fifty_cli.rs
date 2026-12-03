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
mod builder;
mod signing;
mod view;
use builder::prepare;
use signing::{input_cells, signatures, validate_signed, wallet};
use view::{capabilities, head};
#[cfg(test)]
use view::{decimal_text, head_from_row};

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
fn refund_only(r: &Value) -> bool {
    r["operation"] == "fifty-prepare-anchor-reclaim"
        && r["manifest"].is_null()
        && r["head"]["financial_proof_only"] == true
}
fn request_profile(r: &Value) -> Result<&str> {
    let value = if refund_only(r) {
        &r["head"]["profile"]
    } else {
        &r["manifest"]["profile"]
    };
    value
        .as_str()
        .context("manifest or refund proof profile required")
}
fn request_manifest_hash(r: &Value) -> Result<String> {
    if refund_only(r) {
        let job: ChainCell = serde_json::from_value(r["head"]["native_cells"]["job"].clone())?;
        let view = crate::fifty_v2::embedded()?.validate_job(&job)?;
        let hash = hex::encode(view.manifest_hash);
        ensure!(
            r["head"]["manifest_hash"] == hash,
            "refund proof manifest hash differs"
        );
        Ok(hash)
    } else {
        crate::fifty_manifest::hash(&r["manifest"])
    }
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
            Ok(json!({"manifest":m,
"manifest_hash":crate::fifty_manifest::hash(m)?,
"activation_payload_hex":hex::encode(protocol::canonical(m)?),
"reward_sompi":"200000000",
"max_answers":50,
"pool_sompi":"10000000000",
"job_anchor_sompi":"100000000",
"pledge_token_atomic":"21000000000",
"source_policy":crate::fifty_manifest::SOURCE_POLICY,
"broadcast":false}))
        }
        "fifty-head" => head(r),
        "fifty-capabilities" => capabilities(r),
        "fifty-prepare-create" | "fifty-prepare-finalize" | "fifty-prepare-anchor-reclaim" => {
            let (native, p, fee, mass) = prepare(r)?;
            let w = wallet(&p)?;
            Ok(json!({"profile":request_profile(r)?,
"manifest":r["manifest"],
"manifest_hash":request_manifest_hash(r)?,
"wallet_transaction_json":serde_json::to_string(&w)?,
"transaction":wire::rpc(&p.transaction),
"sign_inputs":p.signature_slots.iter().map(|i|json!({"index":i,
"sighashType":1})).collect::<Vec<_>>(),
"total_fee_sompi":fee.to_string(),
"mass":mass.to_string(),
"internal_state":{"request":r,
"native":native,
"input_utxos":input_cells(&p)?,
"manifest":r["manifest"],
"action":if r["operation"]=="fifty-prepare-create"{"create"}else{"refund"}},
"vm_verified":false,
"broadcast":false}))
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
            Ok(json!({"profile":request_profile(original)?,
"vm_verified":true,
"transaction_id":tx.id().to_string(),
"transaction":wire::rpc(&tx),
"total_fee_sompi":fee.to_string(),
"next_states":p.next_states,
"broadcast":false}))
        }
        _ => bail!("unknown fifty operation"),
    }
}
#[cfg(test)]
#[path = "fifty_cli_tests.rs"]
mod tests;
