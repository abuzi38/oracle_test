//! Scheduler delegates expose only borrowed, canonical delivery capabilities.
use super::Executor;
use crate::delivery::{DeliveryContext, DeliveryPolicy};
use anyhow::Result;
use serde_json::Value;

impl Executor {
    pub(in crate::jobs::daemon::fifty) fn retry_pending(&mut self, row: &Value) -> Result<bool> {
        let context = DeliveryContext::new(
            &self.store,
            &self.chain,
            &self.wallet,
            DeliveryPolicy {
                node_key: &self.identity.node_key,
                max_fee_sompi: self.config.max_fee_sompi,
                poll_seconds: self.config.poll_seconds,
            },
            &self.token,
            &self.chain_healthy,
        );
        context.retry_pending_observed(row, &mut self.cooldown, &self.diagnostics)
    }
    pub(in crate::jobs::daemon::fifty) fn prepare_fifty_retry(&self, row: &Value) -> Result<Value> {
        let context = DeliveryContext::new(
            &self.store,
            &self.chain,
            &self.wallet,
            DeliveryPolicy {
                node_key: &self.identity.node_key,
                max_fee_sompi: self.config.max_fee_sompi,
                poll_seconds: self.config.poll_seconds,
            },
            &self.token,
            &self.chain_healthy,
        );
        context.prepare_fifty_retry_observed(row, &self.diagnostics)
    }
}
