use crate::{chain::Chain, config::uint, wallet::operator};
use anyhow::{Result, ensure};
use serde_json::Value;



pub(super) fn authorize(uid: u32, worker: u32, operation: &str) -> Result<()> {
    let automatic = matches!(
        operation,
        "info" | "fifty-receipt" | "fifty-admit" | "fifty-activate"
    );
    let administrative = matches!(
        operation,
        "send-kas"
            | "send-token"
            | "stake-v5-register"
            | "stake-v5-topup"
            | "stake-v5-withdraw-partial"
            | "stake-v5-withdraw"
            | "stake-v5-reclaim"
    );
    ensure!(
        (uid == worker && automatic) || (uid == 0 && (automatic || administrative)),
        "signer operation not authorized"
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
    authorize(0, 0, operation)?;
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
        let job = crate::transactions::native::fifty::validate(request, key)?;
        let query_at = match job.state.get("queryAt") {
            Some(argent_runtime::ArtifactValue::Int(value)) => u64::try_from(*value)?,
            _ => anyhow::bail!("fifty query time missing"),
        };
        ensure!(
            query_at >= 500_000_000_000,
            "fifty query time is outside the timestamp domain"
        );
        let adapter = crate::fifty::adapter_for_cell(&job)?;
        if adapter.uses_server_clock() {
            let current = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_millis();
            ensure!(
                current >= u128::from(query_at),
                "fifty query time has not reached server time"
            );
        } else {
            ensure!(
                uint(&consensus["pastMedianTime"])? > query_at,
                "fifty query time has not passed consensus time"
            );
        }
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
        let proof = crate::transactions::native::fifty::proof(&job.outpoint, &job.utxo);
        let address = crate::chain::contracts::address(job.utxo.script_public_key.script())?;
        let reference = serde_json::json!({
        "inputs":[
        {
        "txid":job.outpoint.transaction_id.to_string(),
        "index":job.outpoint.index
        }
        ],
        "transaction":{
        "inputs":[
        {
        "previousOutpoint":proof[
        "outpoint"
        ]
        }
        ]
        },
        "input_utxos":[
        proof
        ],
        "input_addresses":[
        address
        ]
        });
        operator::validate_inputs(chain, &reference)?;
        return Ok(());
    }
    operator::validate_request(chain, key, operation, request)?;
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
    let fee = uint(&prepared["fee_sompi"])?;
    ensure!(
        fee > 0 && fee <= max_fee && fee <= uint(&request["max_fee_sompi"])?,
        "signed fee ceiling exceeded"
    );
    Ok(())
}
