#[cfg(test)]
extern crate self as oracle_node;
pub mod attested;
pub mod attested_consumer;
pub mod chain;
pub mod cli;
pub mod config;
pub mod daemon;
pub mod governance;
pub mod http;
pub mod job_builder;
pub mod logging;
pub mod protocol;
pub mod setup;
pub mod signer;
pub mod storage;
pub mod wallet;

pub mod fifty_cli;
pub mod fifty_manifest;

pub mod fifty;

pub mod fifty_v2;
pub mod stake_v5;
