//! In-process pinned transaction builder, key isolation, and public wallet projections.
mod legacy;
pub(crate) use crate::transactions::native;
pub mod operator;
pub mod operator_runtime;
pub mod receipts;
pub mod stake;
pub mod stake_v5;
pub mod state;
pub use crate::delivery::operator as submission;
pub mod token_index;
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    os::{
        fd::AsRawFd,
        unix::{
            fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
            net::UnixStream,
        },
    },
    time::Duration,
};
use zeroize::Zeroizing;
/// Funding may be extended before persistence only for this explicit builder result.
#[derive(Debug)]
pub struct InsufficientFunding;
impl std::fmt::Display for InsufficientFunding {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("insufficient KAS for covenant carriers and fee")
    }
}
impl std::error::Error for InsufficientFunding {}
/// Public fee quote for an explicit spending-policy rejection; contains no secrets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FeeCeilingExceeded {
    pub required: u64,
    pub ceiling: u64,
}
impl std::fmt::Display for FeeCeilingExceeded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "measured fee requires {} sompi, exceeding the configured ceiling of {} sompi; review max_fee_sompi in both worker and signer configuration",
            self.required, self.ceiling
        )
    }
}
impl std::error::Error for FeeCeilingExceeded {}
/// Recompute relay requirements from a transaction and its public input proofs.
/// This neither reads private keys nor establishes that the inputs remain live.
pub fn prepared_fee_requirements(prepared: &Value, relay_rate_milli: u64) -> Result<Value> {
    native::prepared_fee_requirements(prepared, relay_rate_milli)
        .map_err(|error| anyhow::anyhow!("public fee validation failed: {error}"))
}
const IPC_LIMIT: usize = 4 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PublicWallet {
    network: String,
    node_key: String,
    address: String,
    signer_socket: PathBuf,
}

impl PublicWallet {
    fn identity(&self) -> Result<Value> {
        ensure!(self.network == "kaspa-mainnet", "wallet network mismatch");
        crate::config::hex32(&json!(self.node_key))?;
        let public = hex::decode(&self.node_key)?;
        secp256k1::XOnlyPublicKey::from_slice(&public)?;
        let address = kaspa_addresses::Address::new(
            kaspa_addresses::Prefix::Mainnet,
            kaspa_addresses::Version::PubKey,
            &public,
        )
        .to_string();
        ensure!(self.address == address, "public wallet identity mismatch");
        ensure!(
            self.signer_socket.is_absolute(),
            "absolute signer socket required"
        );
        ensure!(
            self.signer_socket.as_os_str().as_encoded_bytes().len() < 108,
            "signer socket path too long"
        );
        Ok(json!({"network":self.network,"node_key":self.node_key,"address":self.address}))
    }
}

#[derive(Clone)]
pub struct Wallet {
    pub path: PathBuf,
}
impl Wallet {
    pub fn new(path: &Path) -> Self {
        Self { path: path.into() }
    }
    fn public_descriptor(&self) -> Result<Option<PublicWallet>> {
        let file = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&self.path)?;
        let metadata = file.metadata()?;
        ensure!(
            metadata.is_file() && metadata.len() <= 4096,
            "invalid wallet descriptor"
        );
        let mut data = Zeroizing::new(Vec::new());
        file.take(4097).read_to_end(&mut data)?;
        ensure!(data.len() <= 4096, "wallet descriptor exceeds limit");
        #[derive(Deserialize)]
        struct Kind {
            signer_socket: Option<String>,
        }
        let kind: Kind = serde_json::from_slice(&data).context("invalid wallet descriptor")?;
        if kind.signer_socket.is_none() {
            return Ok(None);
        }
        ensure!(
            (metadata.uid() == 0 || metadata.uid() == operator_runtime::filesystem_uid())
                && metadata.mode() & 0o022 == 0,
            "public wallet descriptor must have a trusted owner and deny shared writes"
        );
        let descriptor: PublicWallet =
            serde_json::from_slice(&data).context("invalid public wallet descriptor")?;
        descriptor.identity()?;
        Ok(Some(descriptor))
    }
    fn signer_call(descriptor: &PublicWallet, request: &Value) -> Result<Value> {
        let metadata = fs::symlink_metadata(&descriptor.signer_socket)?;
        ensure!(metadata.file_type().is_socket(), "signer socket required");
        let parent = descriptor
            .signer_socket
            .parent()
            .context("signer socket parent missing")?;
        let directory = fs::symlink_metadata(parent)?;
        ensure!(
            directory.is_dir()
                && !directory.file_type().is_symlink()
                && (directory.uid() == 0 || directory.uid() == metadata.uid())
                && directory.mode() & 0o022 == 0,
            "signer socket directory is not protected"
        );
        let mut stream =
            UnixStream::connect(&descriptor.signer_socket).context("signer unavailable")?;
        let mut peer: libc::ucred = unsafe { std::mem::zeroed() };
        let mut length = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        let status = unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&mut peer as *mut libc::ucred).cast(),
                &mut length,
            )
        };
        ensure!(
            status == 0
                && length as usize == std::mem::size_of::<libc::ucred>()
                && peer.uid == metadata.uid(),
            "signer peer identity mismatch"
        );
        stream.set_read_timeout(Some(Duration::from_secs(30)))?;
        stream.set_write_timeout(Some(Duration::from_secs(30)))?;
        let mut bytes = serde_json::to_vec(request)?;
        ensure!(bytes.len() <= IPC_LIMIT, "wallet request exceeds limit");
        bytes.push(b'\n');
        stream.write_all(&bytes)?;
        let mut response = Vec::new();
        BufReader::new(stream)
            .take((IPC_LIMIT + 2) as u64)
            .read_until(b'\n', &mut response)?;
        ensure!(
            response.last() == Some(&b'\n') && response.len() <= IPC_LIMIT + 1,
            "invalid signer response length"
        );
        let envelope = crate::protocol::loads(&response).context("invalid signer response")?;
        if envelope["ok"] == false {
            if envelope["code"] == "insufficient_funding" {
                return Err(anyhow::Error::new(InsufficientFunding));
            }
            if envelope["code"] == "fee_ceiling_exceeded" {
                let required = crate::config::uint(&envelope["required_fee_sompi"])?;
                let ceiling = crate::config::uint(&envelope["max_fee_sompi"])?;
                ensure!(
                    required > ceiling && ceiling > 0,
                    "invalid signer fee rejection"
                );
                return Err(FeeCeilingExceeded { required, ceiling }.into());
            }
            anyhow::bail!("signer request rejected");
        }
        ensure!(
            envelope["ok"] == true && envelope.get("result").is_some(),
            "invalid signer response"
        );
        Ok(envelope["result"].clone())
    }
    pub fn call(&self, operation: &str, values: Value) -> Result<Value> {
        ensure!(
            matches!(
                operation,
                "info"
                    | "send-kas"
                    | "send-token"
                    | "stake-v5-register"
                    | "stake-v5-topup"
                    | "stake-v5-withdraw-partial"
                    | "stake-v5-withdraw"
                    | "stake-v5-reclaim"
                    | "fifty-activate"
                    | "fifty-receipt"
                    | "fifty-admit"
            ),
            "unsupported wallet operation"
        );
        ensure!(values.is_object(), "wallet request object required");
        let mut request = values;
        request["operation"] = operation.into();
        ensure!(
            serde_json::to_vec(&request)?.len() <= IPC_LIMIT,
            "wallet request exceeds limit"
        );
        if let Some(descriptor) = self.public_descriptor()? {
            if operation == "info" {
                return descriptor.identity();
            }
            ensure!(
                operation != "init" && operation != "sign-digest",
                "operation unavailable for managed wallet"
            );
            return Self::signer_call(&descriptor, &request);
        }
        let result = legacy::run(
            &request,
            self.path.to_str().context("wallet path is not UTF-8")?,
        )
        .map_err(|error| {
            if error.downcast_ref::<InsufficientFunding>().is_some() {
                anyhow::Error::new(InsufficientFunding)
            } else if let Some(quote) = error.downcast_ref::<FeeCeilingExceeded>() {
                anyhow::Error::new(*quote)
            } else {
                anyhow::anyhow!("wallet request rejected")
            }
        })?;
        ensure!(
            serde_json::to_vec(&result)?.len() <= IPC_LIMIT,
            "wallet response exceeds limit"
        );
        Ok(result)
    }
    /// Managed deployments never fall back to loading a restored plaintext key.
    pub fn require_managed(&self) -> Result<()> {
        ensure!(
            self.public_descriptor()?.is_some(),
            "managed wallet requires a public signer descriptor; use the protected migration helper for legacy wallets"
        );
        Ok(())
    }
    pub fn info(&self) -> Result<Value> {
        self.call("info", json!({}))
    }
    pub fn init(&self) -> Result<Value> {
        if let Some(p) = self.path.parent() {
            fs::create_dir_all(p)?;
        }
        ensure!(
            !self.path.exists(),
            "wallet already exists; initialization never replaces keys"
        );
        let result = legacy::run(
            &json!({"operation":"init"}),
            self.path.to_str().context("wallet path is not UTF-8")?,
        )
        .map_err(|_| anyhow::anyhow!("wallet initialization failed"))?;
        Ok(result)
    }
}
