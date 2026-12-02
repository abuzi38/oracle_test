//! Stable network domain used by the current pinned covenants.
use sha2::{Digest, Sha256};
pub fn network_id(network: &str) -> [u8; 32] {
    let mut data = b"ORAKEL-NETWORK\0v1\0".to_vec();
    data.extend_from_slice(network.as_bytes());
    Sha256::digest(data).into()
}
