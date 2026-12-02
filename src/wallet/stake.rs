//! One explicit stake command performs at most one network submission.
use super::{InsufficientFunding, Wallet, operator, state::WalletState, submission};
use crate::{
    chain::{Chain, contracts::TOKEN_ID},
    config::{Config, uint},
    governance,
    storage::Store,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub(crate) fn live_v5_stakes(
    chain: &Chain,
    config: &Config,
    store: &Store,
    key: &str,
) -> Result<Vec<Value>> {
    super::stake_v5::live_stakes(chain, store, config, key)
}

/// Serialize operator stake selection across processes; daemon discovery stays free.
pub(super) fn operator_lock(wallet: &Wallet) -> Result<std::fs::File> {
    use std::os::{
        fd::AsRawFd,
        unix::fs::{MetadataExt, OpenOptionsExt},
    };
    let mut path = wallet.path.as_os_str().to_os_string();
    path.push(".stake.lock");
    let lock = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(std::path::Path::new(&path))?;
    let metadata = lock.metadata()?;
    ensure!(
        metadata.is_file()
            && metadata.uid() == super::operator_runtime::filesystem_uid()
            && metadata.mode() & 0o077 == 0,
        "stake lock must be owner-only"
    );
    ensure!(
        unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0,
        "another stake command is running for this wallet"
    );
    Ok(lock)
}

/// Decimal token amounts are parsed without floating point or silent rounding.
pub fn token_amount(text: &str) -> Result<u64> {
    let amount = positive_token_amount(text)?;
    ensure!(
        amount >= governance::MIN_STAKE,
        "stake must be at least 7000 SOLUNI504E and fit the token contract"
    );
    Ok(amount)
}
pub fn positive_token_amount(text: &str) -> Result<u64> {
    let parts: Vec<_> = text.split('.').collect();
    ensure!((1..=2).contains(&parts.len()), "invalid SOLUNI504E amount");
    ensure!(
        !parts[0].is_empty() && parts[0].bytes().all(|b| b.is_ascii_digit()),
        "invalid SOLUNI504E amount"
    );
    let whole = parts[0].parse::<u64>()?;
    let fraction = if parts.len() == 2 {
        ensure!(
            !parts[1].is_empty()
                && parts[1].len() <= 8
                && parts[1].bytes().all(|b| b.is_ascii_digit()),
            "at most eight SOLUNI504E decimal places allowed"
        );
        parts[1]
            .parse::<u64>()?
            .checked_mul(10u64.pow(8 - parts[1].len() as u32))
            .context("amount overflow")?
    } else {
        0
    };
    let amount = whole
        .checked_mul(100_000_000)
        .and_then(|v| v.checked_add(fraction))
        .context("amount overflow")?;
    ensure!(
        (1..=i64::MAX as u64).contains(&amount),
        "stake amount must be positive and fit the token contract"
    );
    Ok(amount)
}
fn deposit_payload(p: &Value) -> bool {
    p["stake_state"]["protocol"] == 4
        && p["stake_state"]["birth_daa"] == "0"
        && p["inputs"][0]["txid"] == p["stake_state"]["genesis_author"]["transactionId"]
        && p["inputs"][0]["index"] == p["stake_state"]["genesis_author"]["index"]
        && p["stake_state"]["amount_raw"].is_string()
}
fn live_stakes(chain: &Chain, config: &Config, store: &Store, key: &str) -> Result<Vec<Value>> {
    let mut descriptors = BTreeMap::new();
    let mut rows = store.stake_descriptors()?;
    if !config.governance_registration.is_null() {
        rows.push(config.governance_registration.clone());
    }
    for descriptor in rows {
        let state = crate::attested::builder::stake_from_descriptor(&descriptor)?;
        let cid = descriptor["gate"]["utxoEntry"]["covenantId"]
            .as_str()
            .context("stake covenant ID missing")?;
        descriptors.insert((cid.to_owned(), state.birth_daa), descriptor);
    }
    let mut live = Vec::new();
    for descriptor in descriptors.values() {
        if let Some(stake) = chain.find_governance_stake(descriptor, key)?
            && !live
                .iter()
                .any(|old: &Value| old["gate"]["outpoint"] == stake["gate"]["outpoint"])
        {
            live.push(stake);
        }
    }
    Ok(live)
}
pub(super) fn funding(mut cells: Vec<Value>, key: &str) -> Result<Vec<Value>> {
    cells.retain(|c| {
        c["asset"] == "kas"
            && c["utxoEntry"]["covenantId"].is_null()
            && c["utxoEntry"]["scriptPublicKey"]
                == json!({"version":0,"scriptPublicKey":format!("20{key}ac")})
    });
    let mut ranked = cells
        .into_iter()
        .map(|c| Ok((uint(&c["utxoEntry"]["amount"])?, c)))
        .collect::<Result<Vec<_>>>()?;
    ranked.sort_by(|a, b| {
        b.0.cmp(&a.0).then_with(|| {
            a.1["outpoint"]
                .to_string()
                .cmp(&b.1["outpoint"].to_string())
        })
    });
    Ok(ranked.into_iter().map(|(_, c)| c).collect())
}
fn prepare(wallet: &Wallet, chain: &Chain, operation: &str, request: &Value) -> Result<Value> {
    operator::validate_request(
        chain,
        request["node_key"].as_str().context("node key missing")?,
        operation,
        request,
    )?;
    let mut p = wallet.call(operation, request.clone())?;
    operator::attach_input_proofs(&mut p, request)?;
    operator::validate_prepared(&p)?;
    Ok(p)
}
pub(super) fn build_funded(
    wallet: &Wallet,
    chain: &Chain,
    operation: &str,
    mut request: Value,
    cells: Vec<Value>,
    limit: usize,
) -> Result<Value> {
    let mut selected = vec![];
    for cell in cells.into_iter().take(limit) {
        selected.push(cell);
        request["funding_utxos"] = json!(selected);
        match prepare(wallet, chain, operation, &request) {
            Ok(p) => return Ok(p),
            Err(e) if e.downcast_ref::<InsufficientFunding>().is_some() => continue,
            Err(e) => return Err(e),
        }
    }
    anyhow::bail!("not enough available KAS funding for stake, carriers and fee")
}
/// A manual command may replace its rejected attempt, never use other inputs.
pub(super) fn reuse(
    wallet: &Wallet,
    chain: &Chain,
    store: &Store,
    operation: &str,
    request: Value,
    old: &Value,
    ceiling: u64,
) -> Result<Value> {
    if chain.is_confirmed(old)? || chain.is_in_mempool(old).unwrap_or(false) {
        // Even an already accepted attempt must become one-shot durably.
        return submission::submit_once(chain, store, old, ceiling);
    }
    operator::validate_inputs(chain, old)?;
    let new = prepare(wallet, chain, operation, &request)?;
    let prepared = if uint(&new["fee_sompi"])? > uint(&old["fee_sompi"])? {
        store.save_wallet_replacement(old["txid"].as_str().context("old transaction id")?, &new)?;
        new
    } else {
        old.clone()
    };
    submission::submit_once(chain, store, &prepared, ceiling)
}
pub fn deposit(
    chain: &Chain,
    store: &Store,
    wallet: &Wallet,
    config: &Config,
    amount: u64,
) -> Result<Value> {
    deposit_with_reader(
        chain,
        store,
        wallet,
        config,
        amount,
        &super::token_index::PublicReader,
    )
}
/// Inject only public token discovery; funding and signing still use local proofs.
pub fn deposit_with_reader(
    chain: &Chain,
    store: &Store,
    wallet: &Wallet,
    config: &Config,
    amount: u64,
    reader: &dyn super::token_index::Reader,
) -> Result<Value> {
    let _lock = operator_lock(wallet)?;
    chain.state()?;
    let state = WalletState::new(wallet)?;
    let rows = store.wallet_transactions(None)?;
    let mut pending = vec![];
    for row in &rows {
        if !deposit_payload(&row["payload"])
            || !["prepared", "submitted"]
                .iter()
                .any(|s| row["status"] == *s)
        {
            continue;
        }
        if store
            .wallet_delivery(row["txid"].as_str().context("transaction id")?)?
            .is_some_and(|d| d["replacement_txid"].is_string())
        {
            continue;
        }
        if !chain.is_confirmed(&row["payload"])? {
            pending.push(&row["payload"]);
        }
    }
    ensure!(
        pending.len() <= 1,
        "multiple unresolved stake deposits; resolve their identities before sending"
    );
    if let Some(old) = pending.first() {
        ensure!(
            uint(&old["stake_state"]["amount_raw"])? == amount,
            "another stake amount is already pending; no second deposit was created"
        );
        let proofs = old["input_utxos"]
            .as_array()
            .context("pending stake input proofs missing")?;
        let tokens: Vec<_> = proofs
            .iter()
            .filter(|c| c["utxoEntry"]["covenantId"] == TOKEN_ID)
            .cloned()
            .collect();
        let fees: Vec<_> = proofs
            .iter()
            .filter(|c| c["utxoEntry"]["covenantId"] != TOKEN_ID)
            .cloned()
            .collect();
        let request = json!({"node_key":state.node_key,"network_id":hex::encode(governance::network_id("kaspa-mainnet")),"amount_raw":amount.to_string(),"fee_rate_milli":"1000","max_fee_sompi":config.max_fee_sompi.to_string(),"funding_utxos":fees,"token_utxos":tokens});
        return reuse(
            wallet,
            chain,
            store,
            "attested-register",
            request,
            old,
            config.max_fee_sompi,
        );
    }
    ensure!(
        live_stakes(chain, config, store, &state.node_key)?.is_empty(),
        "a stake already exists; withdraw it before creating another"
    );
    let excluded = store.reserved_inputs()?;
    let balance = state.balance_with_reader(chain, store, &excluded, reader)?;
    ensure!(
        balance["token_balance_available"] == true,
        "verified token balance unavailable; no transaction sent"
    );
    let cells = balance["outputs"]
        .as_array()
        .context("wallet outputs missing")?;
    let mut tokens = cells
        .iter()
        .filter(|c| c["asset"] == "soluni504e")
        .map(|c| Ok((uint(&c["amount_raw"])?, c.clone())))
        .collect::<Result<Vec<_>>>()?;
    tokens.sort_by(|a, b| {
        b.0.cmp(&a.0).then_with(|| {
            a.1["outpoint"]
                .to_string()
                .cmp(&b.1["outpoint"].to_string())
        })
    });
    let mut selected = vec![];
    let mut total = 0u64;
    for (value, cell) in tokens.into_iter().take(3) {
        selected.push(cell);
        total = total.checked_add(value).context("token sum overflow")?;
        if total >= amount {
            break;
        }
    }
    ensure!(
        total >= amount,
        "stake requires more than the supported three token inputs or balance is insufficient"
    );
    let cash = funding(cells.clone(), &state.node_key)?;
    let request = json!({"node_key":state.node_key,"network_id":hex::encode(governance::network_id("kaspa-mainnet")),"amount_raw":amount.to_string(),"fee_rate_milli":"1000","max_fee_sompi":config.max_fee_sompi.to_string(),"token_utxos":selected});
    let p = build_funded(
        wallet,
        chain,
        "attested-register",
        request,
        cash,
        config.max_funding_inputs,
    )?;
    store.save_wallet_transaction(&p, "prepared")?;
    submission::submit_once(chain, store, &p, config.max_fee_sompi)
}
pub fn withdraw(chain: &Chain, store: &Store, wallet: &Wallet, config: &Config) -> Result<Value> {
    let _lock = operator_lock(wallet)?;
    chain.state()?;
    let state = WalletState::new(wallet)?;
    let rows = store.wallet_transactions(None)?;
    let stakes = live_stakes(chain, config, store, &state.node_key)?;
    ensure!(
        stakes.len() == 1,
        "exactly one live stake is required for withdrawal"
    );
    let stake = &stakes[0];
    let pending: Vec<_> = rows
        .iter()
        .filter(|r| {
            ["prepared", "submitted"].iter().any(|s| r["status"] == *s)
                && r["payload"]["inputs"][0]["txid"] == stake["gate"]["outpoint"]["transactionId"]
                && r["payload"]["inputs"][0]["index"] == stake["gate"]["outpoint"]["index"]
                && r["payload"]["stake_state"].is_null()
        })
        .collect();
    let mut pending_active = vec![];
    for row in pending {
        if !store
            .wallet_delivery(row["txid"].as_str().context("transaction id")?)?
            .is_some_and(|d| d["replacement_txid"].is_string())
        {
            pending_active.push(&row["payload"]);
        }
    }
    ensure!(
        pending_active.len() <= 1,
        "multiple pending stake withdrawals"
    );
    if let Some(old) = pending_active.first() {
        let fees: Vec<_> = old["input_utxos"]
            .as_array()
            .context("pending withdrawal proofs missing")?
            .iter()
            .skip(2)
            .cloned()
            .collect();
        let request = json!({"node_key":state.node_key,"network_id":hex::encode(governance::network_id("kaspa-mainnet")),"stake":stake,"fee_rate_milli":"1000","max_fee_sompi":config.max_fee_sompi.to_string(),"funding_utxos":fees});
        return reuse(
            wallet,
            chain,
            store,
            "attested-withdraw",
            request,
            old,
            config.max_fee_sompi,
        );
    }
    let excluded = store.reserved_inputs()?;
    let cash = funding(state.current(chain, store, &excluded)?, &state.node_key)?;
    let request = json!({"node_key":state.node_key,"network_id":hex::encode(governance::network_id("kaspa-mainnet")),"stake":stake,"fee_rate_milli":"1000","max_fee_sompi":config.max_fee_sompi.to_string()});
    let p = build_funded(
        wallet,
        chain,
        "attested-withdraw",
        request,
        cash,
        config.max_funding_inputs,
    )?;
    store.save_wallet_transaction(&p, "prepared")?;
    submission::submit_once(chain, store, &p, config.max_fee_sompi)
}
