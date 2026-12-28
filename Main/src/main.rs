use anyhow::{Context, Result, ensure};
use oracle_main::{config::Config, runtime};
use std::path::PathBuf;

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1);
    ensure!(
        args.next().as_deref() == Some("--config"),
        "usage: oracle-main --config PATH run|status|reclaim-once"
    );
    let path = PathBuf::from(args.next().context("configuration path missing")?);
    let command = args.next().context("command missing")?;
    ensure!(args.next().is_none(), "unexpected argument");
    let config = Config::load(&path)?;
    match command.as_str() {
        "run" => runtime::run(config),
        "reclaim-once" => {
            println!("{}", oracle_main::receipt_return::run(&config)?);
            Ok(())
        }
        "status" => {
            println!("{}", runtime::status(&config.journal_db)?);
            Ok(())
        }
        _ => anyhow::bail!("usage: oracle-main --config PATH run|status|reclaim-once"),
    }
}
