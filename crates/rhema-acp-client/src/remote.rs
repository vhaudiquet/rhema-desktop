//! Remote environments reached through a native Rust SSH client.
//! Unix desktops forward from a local Unix socket; Windows forwards
//! from a loopback TCP port to the remote Unix socket.
//!
//! A remote `rhema-broker` owns the ACP client and conversation.
//! This module starts that broker and carries one desktop-protocol attachment.
//! Dropping the attachment kills the local SSH forward, not the broker.

#![forbid(unsafe_code)]

use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::state::{BackendSnapshot, LiveActivity, LivePhase, SessionRow, UiEvent};
use crate::transport::Stream;

/// How long the remote launcher and the forwarded socket each get. The
/// launcher allows `ConnectTimeout=10`, short `timeout 3` probes, and a
/// 20-second bind wait, so its own deadline must sit comfortably above that.
const SSH_TIMEOUT: Duration = Duration::from_secs(45);
/// One SSH connection attempt: DNS plus the TCP dial. The `ssh` shell-out
/// this client replaced passed `ConnectTimeout=10`, and russh's own
/// `client::connect` has no deadline at all; without this bound a
/// black-holed route (no internet) holds the caller for the OS-level SYN
/// timeout — minutes, on the agent worker every reconnect attempt runs on.
const SSH_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// One more second than the launcher leaves for the broker's first listen.
const FORWARD_TIMEOUT: Duration = Duration::from_secs(30);
/// Uploading a broker can take longer than the short launcher probe.
const INSTALL_TIMEOUT: Duration = Duration::from_secs(120);
/// The launcher's distinct status for a missing remote executable.
const BROKER_NOT_INSTALLED: i32 = 42;
/// The launcher's status for a remote broker from another wire build.
const BROKER_OUTDATED: i32 = 43;
/// The launcher's status for a live socket from another wire build.
const BROKER_WIRE_MISMATCH: i32 = crate::wire::PROBE_WIRE_MISMATCH;
/// A peer that stops reading cannot hold a desktop worker indefinitely.
const WRITE_TIMEOUT: Duration = Duration::from_secs(20);
/// Folder suggestions wait less than a connection so typing stays responsive.
const FOLDER_LIST_TIMEOUT: Duration = Duration::from_secs(8);
/// The most folder names returned for one directory.
const FOLDER_LIST_LIMIT: usize = 512;

mod clock;
mod connect;
mod connection;
mod environment;
mod folders;
mod forward;
mod launcher;
mod ssh;
mod ssh_client;
mod state;
#[cfg(test)]
mod tests;

use clock::*;
#[cfg(test)]
use connection::spawn_writer;
#[cfg(test)]
use environment::default_environment_icon;
#[cfg(all(test, unix))]
use folders::folder_list_script;
use forward::*;
use launcher::{broker_installer_script, install_script, launcher_script};
use ssh::*;
use state::*;

pub use connect::connect;

/// The whole `connect` outcome, sent from the attach thread to the agent
/// worker. A superseded result is never received: its connection then
/// drops with the sending thread and closes its own forward.
pub type AttachResult = Result<(RemoteConnection, String, PathBuf)>;
pub use connection::RemoteConnection;
pub use environment::{DEFAULT_ENVIRONMENT_ICON, ENVIRONMENT_ICONS, RemoteEnvironment};
pub use folders::list_folders;
pub use launcher::shell_quote;
