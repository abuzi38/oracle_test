//! Borrowed delivery capabilities; signing authority remains in the isolated signer.
mod outbox;
mod retry;
use crate::{
    jobs::readiness, kaspa::Chain, sources::http::Cancellation, storage::Store, wallet::Wallet,
};
use anyhow::Result;
use std::sync::atomic::AtomicBool;

/// Public identity and already validated operator delivery limits only.
pub(crate) struct DeliveryPolicy<'a> {
    pub(crate) node_key: &'a str,
    pub(crate) max_fee_sompi: u64,
    pub(crate) poll_seconds: u64,
}

/// This context owns no thread, mutable scheduler, key or protected journal.
pub(crate) struct DeliveryContext<'a> {
    store: &'a Store,
    chain: &'a Chain,
    wallet: &'a Wallet,
    policy: DeliveryPolicy<'a>,
    token: &'a Cancellation,
    chain_healthy: &'a AtomicBool,
}
impl<'a> DeliveryContext<'a> {
    pub(crate) fn new(
        store: &'a Store,
        chain: &'a Chain,
        wallet: &'a Wallet,
        policy: DeliveryPolicy<'a>,
        token: &'a Cancellation,
        chain_healthy: &'a AtomicBool,
    ) -> Self {
        Self {
            store,
            chain,
            wallet,
            policy,
            token,
            chain_healthy,
        }
    }
    fn ensure_job_active(&self, id: &str) -> Result<()> {
        readiness::ensure_job_active(self.store, self.token, self.chain_healthy, id)
    }
}
