use crate::{
    chain::Chain,
    config::{text, uint},
    protocol,
    wallet::operator,
};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
pub(super) fn authorize(uid: u32, worker: u32, operation: &str) -> Result<()> {
    let automatic = matches!(
        operation,
        "info"
            | "attested-answer"
            | "attested-claim"
            | "fifty-receipt"
            | "fifty-admit"
            | "fifty-activate"
    );
    let administrative = matches!(
        operation,
        "send-kas"
            | "send-token"
            | "attested-register"
            | "attested-withdraw"
            | "attested-reclaim"
            | "stake-v5-register"
            | "stake-v5-topup"
            | "stake-v5-withdraw-partial"
            | "stake-v5-withdraw"
            | "stake-v5-reclaim"
            | "job-create"
            | "job-refund"
    );
    ensure!(
        (uid == worker && automatic) || (uid == 0 && (automatic || administrative)),
        "signer operation not authorized"
    );
    Ok(())
}
fn answer_time(time: &Value, answer: &Value, current: u64) -> Result<()> {
    ensure!(
        uint(&answer["round"])? == 0,
        "only the single scheduled query is supported"
    );
    let start = uint(&time["start"])?;
    let end = uint(&time["end"])?;
    let observed = uint(&answer["observed_at"])?;
    ensure!(
        observed >= start && observed < end && observed <= current && current < end,
        "answer outside scheduled query or delivery deadline"
    );
    Ok(())
}
pub(super) fn request(
    chain: &Chain,
    key: &str,
    operation: &str,
    request: &mut Value,
    max_fee: u64,
) -> Result<()> {
    ensure!(
        request["node_key"] == key,
        "signer wallet identity mismatch"
    );
    let requested = uint(&request["max_fee_sompi"])?;
    ensure!(
        requested > 0 && requested <= max_fee,
        "signer fee ceiling exceeded"
    );
    request["max_fee_sompi"] = requested.to_string().into();
    let consensus = chain.state()?;
    if matches!(
        operation,
        "fifty-receipt" | "fifty-admit" | "fifty-activate"
    ) {
        let job = crate::wallet::native::fifty::validate(request, key)?;
        let query_at = match job.state.get("queryAt") {
            Some(argent_runtime::ArtifactValue::Int(value)) => u64::try_from(*value)?,
            _ => anyhow::bail!("fifty query time missing"),
        };
        ensure!(
            query_at >= 500_000_000_000 && query_at <= uint(&consensus["pastMedianTime"])?,
            "fifty query is not due"
        );
        if operation == "fifty-admit" {
            let admission: crate::fifty::AdmissionRequest =
                serde_json::from_value(request["admission"].clone())?;
            ensure!(
                admission.current_daa <= uint(&consensus["virtualDaaScore"])?,
                "future fifty maturity coordinate"
            );
        }
        // The receipt references the current job without spending it. Prove that
        // reference independently, as well as all actual inputs after building.
        let proof = crate::wallet::native::fifty::proof(&job.outpoint, &job.utxo);
        let address = crate::chain::contracts::address(job.utxo.script_public_key.script())?;
        let reference = serde_json::json!({"inputs":[{"txid":job.outpoint.transaction_id.to_string(),"index":job.outpoint.index}],"transaction":{"inputs":[{"previousOutpoint":proof["outpoint"]}]},"input_utxos":[proof],"input_addresses":[address]});
        operator::validate_inputs(chain, &reference)?;
        return Ok(());
    }
    operator::validate_request(chain, key, operation, request)?;
    if operation == "attested-answer" {
        let record = &request["job_record"];
        chain.check_job(record)?;
        ensure!(
            request["job_id"] == record["job_id"],
            "answer job transaction identity differs"
        );
        let answer = &request["answer"];
        protocol::fields(answer, &["round", "observed_at", "values"], &[])?;
        answer_time(&record["manifest"]["time"], answer, crate::config::now())?;
        let values = answer["values"]
            .as_array()
            .context("answer values missing")?;
        ensure!(
            (1..=3).contains(&values.len())
                && Some(values.len()) == record["manifest"]["sources"].as_array().map(Vec::len),
            "answer source count differs"
        );
    }
    if operation == "attested-claim" {
        ensure!(
            uint(&request["observed_daa_score"])? <= uint(&consensus["virtualDaaScore"])?,
            "future stake maturity score"
        );
        let raw = hex::decode(text(&request["answer_hex"])?)?;
        let envelope = crate::attested::ProofEnvelope::decode(&raw)?;
        ensure!(
            hex::encode(envelope.answer.node) == key,
            "claim answer belongs to another node"
        );
        ensure!(
            serde_json::to_value(envelope)? == request["receipt"]["envelope"],
            "claim receipt statement differs"
        );
    }
    Ok(())
}
pub(super) fn prepared(
    chain: &Chain,
    request: &Value,
    prepared: &mut Value,
    max_fee: u64,
) -> Result<()> {
    operator::attach_input_proofs(prepared, request)?;
    operator::validate_prepared(prepared)?;
    operator::validate_inputs(chain, prepared)?;
    if request["operation"] == "attested-answer" {
        let raw = hex::decode(text(&prepared["transaction"]["payload"])?)?;
        let envelope = crate::attested::ProofEnvelope::decode(&raw)?;
        ensure!(
            hex::encode(envelope.answer.node) == request["node_key"]
                && hex::encode(envelope.answer.job) == request["job_id"]
                && envelope.answer.round == uint(&request["answer"]["round"])?
                && envelope.answer.observed_at == uint(&request["answer"]["observed_at"])?
                && serde_json::to_value(&envelope.answer.values)? == request["answer"]["values"],
            "signed answer differs from requested statement"
        );
        ensure!(
            serde_json::to_value(&envelope)? == prepared["envelope"]
                && hex::encode(envelope.digest()?) == prepared["answer_hash"],
            "signed proof metadata differs"
        );
    }
    if request["operation"] == "attested-claim" {
        ensure!(
            prepared["transaction"]["payload"] == request["answer_hex"],
            "claim changed the published answer"
        );
    }
    let fee = uint(&prepared["fee_sompi"])?;
    ensure!(
        fee > 0 && fee <= max_fee && fee <= uint(&request["max_fee_sompi"])?,
        "signed fee ceiling exceeded"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{chain::rpc::Rpc, config::now};
    use serde_json::json;
    use std::{path::Path, sync::Arc};
    struct MockRpc;
    impl Rpc for MockRpc {
        fn call(&self, method: &str, _request: &Value) -> Result<Value> {
            match method {
                "getInfo" => Ok(json!({"isSynced":true,"isUtxoIndexed":true})),
                "getBlockDagInfo" => Ok(
                    json!({"networkName":"kaspa-mainnet","pastMedianTime":(now()*1000).to_string(),"virtualDaaScore":"100"}),
                ),
                _ => anyhow::bail!("unexpected mock RPC"),
            }
        }
    }
    #[test]
    fn peer_and_operation_permissions_are_not_caller_controlled() {
        for operation in [
            "attested-claim",
            "attested-answer",
            "fifty-receipt",
            "fifty-admit",
            "fifty-activate",
        ] {
            assert!(authorize(996, 996, operation).is_ok());
            assert!(authorize(997, 996, operation).is_err());
        }
        for operation in [
            "send-kas",
            "send-token",
            "attested-withdraw",
            "attested-register",
            "attested-reclaim",
            "stake-v5-register",
            "stake-v5-topup",
            "stake-v5-withdraw-partial",
            "stake-v5-withdraw",
            "stake-v5-reclaim",
            "job-create",
        ] {
            assert!(authorize(996, 996, operation).is_err());
            assert!(authorize(0, 996, operation).is_ok());
        }
        for operation in [
            "sign-digest",
            "sign-report",
            "init",
            "export",
            "unknown",
            "result",
            "register",
            "withdraw",
            "governance-register",
            "governance-activate",
            "governance-answer",
            "governance-claim",
            "governance-withdraw",
        ] {
            assert!(authorize(996, 996, operation).is_err());
            assert!(authorize(0, 996, operation).is_err());
        }
    }
    #[test]
    fn independent_fee_and_owner_policy_rejects_before_signing() -> Result<()> {
        let chain = Chain::new(Arc::new(MockRpc), Path::new("/unused"));
        let key = "11".repeat(32);
        let mut request = json!({"node_key":key,"max_fee_sompi":"101"});
        assert!(super::request(&chain, &key, "send-kas", &mut request, 100).is_err());
        request["max_fee_sompi"] = "100".into();
        request["node_key"] = "22".repeat(32).into();
        assert!(super::request(&chain, &key, "send-kas", &mut request, 100).is_err());
        request["node_key"] = key.clone().into();
        super::request(&chain, &key, "send-kas", &mut request, 100)?;
        request["max_fee_sompi"] = "0".into();
        assert!(super::request(&chain, &key, "send-kas", &mut request, 100).is_err());
        Ok(())
    }
    #[test]
    fn synchronized_rpc_cannot_be_substituted_by_request_fields() -> Result<()> {
        let chain = Chain::new(Arc::new(MockRpc), Path::new("/unused"));
        let key = "11".repeat(32);
        let mut request = json!({"node_key":key,"network_id":hex::encode(crate::governance::network_id("kaspa-mainnet")),"max_fee_sompi":"100","observed_daa_score":"101","rpc_server":"attacker","compiler":"attacker"});
        assert!(super::request(&chain, &key, "attested-claim", &mut request, 100).is_err());
        request["observed_daa_score"] = "100".into();
        assert!(super::request(&chain, &key, "attested-claim", &mut request, 100).is_err());
        Ok(())
    }
    #[test]
    fn signed_outputs_and_live_input_proofs_are_checked_independently() -> Result<()> {
        struct FundingRpc(Value);
        impl Rpc for FundingRpc {
            fn call(&self, method: &str, request: &Value) -> Result<Value> {
                if method == "getUtxosByAddresses" {
                    Ok(json!({"entries":[self.0.clone()]}))
                } else {
                    MockRpc.call(method, request)
                }
            }
        }
        let pair = secp256k1::Keypair::from_seckey_slice(secp256k1::SECP256K1, &[1; 32])?;
        let key = pair.x_only_public_key().0.serialize();
        let address = kaspa_addresses::Address::new(
            kaspa_addresses::Prefix::Mainnet,
            kaspa_addresses::Version::PubKey,
            &key,
        )
        .to_string();
        let funding = json!({"outpoint":{"transactionId":"11".repeat(32),"index":0},"utxoEntry":{"amount":"1000000000","scriptPublicKey":{"version":0,"scriptPublicKey":format!("20{}ac",hex::encode(key))},"blockDaaScore":"50","isCoinbase":false}});
        let request = json!({"operation":"send-kas","node_key":hex::encode(key),"recipient":address,"amount_raw":"100000000","funding_utxos":[funding],"fee_rate_milli":"1000","max_fee_sompi":"10000000"});
        let signed = crate::wallet::native::run_with_key(&request, &pair)
            .map_err(|_| anyhow::anyhow!("synthetic transaction build failed"))?;
        let chain = Chain::new(Arc::new(FundingRpc(funding.clone())), Path::new("/unused"));
        let mut verified = signed.clone();
        super::prepared(&chain, &request, &mut verified, 10_000_000)?;
        let mut substituted = signed.clone();
        substituted["transaction"]["outputs"][0]["amount"] = "1".into();
        assert!(super::prepared(&chain, &request, &mut substituted, 10_000_000).is_err());
        let mut false_live = funding;
        false_live["utxoEntry"]["amount"] = "1000000001".into();
        let chain = Chain::new(Arc::new(FundingRpc(false_live)), Path::new("/unused"));
        assert!(super::prepared(&chain, &request, &mut signed.clone(), 10_000_000).is_err());
        assert!(super::prepared(&chain, &request, &mut signed.clone(), 1).is_err());
        Ok(())
    }
    #[test]
    fn answer_time_matches_single_query_boundaries() -> Result<()> {
        let time = json!({"start":1000,"end":1300});
        answer_time(&time, &json!({"round":0,"observed_at":1000}), 1000)?;
        answer_time(&time, &json!({"round":0,"observed_at":1299}), 1299)?;
        for (round, observed, current) in [
            (1, 1000, 1000),
            (0, 999, 1000),
            (0, 1300, 1300),
            (0, 1100, 1099),
            (0, 1000, 1300),
        ] {
            assert!(
                answer_time(
                    &time,
                    &json!({"round":round,"observed_at":observed}),
                    current
                )
                .is_err()
            );
        }
        Ok(())
    }
}
