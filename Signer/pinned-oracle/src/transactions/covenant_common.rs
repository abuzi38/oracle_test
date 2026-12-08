//! Shared native covenant identities. This module embeds no contract program.
use anyhow::Result;
use kaspa_consensus_core::tx::TransactionOutpoint;
use serde::{Deserialize, Serialize};
pub const TOKEN_ACTOR: &str = "kcc20_public_mint::KCC20";
pub type State = std::collections::BTreeMap<String, argent_runtime::ArtifactValue>;
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Outpoint {
    pub txid: [u8; 32],
    pub index: u32,
}
impl Outpoint {
    pub fn native(self) -> Result<TransactionOutpoint> {
        Ok(TransactionOutpoint::new(
            hex::encode(self.txid).parse()?,
            self.index,
        ))
    }
    pub fn from_native(value: TransactionOutpoint) -> Self {
        Self {
            txid: value.transaction_id.as_bytes(),
            index: value.index,
        }
    }
}
