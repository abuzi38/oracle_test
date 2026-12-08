//! Protected loading of the pinned Oracle wallet identity.
use anyhow::{Context, Result, bail, ensure};
use kaspa_addresses::{Address, Prefix, Version};
use secp256k1::{Keypair, SECP256K1};
use serde::Deserialize;
use std::{
    fs,
    io::Read,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::Path,
};
use zeroize::Zeroizing;

pub struct Wallet {
    keypair: Keypair,
    public_key: [u8; 32],
    address: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WalletDocument {
    network: String,
    #[serde(deserialize_with = "secret_text")]
    private_key: Zeroizing<String>,
}

fn secret_text<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Zeroizing<String>, D::Error> {
    <String as Deserialize>::deserialize(deserializer).map(Zeroizing::new)
}

impl Wallet {
    /// Reads the existing protected credential; never creates or replaces a key.
    pub fn load(path: &Path, expected_public_key_hex: &str) -> Result<Self> {
        ensure!(
            expected_public_key_hex.len() == 64,
            "expected wallet identity must be 32 bytes"
        );
        let expected = hex::decode(expected_public_key_hex)
            .context("expected wallet identity is invalid hex")?;
        let file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)
            .context("wallet credential could not be opened")?;
        let metadata = file.metadata()?;
        let effective_uid = unsafe { libc::geteuid() };
        ensure!(
            metadata.is_file()
                && (metadata.uid() == effective_uid || metadata.uid() == 0)
                && metadata.mode() & 0o177 == 0
                && metadata.len() <= 4096,
            "wallet credential must be a protected regular file"
        );
        let mut raw = Zeroizing::new(Vec::new());
        file.take(4097).read_to_end(&mut raw)?;
        ensure!(raw.len() <= 4096, "wallet credential exceeds size limit");
        Self::from_document(&raw, Some(expected.as_slice()))
    }

    /// Validate an offline credential document without a stored identity pin.
    /// This is used only by the root provisioning utility before the pin exists.
    pub fn inspect(raw: &[u8]) -> Result<Self> {
        ensure!(raw.len() <= 4096, "wallet credential exceeds size limit");
        Self::from_document(raw, None)
    }

    fn from_document(raw: &[u8], expected: Option<&[u8]>) -> Result<Self> {
        let document: WalletDocument =
            serde_json::from_slice(raw).context("wallet credential is invalid")?;
        ensure!(
            document.network == "kaspa-mainnet",
            "wallet network mismatch"
        );
        ensure!(
            document.private_key.len() == 64
                && document.private_key.bytes().all(|b| b.is_ascii_hexdigit()),
            "wallet private key encoding is invalid"
        );
        let private = Zeroizing::new(hex::decode(document.private_key.as_str())?);
        let keypair = Keypair::from_seckey_slice(SECP256K1, &private)
            .context("wallet private key is invalid")?;
        let public_key = keypair.x_only_public_key().0.serialize();
        if let Some(expected) = expected {
            if expected != public_key {
                bail!("wallet identity differs from pinned public key");
            }
        }
        let address = Address::new(Prefix::Mainnet, Version::PubKey, &public_key).to_string();
        Ok(Self {
            keypair,
            public_key,
            address,
        })
    }

    pub fn public_key_hex(&self) -> String {
        hex::encode(self.public_key)
    }
    pub fn address(&self) -> &str {
        &self.address
    }
    pub(crate) fn keypair(&self) -> &Keypair {
        &self.keypair
    }
}
