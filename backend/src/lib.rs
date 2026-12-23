//! Headless agent worker and desktop broker protocol.

#![forbid(unsafe_code)]

pub mod acp;
pub mod agent;
pub mod broker;
pub mod capabilities;
pub mod catalog;
#[cfg(feature = "embedded")]
pub mod chatgpt;
pub mod config;
pub mod files;
pub mod mcp;
pub mod reduce;
pub mod remote;
pub mod state;
#[cfg(feature = "embedded")]
pub mod transcript;
pub mod usage;
#[cfg(feature = "embedded")]
pub mod wire;
