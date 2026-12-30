//! The public wire contract between a Rhema broker and any attachment.
//!
//! A broker endpoint is a local byte stream (a Unix socket, or a
//! loopback TCP port described by a small endpoint file on Windows).
//! Messages are newline-delimited JSON envelopes. The envelope is
//! generic over the snapshot, event, and command payloads so another
//! backend can speak the same framing and handshake without depending
//! on Rhema Desktop's conversation state.

#![forbid(unsafe_code)]

pub mod transport;

use std::io::{BufRead, BufReader, Read as _, Write};
use std::path::Path;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use transport::Stream;

/// Wire 10: SetDefaultModel changes the default for new sessions without
/// switching the open conversation, and snapshots carry that default. Wire
/// 9: title updates travel as SessionTitleChanged and a first-prompt load
/// that lost the selection race uses SessionLoadedBackground. Wire 8:
/// a new conversation stays a draft until its first prompt creates its
/// session. Wire 7: capabilities settings join the snapshot and capability
/// commands cross the wire. Wire 11 carries non-image file attachments in
/// Submit, so an older broker would silently drop them; bumping retires it
/// instead. Wire 6 adds NewSessionIn, which starts a
/// conversation in a project other than the active one. Wire 5 made
/// profiles join the snapshot and profile commands cross the wire. Wire 4
/// made FetchCatalog refresh the agent's provider catalogs instead of
/// re-emitting the model select cached at session start. Bumping the wire
/// also retires a persistent broker built before that behaviour.
pub const WIRE_VERSION: u32 = 11;

/// Six 15 MiB attachments become about 120 MiB after base64 encoding.
/// Leave room for the rest of a command and for a snapshot carrying them.
pub const MAX_WIRE_BYTES: usize = 256 * 1024 * 1024;

const _: () = assert!(
    MAX_WIRE_BYTES >= 6 * 15 * 1024 * 1024 * 4 / 3 + 1024 * 1024,
    "the frame limit must cover six maximum-size attachments"
);

/// Exit status a broker prints when a live socket speaks another wire
/// version. Launchers translate it into "outdated", distinct from a
/// broker that could not start.
pub const PROBE_WIRE_MISMATCH: i32 = 44;

/// How long a launcher waits for the convention's greeting.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// The version line identifies the broker, its package, and its wire
/// shape. Attachments compare the wire suffix before reusing a live
/// persistent broker.
pub fn version_string(package_version: &str) -> String {
    format!("rhema-broker {package_version} wire {WIRE_VERSION}")
}

/// Messages on a broker socket. The envelope is deliberately not ACP:
/// the broker is the ACP client, and frontends attach to its reduced
/// state. Payload types belong to the broker and its frontend.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WireMessage<Snapshot, Event, Command> {
    Hello {
        version: u32,
        /// The broker's clock, used by new attachments to rebase
        /// timestamps. Older peers ignore this field and older brokers
        /// omit it.
        #[serde(default)]
        sent_ms: u64,
    },
    Snapshot(Snapshot),
    Event(Event),
    Command(Command),
}

/// Reads one framed message with the default frame limit.
pub fn read_wire<Snapshot, Event, Command>(
    reader: &mut impl BufRead,
) -> Result<WireMessage<Snapshot, Event, Command>>
where
    Snapshot: DeserializeOwned,
    Event: DeserializeOwned,
    Command: DeserializeOwned,
{
    read_wire_limited(reader, MAX_WIRE_BYTES)
}

/// Reads one newline-delimited JSON frame, stopping at `max_bytes`.
pub fn read_wire_limited<Snapshot, Event, Command>(
    reader: &mut impl BufRead,
    max_bytes: usize,
) -> Result<WireMessage<Snapshot, Event, Command>>
where
    Snapshot: DeserializeOwned,
    Event: DeserializeOwned,
    Command: DeserializeOwned,
{
    let mut line = String::new();
    let read = reader
        .take(max_bytes as u64 + 1)
        .read_line(&mut line)
        .context("cannot read a broker message")?;
    if read == 0 {
        bail!("the broker closed the connection");
    }
    if line.len() > max_bytes {
        bail!("the broker message exceeds the {max_bytes} byte limit");
    }
    serde_json::from_str(&line).context("cannot decode a broker message")
}

/// Writes one framed message with the default frame limit.
pub fn write_wire<Snapshot, Event, Command>(
    writer: &mut impl Write,
    message: &WireMessage<Snapshot, Event, Command>,
) -> Result<()>
where
    Snapshot: Serialize,
    Event: Serialize,
    Command: Serialize,
{
    write_wire_limited(writer, message, MAX_WIRE_BYTES)
}

/// Writes one newline-delimited JSON frame after checking its size.
/// An over-limit message writes no partial bytes.
pub fn write_wire_limited<Snapshot, Event, Command>(
    writer: &mut impl Write,
    message: &WireMessage<Snapshot, Event, Command>,
    max_bytes: usize,
) -> Result<()>
where
    Snapshot: Serialize,
    Event: Serialize,
    Command: Serialize,
{
    let mut bytes = serde_json::to_vec(message).context("cannot encode a broker message")?;
    if bytes.len() > max_bytes {
        bail!("the broker message exceeds the {max_bytes} byte limit");
    }
    bytes.push(b'\n');
    writer
        .write_all(&bytes)
        .context("cannot write a broker message")?;
    Ok(())
}

/// The error returned when a live endpoint greets with another wire
/// version. Brokers map it to [`PROBE_WIRE_MISMATCH`].
#[derive(Debug)]
pub struct WireMismatch {
    pub version: u32,
}

impl std::fmt::Display for WireMismatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "broker protocol {} does not match desktop protocol {}",
            self.version, WIRE_VERSION
        )
    }
}

impl std::error::Error for WireMismatch {}

/// Checks the cheap handshake without waiting for a potentially large
/// snapshot. A launcher uses this to decide whether to reuse a live
/// broker.
pub fn probe(path: &Path) -> Result<()> {
    let stream =
        Stream::connect(path).with_context(|| format!("cannot connect to {}", path.display()))?;
    stream
        .set_read_timeout(Some(PROBE_TIMEOUT))
        .context("cannot set the broker probe timeout")?;
    let mut reader = BufReader::new(stream);
    match read_wire::<serde_json::Value, serde_json::Value, serde_json::Value>(&mut reader)? {
        WireMessage::Hello { version, .. } if version == WIRE_VERSION => Ok(()),
        WireMessage::Hello { version, .. } => Err(WireMismatch { version }.into()),
        _ => bail!("the broker did not start with a hello message"),
    }
}
