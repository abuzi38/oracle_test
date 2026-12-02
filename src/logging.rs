//! Fixed, redacted events with an optional three-megabyte rolling file budget.
use anyhow::{Result, ensure};
use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};
static LOG: OnceLock<Mutex<RollingLog>> = OnceLock::new();
struct RollingLog {
    path: PathBuf,
    file: File,
}
fn open(path: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    let m = file.metadata()?;
    ensure!(
        m.is_file()
            && m.mode() & 0o077 == 0
            && m.uid() == crate::wallet::operator_runtime::filesystem_uid(),
        "log must be owner-only regular file"
    );
    Ok(file)
}
pub fn init(path: Option<&Path>) -> Result<()> {
    if let Some(path) = path {
        if let Some(p) = path.parent() {
            fs::create_dir_all(p)?;
        }
        let logger = RollingLog {
            path: path.into(),
            file: open(path)?,
        };
        ensure!(
            LOG.set(Mutex::new(logger)).is_ok(),
            "log already initialized"
        );
    }
    Ok(())
}
pub fn event(message: &str) {
    let bounded: String = message
        .chars()
        .filter(|c| !c.is_control())
        .take(1024)
        .collect();
    if let Some(log) = LOG.get()
        && let Ok(mut log) = log.lock()
    {
        let line = format!("{} {}\n", crate::config::now(), bounded);
        if log
            .file
            .metadata()
            .map(|m| m.len() + line.len() as u64 > 1024 * 1024)
            .unwrap_or(true)
        {
            let first = PathBuf::from(format!("{}.1", log.path.display()));
            let second = PathBuf::from(format!("{}.2", log.path.display()));
            if first.exists() {
                let _ = fs::rename(&first, &second);
            }
            let path = log.path.clone();
            if fs::rename(&path, &first).is_ok() {
                match open(&path) {
                    Ok(file) => log.file = file,
                    Err(_) => {
                        eprintln!("log_rotation_failed");
                        return;
                    }
                }
            } else {
                eprintln!("log_rotation_failed");
                return;
            }
        }
        if log.file.write_all(line.as_bytes()).is_ok() {
            return;
        }
    }
    eprintln!("{bounded}");
}

/// Keep the concrete cause while removing sensitive material that may appear in
/// free-form upstream errors. No request or response body is added here.
pub fn discovery_failure(error: &anyhow::Error) -> serde_json::Value {
    const PHASES: &[&str] = &[
        "readiness",
        "accepted_chain",
        "job_validation",
        "reward_tracking",
        "wallet_delta",
        "commit",
        "reorganization",
        "prune",
        "collections",
        "scheduling",
    ];
    let mut phase = "unknown";
    let mut causes = std::collections::VecDeque::new();
    // Keep the underlying cause even when gRPC contributes several wrappers.
    for cause in error.chain().take(32) {
        let raw = cause.to_string();
        if let Some(value) = raw.strip_prefix("discovery phase: ")
            && let Some(known) = PHASES.iter().copied().find(|p| *p == value)
        {
            phase = known;
        }
        if causes.len() == 6 {
            causes.pop_front();
        }
        causes.push_back(safe_cause(&raw));
    }
    serde_json::json!({"phase":phase,"causes":causes})
}

fn safe_cause(raw: &str) -> String {
    static SCRUBBERS: OnceLock<Vec<regex::Regex>> = OnceLock::new();
    let scrubbers = SCRUBBERS.get_or_init(|| {
        [
            r#"(?i)\b[a-z][a-z0-9+.-]*://[^\s"'<>]+"#,
            r"(?i)\bkaspa(?:test|sim|dev)?:[a-z0-9]+",
            r"(?i)\b[0-9a-f]{64,}\b",
            r"(?i)\b(?:bearer|basic)\s+\S+",
            r#"(?i)\b(?:private[_ -]?key|mnemonic|seed|password|token|secret|authorization|cookie|payload)\s*[:=]\s*(?:\{.*|\[.*|"[^"]*"|'[^']*'|\S+)"#,
            r#""(?:[^"\\]|\\.)*(?:"|$)|'(?:[^'\\]|\\.)*(?:'|$)"#,
            r"(?:^|\s)/[^\s,;]+",
        ].iter().map(|pattern| regex::Regex::new(pattern).expect("fixed diagnostic regex")).collect()
    });
    let mut text: String = raw
        .chars()
        .take(4096)
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    for scrubber in scrubbers {
        text = scrubber.replace_all(&text, "[redacted]").into_owned();
    }
    text.chars().take(128).collect()
}

#[cfg(test)]
mod diagnostic_tests {
    use super::*;

    #[test]
    fn static_phase_and_known_causes_remain_actionable() {
        let error =
            anyhow::anyhow!("RPC operation timed out").context("discovery phase: accepted_chain");
        let value = discovery_failure(&error);
        assert_eq!(value["phase"], "accepted_chain");
        assert_eq!(value["causes"][1], "RPC operation timed out");
    }

    #[test]
    fn untrusted_errors_never_expose_urls_addresses_payloads_or_keys() {
        for secret in [
            "https://user:password@api.example/secret?token=abcdef",
            "kaspa:qveryprivateaddress",
            "private_key=0123456789abcdef",
            "payload={\"headers\":{\"Authorization\":\"Bearer secret\"}}",
            "/private/wallet/secret.json",
            "Bearer abcdef\r\nforged_log=true",
            "\"abcdef unclosed upstream value",
        ] {
            let error = anyhow::anyhow!("RPC response exceeds bound: {secret}")
                .context("discovery phase: job_validation");
            let rendered = discovery_failure(&error).to_string();
            assert!(!rendered.contains(secret));
            assert!(!rendered.contains("abcdef"));
            assert!(rendered.contains("[redacted]"));
        }
    }

    #[test]
    fn arbitrary_phase_wrappers_and_transport_details_are_not_trusted() {
        let error = anyhow::anyhow!("connection refused at https://user:pass@private/")
            .context("discovery phase: https://secret/");
        let value = discovery_failure(&error);
        assert_eq!(value["phase"], "unknown");
        assert_eq!(value["causes"][1], "connection refused at [redacted]");
        assert!(!value.to_string().contains("https"));
    }

    #[test]
    fn novel_local_and_operating_system_causes_remain_concrete() {
        for message in [
            "jobs count limit reached",
            "missing compiler",
            "reorg baseline missing",
            "No such file or directory (os error 2)",
            "database is locked",
        ] {
            assert_eq!(safe_cause(message), message);
        }
        assert_eq!(safe_cause(&"a".repeat(64)), "[redacted]");
    }

    #[test]
    fn diagnostics_are_bounded_and_do_not_mutate_the_error_chain() {
        let mut error = anyhow::anyhow!("{}", "secret".repeat(5000));
        for _ in 0..30 {
            error = error.context("discovery phase: commit");
        }
        let value = discovery_failure(&error);
        assert_eq!(value["causes"].as_array().unwrap().len(), 6);
        assert!(value.to_string().len() < 1024);
        assert_eq!(error.chain().count(), 31);
        assert!(
            value["causes"]
                .as_array()
                .unwrap()
                .last()
                .unwrap()
                .as_str()
                .unwrap()
                .starts_with("secret")
        );
    }
}
