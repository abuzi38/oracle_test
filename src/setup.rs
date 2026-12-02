//! Public RPC compatibility checks and a checksum-pinned optional Kaspa download.
//! This module never opens Oracle configuration, credentials, or a wallet.
use crate::chain::rpc::{DirectRpc, Rpc};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    net::{TcpListener, TcpStream, ToSocketAddrs},
    os::unix::fs::PermissionsExt,
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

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

pub fn download(destination: &Path) -> Result<()> {
    ensure!(
        std::env::consts::ARCH == "x86_64" && std::env::consts::OS == "linux",
        "bundled Kaspa download requires Linux x86_64"
    );
    let destination = if destination.is_absolute() {
        destination.to_path_buf()
    } else {
        std::env::current_dir()?.join(destination)
    };
    ensure_absent(&destination)?;
    let parent = destination
        .parent()
        .context("Kaspa destination needs a parent directory")?;
    create_real_directories(parent)?;
    let mut archive = tempfile::NamedTempFile::new_in(parent)?;
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .https_only(true)
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(300))
        .redirect(reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 5 || !official_url(attempt.url()) {
                attempt.error("Kaspa download redirect is not an allowed GitHub HTTPS endpoint")
            } else {
                attempt.follow()
            }
        }))
        .build()?;
    let mut response = client.get(ARCHIVE_URL).send()?.error_for_status()?;
    if let Some(length) = response.content_length() {
        ensure!(
            length == ARCHIVE_BYTES,
            "Kaspa archive Content-Length differs from pinned release"
        );
    }
    verify_archive(&mut response, archive.as_file_mut())?;
    archive.as_file_mut().sync_all()?;
    // No archive content is interpreted until the complete SHA-256 matches.
    let listing = capture(
        Command::new("unzip").arg("-Z1").arg(archive.path()),
        1024 * 1024,
        Duration::from_secs(15),
    )?;
    let entry = binary_entry(std::str::from_utf8(&listing).context("ZIP listing is not UTF-8")?)?;
    let binary = capture(
        Command::new("unzip")
            .arg("-p")
            .arg(archive.path())
            .arg(entry),
        MAX_BINARY_BYTES,
        Duration::from_secs(30),
    )?;
    validate_elf(&binary)?;
    let mut executable = tempfile::NamedTempFile::new_in(parent)?;
    executable.write_all(&binary)?;
    executable.as_file_mut().sync_all()?;
    fs::set_permissions(executable.path(), fs::Permissions::from_mode(0o755))?;
    // Linux refuses execution while an executable is still open for writing.
    let executable = executable.into_temp_path();
    smoke_version(Command::new(&executable).arg("--version"))?;
    executable
        .persist_noclobber(&destination)
        .map_err(|e| e.error)
        .context("Kaspa destination already exists or cannot be installed")?;
    eprintln!(
        "Installed checksum-verified Kaspa v2.1.0 at {}",
        destination.display()
    );
    Ok(())
}

fn official_url(url: &url::Url) -> bool {
    url.scheme() == "https"
        && url.username().is_empty()
        && url.password().is_none()
        && url.port().is_none_or(|port| port == 443)
        && matches!(
            url.host_str(),
            Some(
                "github.com"
                    | "release-assets.githubusercontent.com"
                    | "objects.githubusercontent.com"
                    | "github-releases.githubusercontent.com"
            )
        )
}

fn ensure_absent(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Ok(_) => bail!("Kaspa destination already exists; refusing to overwrite"),
        Err(error) => Err(error.into()),
    }
}

fn create_real_directories(path: &Path) -> Result<()> {
    let mut current = PathBuf::new();
    for component in path.components() {
        ensure!(
            !matches!(component, Component::ParentDir | Component::Prefix(_)),
            "Kaspa destination must not traverse parent directories"
        );
        current.push(component.as_os_str());
        match fs::symlink_metadata(&current) {
            Ok(metadata) => ensure!(
                metadata.is_dir() && !metadata.file_type().is_symlink(),
                "Kaspa destination parent is not a real directory"
            ),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => fs::create_dir(&current)?,
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

fn verify_archive(reader: &mut impl Read, writer: &mut impl Write) -> Result<()> {
    let mut digest = Sha256::new();
    let mut count = 0u64;
    let mut buffer = [0u8; 65536];
    loop {
        let size = reader.read(&mut buffer)?;
        if size == 0 {
            break;
        }
        count = count
            .checked_add(size as u64)
            .context("Kaspa archive size overflow")?;
        ensure!(count <= ARCHIVE_BYTES, "Kaspa archive exceeds pinned size");
        digest.update(&buffer[..size]);
        writer.write_all(&buffer[..size])?;
    }
    ensure!(
        count == ARCHIVE_BYTES && hex::encode(digest.finalize()) == ARCHIVE_SHA256,
        "Kaspa archive size or SHA-256 differs from pinned release"
    );
    Ok(())
}

fn binary_entry(listing: &str) -> Result<&str> {
    let entries = listing
        .lines()
        .filter(|entry| *entry == "kaspad" || entry.ends_with("/kaspad"))
        .collect::<Vec<_>>();
    ensure!(
        entries.len() == 1,
        "Kaspa archive must contain exactly one kaspad executable"
    );
    let entry = entries[0];
    ensure!(
        !entry.starts_with('/')
            && !entry.starts_with('-')
            && entry
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._-/".contains(&c))
            && !Path::new(entry)
                .components()
                .any(|component| matches!(component, Component::ParentDir)),
        "unsafe Kaspa executable entry"
    );
    Ok(entry)
}

fn validate_elf(binary: &[u8]) -> Result<()> {
    ensure!(
        binary.len() >= 64
            && binary.starts_with(b"\x7fELF")
            && binary[4] == 2
            && binary[5] == 1
            && matches!(u16::from_le_bytes([binary[16], binary[17]]), 2 | 3)
            && u16::from_le_bytes([binary[18], binary[19]]) == 62,
        "Kaspa executable must be ELF64 little-endian x86_64"
    );
    Ok(())
}

fn smoke_version(command: &mut Command) -> Result<()> {
    // Official v2.1.0 uses clap's display-version path and exits 1, including
    // on success. This exception is confined to this exact version response.
    let bytes = capture_status(command, 4096, Duration::from_secs(10), true)?;
    let version = std::str::from_utf8(&bytes).context("Kaspa version output is not UTF-8")?;
    ensure!(
        matches!(version.trim(), "kaspad 2.1.0" | "kaspad v2.1.0"),
        "downloaded Kaspa executable reports an unexpected version"
    );
    Ok(())
}

fn capture(command: &mut Command, maximum: usize, timeout: Duration) -> Result<Vec<u8>> {
    capture_status(command, maximum, timeout, false)
}

fn capture_status(
    command: &mut Command,
    maximum: usize,
    timeout: Duration,
    display_version: bool,
) -> Result<Vec<u8>> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("cannot run setup verification command")?;
    let output = child.stdout.take().context("verification stdout missing")?;
    let errors = child.stderr.take().context("verification stderr missing")?;
    let reader = thread::spawn(move || {
        let mut bytes = Vec::new();
        output
            .take(maximum as u64 + 1)
            .read_to_end(&mut bytes)
            .map(|_| bytes)
    });
    let error_reader = thread::spawn(move || {
        let mut bytes = Vec::new();
        errors.take(4097).read_to_end(&mut bytes).map(|_| bytes)
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            let _ = reader.join();
            let _ = error_reader.join();
            bail!("Kaspa setup command timed out");
        }
        thread::sleep(Duration::from_millis(10));
    };
    let bytes = reader
        .join()
        .map_err(|_| anyhow::anyhow!("setup output reader panicked"))??;
    let errors = error_reader
        .join()
        .map_err(|_| anyhow::anyhow!("setup error reader panicked"))??;
    ensure!(
        bytes.len() <= maximum && errors.len() <= 4096,
        "Kaspa setup command exceeded output limit"
    );
    ensure!(
        status.success() || (display_version && status.code() == Some(1)),
        "Kaspa setup command failed"
    );
    ensure!(
        !display_version || errors.is_empty(),
        "Kaspa version verification produced unexpected diagnostics"
    );
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    struct Mock {
        info: Option<Value>,
        dag: Value,
    }
    impl Rpc for Mock {
        fn call(&self, method: &str, _: &Value) -> Result<Value> {
            match method {
                "getInfo" => self.info.clone().context("synthetic failed RPC"),
                "getBlockDagInfo" => Ok(self.dag.clone()),
                _ => bail!("unexpected RPC"),
            }
        }
    }
    fn fixture() -> Mock {
        Mock {
            info: Some(json!({"serverVersion":"2.1.0","isSynced":true,"isUtxoIndexed":true})),
            dag: json!({"networkName":"kaspa-mainnet","pastMedianTime":"1000000","virtualDaaScore":"123"}),
        }
    }
    #[test]
    fn probe_requires_compatible_mainnet_index_and_fresh_synchronization() -> Result<()> {
        let mut rpc = fixture();
        assert_eq!(
            probe_with(&rpc, || bail!("TCP must not be inspected"), 1000)?,
            Probe::Ready
        );
        rpc.info.as_mut().unwrap()["isSynced"] = false.into();
        assert_eq!(probe_with(&rpc, || Ok(true), 1000)?, Probe::Syncing);
        rpc.info.as_mut().unwrap()["isSynced"] = true.into();
        assert_eq!(probe_with(&rpc, || Ok(true), 1601)?, Probe::Syncing);
        rpc.dag["networkName"] = "kaspa-testnet-10".into();
        assert!(probe_with(&rpc, || Ok(true), 1000).is_err());
        let mut rpc = fixture();
        rpc.info.as_mut().unwrap()["isUtxoIndexed"] = false.into();
        assert!(probe_with(&rpc, || Ok(true), 1000).is_err());
        for version in ["1.9.9", "3.0.0", "2.0.0-rc1", "2.x.0", ""] {
            let mut rpc = fixture();
            rpc.info.as_mut().unwrap()["serverVersion"] = version.into();
            assert!(probe_with(&rpc, || Ok(true), 1000).is_err());
        }
        Ok(())
    }
    #[test]
    fn rpc_failure_only_means_absent_when_tcp_port_is_unreachable() -> Result<()> {
        let rpc = Mock {
            info: None,
            dag: Value::Null,
        };
        assert_eq!(probe_with(&rpc, || Ok(false), 1000)?, Probe::Unreachable);
        assert!(probe_with(&rpc, || Ok(true), 1000).is_err());
        assert!(probe_with(&rpc, || bail!("DNS failed"), 1000).is_err());
        Ok(())
    }
    #[test]
    fn local_port_presence_uses_exclusive_bind_and_preserves_existing_listener() -> Result<()> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let address = listener.local_addr()?;
        assert!(port_open(&address.to_string())?);
        assert_eq!(listener.local_addr()?, address);
        drop(listener);
        // Port zero requests an available port atomically. Rechecking a released
        // ephemeral port races unrelated parallel listeners on the same host.
        assert!(!port_open("127.0.0.1:0")?);
        assert!(port_open("127.0.0.1:not-a-port").is_err());
        Ok(())
    }
    #[test]
    fn archive_rejects_changed_short_and_oversize_downloads_before_execution() {
        assert!(verify_archive(&mut b"changed".as_slice(), &mut std::io::sink()).is_err());
        assert!(
            verify_archive(
                &mut std::io::repeat(0).take(ARCHIVE_BYTES),
                &mut std::io::sink()
            )
            .is_err()
        );
        assert!(
            verify_archive(
                &mut std::io::repeat(0).take(ARCHIVE_BYTES + 1),
                &mut std::io::sink()
            )
            .is_err()
        );
    }
    #[test]
    fn extraction_and_redirect_policy_are_narrow() -> Result<()> {
        assert_eq!(
            binary_entry("bundle/kaspad\nbundle/readme\n")?,
            "bundle/kaspad"
        );
        for list in [
            "kaspad\nx/kaspad\n",
            "../kaspad\n",
            "/kaspad\n",
            "x[1]/kaspad\n",
            "",
        ] {
            assert!(binary_entry(list).is_err());
        }
        for address in [
            ARCHIVE_URL,
            "https://release-assets.githubusercontent.com/asset",
        ] {
            assert!(official_url(&url::Url::parse(address)?));
        }
        for address in [
            "http://github.com/asset",
            "https://github.com.evil.test/asset",
            "https://user@github.com/asset",
            "https://example.com/asset",
        ] {
            assert!(!official_url(&url::Url::parse(address)?));
        }
        assert!(validate_elf(b"#!/bin/sh").is_err());
        let mut elf = [0u8; 64];
        elf[..4].copy_from_slice(b"\x7fELF");
        elf[4] = 2;
        elf[5] = 1;
        elf[16] = 3;
        elf[18] = 62;
        validate_elf(&elf)?;
        elf[18] = 183;
        assert!(validate_elf(&elf).is_err());
        Ok(())
    }
    #[test]
    fn download_destination_cannot_replace_files_or_follow_symlink_parents() -> Result<()> {
        let root = tempfile::tempdir()?;
        let existing = root.path().join("kaspad");
        fs::write(&existing, b"preserve")?;
        assert!(download(&existing).is_err());
        assert_eq!(fs::read(existing)?, b"preserve");
        let link = root.path().join("linked");
        std::os::unix::fs::symlink(root.path(), &link)?;
        assert!(create_real_directories(&link.join("child")).is_err());
        assert!(create_real_directories(&root.path().join("../escape")).is_err());
        Ok(())
    }
    #[test]
    fn official_version_exit_one_is_accepted_only_for_exact_clean_version_output() -> Result<()> {
        smoke_version(Command::new("sh").args(["-c", "printf 'kaspad 2.1.0\n\n'; exit 1"]))?;
        for script in [
            "printf 'unrelated failure'; exit 1",
            "printf 'kaspad 2.1.0'; printf 'error' >&2; exit 1",
            "printf 'kaspad 2.1.0'; exit 2",
            "printf 'kaspad 2.1.0 extra'; exit 1",
        ] {
            assert!(smoke_version(Command::new("sh").args(["-c", script])).is_err());
        }
        assert!(
            capture(
                Command::new("sh").args(["-c", "printf 'kaspad 2.1.0'; exit 1"]),
                4096,
                Duration::from_secs(1)
            )
            .is_err()
        );
        Ok(())
    }
    #[test]
    fn external_command_output_and_execution_time_are_bounded() -> Result<()> {
        assert!(
            capture(
                Command::new("sh").args(["-c", "printf 'too much'"]),
                3,
                Duration::from_secs(1)
            )
            .is_err()
        );
        assert!(
            capture(
                Command::new("sleep").arg("1"),
                10,
                Duration::from_millis(20)
            )
            .is_err()
        );
        assert_eq!(
            capture(Command::new("printf").arg("ok"), 2, Duration::from_secs(1))?,
            b"ok"
        );
        Ok(())
    }
}
