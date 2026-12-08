//! Process lifecycle and command dispatch; domain logic belongs to library modules.
#[path = "app/mod.rs"]
mod app;
#[path = "daemon_log.rs"]
mod daemon_log;

use anyhow::{Context, Result, ensure};
use app::{guard_managed_wallet, managed_wallet_init, port_occupied, setup_endpoint};
use oracle_node::{
    chain::{Chain, contracts, rpc},
    cli::{Arguments, Command},
    config::Config,
    daemon::Daemon,
    storage::Store,
    wallet::{Wallet, operator, state::WalletState},
};
use serde_json::{Value, json};
use std::{
    fs::{self, OpenOptions},
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn stop(_: libc::c_int) {
    STOP.store(true, Ordering::Relaxed);
}

pub(super) fn main() {
    if let Err(error) = run() {
        eprintln!("oracle-node: {error}");
        std::process::exit(1);
    }
}

fn print(value: &Value) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

fn print_submission(value: &Value) -> Result<()> {
    print(value)?;
    ensure!(
        value["status"] != "rejected",
        "transaction rejected; no automatic retry"
    );
    ensure!(
        value["status"] != "unknown",
        "submission outcome unknown; inputs retained and no automatic retry"
    );
    Ok(())
}

fn request(path: &Path) -> Result<Value> {
    oracle_node::protocol::loads(&oracle_node::config::read_bounded(
        path,
        4 * 1024 * 1024,
        false,
    )?)
}

fn run() -> Result<()> {
    let args = Arguments::parse(std::env::args().skip(1))?;
    // Local inspection returns before managed runtime identity or secret loading.
    match &args.command {
        Command::Status => {
            let config = Config::load_for_status(&args.config)?;
            let mut status = Store::read_status(&config.database)?;
            status["version"] = env!("CARGO_PKG_VERSION").into();
            return print(&status);
        }
        Command::KaspaEndpoint => {
            println!("{}", setup_endpoint(&args.config)?);
            return Ok(());
        }
        Command::KaspaProbe => {
            let endpoint = setup_endpoint(&args.config)?;
            match oracle_node::setup::probe(&endpoint)? {
                oracle_node::setup::Probe::Ready => return Ok(()),
                oracle_node::setup::Probe::Syncing => std::process::exit(10),
                oracle_node::setup::Probe::Unreachable => std::process::exit(11),
            }
        }
        Command::KaspaDownload(destination) => {
            return oracle_node::setup::download(destination);
        }
        Command::KaspaPortCheck(endpoint) => {
            if port_occupied(endpoint)? {
                std::process::exit(1);
            }
            return Ok(());
        }
        Command::Help => {
            println!(
                "Oracle Node {}\n\n{}",
                env!("CARGO_PKG_VERSION"),
                oracle_node::cli::HELP
            );
            return Ok(());
        }
        Command::Version => {
            println!("{}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        Command::Contracts => {
            let entries: Vec<_> = contracts::contract_sources()
                .iter()
                .map(|s| {
                    json!({
                        "id":s.id,"path":s.path,"sha256":s.sha256,"role":s.role,
                    })
                })
                .collect();
            return print(&json!({"compiler_sha256":contracts::COMPILER_SHA,"contracts":entries}));
        }
        Command::ContractSource(id) => {
            let source = contracts::contract_sources()
                .into_iter()
                .find(|s| s.id == id)
                .context("unknown contract identifier; see --contracts")?;
            print!("{}", source.source);
            return Ok(());
        }
        Command::FiftyBuilder(path) => {
            return print(&oracle_node::fifty_cli::run(&request(path)?)?);
        }
        Command::JobBuilder(path) => {
            let input = request(path)?;
            if input["operation"]
                .as_str()
                .is_some_and(|o| o.starts_with("fifty-"))
            {
                return print(&oracle_node::fifty_cli::run(&input)?);
            }
            anyhow::bail!(
                "unsupported legacy job builder; only Fifty2/Fifty3 operations are available"
            );
        }
        _ => {}
    }
    if args.command == Command::WalletInit && managed_wallet_init(&args.config)? {
        return Ok(());
    }
    let _operator_filesystem = oracle_node::wallet::operator_runtime::OperatorFilesystem::enter(
        &args.config,
        args.command == Command::Run,
    )?;
    let config = Config::load(&args.config)?;
    if matches!(
        &args.command,
        Command::WalletInfo
            | Command::WalletBalance
            | Command::ReceiptBalance
            | Command::ReceiptReclaim(_)
            | Command::StakeDeposit(_)
            | Command::StakeWithdraw
            | Command::StakeTopup(_)
            | Command::StakeWithdrawPartial(_)
            | Command::Prepare(_)
            | Command::Submit(_)
    ) || args.command == Command::Run && !args.observe
    {
        guard_managed_wallet(&args.config, &config.wallet)?;
    }
    oracle_node::logging::init(config.log_file.as_deref())?;
    match args.command {
        Command::WalletInit => return print(&Wallet::new(&config.wallet).init()?),
        Command::WalletInfo => return print(&Wallet::new(&config.wallet).info()?),
        _ => {}
    }
    let rpc = rpc::shared_with_response_limit(&config.rpc_server, config.scan.max_response_bytes)?;
    let chain = Chain::with_limits(rpc, &config.compiler, config.scan.clone())?;
    match &args.command {
        Command::Doctor => {
            return print(&json!({
                "version":env!("CARGO_PKG_VERSION"),"consensus":chain.state()?,"broadcast":false,
            }));
        }
        Command::WalletBalance => {
            let store = Store::open(&config.database, config.storage.clone())?;
            let state = WalletState::new(&Wallet::new(&config.wallet))?;
            return print(&state.balance_with_indexers(
                &chain,
                &store,
                &store.reserved_inputs()?,
            )?);
        }
        Command::StakeDeposit(amount) => {
            let amount = oracle_node::wallet::stake::positive_token_amount(amount)?;
            let store = Store::open(&config.database, config.storage.clone())?;
            return print_submission(&oracle_node::wallet::stake::deposit(
                &chain,
                &store,
                &Wallet::new(&config.wallet),
                &config,
                amount,
            )?);
        }
        Command::ReceiptBalance => {
            let store = Store::open(&config.database, config.storage.clone())?;
            return print(&oracle_node::wallet::receipts::balance(
                &chain,
                &store,
                &Wallet::new(&config.wallet),
                &config,
            )?);
        }
        Command::ReceiptReclaim(id) => {
            let store = Store::open(&config.database, config.storage.clone())?;
            return print_submission(&oracle_node::wallet::receipts::reclaim(
                &chain,
                &store,
                &Wallet::new(&config.wallet),
                &config,
                id,
            )?);
        }
        Command::StakeWithdraw => {
            let store = Store::open(&config.database, config.storage.clone())?;
            return print_submission(&oracle_node::wallet::stake::withdraw(
                &chain,
                &store,
                &Wallet::new(&config.wallet),
                &config,
            )?);
        }
        Command::StakeTopup(amount) | Command::StakeWithdrawPartial(amount) => {
            let amount = oracle_node::wallet::stake::positive_token_amount(amount)?;
            let operation = if matches!(args.command, Command::StakeTopup(_)) {
                "stake-v5-topup"
            } else {
                "stake-v5-withdraw-partial"
            };
            let store = Store::open(&config.database, config.storage.clone())?;
            return print_submission(&oracle_node::wallet::stake_v5::execute(
                &chain,
                &store,
                &Wallet::new(&config.wallet),
                &config,
                operation,
                Some(amount),
            )?);
        }
        Command::Prepare(path) => {
            let request = request(path)?;
            let requested_fee = oracle_node::config::uint(&request["max_fee_sompi"])?;
            ensure!(
                requested_fee > 0 && requested_fee <= config.max_fee_sompi,
                "request fee ceiling exceeds the configured operator budget"
            );
            let operation = request["operation"]
                .as_str()
                .context("operation required")?
                .to_owned();
            ensure!(
                [
                    "send-kas",
                    "send-token",
                    "stake-v5-register",
                    "stake-v5-topup",
                    "stake-v5-withdraw-partial",
                    "stake-v5-withdraw",
                    "stake-v5-reclaim",
                ]
                .contains(&operation.as_str()),
                "unsupported operator preparation"
            );
            let store = Store::open(&config.database, config.storage.clone())?;
            operator::ensure_v5_only(&config, &store)?;
            let wallet = Wallet::new(&config.wallet);
            let identity = wallet.info()?;
            operator::validate_request(
                &chain,
                identity["node_key"]
                    .as_str()
                    .context("wallet identity missing")?,
                &operation,
                &request,
            )?;
            let mut prepared = wallet.call(&operation, request.clone())?;
            operator::attach_input_proofs(&mut prepared, &request)?;
            operator::validate_prepared(&prepared)?;
            ensure!(
                oracle_node::config::uint(&prepared["fee_sompi"])? <= config.max_fee_sompi,
                "prepared fee exceeds the configured operator budget"
            );
            store.save_wallet_transaction(&prepared, "prepared")?;
            return print(&prepared);
        }
        Command::Submit(path) => {
            let prepared = request(path)?;
            let store = Store::open(&config.database, config.storage.clone())?;
            operator::ensure_v5_only(&config, &store)?;
            ensure!(
                !operator::legacy_financial_payload(&prepared),
                "{}",
                operator::LEGACY_RECOVERY
            );
            let txid = prepared["txid"]
                .as_str()
                .context("transaction identity missing")?;
            let known = store
                .wallet_transactions(None)?
                .into_iter()
                .find(|r| r["txid"] == txid)
                .context("transaction must be durably prepared locally")?;
            ensure!(
                known["payload"] == prepared,
                "prepared transaction differs from frozen local state"
            );
            ensure!(
                known["status"] == "prepared" || known["status"] == "submitted",
                "only prepared or unresolved submitted transactions may be submitted"
            );
            operator::validate_prepared(&prepared)?;
            ensure!(
                oracle_node::config::uint(&prepared["fee_sompi"])? <= config.max_fee_sompi,
                "prepared fee exceeds the configured operator budget"
            );
            return print_submission(&oracle_node::wallet::submission::submit_once(
                &chain,
                &store,
                &prepared,
                config.max_fee_sompi,
            )?);
        }
        _ => {}
    }
    let _lock = process_lock(&config.database)?;
    unsafe {
        libc::signal(libc::SIGTERM, stop as *const () as libc::sighandler_t);
        libc::signal(libc::SIGINT, stop as *const () as libc::sighandler_t);
    }
    let grace = Duration::from_secs(config.shutdown_grace_seconds);
    let mut daemon = Daemon::new(config, chain, args.observe)?;
    let result = run_daemon(&mut daemon, args.ticks);
    if !daemon.shutdown(grace) {
        oracle_node::logging::event("shutdown_pending; durable_transactions_retained=true");
    }
    result
}

/// An operator-selected compiler is still checked against its pinned hash before use.
fn process_lock(database: &Path) -> Result<std::fs::File> {
    if let Some(parent) = database.parent() {
        fs::create_dir_all(parent)?;
    }
    let path = PathBuf::from(format!("{}.lock", database.display()));
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    ensure!(
        unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0,
        "another daemon holds this database"
    );
    Ok(lock)
}

fn run_daemon(daemon: &mut Daemon, ticks: Option<u64>) -> Result<()> {
    let mut count = 0u64;
    let mut status_log = daemon_log::StatusLog::default();
    while !STOP.load(Ordering::Relaxed) {
        // Capture before scanning: an event during the scan must not get lost
        // between reaching the tip and entering the notification wait.
        let observed = daemon.chain.rpc.chain_event_cursor();
        match daemon.tick() {
            Ok(status) => {
                if ticks.is_some() {
                    print(&status)?;
                } else if let Some(summary) = status_log.record(&status, std::time::Instant::now())
                {
                    println!("{}", serde_json::to_string(&summary)?);
                }
                ensure!(
                    ticks.is_none() || status["discovery_error"] != true,
                    "discovery failed; cursor and signed state retained: {}",
                    status["discovery_failure"]
                );
            }
            Err(error) => {
                let failure = oracle_node::logging::discovery_failure(&error);
                if ticks.is_some() {
                    anyhow::bail!("tick failed; retained cursor and signed state: {}", failure);
                }
                oracle_node::logging::event(&format!(
                    "tick_failed; retained_cursor_and_signed_state=true {}",
                    failure
                ));
            }
        }
        if let Some(event) = daemon.diagnostic_event(std::time::Instant::now()) {
            oracle_node::logging::event(&event);
        }
        count = count.saturating_add(1);
        if ticks.is_some_and(|n| count >= n) {
            if !STOP.load(Ordering::SeqCst) {
                daemon
                    .settle_ready_work(Duration::from_secs(daemon.config.shutdown_grace_seconds))?;
            }
            break;
        }
        let delay = daemon.next_scan_delay()?;
        if delay.is_zero() {
            // One committed resource-bounded batch per tick; worker service and
            // SIGTERM checks run between batches without an artificial pause.
            std::thread::yield_now();
            continue;
        }
        let next_scan = std::time::Instant::now()
            .checked_add(delay)
            .context("scan interval exceeds supported clock duration")?;
        while !STOP.load(Ordering::Relaxed) && std::time::Instant::now() < next_scan {
            let slice = Duration::from_millis(100)
                .min(next_scan.saturating_duration_since(std::time::Instant::now()));
            match daemon.wait_for_scan_event(observed, slice) {
                Ok(true) => break,
                Ok(false) => {}
                Err(error) => {
                    oracle_node::logging::event(&format!(
                        "scheduler_service_failed; durable_state_retained=true {}",
                        oracle_node::logging::discovery_failure(&error),
                    ));
                    std::thread::sleep(slice);
                }
            }
        }
    }
    Ok(())
}
