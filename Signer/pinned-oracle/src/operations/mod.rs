//! Operator commands, configuration, installation and bounded diagnostics.
pub mod cli;
pub mod config;
pub mod logging;
pub mod setup;

// worker.rs, app/ and daemon_log.rs are binary-private lifecycle modules.

pub(crate) mod diagnostics;
