//! Bounded advisory observations; diagnostics never authorize financial work.
mod monitor;
mod render;
mod state;

use crate::delivery::diagnostics::{DeliveryObservation, DeliveryObserver, WorkRef};
pub(crate) use monitor::{DiagnosticPolicy, WaitMonitor};
pub(crate) use render::DiagnosticEvent;
pub(crate) use state::{Diagnostics, LaneId, SnapshotRead};
use std::{
    sync::{Arc, Mutex},
    time::Instant,
};

#[derive(Clone)]
pub(crate) struct DiagnosticsHandle {
    state: Arc<Mutex<Diagnostics>>,
}
impl DiagnosticsHandle {
    pub(crate) fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(Diagnostics::default())),
        }
    }
    pub(crate) fn serviced(&self, lane: LaneId, now: Instant) {
        if let Ok(mut state) = self.state.try_lock() {
            state.serviced(lane, now);
        }
    }
    pub(crate) fn sampled_work(&self) -> Option<WorkRef> {
        self.state.try_lock().ok()?.sampled_work()
    }
    pub(crate) fn snapshot(&self, executor_alive: Option<bool>) -> SnapshotRead {
        match self.state.try_lock() {
            Ok(state) => state.snapshot(executor_alive).into(),
            Err(_) => SnapshotRead::unavailable(),
        }
    }
}
impl DeliveryObserver for DiagnosticsHandle {
    fn observe(&self, event: DeliveryObservation) {
        if let Ok(mut state) = self.state.try_lock() {
            state.apply(event, Instant::now());
        }
    }
}
