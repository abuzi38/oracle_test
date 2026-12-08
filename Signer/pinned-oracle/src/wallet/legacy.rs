//! Legacy owner-only wallet IO. Managed descriptors never enter this path.
use crate::transactions::native::{self, key_document};
use secp256k1::{Keypair, SECP256K1};
use serde_json::{Value, json};
use std::{
    fs,
    io::{Read, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
};
use zeroize::Zeroizing;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

struct LocalKey(Keypair);
impl Drop for LocalKey {
    fn drop(&mut self) {
        self.0.non_secure_erase();
    }
}
fn wallet(path: &str) -> Result<Keypair> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    let meta = file.metadata()?;
    let owner = unsafe { libc::geteuid() };
    let permitted = meta.uid() == owner && meta.mode() & 0o077 == 0;
    if !meta.is_file() || !permitted || meta.len() > 4096 {
        return Err("wallet must be a small protected regular file".into());
    }
    let mut raw = Zeroizing::new(Vec::new());
    file.take(4097).read_to_end(&mut raw)?;
    if raw.len() > 4096 {
        return Err("wallet too large".into());
    }
    key_document::decode(&raw)
}

pub(super) fn run(r: &Value, path: &str) -> Result<Value> {
    if r["operation"] == "init" {
        let mut raw = Zeroizing::new([0u8; 32]);
        fs::File::open("/dev/urandom")?.read_exact(raw.as_mut())?;
        let k = LocalKey(Keypair::from_seckey_slice(SECP256K1, raw.as_ref())?);
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)?;
        let encoded = Zeroizing::new(hex::encode(raw.as_ref()));
        let serialized = Zeroizing::new(format!(
            r#"{{"network":"kaspa-mainnet","private_key":"{}"}}"#,
            encoded.as_str()
        ));
        f.write_all(serialized.as_bytes())?;
        f.sync_all()?;
        let parent = std::path::Path::new(path)
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(std::path::Path::new("."));
        fs::File::open(parent)?.sync_all()?;
        return native::run_with_key(&json!({"operation":"info"}), &k.0);
    }
    let k = LocalKey(wallet(path)?);
    native::run_with_key(r, &k.0)
}
