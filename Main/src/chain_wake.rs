//! Forward one chain-change hint per idle turn. Proofs still come from RPC.
use crate::runtime::Dispatcher;
use oracle_node::chain::rpc::Rpc;
use std::{
    sync::{Arc, mpsc},
    thread,
    time::Duration,
};

pub(crate) struct ChainWake(mpsc::SyncSender<u64>);

impl ChainWake {
    pub(crate) fn new(rpc: Arc<dyn Rpc>) -> std::io::Result<Self> {
        let dispatcher = Dispatcher::current();
        let (send, receive) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name("pending-chain".into())
            .spawn(move || {
                while let Ok(observed) = receive.recv() {
                    if rpc.wait_for_chain_change(observed, Duration::from_millis(250)) {
                        dispatcher.notify();
                    }
                }
            })?;
        Ok(Self(send))
    }

    pub(crate) fn arm(&self, observed: Option<u64>) {
        if let Some(cursor) = observed {
            // A queued older cursor also covers all later events.
            let _ = self.0.try_send(cursor);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;
    use std::{sync::atomic::AtomicBool, time::Instant};
    struct Changed;
    impl Rpc for Changed {
        fn call(&self, _: &str, _: &Value) -> anyhow::Result<Value> {
            panic!("wake hints must never submit or verify")
        }
        fn wait_for_chain_change(&self, observed: u64, _: Duration) -> bool {
            observed == 7
        }
    }
    #[test]
    fn change_during_step_wakes_pending_turn() {
        let listener = ChainWake::new(Arc::new(Changed)).unwrap();
        let stop = AtomicBool::new(false);
        let before = Instant::now();
        listener.arm(Some(7));
        crate::runtime::wait_or_stop(&stop, Duration::from_millis(500));
        assert!(before.elapsed() < Duration::from_millis(200));
        let before = Instant::now();
        listener.arm(None);
        crate::runtime::wait_or_stop(&stop, Duration::from_millis(30));
        assert!(before.elapsed() >= Duration::from_millis(25));
    }
}
