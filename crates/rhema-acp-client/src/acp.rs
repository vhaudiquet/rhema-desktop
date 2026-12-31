//! The ACP backend: the desktop drives a `rhema acp` subprocess as an
//! ACP client, over protocol v2. The agent owns the session store, the
//! providers, and the turn engine; the desktop renders what the wire
//! carries. The same client attaches over SSH to an agent on another
//! machine, and the remote process outlives the window.
//!
//! The contract is protocol v2's: `session/prompt` answers as soon as
//! the agent accepts the message, the turn streams entirely through
//! `session/update` (state flips, message chunks, tool calls, usage).
//! Rhema's negotiated steering marker splits generations; without it,
//! the desktop parks prompts locally until each Idle. The session surface is
//! `session/list` for the sidebar, `session/resume` for restore (the
//! agent replays the history as updates), and `session/new` with the
//! config selects carrying the model choices.
//!
//! `RHEMA_DESKTOP_ACP_COMMAND` overrides the binary (default `rhema` on
//! the PATH) and `RHEMA_DESKTOP_ACP_ARGS` the argument string.
//!
//! Permission requests are answered on the wire without a desktop
//! dialog. Active-session requests select the agent's allow option;
//! stale-session requests are rejected.

#![forbid(unsafe_code)]

mod air;
mod connection;
mod parsing;
mod replay;
mod requests;
mod state;
mod updates;

#[cfg(test)]
mod probe;
#[cfg(test)]
mod tests;

pub use connection::Acp;
pub(crate) use connection::RESUME_MISSING;
pub(crate) use parsing::model_parts;
pub use state::DraftSeed;
