//! Rhema's ACP client: the `rhema acp` subprocess, remote SSH
//! attachments, config, capabilities, conversation state, and the
//! desktop broker wire payloads. It has no windowing or Rune dependency.

#![forbid(unsafe_code)]

pub mod acp;
pub mod agent;
pub mod capabilities;
pub mod catalog;
pub mod config;
pub mod files;
pub mod login;
pub mod mcp;
pub mod reduce;
pub mod remote;
pub mod state;
pub mod usage;
pub mod wire;

pub use rhema_broker_protocol::transport;
