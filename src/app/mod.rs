use anyhow::{Context, Result, ensure};
use oracle_node::{chain::rpc, wallet::Wallet};
use std::{fs, os::unix::fs::MetadataExt, path::Path};

// Installer inspection must never load API credentials, a wallet or SQLite.
pub(super) fn setup_endpoint(path: &Path) -> Result<String> {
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

pub(super) fn port_occupied(endpoint: &str) -> Result<bool> {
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
pub(super) fn managed_wallet_init(config_path: &Path) -> Result<bool> {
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

pub(super) fn guard_managed_wallet(config_path: &Path, wallet: &Path) -> Result<()> {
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
