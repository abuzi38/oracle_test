use super::*;
use anyhow::bail;
use std::{fs, io::Read, process::Command};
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
