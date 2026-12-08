//! Protected signer credential IO; worker modules receive no path-loading capability.
use crate::transactions::native::key_document;
use secp256k1::Keypair;
use std::{
    fs,
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
};
use zeroize::Zeroizing;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn read_key(path: &str) -> Result<Keypair> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    let meta = file.metadata()?;
    let owner = unsafe { libc::geteuid() };
    let permitted = (meta.uid() == owner || meta.uid() == 0) && meta.mode() & 0o137 == 0;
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

pub(super) fn load_key(path: &std::path::Path) -> anyhow::Result<Keypair> {
    let path = path
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("credential path must be UTF-8"))?;
    read_key(path).map_err(|_| anyhow::anyhow!("signer credential rejected"))
}
