use super::*;
#[test]
fn unix_peer_credentials_are_kernel_authenticated() -> Result<()> {
    let (first, _second) = UnixStream::pair()?;
    assert_eq!(peer_uid(&first)?, unsafe { libc::geteuid() });
    Ok(())
}
#[test]
fn protocol_requires_bounded_complete_json_line() -> Result<()> {
    let (first, mut second) = UnixStream::pair()?;
    second.write_all(b"{\"operation\":\"info\"}\n")?;
    assert_eq!(message(&first)?["operation"], "info");
    let (first, mut second) = UnixStream::pair()?;
    second.write_all(b"{\"operation\":\"info\"}")?;
    second.shutdown(std::net::Shutdown::Write)?;
    assert!(message(&first).is_err());
    Ok(())
}
#[test]
fn unsupported_fifty_request_cannot_release_an_exact_cached_response() -> Result<()> {
    use crate::chain::rpc::Rpc;
    use sha2::{Digest, Sha256};
    struct Consensus;
    impl Rpc for Consensus {
        fn call(&self, method: &str, _: &Value) -> Result<Value> {
            Ok(match method {
                "getInfo" => json!({"isSynced":true,"isUtxoIndexed":true}),
                "getBlockDagInfo" => {
                    json!({"networkName":"kaspa-mainnet","pastMedianTime":crate::config::now()*1000,"virtualDaaScore":"2000000"})
                }
                _ => anyhow::bail!("unsupported cache must not trigger other RPC"),
            })
        }
    }
    let root = tempfile::tempdir()?;
    let path = root.path().join("signer-attested-v4.sqlite3");
    let journal = Journal::open(&path)?;
    let key = Keypair::from_seckey_slice(SECP256K1, &[1; 32])?;
    let public = identity(&key);
    let request = json!({
    "operation":"fifty-receipt",
    "node_key":public[
    "node_key"
    ],
    "max_fee_sompi":"10000000",
    "profile":"oracle-fifty-atomic/1",
    "receipt":{
    "job":{
    "profile":"oracle-fifty-atomic/1"
    }
    }
    });
    let cached = json!({"fee_sompi":"1","txid":"11".repeat(32),"cached_old_bytes":true});
    let hash = hex::encode(Sha256::digest(crate::protocol::canonical(&request)?));
    let db = rusqlite::Connection::open(&path)?;
    db.execute(
        "INSERT INTO signer_responses VALUES(?1,?1,?2)",
        rusqlite::params![hash, serde_json::to_string(&cached)?],
    )?;
    assert_eq!(journal.existing(&request)?, Some(cached));
    let config = SignerConfig {
        socket_path: root.path().join("socket"),
        journal_path: path,
        public_wallet_path: root.path().join("public"),
        worker_uid: 996,
        socket_group: None,
        rpc_server: "unused".into(),
        compiler: root.path().join("unused"),
        max_fee_sompi: 10000000,
    };
    let mut service = Service {
        config,
        key: Secret(key),
        public,
        chain: Chain::new(Arc::new(Consensus), Path::new("unused")),
        journal,
    };
    assert!(service.request(996, request).is_err());
    assert_eq!(
        db.query_row("SELECT count(*) FROM signer_responses", [], |r| r
            .get::<_, i64>(0))?,
        1
    );
    Ok(())
}
#[test]
fn unsendable_response_is_rejected_before_journal_commit() -> Result<()> {
    let temporary = tempfile::tempdir()?;
    let mut journal = Journal::open(&temporary.path().join("journal"))?;
    let request = json!({"operation":"send-kas","node_key":"node","amount_raw":"100"});
    let oversized = json!({"inputs":[{"txid":"a","index":0}],"transaction":{"payload":"x".repeat(MAX_MESSAGE)}});
    let error = persist_response(&mut journal, &request, oversized).unwrap_err();
    assert!(error.is::<ResponseCapacity>());
    assert!(journal.existing(&request)?.is_none());
    let valid = json!({"inputs":[{"txid":"a","index":0}],"transaction":{"payload":"a"}});
    assert_eq!(
        persist_response(&mut journal, &request, valid.clone())?,
        valid
    );
    assert_eq!(journal.existing(&request)?, Some(valid));
    let overhead = success_frame(&Value::Null)?.len() - 4;
    assert_eq!(
        success_frame(&json!("x".repeat(MAX_MESSAGE - overhead - 2)))?.len(),
        MAX_MESSAGE
    );
    assert!(success_frame(&json!("x".repeat(MAX_MESSAGE - overhead - 1))).is_err());
    Ok(())
}
