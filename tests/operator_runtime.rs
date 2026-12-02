//! Root-only integration proof is run in an isolated Docker container; no real wallet.
use anyhow::{Result, ensure};
use oracle_node::{
    chain::{Chain, rpc::Rpc},
    config::Config,
    logging,
    storage::Store,
    wallet::{
        Wallet,
        operator_runtime::{OperatorFilesystem, filesystem_uid},
        stake,
    },
};
use secp256k1::{Keypair, SECP256K1};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::{
        fd::AsRawFd,
        unix::{
            fs::{MetadataExt, PermissionsExt},
            net::UnixListener,
            process::CommandExt,
        },
    },
    path::Path,
    sync::Arc,
    thread,
};
const UID: u32 = 996;
const GID: u32 = 996;
fn own(path: &Path, uid: u32, gid: u32, mode: u32) -> Result<()> {
    let p = std::ffi::CString::new(path.as_os_str().as_encoded_bytes())?;
    ensure!(
        unsafe { libc::chown(p.as_ptr(), uid, gid) } == 0,
        "fixture chown"
    );
    fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    Ok(())
}
struct Offline;
impl Rpc for Offline {
    fn call(&self, _method: &str, _request: &Value) -> Result<Value> {
        anyhow::bail!("intentional fixture offline")
    }
}
fn check_files(config: &Config) -> Result<()> {
    for path in [
        config.wallet.clone(),
        config.database.clone(),
        config.log_file.clone().unwrap(),
        config.wallet.with_extension("json.stake.lock"),
    ] {
        let metadata = fs::symlink_metadata(path)?;
        ensure!(
            metadata.uid() == UID && metadata.gid() == GID && metadata.mode() & 0o077 == 0,
            "worker ownership changed"
        );
    }
    Ok(())
}
fn exercise(config: &Config) -> Result<()> {
    logging::init(config.log_file.as_deref())?;
    logging::event("synthetic_operator_probe");
    let store = Store::open(&config.database, None)?;
    let chain = Chain::new(Arc::new(Offline), Path::new("/unused"));
    let error = stake::deposit(
        &chain,
        &store,
        &Wallet::new(&config.wallet),
        config,
        700_000_000_000,
    )
    .unwrap_err();
    ensure!(
        error.to_string().contains("intentional fixture offline"),
        "stake lock or owner preflight failed: {error}"
    );
    for suffix in ["-wal", "-shm"] {
        let mut path = config.database.as_os_str().to_os_string();
        path.push(suffix);
        let metadata = fs::symlink_metadata(Path::new(&path))?;
        ensure!(
            metadata.uid() == UID && metadata.gid() == GID && metadata.mode() & 0o077 == 0,
            "SQLite sidecar ownership changed"
        );
    }
    check_files(config)?;
    drop(store);
    Ok(())
}
#[test]
fn worker_followup() -> Result<()> {
    let Some(path) = std::env::var_os("ORACLE_OPERATOR_WORKER_FIXTURE") else {
        return Ok(());
    };
    ensure!(unsafe { libc::geteuid() } == UID, "fixture worker uid");
    let config = Config::load(Path::new(&path))?;
    Wallet::new(&config.wallet).require_managed()?;
    exercise(&config)
}
#[test]
fn root_operator_preserves_worker_files_and_root_signer_peer() -> Result<()> {
    if unsafe { libc::geteuid() } != 0 {
        eprintln!("Root integration proof requires the isolated privileged test container.");
        return Ok(());
    }
    let root = tempfile::Builder::new()
        .prefix("oracle-operator-runtime-test.")
        .tempdir()?;
    own(root.path(), 0, 0, 0o755)?;
    let config_dir = root.path().join("config");
    fs::create_dir(&config_dir)?;
    own(&config_dir, 0, GID, 0o750)?;
    let state = root.path().join("state");
    fs::create_dir(&state)?;
    own(&state, UID, GID, 0o700)?;
    let socket = root.path().join("sign.sock");
    let listener = UnixListener::bind(&socket)?;
    own(&socket, 0, GID, 0o660)?;
    let key = Keypair::from_seckey_slice(SECP256K1, &[1; 32])?;
    let public = key.x_only_public_key().0.serialize();
    let wallet = state.join("wallet.json");
    fs::write(
        &wallet,
        serde_json::to_vec(
            &json!({"network":"kaspa-mainnet","node_key":hex::encode(public),"address":kaspa_addresses::Address::new(kaspa_addresses::Prefix::Mainnet,kaspa_addresses::Version::PubKey,&public).to_string(),"signer_socket":socket}),
        )?,
    )?;
    own(&wallet, UID, GID, 0o600)?;
    let credentials = state.join("credentials.json");
    fs::write(&credentials, b"{}")?;
    own(&credentials, UID, GID, 0o600)?;
    let config_path = config_dir.join("config.json");
    let database = state.join("jobs.sqlite3");
    fs::write(
        &config_path,
        serde_json::to_vec(
            &json!({"network":"kaspa-mainnet","wallet":wallet,"database":database,"compiler":"/unused","log_file":state.join("rust-node.log"),"credentials_file":credentials}),
        )?,
    )?;
    own(&config_path, 0, GID, 0o640)?;
    let policy = config_dir.join("signer.json");
    fs::write(&policy, serde_json::to_vec(&json!({"worker_uid":UID}))?)?;
    own(&policy, 0, 994, 0o640)?;
    ensure!(
        OperatorFilesystem::enter(&config_path, true).is_err(),
        "root daemon accepted"
    );
    let server = thread::spawn(move || -> Result<()> {
        let (mut stream, _) = listener.accept()?;
        let mut peer: libc::ucred = unsafe { std::mem::zeroed() };
        let mut size = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        ensure!(
            unsafe {
                libc::getsockopt(
                    stream.as_raw_fd(),
                    libc::SOL_SOCKET,
                    libc::SO_PEERCRED,
                    (&mut peer as *mut libc::ucred).cast(),
                    &mut size,
                )
            } == 0
                && peer.uid == 0,
            "root signer authorization lost"
        );
        let mut line = Vec::new();
        BufReader::new(stream.try_clone()?).read_until(b'\n', &mut line)?;
        ensure!(
            serde_json::from_slice::<Value>(&line)?["operation"] == "stake-v5-withdraw",
            "wrong fixture operation"
        );
        stream.write_all(b"{\"ok\":true,\"result\":{\"root_peer\":true}}\n")?;
        Ok(())
    });
    {
        let _scope = OperatorFilesystem::enter(&config_path, false)?.unwrap();
        ensure!(
            unsafe { libc::geteuid() } == 0 && filesystem_uid() == UID,
            "root socket / worker filesystem identities not separated"
        );
        let config = Config::load(&config_path)?;
        Wallet::new(&config.wallet).require_managed()?;
        ensure!(
            Wallet::new(&config.wallet).call("stake-v5-withdraw", json!({"synthetic":true}))?["root_peer"]
                == true,
            "root peer not accepted"
        );
        exercise(&config)?;
    }
    server.join().unwrap()?;
    ensure!(filesystem_uid() == 0, "filesystem identity not restored");
    let result = std::process::Command::new(std::env::current_exe()?)
        .args(["--exact", "worker_followup", "--nocapture"])
        .env("ORACLE_OPERATOR_WORKER_FIXTURE", &config_path)
        .uid(UID)
        .gid(GID)
        .output()?;
    ensure!(
        result.status.success(),
        "worker could not continue: {}{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    {
        let _scope = OperatorFilesystem::enter(&config_path, false)?.unwrap();
        let config = Config::load(&config_path)?;
        check_files(&config)?;
    }
    let original_policy = config_dir.join("signer-original.json");
    fs::rename(&policy, &original_policy)?;
    std::os::unix::fs::symlink(&original_policy, &policy)?;
    ensure!(
        OperatorFilesystem::enter(&config_path, false).is_err(),
        "symlink signer policy accepted"
    );
    fs::remove_file(&policy)?;
    fs::rename(&original_policy, &policy)?;
    fs::rename(&database, state.join("original.sqlite3"))?;
    let victim = root.path().join("protected-victim");
    fs::write(&victim, b"unchanged")?;
    std::os::unix::fs::symlink(&victim, &database)?;
    ensure!(
        OperatorFilesystem::enter(&config_path, false).is_err(),
        "symlink database accepted"
    );
    ensure!(
        fs::read(&victim)? == b"unchanged",
        "unrelated file modified"
    );
    Ok(())
}
