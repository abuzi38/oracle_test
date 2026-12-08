use anyhow::{Context, Result, ensure};
use oracle_node::{governance, stake_v5};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
};

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct LaneLimits {
    pub api: usize,
    pub rpc: usize,
    pub signer: usize,
    pub ready: usize,
}

impl Default for LaneLimits {
    fn default() -> Self {
        Self {
            api: 8,
            rpc: 4,
            signer: 8,
            ready: 512,
        }
    }
}

impl LaneLimits {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            (1..=8).contains(&self.api),
            "API concurrency exceeds HTTP capacity"
        );
        ensure!(
            (2..=32).contains(&self.rpc),
            "RPC concurrency must reserve a live-job slot"
        );
        ensure!(
            (1..=16).contains(&self.signer),
            "Signer concurrency exceeds connection capacity"
        );
        ensure!(
            (1..=100_000).contains(&self.ready),
            "invalid ready queue capacity"
        );
        Ok(())
    }
}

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
    #[serde(default)]
    pub lanes: LaneLimits,
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        Self::from_value(serde_json::from_slice(&fs::read(path)?)?)
    }

    pub fn from_value(value: Value) -> Result<Self> {
        let config: Self = serde_json::from_value(value)?;
        config.lanes.validate()?;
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

#[cfg(test)]
mod lane_tests {
    use super::*;

    #[test]
    fn lane_caps_cannot_exceed_transport_limits() {
        let mut lanes = LaneLimits::default();
        assert!(lanes.validate().is_ok());
        lanes.api = 9;
        assert!(lanes.validate().is_err());
        lanes.api = 8;
        lanes.signer = 17;
        assert!(lanes.validate().is_err());
        lanes.signer = 16;
        lanes.rpc = 0;
        assert!(lanes.validate().is_err());
        lanes.rpc = 1;
        assert!(lanes.validate().is_err());
    }
}
