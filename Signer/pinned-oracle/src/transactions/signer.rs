//! Local policy-enforcing signer. Private credentials never enter the worker.
mod credentials;
mod journal;
mod policy;
mod server;

pub use server::{SignerConfig, serve, wallet_identity_stdin};

pub const MAX_MESSAGE: usize = 4 * 1024 * 1024;
