use anyhow::{Context, Result, ensure};
use oracle_node::{governance, stake_v5};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub indexer_db: PathBuf,
    pub journal_db: PathBuf,
    pub signer_socket: PathBuf,
    pub rpc_address: String,
    pub node_key: String,
    pub stake_descriptor: Value,
    #[serde(default)]
    pub source_credentials_path: Option<PathBuf>,
    pub max_fee_sompi: u64,
    pub poll_interval_ms: u64,
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        Self::from_value(serde_json::from_slice(&fs::read(path)?)?)
    }

    pub fn from_value(value: Value) -> Result<Self> {
        let config: Self = serde_json::from_value(value)?;
        for path in [
            &config.indexer_db,
            &config.journal_db,
            &config.signer_socket,
        ] {
            ensure!(path.is_absolute(), "service paths must be absolute");
        }
        if let Some(path) = &config.source_credentials_path {
            ensure!(
                path.is_absolute(),
                "source credentials path must be absolute"
            );
        }
        ensure!(hex32(&config.node_key), "invalid node public key");
        ensure!(
            config.stake_descriptor.is_object(),
            "stake descriptor missing"
        );
        ensure!(
            config.stake_descriptor["node_key"] == config.node_key,
            "stake descriptor belongs to another wallet"
        );
        let stake = stake_v5::builder::stake_from_descriptor(&config.stake_descriptor)?;
        ensure!(
            stake.network == governance::network_id("kaspa-mainnet"),
            "mainnet stake descriptor required"
        );
        if stake.birth_daa == 0 {
            let original_birth = config.stake_descriptor["original_birth_daa"]
                .as_str()
                .and_then(|v| v.parse::<u64>().ok())
                .or_else(|| {
                    config.stake_descriptor["gate"]["utxoEntry"]["blockDaaScore"]
                        .as_str()
                        .and_then(|v| v.parse::<u64>().ok())
                });
            ensure!(
                original_birth.is_some_and(|daa| daa > 0),
                "uninitialized stake descriptor needs accepted original birth DAA"
            );
        }
        ensure!(
            (1..=100_000_000).contains(&config.max_fee_sompi),
            "invalid fee ceiling"
        );
        ensure!(
            (250..=60_000).contains(&config.poll_interval_ms),
            "invalid polling interval"
        );
        let host_port = ["127.0.0.1", "localhost", "[::1]"]
            .iter()
            .find_map(|host| config.rpc_address.strip_prefix(host)?.strip_prefix(':'))
            .context("RPC must use loopback host and port")?;
        let port = host_port.parse::<u16>().context("invalid RPC port")?;
        ensure!(port > 0, "invalid RPC port");
        Ok(config)
    }
}

fn hex32(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}
