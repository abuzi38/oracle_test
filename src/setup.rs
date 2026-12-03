//! Public RPC compatibility checks and a checksum-pinned optional Kaspa download.
//! This module never opens Oracle configuration, credentials, or a wallet.
use crate::chain::rpc::{DirectRpc, Rpc};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    net::{TcpListener, TcpStream, ToSocketAddrs},
    time::Duration,
};
mod download;
pub use download::download;
#[cfg(test)]
use download::*;

const ARCHIVE_URL: &str = "https://github.com/kaspanet/rusty-kaspa/releases/download/v2.1.0/rusty-kaspa-v2.1.0-linux-amd64.zip";
const ARCHIVE_SHA256: &str = "5ba61c05c013a4856491a8a17666fa73f7bd2aecbfed8affe8ffdc077361dad8";
const ARCHIVE_BYTES: u64 = 48_606_245;
const MAX_BINARY_BYTES: usize = 256 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Probe {
    Ready,
    Syncing,
    Unreachable,
}

pub fn probe(server: &str) -> Result<Probe> {
    let rpc = DirectRpc::with_response_limit(server, 1024 * 1024)?;
    probe_with(&rpc, || port_open(server), crate::config::now())
}

fn probe_with(rpc: &dyn Rpc, open: impl FnOnce() -> Result<bool>, now: u64) -> Result<Probe> {
    let info = match rpc.call("getInfo", &json!({})) {
        Ok(info) => info,
        Err(error) => {
            ensure!(
                !open()?,
                "RPC port is open but does not provide compatible Kaspa getInfo: {error}"
            );
            return Ok(Probe::Unreachable);
        }
    };
    let dag = rpc
        .call("getBlockDagInfo", &json!({}))
        .context("Kaspa getInfo works but block-DAG RPC is incompatible")?;
    inspect(&info, &dag, now)
}

fn port_open(server: &str) -> Result<bool> {
    let addresses = server
        .to_socket_addrs()
        .context("RPC address cannot be resolved")?
        .take(8)
        .collect::<Vec<_>>();
    ensure!(
        !addresses.is_empty(),
        "RPC address has no resolved endpoints"
    );
    for address in addresses {
        if address.ip().is_loopback() {
            // A failed connection can mean an exhausted accept queue or firewall.
            // Only a successful bind proves that this local port is available.
            match TcpListener::bind(address) {
                Ok(listener) => drop(listener),
                Err(error) if error.kind() == std::io::ErrorKind::AddrInUse => return Ok(true),
                Err(error) => {
                    return Err(error)
                        .context("cannot determine whether local Kaspa RPC port is occupied");
                }
            }
        } else if TcpStream::connect_timeout(&address, Duration::from_millis(500)).is_ok() {
            return Ok(true);
        }
    }
    Ok(false)
}

fn inspect(info: &Value, dag: &Value, now: u64) -> Result<Probe> {
    let version = info["serverVersion"]
        .as_str()
        .context("Kaspa serverVersion missing")?;
    ensure!(
        supported_version(version),
        "Kaspa server version {version:?} is unsupported; a stable 2.x release is required"
    );
    ensure!(
        info["isUtxoIndexed"] == true,
        "Kaspa RPC requires an enabled UTXO index"
    );
    ensure!(
        dag["networkName"] == "kaspa-mainnet",
        "Kaspa RPC must use mainnet"
    );
    let synced = info["isSynced"]
        .as_bool()
        .context("Kaspa synchronization state missing")?;
    let daa = crate::config::uint(&dag["virtualDaaScore"])?;
    let median = crate::config::uint(&dag["pastMedianTime"])?;
    let delta = now as i128 * 1000 - median as i128;
    let fresh = (-120_000..=600_000).contains(&delta);
    eprintln!(
        "Kaspa server={version:?} daa={daa} synchronized={synced} consensus_time_fresh={fresh}"
    );
    Ok(if synced && fresh {
        Probe::Ready
    } else {
        Probe::Syncing
    })
}

fn supported_version(value: &str) -> bool {
    let value = value.strip_prefix('v').unwrap_or(value);
    let version = value.split_once('+').map_or(value, |(version, _)| version);
    let parts = version.split('.').collect::<Vec<_>>();
    parts.len() == 3
        && parts[0] == "2"
        && parts[1..].iter().all(|part| {
            !part.is_empty()
                && part.bytes().all(|c| c.is_ascii_digit())
                && part.parse::<u64>().is_ok()
        })
}

#[cfg(test)]
mod tests;
