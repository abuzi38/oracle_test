//! Validated process configuration; secrets remain in separate owner-only files.
use crate::{chain::ScanLimits, http::HttpLimits};
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use std::{
    fs,
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
};
#[derive(Clone, Debug)]
pub struct Config {
    pub network: String,
    pub rpc_server: String,
    pub database: PathBuf,
    pub wallet: PathBuf,
    pub compiler: PathBuf,
    pub poll_seconds: u64,
    pub workers: usize,
    pub http: HttpLimits,
    pub scan: ScanLimits,
    pub shutdown_grace_seconds: u64,
    pub max_funding_inputs: usize,
    pub max_fee_sompi: u64,
    /// Canonical stake-attestation lineage, verified against live inputs.
    pub governance_registration: Value,
    pub start_block: Option<String>,
    pub storage: Option<Value>,
    pub credentials: Value,
    /// Optional public atomic-profile stake/token registration; no secret material.
    pub fifty: Option<Value>,
    pub log_file: Option<PathBuf>,
}
pub fn uint(value: &Value) -> Result<u64> {
    if let Some(n) = value.as_u64() {
        return Ok(n);
    }
    let s = value.as_str().context("unsigned integer required")?;
    ensure!(
        !s.is_empty() && s.bytes().all(|x| x.is_ascii_digit()),
        "unsigned integer required"
    );
    Ok(s.parse()?)
}
pub fn text(v: &Value) -> Result<&str> {
    v.as_str().context("string required")
}
pub fn hex32(v: &Value) -> Result<&str> {
    let s = text(v)?;
    ensure!(
        s.len() == 64
            && s.bytes()
                .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)),
        "lowercase 32-byte hexadecimal required"
    );
    Ok(s)
}
pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
pub fn read_bounded(path: &Path, max: u64, private: bool) -> Result<Vec<u8>> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.len() <= max,
        "invalid or oversized configuration file"
    );
    if private {
        ensure!(
            meta.mode() & 0o077 == 0
                && meta.uid() == crate::wallet::operator_runtime::filesystem_uid(),
            "credentials must be owner-only and owned by the current user"
        );
    }
    let mut data = Vec::new();
    file.take(max + 1).read_to_end(&mut data)?;
    ensure!(data.len() as u64 <= max, "file exceeds limit");
    Ok(data)
}
impl Config {
    /// Public payment-state inspection needs only the database path, never the
    /// private API credential file or the operator wallet.
    pub fn database_path(path: &Path) -> Result<PathBuf> {
        let value = crate::protocol::loads(&read_bounded(path, 65536, false)?)?;
        ensure!(value.is_object(), "configuration object required");
        let database = match value.get("database") {
            Some(value) => value
                .as_str()
                .filter(|s| !s.is_empty())
                .context("invalid database path")?,
            None => "state/attested-v4.sqlite3",
        };
        let database = PathBuf::from(database);
        Ok(if database.is_absolute() {
            database
        } else {
            path.parent().unwrap_or(Path::new(".")).join(database)
        })
    }
    pub fn load(path: &Path) -> Result<Self> {
        let v: Value = crate::protocol::loads(&read_bounded(path, 65536, false)?)?;
        Self::from_value(&v, path.parent().unwrap_or(Path::new(".")))
    }
    /// Validate public configuration for local status without opening secrets.
    pub fn load_for_status(path: &Path) -> Result<Self> {
        let v: Value = crate::protocol::loads(&read_bounded(path, 65536, false)?)?;
        Self::parse_value(&v, path.parent().unwrap_or(Path::new(".")), false)
    }
    pub fn from_value(v: &Value, base: &Path) -> Result<Self> {
        Self::parse_value(v, base, true)
    }
    fn parse_value(v: &Value, base: &Path, load_credentials: bool) -> Result<Self> {
        ensure!(v.is_object(), "configuration object required");
        let allowed = [
            "database",
            "network",
            "rpc_server",
            "poll_seconds",
            "start_block",
            "wallet",
            "wallet_binary",
            "governance_registration",
            "credentials_file",
            "max_fee_sompi",
            "storage",
            "workers",
            "http",
            "scan",
            "shutdown_grace_seconds",
            "max_funding_inputs",
            "log_file",
            "compiler",
            "fifty",
        ];
        ensure!(
            v.as_object()
                .unwrap()
                .keys()
                .all(|k| allowed.contains(&k.as_str())),
            "unknown configuration field"
        );
        for key in [
            "network",
            "rpc_server",
            "database",
            "wallet",
            "compiler",
            "wallet_binary",
            "log_file",
            "credentials_file",
        ] {
            if let Some(value) = v.get(key) {
                ensure!(value.is_string(), "{key} must be a string");
                ensure!(
                    !value.as_str().unwrap().is_empty(),
                    "{key} must not be empty"
                );
            }
        }
        let network = v["network"].as_str().unwrap_or("kaspa-mainnet");
        ensure!(
            network == "kaspa-mainnet",
            "only the pinned kaspa-mainnet deployment profile is supported"
        );
        let path = |name: &str, default: &str| {
            let p = PathBuf::from(v[name].as_str().unwrap_or(default));
            if p.is_absolute() { p } else { base.join(p) }
        };
        let positive = |key: &str, default: u64| -> Result<u64> {
            let n = match v.get(key) {
                Some(value) => value
                    .as_u64()
                    .with_context(|| format!("{key} must be a positive integer"))?,
                None => default,
            };
            ensure!(n > 0, "{key} must be positive");
            Ok(n)
        };
        let poll_seconds = positive("poll_seconds", 5)?;
        let workers = usize::try_from(positive("workers", 4)?)?;
        ensure!(
            std::time::Instant::now()
                .checked_add(std::time::Duration::from_secs(poll_seconds))
                .is_some(),
            "poll_seconds exceeds supported duration"
        );
        ensure!(
            workers.checked_add(1).is_some(),
            "worker queue capacity overflow"
        );
        let http: HttpLimits = match v.get("http") {
            Some(value) => serde_json::from_value(value.clone()).context("invalid HTTP limits")?,
            None => HttpLimits::default(),
        };
        http.validate()?;
        let scan: ScanLimits = match v.get("scan") {
            Some(value) => serde_json::from_value(value.clone()).context("invalid scan limits")?,
            None => ScanLimits::default(),
        };
        scan.validate()?;
        let shutdown_grace_seconds = positive("shutdown_grace_seconds", 5)?;
        ensure!(
            std::time::Instant::now()
                .checked_add(std::time::Duration::from_secs(shutdown_grace_seconds))
                .is_some(),
            "shutdown grace exceeds supported duration"
        );
        let max_funding_inputs = usize::try_from(positive("max_funding_inputs", 20)?)?;
        let max_fee_sompi = positive("max_fee_sompi", 25_000_000)?;
        ensure!(
            max_fee_sompi > 0 && max_fee_sompi <= i64::MAX as u64,
            "invalid fee ceiling"
        );
        let credentials =
            if let Some(p) = v["credentials_file"].as_str().filter(|_| load_credentials) {
                let p = Path::new(p);
                let p = if p.is_absolute() {
                    p.to_path_buf()
                } else {
                    base.join(p)
                };
                crate::protocol::loads(&read_bounded(&p, 1024 * 1024, true)?)?
            } else {
                json!({})
            };
        ensure!(credentials.is_object(), "credential mapping required");
        for key in ["start_block"] {
            if !v[key].is_null() {
                hex32(&v[key])?;
            }
        }
        if let Some(storage) = v.get("storage") {
            ensure!(storage.is_object(), "storage must be an object");
        }
        ensure!(
            v["governance_registration"].is_null()
                || v["governance_registration"].is_object()
                    && v["governance_registration"]["protocol"] == 5,
            "governance_registration must be a V5 stake descriptor or null"
        );
        if let Some(fifty) = v.get("fifty") {
            crate::protocol::fields(fifty, &[], &["enabled", "fee_sompi"])?;
            if let Some(enabled) = fifty.get("enabled") {
                ensure!(enabled.is_boolean(), "fifty.enabled must be boolean");
            }
            if let Some(fee) = fifty.get("fee_sompi") {
                let fee = fee
                    .as_u64()
                    .context("fifty.fee_sompi must be positive integer")?;
                ensure!(
                    fee > 0 && fee <= max_fee_sompi,
                    "Fifty fee exceeds operator ceiling"
                );
            }
        }
        Ok(Self {
            network: network.into(),
            rpc_server: v["rpc_server"].as_str().unwrap_or("127.0.0.1:16110").into(),
            database: path("database", "state/attested-v4.sqlite3"),
            wallet: path("wallet", "state/wallet.json"),
            compiler: path("compiler", "bin/silverc"),
            poll_seconds,
            workers,
            http,
            scan,
            shutdown_grace_seconds,
            max_funding_inputs,
            max_fee_sompi,
            governance_registration: v["governance_registration"].clone(),
            start_block: v["start_block"].as_str().map(str::to_owned),
            storage: v.get("storage").cloned(),
            log_file: v["log_file"]
                .as_str()
                .map(|_| path("log_file", "state/node.log")),
            credentials,
            fifty: v.get("fifty").cloned(),
        })
    }
}
