//! Command parsing without configuration, network or wallet access.
use anyhow::{Context, Result, bail, ensure};
use std::{collections::BTreeSet, path::PathBuf};

#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    Run,
    Help,
    Version,
    Status,
    Doctor,
    KaspaProbe,
    KaspaEndpoint,
    KaspaDownload(PathBuf),
    KaspaPortCheck(String),
    WalletInit,
    WalletInfo,
    WalletBalance,
    ReceiptBalance,
    ReceiptReclaim(String),
    StakeDeposit(String),
    StakeWithdraw,
    StakeTopup(String),
    StakeWithdrawPartial(String),
    Prepare(PathBuf),
    Submit(PathBuf),
    JobBuilder(PathBuf),
    FiftyBuilder(PathBuf),
    JobPayment(String),
    Contracts,
    ContractSource(String),
}

#[derive(Debug, PartialEq, Eq)]
pub struct Arguments {
    pub config: PathBuf,
    pub command: Command,
    pub observe: bool,
    pub ticks: Option<u64>,
    pub stake_profile: u16,
}

impl Arguments {
    pub fn parse(args: impl IntoIterator<Item = String>) -> Result<Self> {
        let mut args = args.into_iter();
        let mut result = Self {
            config: "config.json".into(),
            command: Command::Run,
            observe: false,
            ticks: None,
            stake_profile: 4,
        };
        let mut seen = BTreeSet::new();
        while let Some(option) = args.next() {
            ensure!(
                seen.insert(option.clone()),
                "duplicate command option: {option}"
            );
            let command = match option.as_str() {
                "--help" | "-h" => Some(Command::Help),
                "--version" => Some(Command::Version),
                "--status" => Some(Command::Status),
                "--doctor" => Some(Command::Doctor),
                "--kaspa-probe" => Some(Command::KaspaProbe),
                "--kaspa-endpoint" => Some(Command::KaspaEndpoint),
                "--kaspa-download" => Some(Command::KaspaDownload(
                    args.next()
                        .context("new kaspad destination required")?
                        .into(),
                )),
                "--kaspa-port-check" => Some(Command::KaspaPortCheck(
                    args.next().context("host:port required")?,
                )),
                "--wallet-init" => Some(Command::WalletInit),
                "--wallet-info" => Some(Command::WalletInfo),
                "--wallet-balance" => Some(Command::WalletBalance),
                "--receipt-balance" => Some(Command::ReceiptBalance),
                "--receipt-reclaim" => Some(Command::ReceiptReclaim(
                    args.next().context("receipt TXID:INDEX required")?,
                )),
                "--contracts" => Some(Command::Contracts),
                "--contract-source" => Some(Command::ContractSource(
                    args.next().context("contract identifier required")?,
                )),
                "--stake-deposit" => Some(Command::StakeDeposit(
                    args.next().context("SOLUNI504E amount required")?,
                )),
                "--stake-withdraw" => Some(Command::StakeWithdraw),
                "--stake-topup" => Some(Command::StakeTopup(
                    args.next().context("SOLUNI504E increment required")?,
                )),
                "--stake-withdraw-amount" => Some(Command::StakeWithdrawPartial(
                    args.next()
                        .context("SOLUNI504E withdrawal amount required")?,
                )),
                "--stake-profile" => {
                    result.stake_profile = match args
                        .next()
                        .context("stake profile v4 or v5 required")?
                        .as_str()
                    {
                        "v4" => 4,
                        "v5" => 5,
                        _ => bail!("stake profile must be v4 or v5"),
                    };
                    None
                }
                "--prepare-request" => Some(Command::Prepare(
                    args.next().context("JSON input path required")?.into(),
                )),
                "--submit-prepared" => Some(Command::Submit(
                    args.next().context("JSON input path required")?.into(),
                )),
                "--fifty-builder" => Some(Command::FiftyBuilder(
                    args.next().context("JSON input path required")?.into(),
                )),
                "--job-builder" => Some(Command::JobBuilder(
                    args.next().context("JSON input path required")?.into(),
                )),
                "--job-payment" => Some(Command::JobPayment(
                    args.next().context("job genesis transaction ID required")?,
                )),
                "--config" => {
                    result.config = args.next().context("configuration path required")?.into();
                    None
                }
                "--observe" => {
                    result.observe = true;
                    None
                }
                "--once" => {
                    ensure!(result.ticks.is_none(), "choose --once or --ticks");
                    result.ticks = Some(1);
                    None
                }
                "--ticks" => {
                    ensure!(result.ticks.is_none(), "choose --once or --ticks");
                    let count = args.next().context("tick count required")?.parse::<u64>()?;
                    ensure!(count > 0, "tick count must be positive");
                    result.ticks = Some(count);
                    None
                }
                _ => bail!("unknown option: {option}"),
            };
            if let Some(command) = command {
                ensure!(result.command == Command::Run, "choose one command");
                result.command = command;
            }
        }
        ensure!(
            result.command == Command::Run || !result.observe && result.ticks.is_none(),
            "--observe, --once and --ticks are daemon options"
        );
        ensure!(
            result.stake_profile == 4
                || matches!(
                    result.command,
                    Command::StakeDeposit(_)
                        | Command::StakeTopup(_)
                        | Command::StakeWithdrawPartial(_)
                        | Command::StakeWithdraw
                ),
            "--stake-profile v5 is only for explicit stake commands"
        );
        ensure!(
            !matches!(
                result.command,
                Command::StakeTopup(_) | Command::StakeWithdrawPartial(_)
            ) || result.stake_profile == 5,
            "installments require explicit --stake-profile v5"
        );
        Ok(result)
    }
}

pub const HELP: &str = "Usage: oracle-node --config FILE [--observe] [--once | --ticks N]

Commands:
  --status                 Read SQLite state without opening a writer
  --doctor                 Check synchronized Kaspa RPC and UTXO indexing
  --kaspa-probe            Installer readiness (0 ready, 10 syncing, 11 offline)
  --kaspa-endpoint         Print the configured public Kaspa RPC endpoint
  --kaspa-download FILE    Download and verify the pinned Kaspa executable
  --kaspa-port-check HOST  Check a loopback host:port (0 free, 1 unsafe/occupied)
  --wallet-init            Initialize a wallet once; managed recovery key shown on terminal only
  --wallet-info            Show the existing public wallet identity
  --wallet-balance         Verify current owned UTXOs
  --receipt-balance        Verify journal-discovered refundable receipt carriers
  --receipt-reclaim TXID:INDEX  Explicitly return one receipt carrier; spends answer proof
  --stake-deposit AMOUNT   Deposit SOLUNI504E stake; submit once, without request files
  --stake-withdraw         Return the current stake; submit once, without request files
  --stake-profile v4|v5    Explicit stake profile; default v4, never migrates funds
  --stake-topup AMOUNT     Add tokens to v5 stake; requires --stake-profile v5
  --stake-withdraw-amount AMOUNT  Reduce v5 stake; requires --stake-profile v5
  --prepare-request FILE   Prepare and store an operator transaction
  --submit-prepared FILE   Validate and submit an exact stored transaction
  --fifty-builder FILE     Build/validate an atomic fifty-answer job offline
  --job-builder FILE       Build/validate a job without opening the node wallet
  --job-payment TXID       Read the canonical payment state of a discovered job
  --contracts              List the embedded contracts and source hashes
  --contract-source ID     Print an embedded contract source
  --observe                Discover/store only, without wallet or submission
  --version                Print the node version
  --help                   Show this help";
