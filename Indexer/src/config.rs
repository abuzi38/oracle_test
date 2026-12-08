use anyhow::{Result, ensure};
use serde::Deserialize;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub rpc_endpoint: String,
    pub database: PathBuf,
    pub poll_ms: u64,
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        let bytes = std::fs::read(path)?;
        ensure!(bytes.len() <= 65_536, "configuration exceeds 64 KiB");
        let mut config: Self = serde_json::from_slice(&bytes)?;
        ensure!(
            !config.rpc_endpoint.is_empty()
                && config.rpc_endpoint.len() <= 256
                && config.rpc_endpoint.contains(':')
                && !config.rpc_endpoint.contains(['/', '@']),
            "RPC endpoint must be host:port"
        );
        ensure!(
            (100..=60_000).contains(&config.poll_ms),
            "poll_ms must be 100..60000"
        );
        ensure!(
            !config.database.as_os_str().is_empty(),
            "database path is empty"
        );
        if config.database.is_relative() {
            config.database = path
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .join(&config.database);
        }
        Ok(config)
    }
}
