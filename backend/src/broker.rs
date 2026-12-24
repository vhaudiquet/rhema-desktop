//! Headless desktop broker. One process owns the local ACP worker and its
//! reduced conversation state while any number of windows attach over a
//! private Unix socket. Detaching a window does not touch the ACP worker.

#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read as _, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;
use std::time::Duration;

use anyhow::{Context, Result, bail};

use crate::state::{BackendSnapshot, BackendState, Cmd, UiEvent, Waker};

// Wire 10: SetDefaultModel changes the default for new sessions without
// switching the open conversation, and snapshots carry that default. Wire
// 9: title updates travel as SessionTitleChanged and a first-prompt load
// that lost the selection race uses SessionLoadedBackground. Wire 8:
// a new conversation stays a
// draft until its first prompt creates its session. Wire 7: capabilities
// settings join the snapshot and capability commands cross the wire. Wire
// 6 adds NewSessionIn, which starts a conversation in a project other
// than the active one. Wire 5 made profiles join the snapshot and
// profile commands cross the wire. Wire 4 made FetchCatalog refresh the
// agent's provider catalogs instead of re-emitting the model select
// cached at session start. Bumping the wire also retires a persistent
// broker built before that behaviour.
pub(crate) const WIRE_VERSION: u32 = 10;

/// The version line identifies both the crate and the wire shape. The
/// desktop compares it before reusing a persistent remote broker.
pub(crate) fn version_string() -> String {
    format!(
        "rhema-broker {} wire {}",
        env!("CARGO_PKG_VERSION"),
        WIRE_VERSION
    )
}
// Six 15 MiB attachments become about 120 MiB after base64 encoding.
// Leave room for the rest of a command and for a snapshot carrying them.
const MAX_WIRE_BYTES: usize = 256 * 1024 * 1024;
const _: () = assert!(
    MAX_WIRE_BYTES >= 6 * 15 * 1024 * 1024 * 4 / 3 + 1024 * 1024,
    "the frame limit must cover six maximum-size attachments"
);
const _: () = assert!(
    MAX_WIRE_BYTES >= crate::files::MAX_IMAGE_BYTES * 4 / 3 + 1024 * 1024,
    "the frame limit must cover one maximum-size markdown image"
);
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

fn epoch_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|time| time.as_millis() as u64)
        .unwrap_or(0)
}

/// Messages on the desktop broker socket. This is deliberately not ACP:
/// the broker is the ACP client, and windows attach to its reduced state.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum WireMessage {
    Hello {
        version: u32,
        /// The broker's clock, used by new desktops to rebase timestamps.
        /// Old desktops ignore this field and old brokers omit it.
        #[serde(default)]
        sent_ms: u64,
    },
    Snapshot(Box<BackendSnapshot>),
    Event(UiEvent),
    Command(Cmd),
}

pub(crate) fn read_wire(reader: &mut impl BufRead) -> Result<WireMessage> {
    read_wire_limited(reader, MAX_WIRE_BYTES)
}

fn read_wire_limited(reader: &mut impl BufRead, max_bytes: usize) -> Result<WireMessage> {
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

pub(crate) fn write_wire(writer: &mut impl Write, message: &WireMessage) -> Result<()> {
    write_wire_limited(writer, message, MAX_WIRE_BYTES)
}

fn write_wire_limited(
    writer: &mut impl Write,
    message: &WireMessage,
    max_bytes: usize,
) -> Result<()> {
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

/// Runs the standalone binary. Both direct arguments and the original
/// `--broker` spelling are accepted for existing launchers.
pub fn main_args() -> Result<()> {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    if args.iter().any(|arg| arg == "-h" || arg == "--help") {
        println!("{}", usage());
        return Ok(());
    }
    if args.iter().any(|arg| arg == "-V" || arg == "--version") {
        println!("{}", version_string());
        return Ok(());
    }
    if matches!(
        args.first().map(String::as_str),
        Some("--broker" | "--probe-socket")
    ) {
        return handle_args().unwrap_or_else(|| bail!("missing broker arguments"));
    }
    if args.is_empty() {
        bail!("usage: rhema-broker --socket PATH [--workspace PATH] [--resume-session ID]");
    }
    let (socket, workspace, resume_on_start) = parse_broker_args(args.into_iter())?;
    run(socket, &workspace, resume_on_start)
}

fn usage() -> &'static str {
    concat!(
        "Run a persistent headless Rhema ACP broker.\n",
        "\n",
        "Usage: rhema-broker --socket <PATH> --workspace <PATH> [OPTIONS]\n",
        "\n",
        "Options:\n",
        "  --socket <PATH>          Unix socket for desktop attachments\n",
        "  --workspace <PATH>       Absolute workspace for the ACP agent\n",
        "  --resume-session <ID>    Restore a saved session before accepting clients\n",
        "  --broker                 Accepted for compatibility with older launchers\n",
        "  -h, --help               Print help\n",
        "  -V, --version            Print version",
    )
}

/// Handles headless modes before Rune sees the process arguments.
pub fn handle_args() -> Option<Result<()>> {
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some("--probe-socket") => Some((|| {
            let path = args
                .next()
                .map(PathBuf::from)
                .context("--probe-socket needs a socket path")?;
            if args.next().is_some() {
                bail!("--probe-socket accepts only one socket path");
            }
            probe(&path)
        })()),
        Some("--broker") => Some(parse_broker_args(args).and_then(
            |(socket, workspace, resume_on_start)| run(socket, &workspace, resume_on_start),
        )),
        _ => None,
    }
}

fn parse_broker_args(
    mut args: impl Iterator<Item = String>,
) -> Result<(PathBuf, PathBuf, Option<String>)> {
    let mut socket = None;
    let mut workspace = None;
    let mut resume_on_start = None;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--socket" => {
                socket = Some(PathBuf::from(args.next().context("--socket needs a path")?));
            }
            "--workspace" => {
                workspace = Some(PathBuf::from(
                    args.next().context("--workspace needs a path")?,
                ));
            }
            "--resume-session" => {
                let id = args.next().context("--resume-session needs a session id")?;
                if id.is_empty() || id.chars().any(|ch| ch == '\0' || ch == '\n' || ch == '\r') {
                    bail!("--resume-session needs a nonempty id without control characters");
                }
                resume_on_start = Some(id);
            }
            _ => bail!("unknown broker argument {arg:?}"),
        }
    }
    let socket = socket.context("rhema-broker needs --socket")?;
    let workspace = match workspace {
        Some(path) => path,
        None => std::env::current_dir().context("cannot read the broker workspace")?,
    };
    let workspace = workspace
        .canonicalize()
        .context("cannot resolve the broker workspace")?;
    Ok((socket, workspace, resume_on_start))
}

/// Exit status the broker binary prints for a live socket that speaks another
/// wire version. The launcher translates it into `BROKER_WIRE_MISMATCH`.
pub const PROBE_WIRE_MISMATCH: i32 = 44;

/// The probe error that tells the binary to use `PROBE_WIRE_MISMATCH`.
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
/// snapshot. The launcher uses this to reuse a live broker.
fn probe(path: &Path) -> Result<()> {
    let stream = std::os::unix::net::UnixStream::connect(path)
        .with_context(|| format!("cannot connect to {}", path.display()))?;
    stream
        .set_read_timeout(Some(PROBE_TIMEOUT))
        .context("cannot set the broker probe timeout")?;
    let mut reader = BufReader::new(stream);
    match read_wire(&mut reader)? {
        WireMessage::Hello { version, .. } if version == WIRE_VERSION => Ok(()),
        WireMessage::Hello { version, .. } => Err(WireMismatch { version }.into()),
        _ => bail!("the broker did not start with a hello message"),
    }
}

/// Removes the broker socket on exit, but only while the path still names
/// the socket this broker bound. A broker that was replaced at the same
/// path must not unlink its successor's socket.
struct SocketGuard {
    path: PathBuf,
    #[cfg(unix)]
    identity: Option<(u64, u64)>,
}

impl SocketGuard {
    fn new(path: &Path) -> Self {
        #[cfg(unix)]
        let identity = {
            use std::os::unix::fs::MetadataExt;
            std::fs::symlink_metadata(path)
                .ok()
                .map(|meta| (meta.dev(), meta.ino()))
        };
        Self {
            path: path.to_path_buf(),
            #[cfg(unix)]
            identity,
        }
    }
}

impl Drop for SocketGuard {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::{FileTypeExt, MetadataExt};
            let Some((dev, ino)) = self.identity else {
                return;
            };
            if let Ok(meta) = std::fs::symlink_metadata(&self.path)
                && meta.file_type().is_socket()
                && (meta.dev(), meta.ino()) == (dev, ino)
            {
                let _ = std::fs::remove_file(&self.path);
            }
        }
    }
}

fn prepare_listener(path: &Path) -> Result<std::os::unix::net::UnixListener> {
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};

    let parent = path
        .parent()
        .context("the broker socket needs a parent directory")?;
    let parent_existed = parent.exists();
    std::fs::create_dir_all(parent)
        .with_context(|| format!("cannot create {}", parent.display()))?;
    if !parent_existed {
        std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))
            .with_context(|| format!("cannot protect {}", parent.display()))?;
    }
    let mode = std::fs::metadata(parent)
        .with_context(|| format!("cannot inspect {}", parent.display()))?
        .permissions()
        .mode();
    if mode & 0o077 != 0 {
        bail!(
            "the broker socket directory {} must be private (mode 0700)",
            parent.display()
        );
    }

    if let Ok(meta) = std::fs::symlink_metadata(path) {
        if !meta.file_type().is_socket() {
            bail!("refusing to replace non-socket path {}", path.display());
        }
        if std::os::unix::net::UnixStream::connect(path).is_ok() {
            bail!("a live broker already listens at {}", path.display());
        }
        std::fs::remove_file(path)
            .with_context(|| format!("cannot remove stale socket {}", path.display()))?;
    }

    let listener = std::os::unix::net::UnixListener::bind(path)
        .with_context(|| format!("cannot bind broker socket {}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))
        .with_context(|| format!("cannot protect broker socket {}", path.display()))?;
    Ok(listener)
}

enum BrokerMessage {
    Attached {
        id: u64,
        stream: std::os::unix::net::UnixStream,
        outgoing: Sender<WireMessage>,
    },
    Detached(u64),
    Command {
        id: u64,
        command: Cmd,
    },
    Event(UiEvent),
    WorkerStopped,
}

struct Client {
    stream: std::os::unix::net::UnixStream,
    outgoing: Sender<WireMessage>,
}

fn serve_client(id: u64, stream: std::os::unix::net::UnixStream, internal: Sender<BrokerMessage>) {
    let result = (|| -> Result<()> {
        let mut writer = stream
            .try_clone()
            .context("cannot clone the client socket")?;
        let broker_stream = stream
            .try_clone()
            .context("cannot clone the client socket")?;
        let (outgoing, outgoing_rx) = std::sync::mpsc::channel::<WireMessage>();
        std::thread::Builder::new()
            .name(format!("rhema-broker-writer-{id}"))
            .spawn(move || {
                while let Ok(message) = outgoing_rx.recv() {
                    if write_wire(&mut writer, &message).is_err() {
                        let _ = writer.shutdown(std::net::Shutdown::Both);
                        break;
                    }
                }
            })
            .context("cannot spawn the broker writer")?;

        outgoing
            .send(WireMessage::Hello {
                version: WIRE_VERSION,
                sent_ms: epoch_ms(),
            })
            .context("cannot greet the broker client")?;
        internal
            .send(BrokerMessage::Attached {
                id,
                stream: broker_stream,
                outgoing: outgoing.clone(),
            })
            .context("the broker stopped accepting clients")?;

        let mut reader = BufReader::new(stream);
        loop {
            match read_wire(&mut reader) {
                Ok(WireMessage::Command(command)) => {
                    if internal
                        .send(BrokerMessage::Command { id, command })
                        .is_err()
                    {
                        break;
                    }
                }
                Ok(_) => bail!("a broker client sent a server-only message"),
                Err(_) => break,
            }
        }
        Ok(())
    })();
    let _ = result;
    let _ = internal.send(BrokerMessage::Detached(id));
}

fn accept_clients(listener: std::os::unix::net::UnixListener, internal: Sender<BrokerMessage>) {
    let mut next_id = 0_u64;
    for stream in listener.incoming() {
        let Ok(stream) = stream else {
            continue;
        };
        next_id += 1;
        let internal = internal.clone();
        let _ = std::thread::Builder::new()
            .name(format!("rhema-broker-client-{next_id}"))
            .spawn(move || serve_client(next_id, stream, internal));
    }
}

fn remote_command(command: &Cmd) -> bool {
    matches!(
        command,
        Cmd::Submit { .. }
            | Cmd::Cancel
            | Cmd::Resume(_)
            | Cmd::NewSession
            | Cmd::NewSessionIn(_)
            | Cmd::SelectSession(_)
            | Cmd::SetModel(_)
            | Cmd::SetDefaultModel(_)
            | Cmd::SetEffort(_)
            | Cmd::AddProvider { .. }
            | Cmd::RemoveProvider(_)
            | Cmd::AddProfile(_)
            | Cmd::SelectProfile(_)
            | Cmd::FetchCatalog
            | Cmd::Mcp(_)
            | Cmd::Capabilities(_)
    )
}

/// The transcript transition a window performs when it sends a command.
/// Other commands already produce a worker event that carries their state.
fn command_event(turn_pending: bool, command: &Cmd) -> Option<UiEvent> {
    match command {
        Cmd::Submit {
            prompt,
            images,
            prompt_id,
            ..
        } => {
            let sent = images
                .iter()
                .map(|image| {
                    crate::state::SentImage::pending(
                        image.inline_data().unwrap_or_default().to_owned(),
                    )
                })
                .collect();
            Some(UiEvent::PromptSubmitted {
                prompt: prompt.clone(),
                sent,
                defer: turn_pending,
                id: *prompt_id,
            })
        }
        Cmd::Cancel => Some(UiEvent::PromptsCancelled),
        _ => None,
    }
}

/// The open session a command targets, when it has one.
fn command_session(app: &BackendState, command: &Cmd) -> Option<String> {
    match command {
        Cmd::Submit {
            session: Some(session),
            ..
        } if !session.is_empty() => Some(session.clone()),
        Cmd::Submit { .. }
        | Cmd::Cancel
        | Cmd::SetModel(_)
        | Cmd::SetEffort(_)
        | Cmd::FetchCatalog
        | Cmd::Mcp(_)
        | Cmd::NewSession
        | Cmd::NewSessionIn(_) => app.active_session.clone(),
        _ => None,
    }
}

/// Unwraps a session-scoped event to the event payload.
fn event_payload(event: &UiEvent) -> &UiEvent {
    match event {
        UiEvent::SessionEvent { event, .. } => event_payload(event),
        event => event,
    }
}

/// The event for the current backend, excluding stale scoped generations.
fn current_event(generation: u64, event: &UiEvent) -> Option<&UiEvent> {
    match event {
        UiEvent::ScopedBackendEvent(scope, event) if *scope == generation => Some(event),
        UiEvent::ScopedBackendEvent(_, _) => None,
        event => Some(event),
    }
}

/// Events that describe this broker's own process or the window's local
/// environment must not overwrite the attached window's local state.
fn outgoing_event(app: &BackendState, event: UiEvent) -> Option<UiEvent> {
    match event {
        UiEvent::ScopedBackendEvent(generation, event) if generation == app.backend_generation => {
            Some(*event)
        }
        UiEvent::ScopedBackendEvent(_, _)
        | UiEvent::BackendGeneration(_)
        | UiEvent::Booted(_)
        | UiEvent::BackendSnapshot(_)
        | UiEvent::EnvironmentsChanged(_)
        | UiEvent::EnvironmentConnecting(_)
        | UiEvent::EnvironmentChanged { .. }
        | UiEvent::EnvironmentFailed { .. } => None,
        event => Some(event),
    }
}

fn broadcast(clients: &mut HashMap<u64, Client>, event: UiEvent) {
    broadcast_except(clients, event, None);
}

fn broadcast_except(clients: &mut HashMap<u64, Client>, event: UiEvent, except: Option<u64>) {
    broadcast_message_except(clients, WireMessage::Event(event), except);
}

fn broadcast_message(clients: &mut HashMap<u64, Client>, message: WireMessage) {
    broadcast_message_except(clients, message, None);
}

fn broadcast_message_except(
    clients: &mut HashMap<u64, Client>,
    message: WireMessage,
    except: Option<u64>,
) {
    let mut dead = Vec::new();
    for (id, client) in clients.iter() {
        if Some(*id) == except {
            continue;
        }
        if client.outgoing.send(clone_message(&message)).is_err() {
            dead.push(*id);
        }
    }
    for id in dead {
        if let Some(client) = clients.remove(&id) {
            let _ = client.stream.shutdown(std::net::Shutdown::Both);
        }
    }
}

/// UiEvent is cloneable, but WireMessage also contains commands. Cloning via
/// serde would needlessly put images and transcripts through JSON twice.
fn clone_message(message: &WireMessage) -> WireMessage {
    match message {
        WireMessage::Hello { version, sent_ms } => WireMessage::Hello {
            version: *version,
            sent_ms: *sent_ms,
        },
        WireMessage::Snapshot(snapshot) => WireMessage::Snapshot(snapshot.clone()),
        WireMessage::Event(event) => WireMessage::Event(event.clone()),
        WireMessage::Command(command) => WireMessage::Command(command.clone()),
    }
}

fn run(socket: PathBuf, workspace: &Path, resume_on_start: Option<String>) -> Result<()> {
    let listener = prepare_listener(&socket)?;
    let _socket_guard = SocketGuard::new(&socket);
    let (internal_tx, internal_rx) = std::sync::mpsc::channel::<BrokerMessage>();
    // The listening socket exists while ACP starts, but no client is accepted
    // until BackendReady. A launcher probe therefore cannot mistake a failed
    // resume for a usable broker.
    let mut listener = Some(listener);
    let mut accept_started = false;
    let mut failure = None;

    let cfg = crate::config::Cfg::boot_light(workspace)?;
    let mut prefs = crate::config::load_prefs(&cfg.home);
    prefs.active_environment = None;
    let waker = Waker::default();
    let (worker_cmds, worker_events, worker) =
        crate::agent::start(cfg.clone(), prefs.clone(), waker, resume_on_start);
    let mut app = BackendState::new(cfg, prefs);

    let event_tx = internal_tx.clone();
    std::thread::Builder::new()
        .name("rhema-broker-events".into())
        .spawn(move || {
            while let Ok(event) = worker_events.recv() {
                if event_tx.send(BrokerMessage::Event(event)).is_err() {
                    return;
                }
            }
            let _ = event_tx.send(BrokerMessage::WorkerStopped);
        })
        .context("cannot spawn the broker event forwarder")?;

    let mut clients = HashMap::<u64, Client>::new();
    while let Ok(message) = internal_rx.recv() {
        match message {
            BrokerMessage::Attached {
                id,
                stream,
                outgoing,
            } => {
                let snapshot = WireMessage::Snapshot(Box::new(BackendSnapshot::from_state(&app)));
                if outgoing.send(snapshot).is_ok() {
                    clients.insert(id, Client { stream, outgoing });
                }
            }
            BrokerMessage::Detached(id) => {
                if let Some(client) = clients.remove(&id) {
                    let _ = client.stream.shutdown(std::net::Shutdown::Both);
                }
            }
            BrokerMessage::Command { id, command } => {
                if let Cmd::ReadImage {
                    request,
                    workspace,
                    src,
                } = &command
                {
                    let request = *request;
                    let workspace = workspace.clone();
                    let src = src.clone();
                    let outgoing = clients.get(&id).map(|client| client.outgoing.clone());
                    if let Some(outgoing) = outgoing {
                        let _ = std::thread::Builder::new()
                            .name("rhema-broker-image".into())
                            .spawn(move || {
                                let event =
                                    crate::files::read_image_event(request, &workspace, &src);
                                let _ = outgoing.send(WireMessage::Event(event));
                            });
                    }
                    continue;
                }
                if !remote_command(&command) {
                    continue;
                }
                if let Cmd::SelectSession(Some(session)) = &command {
                    let _ = app.switch_session(session);
                }
                let session = command_session(&app, &command);
                let turn_pending = match session.as_deref() {
                    Some(session) if app.active_session.as_deref() != Some(session) => app
                        .open_sessions
                        .get(session)
                        .is_some_and(crate::state::SessionView::turn_pending),
                    _ => app.turn_pending(),
                };
                // Submit and Cancel also change transcript state in the
                // originating window before the worker answers. Apply that
                // same transition here, then tell every other window. The
                // origin is excluded because it already drew the change.
                let event = command_event(turn_pending, &command).map(|event| match session {
                    Some(session) => UiEvent::SessionEvent {
                        session,
                        event: Box::new(event),
                    },
                    None => event,
                });
                if let Some(event) = event.clone() {
                    crate::reduce::apply_event(&mut app, event);
                }
                if worker_cmds.send(command).is_ok()
                    && let Some(event) = event
                {
                    broadcast_except(&mut clients, event, Some(id));
                }
            }
            BrokerMessage::Event(event) => {
                crate::reduce::apply_event(&mut app, event.clone());
                let current = current_event(app.backend_generation, &event).map(event_payload);
                let ready = matches!(current, Some(UiEvent::BackendReady(_)));
                let rebooted = matches!(current, Some(UiEvent::Booted(_)));
                let failed = match current {
                    Some(UiEvent::BackendFailed(message)) => Some(message.clone()),
                    _ => None,
                };
                if rebooted {
                    // Booted is local to the worker. A fresh snapshot carries
                    // its provider rows to attached windows without exposing
                    // the worker's config document or secret store.
                    let mut snapshot = BackendSnapshot::from_state(&app);
                    snapshot.restore_model = false;
                    broadcast_message(&mut clients, WireMessage::Snapshot(Box::new(snapshot)));
                } else if let Some(event) = outgoing_event(&app, event) {
                    broadcast(&mut clients, event);
                }
                if ready && !accept_started {
                    let accept_tx = internal_tx.clone();
                    let listener = listener.take().expect("broker listener");
                    std::thread::Builder::new()
                        .name("rhema-broker-accept".into())
                        .spawn(move || accept_clients(listener, accept_tx))
                        .context("cannot spawn the broker listener")?;
                    accept_started = true;
                }
                if let Some(message) = failed {
                    failure = Some(message);
                    break;
                }
            }
            BrokerMessage::WorkerStopped => break,
        }
    }

    for (_, client) in clients {
        let _ = client.stream.shutdown(std::net::Shutdown::Both);
    }
    // Drop the loop's command sender so a worker whose backend failed can
    // leave its command loop before we join it.
    drop(worker_cmds);
    worker.join();
    if let Some(message) = failure {
        bail!("the broker backend stopped: {message}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn lifecycle_events_ignore_a_stale_backend_generation() {
        let event =
            UiEvent::ScopedBackendEvent(2, Box::new(UiEvent::BackendFailed("current".to_owned())));
        assert!(matches!(
            current_event(2, &event),
            Some(UiEvent::BackendFailed(message)) if message == "current"
        ));
        assert!(current_event(1, &event).is_none());
    }

    #[test]
    fn broker_args_carry_an_optional_saved_session() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().to_string_lossy().into_owned();
        let args = vec![
            "--socket".to_owned(),
            "/tmp/broker.sock".to_owned(),
            "--workspace".to_owned(),
            workspace,
            "--resume-session".to_owned(),
            "saved-session".to_owned(),
        ];
        let (_, _, resume) = parse_broker_args(args.into_iter()).unwrap();
        assert_eq!(resume.as_deref(), Some("saved-session"));
    }

    #[test]
    fn wire_round_trip_preserves_inline_images() {
        let image =
            rhema_core::message::Image::new(rhema_core::message::ImageMediaType::Png, "aGVsbG8=");
        let message = WireMessage::Command(Cmd::Submit {
            prompt: "look".into(),
            images: vec![image],
            session: None,
            prompt_id: 0,
            generation: Some(42),
        });
        let mut bytes = Vec::new();
        write_wire(&mut bytes, &message).unwrap();
        let mut reader = Cursor::new(bytes);
        let WireMessage::Command(Cmd::Submit {
            prompt,
            images,
            generation,
            ..
        }) = read_wire(&mut reader).unwrap()
        else {
            panic!("expected a submit command");
        };
        assert_eq!(generation, None, "the desktop fence stays off the wire");
        assert_eq!(prompt, "look");
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].inline_data(), Some("aGVsbG8="));
        assert_eq!(
            images[0].media_type,
            rhema_core::message::ImageMediaType::Png
        );
    }

    #[test]
    fn submit_event_preserves_the_prompt_and_inline_image() {
        let image =
            rhema_core::message::Image::new(rhema_core::message::ImageMediaType::Png, "aGVsbG8=");
        let event = command_event(
            false,
            &Cmd::Submit {
                prompt: "look".into(),
                images: vec![image],
                session: None,
                prompt_id: 0,
                generation: None,
            },
        )
        .unwrap();
        let UiEvent::PromptSubmitted {
            prompt,
            sent,
            defer,
            ..
        } = event
        else {
            panic!("expected a prompt event");
        };
        assert_eq!(prompt, "look");
        assert!(!defer);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].b64, "aGVsbG8=");
        assert!(matches!(
            command_event(true, &Cmd::Cancel),
            Some(UiEvent::PromptsCancelled)
        ));
    }

    #[test]
    fn broker_accepts_session_and_active_environment_settings() {
        assert!(remote_command(&Cmd::Cancel));
        assert!(remote_command(&Cmd::SetDefaultModel(
            "work/gpt-5.6".to_owned()
        )));
        assert!(remote_command(&Cmd::FetchCatalog));
        assert!(remote_command(&Cmd::AddProvider {
            name: "work".to_owned(),
            kind: "openai".to_owned(),
            key: "secret".to_owned(),
            base_url: String::new(),
        }));
        assert!(remote_command(&Cmd::RemoveProvider("work".to_owned())));
        assert!(remote_command(&Cmd::AddProfile("work".to_owned())));
        assert!(remote_command(&Cmd::SelectProfile("work".to_owned())));
        assert!(remote_command(&Cmd::Capabilities(
            crate::capabilities::Command::SetSubagentJobs { jobs: 4 }
        )));
        assert!(!remote_command(&Cmd::SelectEnvironment(None)));
        assert!(!remote_command(&Cmd::RebuildBackend));
        assert!(!remote_command(&Cmd::PrefsChanged(Box::default())));
        assert!(!remote_command(&Cmd::EditEnvironment {
            original_name: "box".to_owned(),
            environment: crate::remote::RemoteEnvironment::empty(),
        }));
    }

    #[test]
    fn listener_refuses_to_replace_a_regular_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("broker.sock");
        std::fs::write(&path, b"keep").unwrap();
        assert!(prepare_listener(&path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"keep");
    }

    #[test]
    fn probe_rejects_a_different_protocol_version() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("broker.sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            write_wire(
                &mut stream,
                &WireMessage::Hello {
                    version: 99,
                    sent_ms: 0,
                },
            )
            .unwrap();
        });
        let error = probe(&path).unwrap_err();
        assert!(error.downcast_ref::<WireMismatch>().is_some());
        server.join().unwrap();
    }

    #[test]
    fn a_socket_guard_keeps_a_replacement_socket() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("broker.sock");
        let first = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let guard = SocketGuard::new(&path);
        std::fs::remove_file(&path).unwrap();
        // Keep the first listener open so the filesystem cannot reuse its inode.
        let second = std::os::unix::net::UnixListener::bind(&path).unwrap();
        drop(guard);
        assert!(path.exists(), "the replaced socket was unlinked");
        drop(second);
        drop(first);
    }

    #[test]
    fn a_socket_guard_removes_its_own_socket() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("broker.sock");
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        let guard = SocketGuard::new(&path);
        drop(listener);
        drop(guard);
        assert!(!path.exists());
    }
    #[test]
    fn wire_round_trip_carries_remote_image_reads() {
        let command = WireMessage::Command(Cmd::ReadImage {
            request: 7,
            workspace: PathBuf::from("/work/project"),
            src: ".rhema/shot.png".to_owned(),
        });
        let mut bytes = Vec::new();
        write_wire(&mut bytes, &command).unwrap();
        let mut reader = Cursor::new(bytes);
        let WireMessage::Command(Cmd::ReadImage {
            request,
            workspace,
            src,
        }) = read_wire(&mut reader).unwrap()
        else {
            panic!("expected a read image command");
        };
        assert_eq!(request, 7);
        assert_eq!(workspace, PathBuf::from("/work/project"));
        assert_eq!(src, ".rhema/shot.png");

        let event = WireMessage::Event(UiEvent::ImageData {
            request: 7,
            data: Some("aGVsbG8=".to_owned()),
            error: None,
        });
        let mut bytes = Vec::new();
        write_wire(&mut bytes, &event).unwrap();
        let mut reader = Cursor::new(bytes);
        let WireMessage::Event(UiEvent::ImageData {
            request,
            data,
            error,
        }) = read_wire(&mut reader).unwrap()
        else {
            panic!("expected image data");
        };
        assert_eq!(request, 7);
        assert_eq!(data.as_deref(), Some("aGVsbG8="));
        assert!(error.is_none());
    }

    #[test]
    fn legacy_wire_json_remains_readable() {
        let hello = serde_json::from_str::<WireMessage>(r#"{"hello":{"version":1}}"#).unwrap();
        assert!(matches!(
            hello,
            WireMessage::Hello {
                version: 1,
                sent_ms: 0
            }
        ));

        let command = serde_json::from_str::<WireMessage>(
            r#"{"command":{"Submit":{"prompt":"look","images":[{"media_type":"png","data":"aGVsbG8="}]}}}"#,
        )
        .unwrap();
        let WireMessage::Command(Cmd::Submit { prompt, images, .. }) = command else {
            panic!("expected the legacy submit command");
        };
        assert_eq!(prompt, "look");
        assert_eq!(images[0].inline_data(), Some("aGVsbG8="));

        let event = serde_json::from_str::<WireMessage>(
            r#"{"event":{"PromptSubmitted":{"prompt":"look","sent":[{"b64":"aGVsbG8="}],"defer":false}}}"#,
        )
        .unwrap();
        assert!(matches!(
            event,
            WireMessage::Event(UiEvent::PromptSubmitted { defer: false, .. })
        ));

        let snapshot = serde_json::from_str::<WireMessage>(
            r#"{"snapshot":{"workspace":"/work/project","backend":null,"catalog":"Idle","mcp_snapshot":null,"mcp_supported":null,"mcp_error":null,"notices":[],"rows":[],"live":null,"activity":{"subagents":[],"jobs":[]},"running":false,"awaiting_turn":false,"queued":[],"thinking":"medium","cost":0.0,"last_usage":null,"context_window":null,"checkpoint":null,"sessions":[]}}"#,
        )
        .unwrap();
        let WireMessage::Snapshot(snapshot) = snapshot else {
            panic!("expected the legacy snapshot");
        };
        assert_eq!(snapshot.workspace, PathBuf::from("/work/project"));
        assert_eq!(
            snapshot.thinking,
            rhema_core::request::ThinkingEffort::Medium
        );
    }

    #[test]
    fn old_hello_decoders_ignore_the_optional_clock() {
        #[derive(serde::Deserialize)]
        struct LegacyHello {
            version: u32,
        }

        let encoded = serde_json::to_value(WireMessage::Hello {
            version: 1,
            sent_ms: 123_000,
        })
        .unwrap();
        let legacy: LegacyHello = serde_json::from_value(encoded["hello"].clone()).unwrap();
        assert_eq!(legacy.version, 1);
    }

    #[test]
    fn session_workspace_fields_are_wire_compatible() {
        #[allow(dead_code)]
        #[derive(serde::Deserialize)]
        enum LegacyEvent {
            SessionLoaded {
                rows: serde_json::Value,
                checkpoint: serde_json::Value,
                cost: serde_json::Value,
                usage: serde_json::Value,
                model: serde_json::Value,
                thinking: serde_json::Value,
            },
        }
        #[allow(dead_code)]
        #[derive(serde::Deserialize)]
        struct LegacyRow {
            path: PathBuf,
            title: String,
            saved_ms: u64,
            active: bool,
        }

        let current = UiEvent::SessionLoaded {
            rows: Vec::new(),
            checkpoint: None,
            cost: 0.0,
            usage: None,
            model: None,
            thinking: rhema_core::request::ThinkingEffort::Medium,
            workspace: Some(PathBuf::from("/work/other")),
        };
        let encoded = serde_json::to_value(current).unwrap();
        serde_json::from_value::<LegacyEvent>(encoded).unwrap();

        let legacy = serde_json::json!({"SessionLoaded": {
            "rows": [],
            "checkpoint": null,
            "cost": 0.0,
            "usage": null,
            "model": null,
            "thinking": "medium"
        }});
        let decoded: UiEvent = serde_json::from_value(legacy).unwrap();
        assert!(matches!(
            decoded,
            UiEvent::SessionLoaded {
                workspace: None,
                ..
            }
        ));

        let row = crate::state::SessionRow {
            path: PathBuf::from("session-1"),
            title: "Saved".to_owned(),
            saved_ms: 1,
            active: false,
            workspace: Some(PathBuf::from("/work/other")),
        };
        serde_json::from_value::<LegacyRow>(serde_json::to_value(row).unwrap()).unwrap();
        let legacy_row: crate::state::SessionRow = serde_json::from_value(serde_json::json!({
            "path": "session-1",
            "title": "Saved",
            "saved_ms": 1,
            "active": false
        }))
        .unwrap();
        assert_eq!(legacy_row.workspace, None);
    }

    #[test]
    fn tool_title_fields_are_wire_compatible() {
        #[allow(dead_code)]
        #[derive(serde::Deserialize)]
        struct LegacyToolRow {
            id: String,
            name: String,
            args: String,
            output: String,
            exit: Option<i32>,
            error: bool,
            running: bool,
        }
        #[allow(dead_code)]
        #[derive(serde::Deserialize)]
        enum LegacyEvent {
            ToolCallStart { id: String, name: String },
            ToolCallName { id: String, name: String },
        }

        let row = crate::state::ToolRow {
            id: "call".into(),
            name: "tool".into(),
            title: Some("Ran a command 'cargo test'".into()),
            args: String::new(),
            output: String::new(),
            exit: None,
            error: false,
            running: false,
        };
        let legacy: LegacyToolRow =
            serde_json::from_value(serde_json::to_value(row).unwrap()).unwrap();
        assert_eq!(legacy.name, "tool");
        let row: crate::state::ToolRow = serde_json::from_value(serde_json::json!({
            "id": "call",
            "name": "bash",
            "args": "{}",
            "output": "",
            "exit": null,
            "error": false,
            "running": false
        }))
        .unwrap();
        assert_eq!(row.title, None);

        let start = UiEvent::ToolCallStart {
            id: "call".into(),
            name: "tool".into(),
            title: Some("Ran a command 'cargo test'".into()),
        };
        let legacy =
            serde_json::from_value::<LegacyEvent>(serde_json::to_value(start).unwrap()).unwrap();
        assert!(matches!(
            legacy,
            LegacyEvent::ToolCallStart { id, name } if id == "call" && name == "tool"
        ));
        let start: UiEvent = serde_json::from_value(serde_json::json!({
            "ToolCallStart": {"id": "call", "name": "bash"}
        }))
        .unwrap();
        assert!(matches!(start, UiEvent::ToolCallStart { title: None, .. }));

        let name = UiEvent::ToolCallName {
            id: "call".into(),
            name: String::new(),
            title: Some("Ran a command 'cargo test'".into()),
        };
        serde_json::from_value::<LegacyEvent>(serde_json::to_value(name).unwrap()).unwrap();
    }

    #[test]
    fn wire_writes_reject_over_limit_frames_without_partial_bytes() {
        let message = WireMessage::Event(UiEvent::Notice(
            "x".repeat(64),
            crate::state::NoticeKind::Info,
        ));
        let mut out = Vec::new();
        let Err(error) = write_wire_limited(&mut out, &message, 32) else {
            panic!("an over-limit frame must fail");
        };
        assert!(error.to_string().contains("32 byte limit"));
        assert!(out.is_empty(), "nothing partial lands on the wire");
    }

    #[test]
    fn wire_reads_stop_at_the_configured_limit() {
        let mut reader = BufReader::new(Cursor::new(vec![b'x'; 128]));
        let Err(error) = read_wire_limited(&mut reader, 32) else {
            panic!("an over-limit frame must fail");
        };
        assert!(error.to_string().contains("32 byte limit"));
    }
}
