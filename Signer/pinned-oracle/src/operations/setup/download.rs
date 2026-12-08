use super::{ARCHIVE_BYTES, ARCHIVE_SHA256, ARCHIVE_URL, MAX_BINARY_BYTES};
use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{Read, Write},
    os::unix::fs::PermissionsExt,
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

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

pub(super) fn official_url(url: &url::Url) -> bool {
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

pub(super) fn ensure_absent(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Ok(_) => bail!("Kaspa destination already exists; refusing to overwrite"),
        Err(error) => Err(error.into()),
    }
}

pub(super) fn create_real_directories(path: &Path) -> Result<()> {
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

pub(super) fn verify_archive(reader: &mut impl Read, writer: &mut impl Write) -> Result<()> {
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

pub(super) fn binary_entry(listing: &str) -> Result<&str> {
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

pub(super) fn validate_elf(binary: &[u8]) -> Result<()> {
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

pub(super) fn smoke_version(command: &mut Command) -> Result<()> {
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

pub(super) fn capture(command: &mut Command, maximum: usize, timeout: Duration) -> Result<Vec<u8>> {
    capture_status(command, maximum, timeout, false)
}

pub(super) fn capture_status(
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
