use crate::{
    chain::{Chain, ChainError},
    config::Config,
    token,
    wallet::Wallet,
};
use oracle_node::{
    chain::{contracts, rpc::Rpc},
    governance, stake_v5,
};
use serde_json::{Value, json};
use std::{sync::Arc, time::Duration};

pub struct Service {
    wallet: Wallet,
    rpc: Arc<dyn Rpc>,
    config: Config,
}

impl Service {
    pub fn new(wallet: Wallet, rpc: Arc<dyn Rpc>, config: Config) -> Self {
        Self {
            wallet,
            rpc,
            config,
        }
    }

    pub fn handle(&self, uid: u32, request: Value) -> Value {
        match self.dispatch(uid, &request) {
            Ok(value) => json!({"ok": true, "result": value}),
            Err(error) => error_reply(error),
        }
    }

    fn dispatch(&self, uid: u32, request: &Value) -> anyhow::Result<Value> {
        let operation = request["operation"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("operation missing"))?;
        crate::ipc::authorize(
            uid,
            self.config.worker_uid,
            self.config.admin_uid,
            operation,
        )
        .map_err(|message| anyhow::anyhow!(message))?;
        match operation {
            "identity" => Ok(
                json!({"network": "kaspa-mainnet", "public_key_hex": self.wallet.public_key_hex(), "address": self.wallet.address()}),
            ),
            "receive_address" => {
                Ok(json!({"address": self.wallet.address(), "network": "kaspa-mainnet"}))
            }
            "balances" => self.balances(),
            "stake_descriptor" => self.stake_descriptor(request),
            "submit_oracle" => {
                crate::oracle::submit(request, &self.wallet, Arc::clone(&self.rpc), &self.config)
            }
            "send_kas"
            | "send_token"
            | "stake_deposit"
            | "stake_topup"
            | "stake_withdraw_partial"
            | "stake_withdraw"
            | "receipt_quote"
            | "receipt_return"
            | "stake_reclaim" => self.admin_transaction(operation, request),
            _ => anyhow::bail!("unsupported operation"),
        }
    }

    fn balances(&self) -> anyhow::Result<Value> {
        let entries = self.rpc.call(
            "getUtxosByAddresses",
            &json!({"addresses": [self.wallet.address()]}),
        )?;
        let rows = entries["entries"]
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("wallet UTXO response missing"))?;
        anyhow::ensure!(rows.len() <= 10000, "wallet UTXO response exceeds bound");
        let mut sompi = 0u64;
        for row in rows {
            anyhow::ensure!(
                row["utxoEntry"]["covenantId"].is_null(),
                "unexpected wallet covenant input"
            );
            let amount = row["utxoEntry"]["amount"]
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("wallet amount missing"))?
                .parse::<u64>()?;
            sompi = sompi
                .checked_add(amount)
                .ok_or_else(|| anyhow::anyhow!("wallet balance overflow"))?;
        }
        let token_balance =
            match token::discover(Arc::clone(&self.rpc), &self.wallet.public_key_hex()) {
                Ok(found) => json!({
                    "status": "verified_lower_bound",
                    "amount_raw": found.verified_balance_raw.to_string(),
                    "history_complete": found.history_complete,
                    "source": format!("{:?}", found.source).to_lowercase()
                }),
                Err(_) => json!({"status": "unavailable"}),
            };
        Ok(json!({"kas_sompi": sompi.to_string(), "token_balance": token_balance}))
    }

    fn admin_transaction(&self, operation: &str, request: &Value) -> anyhow::Result<Value> {
        let old_operation = match operation {
            "send_kas" => "send-kas",
            "send_token" => "send-token",
            "stake_deposit" => "stake-v5-register",
            "stake_topup" => "stake-v5-topup",
            "stake_withdraw_partial" => "stake-v5-withdraw-partial",
            "stake_withdraw" => "stake-v5-withdraw",
            "receipt_quote" | "receipt_return" | "stake_reclaim" => "stake-v5-reclaim",
            _ => anyhow::bail!("unsupported admin operation"),
        };
        let mut builder_request = request["request"]
            .as_object()
            .ok_or_else(|| anyhow::anyhow!("builder request missing"))?
            .clone();
        builder_request.insert("operation".into(), json!(old_operation));
        builder_request.insert("node_key".into(), json!(self.wallet.public_key_hex()));
        let builder_request = Value::Object(builder_request);
        let requested_ceiling = builder_request["max_fee_sompi"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("admin fee ceiling missing"))?
            .parse::<u64>()?;
        anyhow::ensure!(
            requested_ceiling > 0 && requested_ceiling <= self.config.max_fee_sompi,
            "admin fee ceiling exceeds signer limit"
        );
        let guarded = matches!(operation, "receipt_quote" | "receipt_return");
        if guarded {
            anyhow::ensure!(
                std::env::var("ORACLE_RECLAIM_ADMIN").as_deref() == Ok("1"),
                "automatic receipt return disabled"
            );
            crate::reclaim_preflight::check_request(&builder_request, requested_ceiling)?;
        }
        let prepared =
            oracle_node::signer_bridge::build_admin(&builder_request, self.wallet.keypair())?;
        let actual_fee = prepared["fee_sompi"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("prepared fee missing"))?
            .parse::<u64>()?;
        anyhow::ensure!(
            actual_fee <= requested_ceiling,
            "prepared fee exceeds signer ceiling"
        );
        oracle_node::signer_bridge::validate_live(Arc::clone(&self.rpc), &prepared)?;
        let txid = prepared["txid"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("prepared transaction ID missing"))?;
        if guarded {
            let tx = builder_request["receipt"]["utxo"]["outpoint"]["transactionId"]
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("missing admission"))?;
            let stake = builder_request["receipt"]["utxo"]["utxoEntry"]["covenantId"]
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("missing stake"))?;
            crate::reclaim_preflight::check_return(
                &prepared,
                &self.wallet.public_key_hex(),
                tx,
                stake,
                requested_ceiling,
            )?;
            if operation == "receipt_quote" {
                return Ok(
                    json!({"txid":txid,"fee_sompi":prepared["fee_sompi"],"broadcast":false}),
                );
            }
            anyhow::ensure!(
                request["quoted_txid"] == txid && request["quoted_fee"] == prepared["fee_sompi"],
                "reclaim differs from quote"
            );
        }
        let proof = Chain::new(Arc::clone(&self.rpc)).submit_and_observe(
            &prepared["transaction"],
            txid,
            Duration::from_millis(self.config.request_timeout_ms),
        )?;
        let mut result = json!({"txid": proof.txid, "accepting_block": proof.accepting_block, "fee_sompi": prepared["fee_sompi"]});
        if operation == "stake_deposit" {
            result["stake_descriptor"] = prepared["stake_state"].clone();
        }
        Ok(result)
    }

    /// Resolve a previously accepted stake registration against the node's
    /// current indexed UTXO pair. This read-only operation never broadcasts.
    fn stake_descriptor(&self, request: &Value) -> anyhow::Result<Value> {
        let hint = &request["stake_descriptor"];
        anyhow::ensure!(hint.is_object(), "stake descriptor hint missing");
        anyhow::ensure!(
            hint["node_key"] == self.wallet.public_key_hex(),
            "stake owner differs"
        );
        let state = stake_v5::builder::stake_from_descriptor(hint)?;
        anyhow::ensure!(
            state.network == governance::network_id("kaspa-mainnet"),
            "stake network differs"
        );
        let artifacts = stake_v5::artifacts()?;
        let builder = artifacts.builder()?;
        let expected_cid = hex::encode(stake_v5::builder::canonical_stake_id(&builder, &state)?);
        anyhow::ensure!(
            hint["gate"]["utxoEntry"]["covenantId"] == expected_cid
                && hint["token"]["utxoEntry"]["covenantId"] == contracts::TOKEN_ID,
            "stake covenant identity differs"
        );
        let gate =
            builder.genesis_output(stake_v5::STAKE_ACTOR, state.to_state()?, stake_v5::CARRIER)?;
        let token = builder.genesis_output(
            stake_v5::TOKEN_ACTOR,
            stake_v5::builder::locked_token_state(&builder, &state)?,
            1,
        )?;
        anyhow::ensure!(
            hint["gate"]["utxoEntry"]["scriptPublicKey"]["scriptPublicKey"]
                == hex::encode(gate.script_public_key.script())
                && hint["token"]["utxoEntry"]["scriptPublicKey"]["scriptPublicKey"]
                    == hex::encode(token.script_public_key.script()),
            "stake script differs from pinned program"
        );
        let mut addresses = Vec::new();
        for field in ["gate", "token"] {
            let script = hint[field]["utxoEntry"]["scriptPublicKey"]["scriptPublicKey"]
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("stake script missing"))?;
            addresses.push(contracts::address(&hex::decode(script)?)?);
        }
        let response = self
            .rpc
            .call("getUtxosByAddresses", &json!({"addresses": addresses}))?;
        let entries = response["entries"]
            .as_array()
            .ok_or_else(|| anyhow::anyhow!("stake UTXO response missing"))?;
        anyhow::ensure!(entries.len() <= 10000, "stake UTXO response exceeds bound");
        let mut resolved = hint.clone();
        for field in ["gate", "token"] {
            let expected = &hint[field];
            let matches = entries
                .iter()
                .filter(|row| {
                    row["outpoint"] == expected["outpoint"]
                        && row["utxoEntry"]["scriptPublicKey"]
                            == expected["utxoEntry"]["scriptPublicKey"]
                        && row["utxoEntry"]["covenantId"] == expected["utxoEntry"]["covenantId"]
                        && row["utxoEntry"]["amount"] == expected["utxoEntry"]["amount"]
                        && row["utxoEntry"]["isCoinbase"] == false
                })
                .collect::<Vec<_>>();
            anyhow::ensure!(
                matches.len() == 1,
                "exact live stake output missing or ambiguous"
            );
            resolved[field] = (*matches[0]).clone();
        }
        let gate_daa = resolved["gate"]["utxoEntry"]["blockDaaScore"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("stake birth DAA missing"))?
            .parse::<u64>()?;
        let token_daa = resolved["token"]["utxoEntry"]["blockDaaScore"]
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("stake token birth DAA missing"))?
            .parse::<u64>()?;
        anyhow::ensure!(
            gate_daa > 0 && gate_daa == token_daa,
            "stake pair birth differs"
        );
        anyhow::ensure!(
            state.birth_daa <= gate_daa,
            "stake origin exceeds live output birth"
        );
        anyhow::ensure!(
            resolved["gate"]["outpoint"]["index"] == 0
                && resolved["token"]["outpoint"]["index"] == 1
                && resolved["gate"]["outpoint"]["transactionId"]
                    == resolved["token"]["outpoint"]["transactionId"],
            "stake output pair identity differs"
        );
        resolved["original_birth_daa"] = json!(
            if state.birth_daa == 0 {
                gate_daa
            } else {
                state.birth_daa
            }
            .to_string()
        );
        Ok(json!({"stake_descriptor": resolved}))
    }
}

fn error_reply(error: anyhow::Error) -> Value {
    if let Some(pre_submit) = error.downcast_ref::<crate::oracle::PreSubmitFailure>() {
        return json!({"ok": false, "error": {
            "code": "not_submitted",
            "message": pre_submit.message,
            "txid": pre_submit.txid
        }});
    }
    let code = match error.downcast_ref::<ChainError>() {
        Some(ChainError::Rejected(_)) => "node_rejected",
        Some(ChainError::Technical(_)) => "technical_error",
        None => "request_failed",
    };
    json!({"ok": false, "error": {"code": code, "message": error.to_string()}})
}

#[cfg(test)]
mod error_tests {
    use super::*;

    #[test]
    fn only_a_pre_submit_failure_reports_definite_non_submission() {
        let txid = "ab".repeat(32);
        let response = error_reply(anyhow::Error::new(crate::oracle::PreSubmitFailure {
            txid: txid.clone(),
            message: "input unavailable".into(),
        }));
        assert_eq!(response["error"]["code"], "not_submitted");
        assert_eq!(response["error"]["txid"], txid);
        let technical = error_reply(anyhow::Error::new(ChainError::Technical("unknown".into())));
        assert_eq!(technical["error"]["code"], "technical_error");
        assert!(technical["error"]["txid"].is_null());
    }
}
