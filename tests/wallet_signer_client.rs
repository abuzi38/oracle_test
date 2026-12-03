//! Managed wallets expose public identity offline and never load signer secrets.
use oracle_node::wallet::{InsufficientFunding, Wallet};
use secp256k1::{Keypair, SECP256K1};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::{
        fs::{PermissionsExt, symlink},
        net::UnixListener,
    },
    path::Path,
    thread,
};

fn descriptor(root: &Path) -> (Wallet, Value) {
    fs::set_permissions(root, fs::Permissions::from_mode(0o700)).unwrap();
    let key = Keypair::from_seckey_slice(SECP256K1, &[1; 32]).unwrap();
    let public = key.x_only_public_key().0.serialize();
    let value = json!({
        "network":"kaspa-mainnet",
        "node_key":hex::encode(public),
        "address":kaspa_addresses::Address::new(kaspa_addresses::Prefix::Mainnet,kaspa_addresses::Version::PubKey,&public).to_string(),
        "signer_socket":root.join("signer.sock")
    });
    let path = root.join("wallet.json");
    fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    (Wallet::new(&path), value)
}

fn exchange(root: &Path, response: Vec<u8>) -> (Wallet, thread::JoinHandle<Value>) {
    let (wallet, value) = descriptor(root);
    let listener = UnixListener::bind(value["signer_socket"].as_str().unwrap()).unwrap();
    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut line = Vec::new();
        BufReader::new(stream.try_clone().unwrap())
            .read_until(b'\n', &mut line)
            .unwrap();
        let request = serde_json::from_slice(&line).unwrap();
        let _ = stream.write_all(&response);
        request
    });
    (wallet, handle)
}

#[test]
fn public_identity_is_verified_without_a_running_signer() {
    let root = tempfile::tempdir().unwrap();
    let (wallet, value) = descriptor(root.path());
    wallet.require_managed().unwrap();
    let identity = wallet.info().unwrap();
    assert_eq!(identity["node_key"], value["node_key"]);
    assert_eq!(identity["address"], value["address"]);
    assert!(identity.get("signer_socket").is_none());
    assert!(identity.get("private_key").is_none());
    assert!(
        wallet
            .call("sign-digest", json!({"digest":"00".repeat(32)}))
            .is_err()
    );
    assert!(wallet.init().is_err());
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&wallet.path).unwrap()).unwrap(),
        value
    );
}

#[test]
fn public_identity_rejects_mismatch_private_fields_and_unsafe_file() {
    let root = tempfile::tempdir().unwrap();
    let (wallet, original) = descriptor(root.path());
    let mut invalid = original.clone();
    invalid["address"] = "kaspa:invalid".into();
    fs::write(&wallet.path, serde_json::to_vec(&invalid).unwrap()).unwrap();
    assert!(wallet.info().is_err());
    invalid = original.clone();
    invalid["private_key"] = "must-not-be-accepted".into();
    fs::write(&wallet.path, serde_json::to_vec(&invalid).unwrap()).unwrap();
    assert!(wallet.info().is_err());
    fs::write(&wallet.path, serde_json::to_vec(&original).unwrap()).unwrap();
    fs::set_permissions(&wallet.path, fs::Permissions::from_mode(0o666)).unwrap();
    assert!(wallet.info().is_err());
    fs::set_permissions(&wallet.path, fs::Permissions::from_mode(0o644)).unwrap();
    let link = root.path().join("link.json");
    symlink(&wallet.path, &link).unwrap();
    assert!(Wallet::new(&link).info().is_err());
}

#[test]
fn signer_transport_preserves_request_and_typed_funding_failure() {
    let root = tempfile::tempdir().unwrap();
    let (wallet, handle) = exchange(
        root.path(),
        b"{\"ok\":false,\"code\":\"insufficient_funding\",\"error\":\"rejected\"}\n".to_vec(),
    );
    let error = wallet
        .call("fifty-receipt", json!({"job":"synthetic"}))
        .unwrap_err();
    assert!(error.downcast_ref::<InsufficientFunding>().is_some());
    assert_eq!(
        handle.join().unwrap(),
        json!({"operation":"fifty-receipt","job":"synthetic"})
    );
}

#[test]
fn signer_transport_accepts_only_framed_success_responses() {
    for (response, accepted) in [
        (
            b"{\"ok\":true,\"result\":{\"signature\":\"synthetic\"}}\n".as_slice(),
            true,
        ),
        (b"{\"ok\":true,\"result\":{}}".as_slice(), false),
        (b"{\"ok\":true}\n".as_slice(), false),
        (
            b"{\"ok\":false,\"error\":\"secret-must-not-leak\"}\n".as_slice(),
            false,
        ),
        (
            b"{\"ok\":true,\"ok\":false,\"result\":{}}\n".as_slice(),
            false,
        ),
    ] {
        let root = tempfile::tempdir().unwrap();
        let (wallet, handle) = exchange(root.path(), response.to_vec());
        let result = wallet.call("send-kas", json!({}));
        assert_eq!(result.is_ok(), accepted);
        if let Err(error) = result {
            assert!(!error.to_string().contains("secret-must-not-leak"));
        }
        handle.join().unwrap();
    }
}

#[test]
fn unsafe_socket_directory_is_rejected_before_connection() {
    let root = tempfile::tempdir().unwrap();
    let (wallet, value) = descriptor(root.path());
    let _listener = UnixListener::bind(value["signer_socket"].as_str().unwrap()).unwrap();
    fs::set_permissions(root.path(), fs::Permissions::from_mode(0o777)).unwrap();
    assert!(wallet.call("fifty-receipt", json!({})).is_err());
}

#[test]
fn managed_guard_rejects_restored_plaintext_without_using_its_key() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("wallet.json");
    fs::write(
        &path,
        br#"{"network":"kaspa-mainnet","private_key":"not-even-a-valid-key"}"#,
    )
    .unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let wallet = Wallet::new(&path);
    assert!(wallet.require_managed().is_err());
}

#[test]
fn public_fee_quote_survives_signer_transport_without_leaking_error_text() {
    let root = tempfile::tempdir().unwrap();
    let (wallet, handle) = exchange(root.path(), br#"{"ok":false,"code":"fee_ceiling_exceeded","required_fee_sompi":"60000000","max_fee_sompi":"50000000","error":"secret-must-not-leak"}
"#.to_vec());
    let error = wallet.call("fifty-admit", json!({})).unwrap_err();
    let quote = error
        .downcast_ref::<oracle_node::wallet::FeeCeilingExceeded>()
        .unwrap();
    assert_eq!(quote.required, 60_000_000);
    assert_eq!(quote.ceiling, 50_000_000);
    assert!(error.to_string().contains("max_fee_sompi"));
    assert!(!error.to_string().contains("secret-must-not-leak"));
    handle.join().unwrap();
}
