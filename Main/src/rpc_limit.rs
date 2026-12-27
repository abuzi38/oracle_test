//! Shared bound for concurrent requests to the Kaspa RPC client.
use anyhow::{Result, ensure};
use oracle_node::chain::rpc::Rpc;
use serde_json::Value;
use std::{
    sync::{Arc, Condvar, Mutex},
    time::Duration,
};

pub struct LimitedRpc {
    inner: Arc<dyn Rpc>,
    budget: Arc<Budget>,
}

struct Budget {
    limit: usize,
    active: Mutex<usize>,
    available: Condvar,
}

impl LimitedRpc {
    pub fn new(inner: Arc<dyn Rpc>, limit: usize) -> Result<Self> {
        ensure!((1..=32).contains(&limit), "invalid RPC concurrency limit");
        Ok(Self {
            inner,
            budget: Arc::new(Budget {
                limit,
                active: Mutex::new(0),
                available: Condvar::new(),
            }),
        })
    }

    pub(crate) fn preview(&self) -> Arc<dyn Rpc> {
        Arc::new(PreviewRpc(self.sibling(self.inner.clone())))
    }

    pub(crate) fn sibling(&self, inner: Arc<dyn Rpc>) -> Self {
        Self {
            inner,
            budget: Arc::clone(&self.budget),
        }
    }
}
// Optional work must never queue for the last available live RPC permit.
struct PreviewRpc(LimitedRpc);
impl Rpc for PreviewRpc {
    fn call(&self, method: &str, request: &Value) -> Result<Value> {
        let budget = &self.0.budget;
        let mut active = budget
            .active
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        ensure!(*active + 1 < budget.limit, "no spare preview capacity");
        *active += 1;
        let _permit = Permit { owner: budget };
        drop(active);
        self.0.inner.call(method, request)
    }
}

impl Budget {
    fn acquire(&self) -> Permit<'_> {
        let mut active = self
            .active
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        while *active >= self.limit {
            active = self
                .available
                .wait(active)
                .unwrap_or_else(|error| error.into_inner());
        }
        *active += 1;
        Permit { owner: self }
    }
}

struct Permit<'a> {
    owner: &'a Budget,
}
impl Drop for Permit<'_> {
    fn drop(&mut self) {
        let mut active = self
            .owner
            .active
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        *active -= 1;
        self.owner.available.notify_one();
    }
}

impl Rpc for LimitedRpc {
    fn call(&self, method: &str, request: &Value) -> Result<Value> {
        let _permit = self.budget.acquire();
        self.inner.call(method, request)
    }
    fn chain_event_cursor(&self) -> Option<u64> {
        self.inner.chain_event_cursor()
    }
    fn wait_for_chain_change(&self, observed: u64, timeout: Duration) -> bool {
        self.inner.wait_for_chain_change(observed, timeout)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::{
            Barrier,
            atomic::{AtomicUsize, Ordering},
        },
        thread,
    };

    struct Fake {
        active: AtomicUsize,
        peak: AtomicUsize,
    }
    impl Rpc for Fake {
        fn call(&self, method: &str, _: &Value) -> Result<Value> {
            let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
            self.peak.fetch_max(active, Ordering::SeqCst);
            thread::sleep(Duration::from_millis(5));
            self.active.fetch_sub(1, Ordering::SeqCst);
            if method == "error" {
                anyhow::bail!("expected error");
            }
            Ok(Value::Null)
        }
        fn chain_event_cursor(&self) -> Option<u64> {
            Some(12)
        }
        fn wait_for_chain_change(&self, observed: u64, _: Duration) -> bool {
            observed == 12
        }
    }

    #[test]
    fn optional_preview_leaves_a_slot_for_live_proofs() {
        let fake = Arc::new(Fake {
            active: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
        });
        let rpc = LimitedRpc::new(fake.clone(), 2).unwrap();
        let preview = rpc.preview();
        let held = rpc.budget.acquire();
        assert!(preview.call("ok", &Value::Null).is_err());
        assert_eq!(fake.peak.load(Ordering::SeqCst), 0);
        assert!(rpc.call("ok", &Value::Null).is_ok());
        drop(held);
        assert!(preview.call("ok", &Value::Null).is_ok());
    }

    #[test]
    fn bounds_calls_and_releases_slots_after_error() {
        let fake = Arc::new(Fake {
            active: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
        });
        let rpc = Arc::new(LimitedRpc::new(fake.clone(), 3).unwrap());
        let audit = Arc::new(rpc.sibling(fake.clone()));
        let barrier = Arc::new(Barrier::new(13));
        let threads: Vec<_> = (0..12)
            .map(|i| {
                let rpc = Arc::clone(if i % 2 == 0 { &rpc } else { &audit });
                let barrier = Arc::clone(&barrier);
                thread::spawn(move || {
                    barrier.wait();
                    let result = rpc.call(if i % 2 == 0 { "error" } else { "ok" }, &Value::Null);
                    assert_eq!(result.is_err(), i % 2 == 0);
                })
            })
            .collect();
        barrier.wait();
        for task in threads {
            task.join().unwrap();
        }
        assert!(fake.peak.load(Ordering::SeqCst) <= 3);
        assert!(rpc.call("ok", &Value::Null).is_ok());
        assert_eq!(rpc.chain_event_cursor(), Some(12));
        assert!(rpc.wait_for_chain_change(12, Duration::ZERO));
        assert!(LimitedRpc::new(fake, 0).is_err());
    }
}
