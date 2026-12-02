use super::{MAX_MESSAGE, journal::Journal, policy};
use crate::{
    chain::{Chain, rpc::DirectRpc},
    config::text,
    wallet::{InsufficientFunding, native},
};
use anyhow::{Context, Result, ensure};
use secp256k1::{Keypair, SECP256K1};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    os::{
        fd::AsRawFd,
        unix::{
            fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt},
            net::{UnixListener, UnixStream},
        },
    },
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use zeroize::Zeroizing;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignerConfig {
    pub socket_path: PathBuf,
    pub journal_path: PathBuf,
    pub public_wallet_path: PathBuf,
    pub worker_uid: u32,
    pub socket_group: Option<u32>,
    pub rpc_server: String,
    pub compiler: PathBuf,
    pub max_fee_sompi: u64,
}

fn read_public_root_file(path: &Path) -> Result<Value> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file()
            && metadata.uid() == 0
            && metadata.mode() & 0o022 == 0
            && metadata.len() <= 16384,
        "root-owned immutable small configuration required"
    );
    Ok(serde_json::from_reader(file.take(16385))?)
}

fn identity(key: &Keypair) -> Value {
    let public = key.x_only_public_key().0.serialize();
    json!({"network":"kaspa-mainnet","node_key":hex::encode(public),"address":kaspa_addresses::Address::new(kaspa_addresses::Prefix::Mainnet,kaspa_addresses::Version::PubKey,&public).to_string()})
}

struct Secret(Keypair);
impl Drop for Secret {
    fn drop(&mut self) {
        self.0.non_secure_erase();
    }
}
#[derive(Debug)]
struct ResponseCapacity;
impl std::fmt::Display for ResponseCapacity {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("signer response exceeds capacity")
    }
}
impl std::error::Error for ResponseCapacity {}
fn success_frame(value: &Value) -> Result<Vec<u8>> {
    let mut frame = serde_json::to_vec(&json!({"ok":true,"result":value}))?;
    if frame.len() >= MAX_MESSAGE {
        return Err(ResponseCapacity.into());
    }
    frame.push(b'\n');
    Ok(frame)
}
fn persist_response(journal: &mut Journal, request: &Value, prepared: Value) -> Result<Value> {
    // A recovering worker must be able to receive the complete frozen response.
    success_frame(&prepared)?;
    journal.record(request, &prepared)?;
    Ok(prepared)
}

/// Administrative provisioning helper: consume private input, emit public identity.
pub fn wallet_identity_stdin() -> Result<()> {
    ensure!(
        unsafe { libc::geteuid() } == 0,
        "wallet provisioning requires root"
    );
    disable_dumping()?;
    let mut raw = Zeroizing::new(Vec::new());
    std::io::stdin().take(4097).read_to_end(&mut raw)?;
    ensure!(raw.len() <= 4096, "wallet input too large");
    let mut value: Value = serde_json::from_slice(&raw)?;
    ensure!(
        value.as_object().is_some_and(|fields| fields.len() == 2
            && fields.contains_key("network")
            && fields.contains_key("private_key")),
        "strict private wallet document required"
    );
    ensure!(
        value["network"] == "kaspa-mainnet",
        "wallet network mismatch"
    );
    let private = Zeroizing::new(
        value["private_key"]
            .as_str()
            .context("wallet private key missing")?
            .to_owned(),
    );
    // Drop the parsed document promptly; the private field is never formatted.
    let value_private = value
        .get_mut("private_key")
        .context("wallet private key missing")?;
    if let Value::String(secret) = value_private {
        use zeroize::Zeroize;
        secret.zeroize();
    }
    let bytes = Zeroizing::new(hex::decode(private.as_str())?);
    let key = Secret(Keypair::from_seckey_slice(SECP256K1, &bytes)?);
    println!("{}", identity(&key.0));
    Ok(())
}

fn peer_uid(stream: &UnixStream) -> Result<u32> {
    let mut credentials = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut size = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let rc = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut credentials as *mut libc::ucred).cast(),
            &mut size,
        )
    };
    ensure!(
        rc == 0 && size as usize == std::mem::size_of::<libc::ucred>(),
        "peer credentials unavailable"
    );
    Ok(credentials.uid)
}

fn message(stream: &UnixStream) -> Result<Value> {
    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    stream.set_write_timeout(Some(Duration::from_secs(30)))?;
    let mut bytes = Vec::new();
    BufReader::new(stream.take((MAX_MESSAGE + 1) as u64)).read_until(b'\n', &mut bytes)?;
    ensure!(
        bytes.len() <= MAX_MESSAGE && bytes.last() == Some(&b'\n'),
        "bounded newline-terminated signer message required"
    );
    let value: Value = serde_json::from_slice(&bytes)?;
    ensure!(value.is_object(), "signer request object required");
    Ok(value)
}

struct Service {
    config: SignerConfig,
    key: Secret,
    public: Value,
    chain: Chain,
    journal: Journal,
}
impl Service {
    fn request(&mut self, uid: u32, mut request: Value) -> Result<Value> {
        let operation = text(&request["operation"])?.to_owned();
        policy::authorize(uid, self.config.worker_uid, &operation)?;
        if operation == "info" {
            return Ok(self.public.clone());
        }
        let key = text(&self.public["node_key"])?;
        policy::request(
            &self.chain,
            key,
            &operation,
            &mut request,
            self.config.max_fee_sompi,
        )?;
        if let Some(prepared) = self.journal.existing(&request)? {
            ensure!(
                crate::config::uint(&prepared["fee_sompi"])?
                    <= crate::config::uint(&request["max_fee_sompi"])?
                    && crate::config::uint(&prepared["fee_sompi"])? <= self.config.max_fee_sompi,
                "frozen signer fee exceeds requested ceiling"
            );
            success_frame(&prepared)?;
            return Ok(prepared);
        }
        let mut prepared = native::run_with_key(&request, &self.key.0).map_err(|error| {
            if error.downcast_ref::<InsufficientFunding>().is_some() {
                anyhow::Error::new(InsufficientFunding)
            } else {
                anyhow::anyhow!("transaction builder rejected request")
            }
        })?;
        policy::prepared(
            &self.chain,
            &request,
            &mut prepared,
            self.config.max_fee_sompi,
        )?;
        // A crash or lost response after this commit is recovered by exact request.
        persist_response(&mut self.journal, &request, prepared)
    }
}

fn socket(config: &SignerConfig) -> Result<UnixListener> {
    let parent = config
        .socket_path
        .parent()
        .context("socket parent missing")?;
    let metadata = fs::symlink_metadata(parent)?;
    ensure!(
        metadata.is_dir()
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.mode() & 0o022 == 0,
        "private signer-owned socket directory required"
    );
    if let Ok(metadata) = fs::symlink_metadata(&config.socket_path) {
        ensure!(
            metadata.file_type().is_socket() && metadata.uid() == unsafe { libc::geteuid() },
            "refuse to replace foreign socket"
        );
        ensure!(
            UnixStream::connect(&config.socket_path).is_err(),
            "signer is already running"
        );
        fs::remove_file(&config.socket_path)?;
    }
    let listener = UnixListener::bind(&config.socket_path)?;
    if let Some(gid) = config.socket_group {
        let path = std::ffi::CString::new(config.socket_path.as_os_str().as_encoded_bytes())?;
        ensure!(
            unsafe { libc::chown(path.as_ptr(), u32::MAX, gid) } == 0,
            "socket group assignment failed"
        );
    }
    fs::set_permissions(&config.socket_path, fs::Permissions::from_mode(0o660))?;
    Ok(listener)
}

fn disable_dumping() -> Result<()> {
    let limits = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    ensure!(
        unsafe { libc::setrlimit(libc::RLIMIT_CORE, &limits) } == 0,
        "disable signer core dumps"
    );
    ensure!(
        unsafe { libc::prctl(libc::PR_SET_DUMPABLE, 0, 0, 0, 0) } == 0,
        "disable signer dumpability"
    );
    Ok(())
}
/// Run as the dedicated signer user under systemd credential delivery.
pub fn serve(path: &Path) -> Result<()> {
    unsafe {
        libc::umask(0o077);
    }
    disable_dumping()?;
    let config: SignerConfig = serde_json::from_value(read_public_root_file(path)?)?;
    ensure!(
        config.worker_uid != 0 && config.max_fee_sompi > 0,
        "invalid signer policy"
    );
    ensure!(
        config.socket_path.is_absolute()
            && config.journal_path.is_absolute()
            && config.compiler.is_absolute()
            && config.public_wallet_path.is_absolute(),
        "absolute signer paths required"
    );
    let compiler = fs::symlink_metadata(&config.compiler)?;
    ensure!(
        compiler.is_file() && compiler.uid() == 0 && compiler.mode() & 0o022 == 0,
        "immutable root-owned compiler required"
    );
    let descriptor = read_public_root_file(&config.public_wallet_path)?;
    ensure!(
        descriptor["signer_socket"]
            == config
                .socket_path
                .to_str()
                .context("socket path UTF-8 required")?,
        "public signer socket differs"
    );
    let credential_dir = PathBuf::from(
        std::env::var_os("CREDENTIALS_DIRECTORY").context("systemd wallet credential missing")?,
    );
    ensure!(
        credential_dir.is_absolute(),
        "absolute credential directory required"
    );
    let credential = credential_dir.join("oracle-wallet");
    let key = Secret(native::load_key(&credential)?);
    let public = identity(&key.0);
    for field in ["network", "node_key", "address"] {
        ensure!(
            descriptor[field] == public[field],
            "signer credential identity differs from pinned public wallet"
        );
    }
    let journal_parent = config
        .journal_path
        .parent()
        .context("journal parent missing")?;
    let metadata = fs::symlink_metadata(journal_parent)?;
    ensure!(
        metadata.is_dir()
            && metadata.uid() == unsafe { libc::geteuid() }
            && metadata.mode() & 0o077 == 0,
        "signer-private journal directory required"
    );
    if let Ok(metadata) = fs::symlink_metadata(&config.journal_path) {
        ensure!(
            metadata.is_file()
                && metadata.uid() == unsafe { libc::geteuid() }
                && metadata.mode() & 0o077 == 0,
            "private signer journal required"
        );
    }
    let journal = Journal::open(&config.journal_path)?;
    let chain = Chain::new(
        Arc::new(DirectRpc::new(&config.rpc_server)?),
        &config.compiler,
    );
    let listener = socket(&config)?;
    let mut service = Service {
        config,
        key,
        public,
        chain,
        journal,
    };
    // Serialize signing and the independent journal to prevent conflicting releases.
    for connection in listener.incoming() {
        let mut stream = match connection {
            Ok(value) => value,
            Err(_) => continue,
        };
        let result = peer_uid(&stream).and_then(|uid| {
            ensure!(
                uid == 0 || uid == service.config.worker_uid,
                "signer peer not authorized"
            );
            service.request(uid, message(&stream)?)
        });
        let response = match result {
            Ok(value) => json!({"ok":true,"result":value}),
            Err(error) => {
                json!({"ok":false,"error":"signer request rejected","code":if error.is::<InsufficientFunding>() {"insufficient_funding"} else if error.is::<ResponseCapacity>() {"capacity"} else {"rejected"}})
            }
        };
        if let Ok(mut raw) = serde_json::to_vec(&response)
            && raw.len() < MAX_MESSAGE
        {
            raw.push(b'\n');
            let _ = stream.write_all(&raw);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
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
        let request = json!({"operation":"fifty-receipt","node_key":public["node_key"],"max_fee_sompi":"10000000","profile":"oracle-fifty-atomic/1","receipt":{"job":{"profile":"oracle-fifty-atomic/1"}}});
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
}
