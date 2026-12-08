//! Runtime equivalents of Argent standard-library functions.
//!
//! These helpers let off-chain code reproduce values calculated by contracts.

/// Rust implementations of functions in Argent `std::core`.
pub mod core {
    use blake2b_simd::{KEYBYTES, Params as Blake2bParams};
    use kaspa_consensus_core::{Hash, tx::TransactionOutpoint};
    use thiserror::Error;

    /// Returns the canonical Silverscript template hash.
    ///
    /// This re-export keeps standard-library-compatible helpers in one
    /// Argent runtime namespace. The implementation remains in
    /// `silverscript-abi`, which owns the template encoding.
    pub use silverscript_abi::template_hash;

    /// An invalid domain passed to [`invocation_uid`].
    #[derive(Debug, Clone, PartialEq, Eq, Error)]
    pub enum InvocationUidError {
        #[error("invocation UID domain must not be empty")]
        EmptyDomain,
        #[error("invocation UID domain contains {length} bytes; the maximum is {KEYBYTES}")]
        DomainTooLong { length: usize },
    }

    /// Returns the UID derived by Argent `std::core::invocation_uid`.
    ///
    /// The outpoint identifies the active actor invocation. The domain must
    /// contain between 1 and 64 bytes.
    pub fn invocation_uid(
        outpoint: &TransactionOutpoint,
        domain: &[u8],
    ) -> Result<Hash, InvocationUidError> {
        if domain.is_empty() {
            return Err(InvocationUidError::EmptyDomain);
        }
        if domain.len() > KEYBYTES {
            return Err(InvocationUidError::DomainTooLong {
                length: domain.len(),
            });
        }

        let mut bytes = Vec::with_capacity(36);
        bytes.extend_from_slice(outpoint.transaction_id.as_bytes().as_slice());
        bytes.extend_from_slice(&outpoint.index.to_le_bytes());
        Ok(Hash::from_slice(
            Blake2bParams::new()
                .hash_length(32)
                .key(domain)
                .hash(&bytes)
                .as_bytes(),
        ))
    }

}
