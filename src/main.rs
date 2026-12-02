//! Process lifecycle and command dispatch; domain logic belongs to library modules.
use anyhow::{Context, Result, ensure};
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
    os::{
        fd::AsRawFd,
        unix::fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

static STOP: AtomicBool = AtomicBool::new(false);

extern "C" fn stop(_: libc::c_int) {
    STOP.store(true, Ordering::Relaxed);
}

fn main() {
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

// Installer inspection must never load API credentials, a wallet or SQLite.
fn setup_endpoint(path: &Path) -> Result<String> {
    let value =
        oracle_node::protocol::loads(&oracle_node::config::read_bounded(path, 65536, false)?)?;
    ensure!(value.is_object(), "configuration object required");
    if let Some(network) = value.get("network") {
        ensure!(network == "kaspa-mainnet", "mainnet configuration required");
    }
    let endpoint = match value.get("rpc_server") {
        Some(value) => value.as_str().context("RPC server must be host:port")?,
        None => "127.0.0.1:16110",
    };
    ensure!(
        !endpoint.is_empty() && !endpoint.chars().any(char::is_whitespace),
        "RPC server must be host:port"
    );
    // Reuse the native transport's validation without connecting.
    rpc::DirectRpc::new(endpoint)?;
    Ok(endpoint.to_owned())
}

fn port_occupied(endpoint: &str) -> Result<bool> {
    use std::net::{TcpListener, ToSocketAddrs};
    let addresses = endpoint.to_socket_addrs()?.collect::<Vec<_>>();
    ensure!(!addresses.is_empty(), "no RPC addresses resolved");
    for address in addresses {
        ensure!(
            address.ip().is_loopback(),
            "port checks require loopback addresses"
        );
        match TcpListener::bind(address) {
            Ok(listener) => drop(listener),
            Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => return Ok(true),
            Err(error) => return Err(error.into()),
        }
    }
    Ok(false)
}

/// Managed initialization belongs to the root-owned provisioner. It alone may
/// display a newly generated recovery key directly on a foreground terminal.
fn managed_wallet_init(config_path: &Path) -> Result<bool> {
    let signer_config = config_path
        .parent()
        .unwrap_or(Path::new("."))
        .join("signer.json");
    let executable = std::env::current_exe()?.canonicalize()?;
    let prefix = executable
        .parent()
        .and_then(Path::parent)
        .context("installation prefix missing")?;
    let helper = prefix.join("libexec/oracle-wallet-provision");
    let metadata = match fs::symlink_metadata(&signer_config) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            ensure!(
                !helper.exists(),
                "managed signer configuration missing; refusing legacy key creation"
            );
            return Ok(false);
        }
        Err(error) => return Err(error.into()),
    };
    ensure!(
        metadata.is_file()
            && !metadata.file_type().is_symlink()
            && metadata.uid() == 0
            && metadata.mode() & 0o022 == 0,
        "managed signer configuration must be a protected root-owned file"
    );
    ensure!(
        unsafe { libc::geteuid() } == 0,
        "managed wallet initialization requires the administrator; run this --wallet-init command with sudo"
    );
    let metadata =
        fs::symlink_metadata(&helper).context("managed wallet provisioner is not installed")?;
    ensure!(
        metadata.is_file()
            && !metadata.file_type().is_symlink()
            && metadata.uid() == 0
            && metadata.mode() & 0o022 == 0,
        "wallet provisioner must be a protected root-owned executable"
    );
    let status = std::process::Command::new(helper)
        .arg("--config")
        .arg(signer_config)
        .arg("init")
        .status()?;
    ensure!(
        status.success(),
        "managed wallet initialization did not complete"
    );
    Ok(true)
}

fn guard_managed_wallet(config_path: &Path, wallet: &Path) -> Result<()> {
    let signer_config = config_path
        .parent()
        .unwrap_or(Path::new("."))
        .join("signer.json");
    match fs::symlink_metadata(&signer_config) {
        Ok(metadata) => {
            ensure!(
                metadata.is_file()
                    && !metadata.file_type().is_symlink()
                    && metadata.uid() == 0
                    && metadata.mode() & 0o022 == 0,
                "managed signer configuration must be a protected root-owned file"
            );
            Wallet::new(wallet).require_managed()
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let executable = std::env::current_exe()?.canonicalize()?;
            let prefix = executable
                .parent()
                .and_then(Path::parent)
                .context("installation prefix missing")?;
            ensure!(
                !prefix.join("libexec/oracle-wallet-provision").exists(),
                "managed signer configuration missing; refusing legacy key access"
            );
            Ok(())
        }
        Err(error) => Err(error.into()),
    }
}

fn run() -> Result<()> {
    let args = Arguments::parse(std::env::args().skip(1))?;
    // Inspection of embedded sources never needs configuration, a wallet or RPC.
    match &args.command {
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
            let compiler = job_compiler()?;
            return print(&oracle_node::job_builder::run(&input, &compiler)?);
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
    if let Command::JobPayment(id) = &args.command {
        oracle_node::config::hex32(&json!(id))?;
        let head = Store::read_reward_head(&Config::database_path(&args.config)?, id)?
            .context("canonical payment state is not available for this job")?;
        return print(&head);
    }
    let config = Config::load(&args.config)?;
    if args.command == Command::Status {
        let mut status = Store::read_status(&config.database)?;
        status["version"] = env!("CARGO_PKG_VERSION").into();
        return print(&status);
    }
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
            if args.stake_profile == 5 {
                let amount = oracle_node::wallet::stake::positive_token_amount(amount)?;
                let store = Store::open(&config.database, config.storage.clone())?;
                return print_submission(&oracle_node::wallet::stake_v5::execute(
                    &chain,
                    &store,
                    &Wallet::new(&config.wallet),
                    &config,
                    "stake-v5-register",
                    Some(amount),
                )?);
            }
            let amount = oracle_node::wallet::stake::token_amount(amount)?;
            let store = Store::open(&config.database, config.storage.clone())?;
            let wallet = Wallet::new(&config.wallet);
            return print_submission(&oracle_node::wallet::stake::deposit(
                &chain, &store, &wallet, &config, amount,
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
            if args.stake_profile == 5 {
                let store = Store::open(&config.database, config.storage.clone())?;
                return print_submission(&oracle_node::wallet::stake_v5::execute(
                    &chain,
                    &store,
                    &Wallet::new(&config.wallet),
                    &config,
                    "stake-v5-withdraw",
                    None,
                )?);
            }
            let store = Store::open(&config.database, config.storage.clone())?;
            let wallet = Wallet::new(&config.wallet);
            return print_submission(&oracle_node::wallet::stake::withdraw(
                &chain, &store, &wallet, &config,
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
            let mut request = request(path)?;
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
                    "attested-register",
                    "attested-withdraw",
                    "attested-reclaim",
                    "stake-v5-register",
                    "stake-v5-topup",
                    "stake-v5-withdraw-partial",
                    "stake-v5-withdraw",
                    "stake-v5-reclaim",
                    "attested-claim",
                    "attested-answer",
                    "job-create",
                    "job-refund"
                ]
                .contains(&operation.as_str()),
                "unsupported operator preparation"
            );
            if operation == "attested-claim" {
                let consensus = chain.state()?;
                request["observed_daa_score"] =
                    oracle_node::config::uint(&consensus["virtualDaaScore"])?
                        .to_string()
                        .into();
            }
            if operation == "job-create" || operation == "job-refund" {
                request["compiler_path"] = config
                    .compiler
                    .to_str()
                    .context("compiler path is not UTF-8")?
                    .into();
            }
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
            let store = Store::open(&config.database, config.storage.clone())?;
            store.save_wallet_transaction(&prepared, "prepared")?;
            return print(&prepared);
        }
        Command::Submit(path) => {
            let prepared = request(path)?;
            let store = Store::open(&config.database, config.storage.clone())?;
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
fn job_compiler() -> Result<PathBuf> {
    if let Some(path) = std::env::var_os("ORACLE_NODE_COMPILER") {
        return Ok(path.into());
    }
    let executable = std::env::current_exe()?;
    if let Some(parent) = executable.parent() {
        let compiler = parent.join("silverc");
        if compiler.is_file() {
            return Ok(compiler);
        }
    }
    Ok(Path::new(env!("CARGO_MANIFEST_DIR")).join("bin/silverc"))
}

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
    while !STOP.load(Ordering::Relaxed) {
        // Capture before scanning: an event during the scan must not get lost
        // between reaching the tip and entering the notification wait.
        let observed = daemon.chain.rpc.chain_event_cursor();
        match daemon.tick() {
            Ok(status) => {
                print(&status)?;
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
