//! Request-session ownership, separate from the independent notification stream.
use anyhow::{Context, Result};
use kaspa_grpc_client::GrpcClient;
use std::{
    sync::{Arc, Mutex},
    time::Instant,
};
use tokio::runtime::Runtime;

#[derive(Default)]
pub(super) struct Sessions {
    current: Mutex<Option<Arc<Session>>>,
}

/// The cache and each in-flight call own one lease. SDK tasks own their own
/// internal Arcs, so dropping GrpcClient alone cannot close its server stream.
pub(super) struct Session {
    pub(super) client: GrpcClient,
    runtime: Arc<Runtime>,
}

impl Sessions {
    pub(super) fn acquire(
        &self,
        runtime: &Arc<Runtime>,
        server: &str,
        deadline: Instant,
    ) -> Result<Arc<Session>> {
        let mut current = self
            .current
            .lock()
            .map_err(|_| anyhow::anyhow!("RPC client lock poisoned"))?;
        // Waiting for another initializer consumes the same operation budget.
        // std::Mutex has no timed wait; do not start a fresh connection after
        // that wait has exhausted the caller's existing deadline.
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .filter(|remaining| !remaining.is_zero())
            .context("RPC connection timed out")?;
        if let Some(session) = current.as_ref() {
            return Ok(session.clone());
        }
        // Serialize initialization, not normal calls. Creating a losing SDK
        // client outside this lock would leave its background tasks running.
        let client = runtime.block_on(async {
            tokio::time::timeout(remaining, GrpcClient::connect(format!("grpc://{server}")))
                .await
                .context("RPC connection timed out")?
                .map_err(anyhow::Error::from)
        })?;
        let session = Arc::new(Session {
            client,
            runtime: runtime.clone(),
        });
        *current = Some(session.clone());
        Ok(session)
    }

    pub(super) fn retire(&self, session: &Arc<Session>) -> Result<()> {
        let retired = {
            let mut current = self
                .current
                .lock()
                .map_err(|_| anyhow::anyhow!("RPC client lock poisoned"))?;
            // An old delayed failure must never remove its replacement.
            if current
                .as_ref()
                .is_some_and(|active| Arc::ptr_eq(active, session))
            {
                current.take()
            } else {
                None
            }
        };
        // Cleanup happens outside the cache lock and only after the final call
        // releases its lease. It cannot interrupt another in-flight submission.
        drop(retired);
        Ok(())
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // Session leases never enter runtime tasks. Their final owner is the
        // synchronous caller or DirectRpc cache, so cleanup can await the SDK's
        // complete shutdown here. Do not cancel disconnect halfway through.
        if let Err(error) = self.runtime.block_on(self.client.disconnect()) {
            eprintln!("RPC session disconnect failed: {error}");
        }
    }
}
