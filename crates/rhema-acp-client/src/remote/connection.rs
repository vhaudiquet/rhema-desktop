//! Live attachment to a remote broker: reader and writer threads, commands and lifecycle.

use super::*;

/// One window's attachment to a persistent remote broker.
pub struct RemoteConnection {
    pub(crate) writer: Mutex<Option<std::sync::mpsc::Sender<crate::state::Cmd>>>,
    pub(crate) writer_thread: Mutex<Option<std::thread::JoinHandle<()>>>,
    /// An independent clone lets close interrupt a blocked writer.
    pub(crate) shutdown: Stream,
    pub(crate) reader: Mutex<Option<std::thread::JoinHandle<()>>>,
    pub(crate) shared: Arc<RemoteShared>,
    pub(crate) closed: Arc<AtomicBool>,
    pub busy: Arc<AtomicBool>,
    pub(crate) _forward: Arc<Forward>,
}
/// Writes commands off the agent worker's thread. A peer that stops reading
/// can therefore delay its own writer without delaying commands, environment
/// switches, or window shutdown.
pub(crate) fn spawn_writer(
    mut writer: Stream,
    commands: std::sync::mpsc::Receiver<crate::state::Cmd>,
    shared: Arc<RemoteShared>,
    closed: Arc<AtomicBool>,
    shutdown: Stream,
) -> Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("rhema-remote-writer".into())
        .spawn(move || {
            while let Ok(command) = commands.recv() {
                if closed.load(Ordering::Acquire) {
                    break;
                }
                if let Err(err) = crate::wire::write_wire(
                    &mut writer,
                    &crate::wire::WireMessage::Command(command),
                ) {
                    if !closed.load(Ordering::Acquire) {
                        shared.fail(format!("cannot send to the remote broker: {err:#}"));
                    }
                    let _ = shutdown.shutdown(std::net::Shutdown::Both);
                    break;
                }
            }
        })
        .context("cannot spawn the remote broker writer")
}

impl RemoteConnection {
    pub(crate) fn new(
        stream: Stream,
        forward: Arc<Forward>,
        events: std::sync::mpsc::Sender<crate::state::UiEvent>,
        waker: crate::state::Waker,
        generation: u64,
    ) -> Result<Self> {
        stream
            .set_read_timeout(Some(FORWARD_TIMEOUT))
            .context("cannot set the broker handshake timeout")?;
        stream
            .set_write_timeout(Some(WRITE_TIMEOUT))
            .context("cannot set the broker write timeout")?;
        let shutdown = stream
            .try_clone()
            .context("cannot clone the broker shutdown socket")?;
        let mut reader = BufReader::new(
            stream
                .try_clone()
                .context("cannot clone the broker socket")?,
        );
        let offset = match crate::wire::read_wire(&mut reader)? {
            crate::wire::WireMessage::Hello { version, sent_ms }
                if version == crate::wire::WIRE_VERSION =>
            {
                clock_offset(sent_ms)
            }
            crate::wire::WireMessage::Hello { version, .. } => {
                bail!(
                    "broker protocol {version} does not match desktop protocol {}",
                    crate::wire::WIRE_VERSION
                );
            }
            _ => bail!("the remote broker did not start with a hello message"),
        };
        let mut snapshot = match crate::wire::read_wire(&mut reader)? {
            crate::wire::WireMessage::Snapshot(snapshot) => snapshot,
            _ => bail!("the remote broker did not send an initial snapshot"),
        };
        rebase_snapshot(&mut snapshot, offset);
        reader
            .get_ref()
            .set_read_timeout(None)
            .context("cannot clear the broker handshake timeout")?;

        let busy = Arc::new(AtomicBool::new(false));
        let shared = Arc::new(RemoteShared {
            generation,
            gate: Mutex::new(RemoteGate::default()),
            core: Mutex::new(RemoteCore::default()),
            events,
            waker,
            busy: busy.clone(),
            failed: AtomicBool::new(false),
        });
        shared.observe_snapshot(&snapshot);
        shared.emit(crate::state::UiEvent::BackendSnapshot(snapshot));

        let closed = Arc::new(AtomicBool::new(false));
        let (writer_tx, writer_rx) = std::sync::mpsc::channel();
        let writer_shutdown = shutdown
            .try_clone()
            .context("cannot clone the broker writer shutdown socket")?;
        let writer_handle = spawn_writer(
            stream,
            writer_rx,
            shared.clone(),
            closed.clone(),
            writer_shutdown,
        )?;
        let reader_shared = shared.clone();
        let reader_closed = closed.clone();
        let reader_handle = std::thread::Builder::new()
            .name("rhema-remote-reader".into())
            .spawn(move || {
                loop {
                    match crate::wire::read_wire(&mut reader) {
                        Ok(crate::wire::WireMessage::Event(mut event)) => {
                            rebase_event(&mut event, offset);
                            reader_shared.observe(&event);
                            reader_shared.emit(event);
                        }
                        Ok(crate::wire::WireMessage::Snapshot(mut snapshot)) => {
                            rebase_snapshot(&mut snapshot, offset);
                            reader_shared.observe_snapshot(&snapshot);
                            reader_shared.emit(crate::state::UiEvent::BackendSnapshot(snapshot));
                        }
                        Ok(_) => {
                            reader_shared.fail("the remote broker sent an invalid message".into());
                            break;
                        }
                        Err(err) => {
                            if !reader_closed.load(Ordering::Relaxed) {
                                reader_shared
                                    .fail(format!("the remote broker connection failed: {err:#}"));
                            }
                            break;
                        }
                    }
                }
            })
            .context("cannot spawn the remote broker reader")?;

        Ok(Self {
            writer: Mutex::new(Some(writer_tx)),
            writer_thread: Mutex::new(Some(writer_handle)),
            shutdown,
            reader: Mutex::new(Some(reader_handle)),
            shared,
            closed,
            busy,
            _forward: forward,
        })
    }

    pub(crate) fn send(&self, command: crate::state::Cmd) -> bool {
        if self.closed.load(Ordering::Acquire) || self.shared.failed.load(Ordering::Acquire) {
            return false;
        }
        let writer = self
            .writer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .cloned();
        writer.is_some_and(|writer| writer.send(command).is_ok())
    }

    pub fn session_id(&self) -> Option<String> {
        self.shared
            .core
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .selected
            .clone()
    }

    pub fn select_session(&self, session: Option<String>) {
        {
            let mut core = self
                .shared
                .core
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            core.selected = session.clone();
        }
        let _ = self.send(crate::state::Cmd::SelectSession(session));
    }

    pub fn submit(
        &self,
        session: Option<String>,
        prompt: String,
        images: Vec<rhema_core::message::Image>,
        files: Vec<crate::state::PromptFile>,
        prompt_id: u64,
    ) {
        let id = match session.as_deref() {
            Some("") => String::new(),
            Some(id) => id.to_owned(),
            None => self.session_id().unwrap_or_default(),
        };
        let draft = id.is_empty();
        {
            let mut core = self
                .shared
                .core
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if draft {
                core.pending_new += 1;
            } else {
                core.selected = Some(id.clone());
                core.session(&id).accepted += 1;
            }
            let busy = core.busy();
            drop(core);
            self.busy.store(busy, Ordering::Relaxed);
        }
        if !self.send(crate::state::Cmd::Submit {
            prompt,
            images,
            files,
            session: Some(id.clone()),
            prompt_id,
            generation: None,
        }) {
            let mut core = self
                .shared
                .core
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if draft {
                core.pending_new = core.pending_new.saturating_sub(1);
            } else if let Some(entry) = core.sessions.get_mut(&id) {
                entry.accepted = entry.accepted.saturating_sub(1);
            }
            let busy = core.busy();
            drop(core);
            self.busy.store(busy, Ordering::Relaxed);
        }
    }

    pub fn cancel(&self) {
        let id = self.session_id().unwrap_or_default();
        {
            let mut core = self
                .shared
                .core
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            let entry = core.session(&id);
            let old_chain = entry.turn_open && !entry.automatic;
            entry.accepted = if old_chain { entry.steered + 1 } else { 0 };
            let busy = core.busy();
            drop(core);
            self.busy.store(busy, Ordering::Relaxed);
        }
        let _ = self.send(crate::state::Cmd::Cancel);
    }

    pub fn resume(&self, id: String) {
        let _ = self.send(crate::state::Cmd::Resume(PathBuf::from(id)));
    }

    pub fn new_session(&self) {
        self.begin_draft();
        let _ = self.send(crate::state::Cmd::NewSession);
    }

    pub fn new_session_in(&self, workspace: PathBuf) {
        self.begin_draft();
        let _ = self.send(crate::state::Cmd::NewSessionIn(workspace));
    }

    fn begin_draft(&self) {
        let mut core = self
            .shared
            .core
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        core.selected = None;
        let busy = core.busy();
        drop(core);
        self.busy.store(busy, Ordering::Relaxed);
    }

    pub fn set_model(&self, model: String) {
        let _ = self.send(crate::state::Cmd::SetModel(model));
    }

    pub fn set_effort(&self, effort: rhema_core::request::ThinkingEffort) {
        let _ = self.send(crate::state::Cmd::SetEffort(effort));
    }

    pub fn catalog(&self) {
        let _ = self.send(crate::state::Cmd::FetchCatalog);
    }

    pub fn mcp(&self, command: crate::mcp::Command) {
        let _ = self.send(crate::state::Cmd::Mcp(command));
    }

    pub fn activate(&self) {
        self.shared.activate();
    }

    pub(crate) fn close(&self) {
        if self.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        // Disconnect the queue as well as the socket. The writer may be
        // idle in recv or blocked in write; either case must wake for join.
        self.writer
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        self.shared.retire();
        let _ = self.shutdown.shutdown(std::net::Shutdown::Both);
        let writer = self
            .writer_thread
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(writer) = writer {
            let _ = writer.join();
        }
        let reader = self
            .reader
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(reader) = reader {
            let _ = reader.join();
        }
    }

    /// Closes only this window's attachment. The remote broker and its ACP
    /// connection stay alive.
    pub fn shutdown(&self) {
        self.close();
    }
}

impl Drop for RemoteConnection {
    fn drop(&mut self) {
        self.close();
    }
}
