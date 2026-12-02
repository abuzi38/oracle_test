//! Offline paid-job compiler and transaction builder. No RPC, keys or broadcasts.
use crate::{chain::contracts::Contracts, protocol};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::path::Path;
pub(crate) mod transaction;
pub const PAYMENT_PROFILE: &str = "orakel-paid-job/2";
pub const REWARD: u64 = 100_000_000;
pub const BUDGET: u64 = 30_000_000_000;
pub const RESERVE: u64 = 100_000_000;
pub const PAYMENT_OUTPUT: usize = 3;
/// Only the stake-attested single-query job profile is supported.
pub fn validate_payment(manifest: &Value) -> Result<()> {
    let p = &manifest["payment"];
    protocol::fields(
        p,
        &[
            "profile",
            "reward_sompi",
            "budget_sompi",
            "reserve_sompi",
            "payment_output",
        ],
        &[],
    )?;
    ensure!(
        p["profile"] == PAYMENT_PROFILE
            && p["reward_sompi"] == "100000000"
            && p["budget_sompi"] == "30000000000"
            && p["reserve_sompi"] == "100000000"
            && p["payment_output"] == PAYMENT_OUTPUT,
        "paid payment policy differs"
    );
    let timing = &manifest["time"];
    let start = protocol::integer(&timing["start"], 500_000_000, 4_000_000_000)?;
    let end = protocol::integer(&timing["end"], start + 1, 4_000_000_000)?;
    let step = protocol::integer(&timing["step"], 1, 31_536_000)?;
    ensure!(
        step >= end - start,
        "stake-attested jobs permit exactly one query"
    );
    let window = protocol::integer(&timing["window"], 1, step)?;
    protocol::integer(&timing["deadline"], window, step)?;
    ensure!(
        manifest["output"] == json!({"type":"json","unit":"value"}),
        "stake-attested jobs preserve exact API values"
    );
    let sources = manifest["sources"].as_array().context("sources required")?;
    ensure!(
        (1..=3).contains(&sources.len()),
        "one to three sources required"
    );
    ensure!(
        sources
            .iter()
            .all(|source| source["as"] == "json" && source["select"]["kind"] == "pointer"),
        "stake-attested sources require JSON field selection"
    );
    ensure!(
        manifest["policy"] == json!({"min":sources.len(),"aggregate":"none","fresh":false}),
        "stake-attested sources must remain separate"
    );
    ensure!(
        manifest["budget"]
            == json!({"sompi":(BUDGET+RESERVE).to_string(),"nodes":300,"report":REWARD.to_string(),"reserve":RESERVE.to_string()}),
        "paid budget differs"
    );
    ensure!(
        manifest["net"] == "kaspa-mainnet",
        "paid job network differs"
    );
    ensure!(
        manifest["pledge"]
            == json!({"profile":crate::chain::contracts::PROFILE,"token_id":crate::chain::contracts::TOKEN_ID,"decimals":8,"extension":"00".repeat(32)}),
        "paid token profile differs"
    );
    Ok(())
}
pub fn make_manifest(settings: &Value, key: &str, now: u64, nonce: &str) -> Result<Value> {
    make_transport_manifest(settings, key, now, nonce, false)
}
pub(crate) fn make_collection_manifest(
    settings: &Value,
    key: &str,
    now: u64,
    nonce: &str,
) -> Result<Value> {
    make_transport_manifest(settings, key, now, nonce, true)
}
fn make_transport_manifest(
    settings: &Value,
    key: &str,
    now: u64,
    nonce: &str,
    collection: bool,
) -> Result<Value> {
    protocol::hex32(&json!(key))?;
    protocol::hex32(&json!(nonce))?;
    protocol::fields(settings, &["name", "sources", "query_at"], &["output"])?;
    let query_at = protocol::integer(&settings["query_at"], 0, 4_000_000_000 - 300)?;
    let start = query_at.max(now);
    let end = start.checked_add(300).context("query window overflow")?;
    let sources = settings["sources"].as_array().context("sources required")?;
    let manifest = json!({"v":2,"name":settings["name"],"net":"kaspa-mainnet","owner":key,"nonce":nonce,
        "pledge":{"profile":crate::chain::contracts::PROFILE,"token_id":crate::chain::contracts::TOKEN_ID,"decimals":8,"extension":"00".repeat(32)},
        "time":{"start":start,"end":end,"step":300,"window":300,"deadline":300},
        "output":settings.get("output").cloned().unwrap_or(json!({"type":"json","unit":"value"})),"sources":sources,
        "policy":{"min":sources.len(),"aggregate":"none","fresh":false},
        "budget":{"sompi":(BUDGET+RESERVE).to_string(),"nodes":300,"report":REWARD.to_string(),"reserve":RESERVE.to_string()},
        "payment":{"profile":PAYMENT_PROFILE,"reward_sompi":REWARD.to_string(),"budget_sompi":BUDGET.to_string(),"reserve_sompi":RESERVE.to_string(),"payment_output":PAYMENT_OUTPUT}});
    if collection {
        protocol::validate_collection(&manifest)?;
    } else {
        protocol::validate(&manifest)?;
    }
    Ok(manifest)
}
pub fn programs(manifest: &Value, compiler: &Path) -> Result<Value> {
    protocol::validate(manifest)?;
    let programs = Contracts::new(compiler).job_programs(manifest)?;
    Ok(
        json!({"programs":{"job":hex::encode(&programs[0]),"pledge":hex::encode(&programs[1])},"manifest_hex":hex::encode(protocol::canonical(manifest)?),"manifest_hash":protocol::job_hash(manifest)?,"publication_hex":hex::encode(protocol::pack_job(manifest)?)}),
    )
}
pub fn run(request: &Value, compiler: &Path) -> Result<Value> {
    match request["operation"]
        .as_str()
        .context("operation required")?
    {
        "make-manifest" => Ok(make_manifest(
            &request["settings"],
            protocol::hex32(&request["public_key"])?,
            protocol::integer(&request["now"], 500_000_000, 4_000_000_000)?,
            protocol::hex32(&request["nonce"])?,
        )?),
        "manifest-info" => {
            let manifest = &request["manifest"];
            protocol::validate(manifest)?;
            Ok(
                json!({"manifest":manifest,"manifest_hex":hex::encode(protocol::canonical(manifest)?),"manifest_hash":protocol::job_hash(manifest)?,"publication_hex":hex::encode(protocol::pack_job(manifest)?)}),
            )
        }
        "build" => {
            let manifest = &request["manifest"];
            validate_payment(manifest)?;
            let mut output = programs(manifest, compiler)?;
            let owner: [u8; 32] = hex::decode(protocol::hex32(&manifest["owner"])?)?
                .try_into()
                .map_err(|_| anyhow::anyhow!("owner length"))?;
            let job_id: [u8; 32] = hex::decode(protocol::job_hash(manifest)?)?
                .try_into()
                .map_err(|_| anyhow::anyhow!("job ID length"))?;
            let state = crate::governance::PaymentState::new(
                crate::governance::network_id(manifest["net"].as_str().unwrap()),
                job_id,
                owner,
                manifest["time"]["end"].as_u64().unwrap() * 1000,
                BUDGET,
                RESERVE,
            )?;
            let artifacts = crate::governance::artifacts()?;
            let builder = artifacts.builder()?;
            let payment = builder.genesis_output(
                crate::governance::PAYMENT_ACTOR,
                state.to_state()?,
                state.value()?,
            )?;
            output["payment_state"] = serde_json::to_value(state)?;
            output["payment_output"] = json!({"index":PAYMENT_OUTPUT,"authorizing_input":0,"value_sompi":payment.value.to_string(),"script_public_key":{"version":payment.script_public_key.version(),"scriptPublicKey":hex::encode(payment.script_public_key.script())}});
            output["reward_policy"] = json!({"budget_sompi":BUDGET.to_string(),"reward_sompi":REWARD.to_string(),"max_paid_nodes":300,"once_per_node_and_job":true,"maturity_daa":crate::governance::MATURITY_DAA});
            output["ready_to_sign"] = json!(false);
            output["broadcast"] = json!(false);
            Ok(output)
        }
        "token-address" => transaction::run(request).map_err(|e| anyhow::anyhow!(e.to_string())),
        "prepare-create" => {
            let mut state = request.clone();
            let m = &request["manifest"];
            validate_payment(m)?;
            ensure!(
                m["owner"] == request["public_key"],
                "manifest owner differs"
            );
            let compiled = programs(m, compiler)?;
            state
                .as_object_mut()
                .context("request object")?
                .extend(compiled.as_object().unwrap().clone());
            state["operation"] = json!("prepare");
            state["action"] = json!("create");
            state["end_at_ms"] = json!((m["time"]["end"].as_u64().unwrap() * 1000).to_string());
            prepared(&state)
        }
        "prepare-refund" => {
            let mut state = request["record"]["internal_state"].clone();
            let m = &state["manifest"];
            let compiled = programs(m, compiler)?;
            ensure!(
                compiled["programs"] == state["programs"]
                    && state["public_key"] == request["public_key"]
                    && state["address"] == request["address"],
                "refund intent differs"
            );
            let origin = request["record"]["transaction_id"]
                .as_str()
                .context("creation transaction ID required")?;
            let verified =
                crate::governance::genesis_head(m, origin, &request["record"]["transaction"])?;
            state["payment_covenant_id"] = verified["utxo"]["utxoEntry"]["covenantId"].clone();
            state
                .as_object_mut()
                .unwrap()
                .extend(compiled.as_object().unwrap().clone());
            state["end_at_ms"] = json!(
                (state["manifest"]["time"]["end"]
                    .as_u64()
                    .context("end time")?
                    * 1000)
                    .to_string()
            );
            state["action"] = json!("refund");
            state["operation"] = json!("prepare");
            state["genesis_transaction_id"] = request["record"]["transaction_id"].clone();
            state["genesis_utxos"] = request["genesis_utxos"].clone();
            state["payment_utxo"] = request["payment_utxo"].clone();
            state["payment_state"] = request["payment_state"].clone();
            state["funding_utxos"] = request["funding_utxos"].clone();
            state["fee_rate"] = request["fee_rate"].clone();
            state.as_object_mut().unwrap().remove("token_utxos");
            prepared(&state)
        }
        "finalize" => {
            let mut state = request["prepared"]["internal_state"].clone();
            let compiled = programs(&state["manifest"], compiler)?;
            for (field, value) in compiled.as_object().unwrap() {
                ensure!(
                    state[field] == *value,
                    "stored derived job field differs: {field}"
                );
            }
            ensure!(
                state["end_at_ms"]
                    == json!(
                        (state["manifest"]["time"]["end"]
                            .as_u64()
                            .context("end time")?
                            * 1000)
                            .to_string()
                    ),
                "stored deadline differs"
            );
            state["operation"] = json!("finalize");
            state["signed_tx_json"] = request["signed_tx_json"].clone();
            state["review_hash"] = request["prepared"]["review_hash"].clone();
            prepared(&state)
        }
        _ => anyhow::bail!("unsupported job-builder operation"),
    }
}
fn prepared(state: &Value) -> Result<Value> {
    let mut out = transaction::run(state).map_err(|e| anyhow::anyhow!(e.to_string()))?;
    out["internal_state"] = state.clone();
    out["broadcast"] = json!(false);
    Ok(out)
}

#[cfg(test)]
mod immediate_schedule_tests {
    use super::*;
    const NOW: u64 = 1_800_000_000;
    const KEY: &str = "12a96485a22db808c23b5dd23ed66a269f934f26110f7385e53e4f7abfca1598";
    fn make(settings: &Value) -> Result<Value> {
        make_manifest(settings, KEY, NOW, &"ab".repeat(32))
    }
    fn query_settings(query_at: u64) -> Value {
        json!({"name":"Immediate schedule","sources":[{"url":"https://example.com/api","select":{"kind":"pointer","path":"/value"},"as":"json","stamp":null}],"query_at":query_at})
    }
    #[test]
    fn one_query_past_or_present_starts_immediately() -> Result<()> {
        for requested in [0, 499_999_999, 500_000_000, NOW - 1, NOW] {
            let manifest = make(&query_settings(requested))?;
            assert_eq!(
                manifest["time"],
                json!({"start":NOW,"end":NOW+300,"step":300,"window":300,"deadline":300})
            );
            assert_eq!(manifest["output"], json!({"type":"json","unit":"value"}));
            assert!(manifest.get("query_at").is_none());
            assert!(manifest.get("requested_query_at").is_none());
        }
        Ok(())
    }
    #[test]
    fn one_query_future_waits_for_requested_time() -> Result<()> {
        let manifest = make(&query_settings(NOW + 600))?;
        assert_eq!(
            manifest["time"],
            json!({"start":NOW+600,"end":NOW+900,"step":300,"window":300,"deadline":300})
        );
        assert!(crate::storage::due_rounds(&manifest, NOW as i64)?.is_empty());
        assert!(crate::storage::due_rounds(&manifest, NOW as i64 + 599)?.is_empty());
        assert_eq!(
            crate::storage::due_rounds(&manifest, NOW as i64 + 600)?,
            vec![0]
        );
        Ok(())
    }
    #[test]
    fn one_query_has_only_round_zero_and_no_round_after_expiry() -> Result<()> {
        let manifest = make(&query_settings(NOW - 10))?;
        for elapsed in [0, 1, 120, 299] {
            assert_eq!(
                crate::storage::due_rounds(&manifest, NOW as i64 + elapsed)?,
                vec![0]
            );
        }
        for elapsed in [300, 301, 600] {
            assert!(crate::storage::due_rounds(&manifest, NOW as i64 + elapsed)?.is_empty());
        }
        Ok(())
    }
    #[test]
    fn one_query_validates_timestamp_and_end_overflow_bounds() -> Result<()> {
        let edge = make(&query_settings(4_000_000_000 - 300))?;
        assert_eq!(edge["time"]["end"], 4_000_000_000u64);
        for query in [4_000_000_000 - 299, 4_000_000_001] {
            assert!(make(&query_settings(query)).is_err());
        }
        let mut invalid = query_settings(NOW);
        for value in [Value::Null, json!(-1), json!(1.5), json!("1800000000")] {
            invalid["query_at"] = value;
            assert!(make(&invalid).is_err());
        }
        assert!(make_manifest(&query_settings(NOW), KEY, u64::MAX, &"ab".repeat(32)).is_err());
        Ok(())
    }
    #[test]
    fn one_query_rejects_value_conversion_and_mixed_timing_schemas() -> Result<()> {
        let mut input = query_settings(NOW);
        input["output"] = json!({"type":"bool","unit":"signal"});
        input["sources"][0]["as"] = json!("bool");
        assert!(make(&input).is_err());
        for field in ["end_at", "rounds", "delay_seconds", "interval_seconds"] {
            let mut mixed = query_settings(NOW);
            mixed[field] = json!(1);
            assert!(make(&mixed).is_err());
        }
        Ok(())
    }
    #[test]
    fn old_schedule_schemas_are_rejected_without_translation() {
        let mut old = query_settings(NOW);
        old.as_object_mut().unwrap().remove("query_at");
        old["end_at"] = json!(NOW + 1001);
        old["rounds"] = json!(3);
        assert!(make(&old).is_err());
        old.as_object_mut().unwrap().remove("end_at");
        old.as_object_mut().unwrap().remove("rounds");
        old["delay_seconds"] = json!(60);
        old["duration_seconds"] = json!(300);
        old["interval_seconds"] = json!(120);
        assert!(make(&old).is_err());
    }
}
