//! Minimal worker entrypoint; operations owns lifecycle and command dispatch.
#[path = "operations/worker.rs"]
mod worker;

fn main() {
    worker::main();
}
