//! Gato Stream Deck daemon (`gato-deck`).
//!
//! The binary is a thin CLI over this library so that the protocol, config
//! parsing, rendering and action code can be exercised by `cargo test` against
//! a fake device, without hardware.

pub mod actions;
pub mod autopage;
pub mod block;
pub mod cli;
pub mod config;
pub mod controls;
pub mod daemon;
pub mod device;
pub mod face;
pub mod gesture;
pub mod hotplug;
pub mod input;
pub mod lan;
pub mod lock;
pub mod model;
pub mod obs;
pub mod paths;
pub mod protocol;
pub mod render;
pub mod resolve;
pub mod scope;
pub mod secrets;
pub mod server;
pub mod sources;
pub mod template;
#[cfg(test)]
pub(crate) mod testutil;
pub mod vars;

/// Version of the daemon binary (and of the crate).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
