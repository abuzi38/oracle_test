//! Explicit V5 owner operations with independently verified financial inputs.
mod selection;
use super::{Wallet, stake, state::WalletState, submission};
use crate::{
    chain::{
        Chain,
        contracts::{TOKEN_ID, address},
    },
    config::{Config, uint},
    storage::Store,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

fn accepted_with_descendants(chain: &Chain, rows: &[Value], payload: &Value) -> Result<bool> {
    if chain.is_confirmed(payload)? {
        return Ok(true);
    }
    let id = payload["txid"].as_str().context("v5 ancestor txid")?;
    let mut descendants = BTreeSet::from([id.to_owned()]);
    loop {
        let before = descendants.len();
        for row in rows {
            let p = &row["payload"];
            let Some(txid) = p["txid"].as_str() else {
                continue;
            };
            if descendants.contains(txid) {
                continue;
            }
            let tx: kaspa_consensus_core::tx::Transaction =
                crate::chain::rpc::to_native_transaction(&p["transaction"])?.try_into()?;
            ensure!(
                tx.id().to_string() == txid,
                "v5 descendant transaction identity differs"
            );
            if tx
                .inputs
                .iter()
                .any(|i| descendants.contains(&i.previous_outpoint.transaction_id.to_string()))
            {
                descendants.insert(txid.to_owned());
            }
        }
        if descendants.len() == before {
            break;
        }
    }
    for row in rows {
        let p = &row["payload"];
        let Some(txid) = p["txid"].as_str() else {
            continue;
        };
        if txid != id && descendants.contains(txid) && chain.is_confirmed(p)? {
            // A live accepted descendant consumes the exact signed ancestor
            // transaction IDs; no old-branch input or date is substituted.
            super::operator::validate_prepared(p)?;
            return Ok(true);
        }
    }
    Ok(false)
}

/// Durable descriptors are hints only: reconstruct both pinned programs and
/// canonical genesis, then prove the exact current pair via synchronized RPC.
pub fn live_stakes(
    chain: &Chain,
    store: &Store,
    config: &Config,
    node: &str,
) -> Result<Vec<Value>> {
    chain.state()?;
    let mut hints = store.v5_stake_descriptors()?;
    hints.extend(
        store
            .wallet_transactions(None)?
            .into_iter()
            .map(|r| r["payload"]["stake_state"].clone())
            .filter(|v| v["protocol"] == 5)
            .collect::<Vec<_>>(),
    );
    if config.governance_registration["protocol"] == 5 {
        hints.push(config.governance_registration.clone());
    }
    let artifacts = crate::stake_v5::artifacts()?;
    let builder = artifacts.builder()?;
    let mut seen = BTreeSet::new();
    let mut found = BTreeMap::new();
    for hint in hints {
        let state = crate::stake_v5::builder::stake_from_descriptor(&hint)?;
        ensure!(
            hex::encode(state.node) == node
                && state.network == crate::governance::network_id("kaspa-mainnet"),
            "v5 stake hint owner/network differs"
        );
        let cid = hex::encode(crate::stake_v5::builder::canonical_stake_id(
            &builder, &state,
        )?);
        if !seen.insert((cid.clone(), state.amount_atoms, state.birth_daa)) {
            continue;
        }
        let gate = builder.genesis_output(
            crate::stake_v5::STAKE_ACTOR,
            state.to_state()?,
            crate::stake_v5::CARRIER,
        )?;
        let token = builder.genesis_output(
            crate::stake_v5::TOKEN_ACTOR,
            crate::stake_v5::builder::locked_token_state(&builder, &state)?,
            1,
        )?;
        let rows = chain.rpc.call(
            "getUtxosByAddresses",
            &json!({
            "addresses":[
            address(gate.script_public_key.script())?,
            address(token.script_public_key.script())?
            ]
            }),
        )?;
        let entries = rows["entries"]
            .as_array()
            .context("v5 stake UTXOs missing")?;
        ensure!(entries.len() <= 10000, "v5 stake response exceeds bound");
        for g in entries {
            let u = &g["utxoEntry"];
            if g["outpoint"]["index"] != 0
                || u["covenantId"] != cid
                || u["isCoinbase"] != false
                || uint(&u["amount"])? != crate::stake_v5::CARRIER
                || u["scriptPublicKey"]
                    != json!({"version":0,"scriptPublicKey":hex::encode(gate.script_public_key.script())})
            {
                continue;
            }
            let pair = entries
                .iter()
                .filter(|t| {
                    t["outpoint"]["index"] == 1
                        && t["outpoint"]["transactionId"] == g["outpoint"]["transactionId"]
                        && t["utxoEntry"]["covenantId"] == TOKEN_ID
                        && t["utxoEntry"]["isCoinbase"] == false
                        && t["utxoEntry"]["scriptPublicKey"]
                            == json!({
                            "version":0,
                            "scriptPublicKey":hex::encode(token.script_public_key.script())
                            })
                })
                .collect::<Vec<_>>();
            ensure!(
                pair.len() == 1,
                "canonical v5 stake pair missing or ambiguous"
            );
            let daa = uint(&u["blockDaaScore"])?;
            ensure!(
                daa > 0
                    && uint(&pair[0]["utxoEntry"]["blockDaaScore"])? == daa
                    && uint(&pair[0]["utxoEntry"]["amount"])? > 0,
                "v5 stake pair creation/carrier differs"
            );
            ensure!(
                state.birth_daa == 0 || state.birth_daa <= daa,
                "v5 stake origin exceeds output birth"
            );
            let mut value = hint.clone();
            value["gate"] = g.clone();
            value["token"] = pair[0].clone();
            value["original_birth_daa"] = json!(
                if state.birth_daa == 0 {
                    daa
                } else {
                    state.birth_daa
                }
                .to_string()
            );
            found.insert(
                format!(
                    "{}:0",
                    g["outpoint"]["transactionId"]
                        .as_str()
                        .context("v5 gate txid")?
                ),
                value,
            );
        }
    }
    Ok(found.into_values().collect())
}

/// At most one explicit send; the signer and durable outbox independently
/// enforce owner identity, native VM conservation and exact-input reservations.
pub fn execute(
    chain: &Chain,
    store: &Store,
    wallet: &Wallet,
    config: &Config,
    operation: &str,
    amount: Option<u64>,
) -> Result<Value> {
    execute_with_reader(
        chain,
        store,
        wallet,
        config,
        operation,
        amount,
        &super::token_index::PublicReader,
    )
}
pub fn execute_with_reader(
    chain: &Chain,
    store: &Store,
    wallet: &Wallet,
    config: &Config,
    operation: &str,
    amount: Option<u64>,
    reader: &dyn super::token_index::Reader,
) -> Result<Value> {
    ensure!(
        [
            "stake-v5-register",
            "stake-v5-topup",
            "stake-v5-withdraw-partial",
            "stake-v5-withdraw"
        ]
        .contains(&operation),
        "unsupported stake-v5 command"
    );
    super::operator::ensure_v5_only(config, store)?;
    let _lock = stake::operator_lock(wallet)?;
    chain.state()?;
    let identity = WalletState::new(wallet)?;
    let rows = store.wallet_transactions(None)?;
    let mut evidence_rows = rows.clone();
    evidence_rows.extend(
        store
            .fifty_evidence()?
            .into_iter()
            .map(|payload| json!({"payload":payload})),
    );
    let mut pending = vec![];
    for row in &rows {
        let p = &row["payload"];
        if !p["stake_operation"]
            .as_str()
            .is_some_and(|op| op.starts_with("stake-v5-") && op != "stake-v5-reclaim")
            || !["prepared", "submitted"]
                .iter()
                .any(|s| row["status"] == *s)
            || store
                .wallet_delivery(p["txid"].as_str().context("v5 pending txid")?)?
                .is_some_and(|v| v["replacement_txid"].is_string())
        {
            continue;
        }
        if accepted_with_descendants(chain, &evidence_rows, p)? {
            let txid = p["txid"].as_str().context("v5 accepted txid")?;
            store.begin_wallet_submission(txid)?;
            store.mark_wallet_transaction(txid, "confirmed")?;
            store.record_wallet_delivery(txid, "confirmed", None)?;
            continue;
        }
        pending.push(p);
    }
    ensure!(
        pending.len() <= 1,
        "multiple unresolved v5 stake operations"
    );
    if let Some(old) = pending.first() {
        ensure!(
            old["stake_operation"] == operation
                && old["stake_amount_raw"]
                    == amount.map(|v| json!(v.to_string())).unwrap_or(Value::Null),
            "another v5 stake operation is pending; no independent action created"
        );
        if chain.is_in_mempool(old).unwrap_or(false) || !old["stake_request"].is_object() {
            return submission::submit_once(chain, store, old, config.max_fee_sompi);
        }
        let mut request = old["stake_request"].clone();
        request["fee_rate_milli"] = json!(super::receipts::fee_rate(chain)?.to_string());
        request["max_fee_sompi"] = json!(config.max_fee_sompi.to_string());
        return stake::reuse(
            wallet,
            chain,
            store,
            operation,
            request,
            old,
            config.max_fee_sompi,
        );
    }
    let live = live_stakes(chain, store, config, &identity.node_key)?;
    if operation == "stake-v5-register" {
        ensure!(
            live.is_empty(),
            "v5 stake exists; use explicit --stake-topup"
        );
    } else {
        ensure!(live.len() == 1, "exactly one live v5 stake required");
    }
    let mut request = json!({
    "node_key":identity.node_key,
    "network_id":hex::encode(crate::governance::network_id("kaspa-mainnet")),
    "fee_rate_milli":super::receipts::fee_rate(chain)?.to_string(),
    "max_fee_sompi":config.max_fee_sompi.to_string()
    });
    if let Some(amount) = amount {
        ensure!(
            (1..=i64::MAX as u64).contains(&amount),
            "positive bounded stake quantity required"
        );
        request["amount_raw"] = json!(amount.to_string());
    }
    if let Some(current) = live.first() {
        request["stake"] = current.clone();
    }
    let excluded = store.reserved_inputs()?;
    let mut cells = identity.current(chain, store, &excluded)?;
    if ["stake-v5-register", "stake-v5-topup"].contains(&operation) {
        let amount = amount.context("v5 amount missing")?;
        let (slots, maximum) = if operation == "stake-v5-register" {
            (3, i64::MAX as u64)
        } else {
            let current = uint(&request["stake"]["amount_raw"])?;
            (
                2,
                (i64::MAX as u64)
                    .checked_sub(current)
                    .context("stake amount overflow")?,
            )
        };
        // Sufficient locally observed tokens need no external balance service.
        // current() independently rechecks scripts, covenant ID and reservations.
        let local = selection::tokens(&cells, amount, maximum, slots)?;
        let selected = if let Some(selected) = local {
            selected
        } else {
            let balance = identity.balance_with_reader(chain, store, &excluded, reader)?;
            ensure!(
                balance["token_balance_available"] == true,
                "not enough locally verified tokens and verified indexer balance unavailable; no transaction sent"
            );
            cells = balance["outputs"]
                .as_array()
                .context("wallet outputs missing")?
                .clone();
            selection::tokens(&cells, amount, maximum, slots)?.context(
                "token balance needs more than supported KCC input slots or exceeds token capacity; consolidate explicitly")?
        };
        request["token_utxos"] = json!(selected);
    }
    let cash = stake::funding(cells, &identity.node_key)?;
    let prepared = stake::build_funded(
        wallet,
        chain,
        operation,
        request,
        cash,
        config.max_funding_inputs,
    )?;
    store.save_wallet_transaction(&prepared, "prepared")?;
    submission::submit_once(chain, store, &prepared, config.max_fee_sompi)
}
