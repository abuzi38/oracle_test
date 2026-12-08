use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

/// Local service configuration. The credential itself is never part of this file.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub socket_path: PathBuf,
    pub rpc_address: String,
    pub credential_path: PathBuf,
    pub expected_public_key_hex: String,
    pub worker_uid: u32,
    pub admin_uid: u32,
    pub request_timeout_ms: u64,
    pub max_request_bytes: usize,
    pub max_fee_sompi: u64,
}

impl Config {
    pub fn load(path: impl AsRef<Path>) -> Result<Self, String> {
        let contents =
            fs::read_to_string(path).map_err(|e| format!("configuration read failed: {e}"))?;
        let config: Self = serde_json::from_str(&contents)
            .map_err(|e| format!("configuration parse failed: {e}"))?;
        config.validate()?;
        Ok(config)
    }

    pub fn validate(&self) -> Result<(), String> {
        if !self.socket_path.is_absolute() || !self.credential_path.is_absolute() {
            return Err("socket and credential paths must be absolute".into());
        }
        if self.worker_uid == 0 || self.worker_uid == self.admin_uid {
            return Err("worker UID must be non-root and distinct from administrator UID".into());
        }
        if !(100..=120_000).contains(&self.request_timeout_ms) {
            return Err("request timeout must be between 100 and 120000 ms".into());
        }
        if !(1024..=4 * 1024 * 1024).contains(&self.max_request_bytes) {
            return Err("request size must be between 1024 and 4194304 bytes".into());
        }
        if !(1..=100_000_000).contains(&self.max_fee_sompi) {
            return Err("maximum fee must be between 1 and 100000000 sompi".into());
        }
        if self.expected_public_key_hex.len() != 64
            || !self
                .expected_public_key_hex
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit())
        {
            return Err("expected public key must be 64 hexadecimal characters".into());
        }
        let rpc_host = self.rpc_address.as_str();
        let port = ["127.0.0.1", "localhost", "[::1]"]
            .iter()
            .find_map(|host| rpc_host.strip_prefix(host)?.strip_prefix(':'));
        if !port.is_some_and(|port| {
            !port.is_empty()
                && port.bytes().all(|byte| byte.is_ascii_digit())
                && port.parse::<u16>().is_ok_and(|port| port > 0)
        }) {
            return Err("RPC address must be a local host:port".into());
        }
        Ok(())
    }
}
