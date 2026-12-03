//! Coalesced wake hints; accepted-chain RPC remains the sole source of truth.
use kaspa_grpc_client::GrpcClient;
use kaspa_notify::scope::{Scope, VirtualChainChangedScope};
use kaspa_rpc_core::{Notification, api::rpc::RpcApi, notify::mode::NotificationMode};
use std::sync::{
    Arc, Condvar, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

#[derive(Default)]
pub(super) struct Events {
    started: AtomicBool,
    generation: Mutex<u64>,
    changed: Condvar,
}
impl Events {
    pub(super) fn start(self: &Arc<Self>, runtime: &tokio::runtime::Runtime, server: &str) {
        if self.started.swap(true, Ordering::AcqRel) {
            return;
        }
        let state = self.clone();
        let server = server.to_owned();
        runtime.spawn(async move { run(server, state).await });
    }
    pub(super) fn cursor(&self) -> u64 {
        *self.generation.lock().unwrap_or_else(|p| p.into_inner())
    }
    fn wake(&self) {
        let mut generation = self.generation.lock().unwrap_or_else(|p| p.into_inner());
        *generation = generation.wrapping_add(1);
        self.changed.notify_all();
    }
    pub(super) fn wait(&self, observed: u64, timeout: Duration) -> bool {
        let generation = self.generation.lock().unwrap_or_else(|p| p.into_inner());
        let (generation, _) = self
            .changed
            .wait_timeout_while(generation, timeout, |current| *current == observed)
            .unwrap_or_else(|p| p.into_inner());
        *generation != observed
    }
    fn notification(&self, notification: &Notification) {
        if let Notification::VirtualChainChanged(change) = notification
            && (!change.removed_chain_block_hashes.is_empty()
                || !change.added_chain_block_hashes.is_empty()
                || !change.accepted_transaction_ids.is_empty())
        {
            self.wake();
        }
    }
}
async fn run(server: String, events: Arc<Events>) {
    loop {
        // This independent stream cannot serialize or replay transaction sends.
        let connection = tokio::time::timeout(
            Duration::from_secs(5),
            GrpcClient::connect_with_args(
                NotificationMode::Direct,
                format!("grpc://{server}"),
                None,
                true,
                None,
                false,
                None,
                Default::default(),
            ),
        )
        .await;
        if let Ok(Ok(client)) = connection {
            let receiver = client.notification_channel_receiver();
            let scope = Scope::VirtualChainChanged(VirtualChainChangedScope::new(false));
            let subscribed = tokio::time::timeout(
                Duration::from_secs(5),
                client.start_notify(GrpcClient::DIRECT_MODE_LISTENER_ID, scope),
            )
            .await;
            if matches!(subscribed, Ok(Ok(()))) {
                // Rescan after subscription establishment; an event could have
                // happened between the previous scan and this new stream.
                events.wake();
                let mut connected = client.is_connected();
                loop {
                    match tokio::time::timeout(Duration::from_secs(1), receiver.recv()).await {
                        Ok(Ok(notification)) => events.notification(&notification),
                        Ok(Err(_)) => break,
                        Err(_) => {}
                    }
                    let current = client.is_connected();
                    if current != connected {
                        events.wake();
                        connected = current;
                    }
                }
            }
            // Unsupported subscriptions and closed streams fall back to the
            // normal scan timer. The SDK restores subscriptions on reconnect.
            // Finish cleanup before creating another client. Cancelling this SDK
            // future halfway through could orphan its remaining monitor tasks.
            // This background task may wait; the main loop retains its timer.
            let _ = client.disconnect().await;
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_virtual_chain_notifications_request_a_rescan() {
        let events = Events::default();
        let before = events.cursor();
        events.notification(&Notification::VirtualDaaScoreChanged(
            kaspa_rpc_core::VirtualDaaScoreChangedNotification {
                virtual_daa_score: 42,
            },
        ));
        assert_eq!(before, events.cursor());
        events.notification(&Notification::VirtualChainChanged(
            kaspa_rpc_core::VirtualChainChangedNotification {
                removed_chain_block_hashes: Arc::new(vec![]),
                added_chain_block_hashes: Arc::new(vec![]),
                accepted_transaction_ids: Arc::new(vec![]),
            },
        ));
        assert!(!events.wait(before, Duration::ZERO));
        for removed in [false, true] {
            let before = events.cursor();
            let hash = format!("{:064x}", 1).parse().unwrap();
            events.notification(&Notification::VirtualChainChanged(
                kaspa_rpc_core::VirtualChainChangedNotification {
                    removed_chain_block_hashes: Arc::new(if removed { vec![hash] } else { vec![] }),
                    added_chain_block_hashes: Arc::new(if removed { vec![] } else { vec![hash] }),
                    accepted_transaction_ids: Arc::new(vec![]),
                },
            ));
            assert!(events.wait(before, Duration::ZERO));
        }
    }
    #[test]
    fn event_between_scan_and_wait_is_not_lost() {
        let events = Events::default();
        let before = events.cursor();
        events.wake();
        assert!(events.wait(before, Duration::ZERO));
        assert!(!events.wait(events.cursor(), Duration::from_millis(1)));
    }
    #[test]
    fn burst_is_coalesced_without_an_unbounded_event_queue() {
        let events = Events::default();
        let before = events.cursor();
        for _ in 0..10000 {
            events.wake();
        }
        assert!(events.wait(before, Duration::ZERO));
        assert!(!events.wait(events.cursor(), Duration::ZERO));
    }
    #[test]
    fn all_waiters_are_woken_and_timeout_is_bounded() {
        let events = Arc::new(Events::default());
        let before = events.cursor();
        let handles: Vec<_> = (0..3)
            .map(|_| {
                let events = events.clone();
                std::thread::spawn(move || events.wait(before, Duration::from_secs(1)))
            })
            .collect();
        events.wake();
        for handle in handles {
            assert!(handle.join().unwrap());
        }
    }
}
