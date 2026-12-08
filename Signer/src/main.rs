use anyhow::Context;
use oracle_wallet_signer::{config::Config, ipc, service::Service, wallet::Wallet};
use std::{
    io::{Read, Write},
    path::PathBuf,
    sync::Arc,
};

fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    if args.next().as_deref() == Some("wallet") {
        return wallet_command(args);
    }
    let mut args = std::env::args().skip(1);
    anyhow::ensure!(
        args.next().as_deref() == Some("--config"),
        "usage: oracle-wallet-signer --config PATH serve"
    );
    let path = PathBuf::from(
        args.next()
            .ok_or_else(|| anyhow::anyhow!("configuration path missing"))?,
    );
    anyhow::ensure!(
        args.next().as_deref() == Some("serve") && args.next().is_none(),
        "usage: oracle-wallet-signer --config PATH serve"
    );
    let config = Config::load(path).map_err(|message| anyhow::anyhow!(message))?;
    let wallet = Wallet::load(&config.credential_path, &config.expected_public_key_hex)?;
    let rpc = oracle_node::chain::rpc::shared(&config.rpc_address)
        .context("RPC client initialization failed")?;
    let service = Arc::new(Service::new(wallet, rpc, config.clone()));
    ipc::serve(&config, move |uid, request| service.handle(uid, request))
        .context("signer socket service failed")?;
    Ok(())
}

fn wallet_command(mut args: impl Iterator<Item = String>) -> anyhow::Result<()> {
    let command = args.next();
    anyhow::ensure!(
        command.as_deref() == Some("inspect") && args.next().is_none(),
        "usage: oracle-wallet-signer wallet inspect"
    );
    let mut raw = zeroize::Zeroizing::new(Vec::new());
    std::io::stdin().take(4097).read_to_end(&mut raw)?;
    anyhow::ensure!(raw.len() <= 4096, "wallet credential exceeds size limit");
    let wallet = Wallet::inspect(&raw)?;
    serde_json::to_writer(
        std::io::stdout(),
        &serde_json::json!({
            "network": "kaspa-mainnet",
            "public_key_hex": wallet.public_key_hex(),
            "address": wallet.address()
        }),
    )?;
    std::io::stdout().write_all(b"\n")?;
    Ok(())
}
