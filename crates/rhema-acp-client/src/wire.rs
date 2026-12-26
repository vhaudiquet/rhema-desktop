//! Rhema Desktop's payloads inside the broker wire envelope.
//!
//! The framing, handshake, and transport live in
//! [`rhema_broker_protocol`]; this module binds the envelope to the
//! client's snapshot, events, and commands.

#![forbid(unsafe_code)]

use std::io::{BufRead, Write};

use anyhow::Result;

use crate::state::{BackendSnapshot, Cmd, UiEvent};

pub use rhema_broker_protocol::{PROBE_WIRE_MISMATCH, WIRE_VERSION};

const _: () = assert!(
    rhema_broker_protocol::MAX_WIRE_BYTES >= crate::files::MAX_IMAGE_BYTES * 4 / 3 + 1024 * 1024,
    "the frame limit must cover one maximum-size markdown image"
);

/// One message on a Rhema Desktop broker attachment.
pub type WireMessage = rhema_broker_protocol::WireMessage<Box<BackendSnapshot>, UiEvent, Cmd>;

/// Reads one broker message with the default frame limit.
pub fn read_wire(reader: &mut impl BufRead) -> Result<WireMessage> {
    rhema_broker_protocol::read_wire(reader)
}

/// Reads one broker message, stopping at `max_bytes`.
pub fn read_wire_limited(reader: &mut impl BufRead, max_bytes: usize) -> Result<WireMessage> {
    rhema_broker_protocol::read_wire_limited(reader, max_bytes)
}

/// Writes one broker message with the default frame limit.
pub fn write_wire(writer: &mut impl Write, message: &WireMessage) -> Result<()> {
    rhema_broker_protocol::write_wire(writer, message)
}

/// Writes one broker message after checking its size.
pub fn write_wire_limited(
    writer: &mut impl Write,
    message: &WireMessage,
    max_bytes: usize,
) -> Result<()> {
    rhema_broker_protocol::write_wire_limited(writer, message, max_bytes)
}
