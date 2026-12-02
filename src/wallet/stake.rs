//! One explicit stake command performs at most one network submission.
use super::{InsufficientFunding, Wallet, operator, submission};
use crate::{
    chain::Chain,
    config::{Config, uint},
    storage::Store,
};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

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

/// Parse positive V5 quantities without floating point or implicit rounding.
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
/// Deposit creates only the supported V5 covenant family.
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
pub fn deposit_with_reader(
    chain: &Chain,
    store: &Store,
    wallet: &Wallet,
    config: &Config,
    amount: u64,
    reader: &dyn super::token_index::Reader,
) -> Result<Value> {
    super::stake_v5::execute_with_reader(
        chain,
        store,
        wallet,
        config,
        "stake-v5-register",
        Some(amount),
        reader,
    )
}
pub fn withdraw(chain: &Chain, store: &Store, wallet: &Wallet, config: &Config) -> Result<Value> {
    super::stake_v5::execute(chain, store, wallet, config, "stake-v5-withdraw", None)
}
