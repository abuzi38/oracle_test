use oracle_node::{
    chain::contracts,
    cli::{Arguments, Command},
    config::Config,
    storage::Store,
};
use serde_json::json;
use std::{path::Path, process::Command as Process};

fn args(values: &[&str]) -> anyhow::Result<Arguments> {
    Arguments::parse(values.iter().map(|s| s.to_string()))
}

#[test]
fn command_parser_keeps_process_controls_explicit() {
    let parsed = args(&[
        "--config",
        "/path with spaces/config.json",
        "--observe",
        "--ticks",
        "100001",
    ])
    .unwrap();
    assert_eq!(parsed.config, Path::new("/path with spaces/config.json"));
    assert_eq!(parsed.command, Command::Run);
    assert!(parsed.observe);
    assert_eq!(parsed.ticks, Some(100001));
    assert_eq!(
        args(&["--job-builder", "/tmp/request.json"])
            .unwrap()
            .command,
        Command::JobBuilder("/tmp/request.json".into())
    );
    assert!(
        args(&["--job-payment", &"01".repeat(32)])
            .unwrap_err()
            .to_string()
            .contains("unsupported")
    );
    for invalid in [
        vec!["--ticks", "0"],
        vec!["--ticks", "-1"],
        vec!["--ticks"],
        vec!["--once", "--ticks", "2"],
        vec!["--ticks", "2", "--once"],
        vec!["--status", "--observe"],
        vec!["--status", "--once"],
        vec!["--status", "--doctor"],
        vec!["--observe", "--observe"],
        vec!["--config"],
        vec!["--contract-source"],
        vec!["--job-builder"],
        vec!["--job-payment"],
        vec!["--kaspa-download"],
        vec!["--kaspa-port-check"],
        vec!["--kaspa-probe", "--observe"],
        vec!["--kaspa-endpoint", "--doctor"],
        vec!["--job-builder", "x.json", "--observe"],
        vec!["--unknown"],
    ] {
        assert!(args(&invalid).is_err(), "{invalid:?}");
    }
}

#[test]
fn installer_endpoint_inspection_never_opens_private_runtime_state() {
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("config.json");
    std::fs::write(
        &config,
        serde_json::to_vec(&json!({
            "network":"kaspa-mainnet", "rpc_server":"kaspa.internal:19110",
            "credentials_file":"/nonexistent/private-api-secrets.json",
            "wallet":"state/wallet.json", "database":"state/jobs.sqlite3",
        }))
        .unwrap(),
    )
    .unwrap();
    let result = Process::new(env!("CARGO_BIN_EXE_oracle-node"))
        .arg("--config")
        .arg(&config)
        .arg("--kaspa-endpoint")
        .output()
        .unwrap();
    assert!(result.status.success(), "{:?}", result.stderr);
    assert_eq!(result.stdout, b"kaspa.internal:19110\n");
    assert!(!directory.path().join("state").exists());
    std::fs::write(
        &config,
        br#"{"network":"kaspa-testnet","rpc_server":"127.0.0.1:16110"}"#,
    )
    .unwrap();
    assert!(
        !Process::new(env!("CARGO_BIN_EXE_oracle-node"))
            .arg("--config")
            .arg(&config)
            .arg("--kaspa-endpoint")
            .output()
            .unwrap()
            .status
            .success()
    );
}

#[test]
fn installer_port_check_rejects_occupied_or_nonlocal_addresses() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let occupied = listener.local_addr().unwrap().to_string();
    let check = |address: &str| {
        Process::new(env!("CARGO_BIN_EXE_oracle-node"))
            .args(["--kaspa-port-check", address])
            .output()
            .unwrap()
            .status
    };
    assert!(!check(&occupied).success());
    drop(listener);
    assert!(check("127.0.0.1:0").success());
    assert!(!check("192.0.2.1:16111").success());
}

#[test]
fn operating_budgets_are_explicit_and_not_silently_defaulted() {
    let config = Config::from_value(
        &json!({
            "workers":64,"poll_seconds":120,"max_funding_inputs":40,
            "http":{"concurrency":128,"dns_concurrency":12,"retry_backoff_ms":0},
            "scan":{"max_anchors_per_scan":64,"max_cache_bytes":33554432},
        }),
        Path::new("/tmp/node"),
    )
    .unwrap();
    assert_eq!(config.workers, 64);
    assert_eq!(config.max_fee_sompi, 25_000_000);
    assert_eq!(
        Config::from_value(&json!({"max_fee_sompi":10_000_000}), Path::new("."))
            .unwrap()
            .max_fee_sompi,
        10_000_000
    );
    assert_eq!(config.poll_seconds, 120);
    assert_eq!(config.max_funding_inputs, 40);
    assert_eq!(config.http.concurrency, 128);
    assert_eq!(config.http.dns_concurrency, 12);
    assert_eq!(config.scan.max_anchors_per_scan, 64);
    assert_eq!(
        config.database,
        Path::new("/tmp/node/state/attested-v4.sqlite3")
    );
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("config.json");
    std::fs::write(&path, b"{}").unwrap();
    assert_eq!(
        Config::database_path(&path).unwrap(),
        directory.path().join("state/attested-v4.sqlite3")
    );
    for invalid in [
        json!({"workers":0}),
        json!({"workers":"4"}),
        json!({"workers":true}),
        json!({"poll_seconds":0}),
        json!({"poll_seconds":u64::MAX}),
        json!({"max_fee_sompi":"1000"}),
        json!({"max_fee_sompi":0}),
        json!({"max_funding_inputs":0}),
        json!({"max_funding_inputs":-1}),
        json!({"shutdown_grace_seconds":0}),
        json!({"database":42}),
        json!({"wallet":""}),
        json!({"network":false}),
        json!({"storage":null}),
        json!({"http":{"concurrency":0}}),
        json!({"http":{"unknown":1}}),
        json!({"scan":{"max_anchors_per_scan":0}}),
        json!({"scan":{"unknown":1}}),
    ] {
        assert!(
            Config::from_value(&invalid, Path::new(".")).is_err(),
            "{invalid}"
        );
    }
}

#[test]
fn embedded_contracts_are_inspectable_without_configuration_or_wallet() {
    let binary = env!("CARGO_BIN_EXE_oracle-node");
    let listing = Process::new(binary)
        .args(["--config", "/nonexistent/config.json", "--contracts"])
        .output()
        .unwrap();
    assert!(listing.status.success());
    let document: serde_json::Value = serde_json::from_slice(&listing.stdout).unwrap();
    assert_eq!(document["compiler_sha256"], contracts::COMPILER_SHA);
    assert!(document["contracts"].as_array().unwrap().len() >= 5);
    for entry in contracts::contract_sources() {
        let source = Process::new(binary)
            .args(["--contract-source", entry.id])
            .output()
            .unwrap();
        assert!(source.status.success(), "{}", entry.id);
        assert_eq!(source.stdout, entry.source.as_bytes());
        assert!(
            document["contracts"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v["id"] == entry.id && v["sha256"] == entry.sha256)
        );
    }
    assert!(
        !Process::new(binary)
            .args(["--contract-source", "missing"])
            .output()
            .unwrap()
            .status
            .success()
    );
}

#[test]
fn status_does_not_initialize_or_migrate_a_database() {
    let dir = tempfile::tempdir().unwrap();
    let database = dir.path().join("state.sqlite3");
    assert!(Store::read_status(&database).is_err());
    assert!(!database.exists());
    drop(Store::open(&database, None).unwrap());
    let before = std::fs::read(&database).unwrap();
    let status = Store::read_status(&database).unwrap();
    assert_eq!(status["counts"]["jobs"], 0);
    assert_eq!(std::fs::read(&database).unwrap(), before);
}

#[test]
fn preparation_rejects_over_budget_requests_before_opening_a_wallet() {
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.json");
    let request = dir.path().join("request.json");
    let database = dir.path().join("state/jobs.sqlite3");
    std::fs::write(&config, br#"{"max_fee_sompi":1000}"#).unwrap();
    for fee in [0, 1001, u64::MAX] {
        std::fs::write(
            &request,
            serde_json::to_vec(&json!({"operation":"register","max_fee_sompi":fee})).unwrap(),
        )
        .unwrap();
        let result = Process::new(env!("CARGO_BIN_EXE_oracle-node"))
            .arg("--config")
            .arg(&config)
            .arg("--prepare-request")
            .arg(&request)
            .output()
            .unwrap();
        assert!(!result.status.success());
        assert!(String::from_utf8_lossy(&result.stderr).contains("operator budget"));
        assert!(!database.exists());
        assert!(!dir.path().join("state/wallet.json").exists());
    }
}
