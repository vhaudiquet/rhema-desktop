//! The worker thread: owns the `HostAgent` and its tokio runtime,
//! drains the command channel, streams `UiEvent`s back over a plain
//! mpsc channel, and wakes the UI thread per event. The UI never
//! blocks on the worker and the worker never touches the UI's state.

#[cfg(feature = "embedded")]
use std::path::PathBuf;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};

#[cfg(feature = "embedded")]
use anyhow::{Context, Result};

#[cfg(feature = "embedded")]
use crate::config;
use crate::config::Cfg;
#[cfg(feature = "embedded")]
use crate::state::BackendInfo;
use crate::state::{Cmd, UiEvent, wake};

// The embedded agent's pieces: the crates behind the `embedded`
// feature. Without the feature the worker drives the ACP subprocess
// and carries none of them.
#[cfg(feature = "embedded")]
use crate::wire;
#[cfg(feature = "embedded")]
use rhema_core::EventSink;
#[cfg(feature = "embedded")]
use rhema_core::output::Usage;
#[cfg(feature = "embedded")]
use rhema_core::request::ThinkingEffort;
#[cfg(feature = "embedded")]
use rhema_core::{Event, ModelProvider, Session};
#[cfg(feature = "embedded")]
use rhema_host_agent::HostAgent;
#[cfg(feature = "embedded")]
use rhema_provider::Pricing;
#[cfg(feature = "embedded")]
use rhema_provider_registry as registry;

/// The worker thread's whole state.
pub struct Worker {
    cfg: Cfg,
    cmds: std::sync::mpsc::Receiver<Cmd>,
    events: Sender<UiEvent>,
    waker: Arc<Mutex<Option<rune::runtime::Waker>>>,
    #[cfg(feature = "embedded")]
    approval: Arc<ApprovalGate>,
    /// The ACP backend, when the spawn is enabled and survived the
    /// handshake. The default backend; `None` falls back to the
    /// embedded agent, when the build carries it.
    acp: Option<crate::acp::Acp>,
    /// Monotonic id for ACP candidates; the UI accepts only the latest
    /// published generation.
    generation: u64,
    // The embedded backend's state: present only when the binary
    // carries the `embedded` feature.
    #[cfg(feature = "embedded")]
    home: rhema_config::Home,
    #[cfg(feature = "embedded")]
    checkpoint: Option<PathBuf>,
    #[cfg(feature = "embedded")]
    sessions_base: PathBuf,
    #[cfg(feature = "embedded")]
    agent: Option<HostAgent>,
    #[cfg(feature = "embedded")]
    provider: Option<Arc<dyn ModelProvider>>,
    #[cfg(feature = "embedded")]
    listing: Option<Arc<dyn rhema_provider::ModelListing>>,
    #[cfg(feature = "embedded")]
    pricing: Option<Pricing>,
    #[cfg(feature = "embedded")]
    context_window: Option<u64>,
    #[cfg(feature = "embedded")]
    reasoning_levels: Vec<ThinkingEffort>,
    #[cfg(feature = "embedded")]
    vision: Option<bool>,
    #[cfg(feature = "embedded")]
    catalog_cards: Vec<rhema_provider::ModelCard>,
    #[cfg(feature = "embedded")]
    model: String,
    #[cfg(feature = "embedded")]
    thinking: ThinkingEffort,
    #[cfg(feature = "embedded")]
    cancel_flag: Option<Arc<std::sync::atomic::AtomicBool>>,
    #[cfg(feature = "embedded")]
    queued: Vec<(String, Vec<rhema_core::message::Image>)>,
    #[cfg(feature = "embedded")]
    busy: bool,
    /// The session wiring: the jobs subscription, the subagent
    /// registry, and the endpoint keepalives, held beside the agent.
    #[cfg(feature = "embedded")]
    wiring: Option<wire::SessionWiring>,
}

/// The approval gate: the desktop's counterpart of the TUI's
/// AllowAll, with an opt-in ask policy. The hook runs on the turn
/// task; it sends the request and parks on a std channel, the UI
/// answers from a button. The UI only ever drains with try_recv and
/// sends answers from handlers, so the round-trip is deadlock-free
/// (the invariants rhema-code's own bridge doc spells out).
///
/// The ACP backend answers permissions on the wire and uses none of
/// this, so the whole gate rides the `embedded` feature.
#[cfg(feature = "embedded")]
pub struct ApprovalGate {
    /// `true` while the session asks per gated call.
    #[cfg(feature = "embedded")]
    pub ask: std::sync::atomic::AtomicBool,
    /// Commands approved for the rest of the session.
    pub allowed: Mutex<std::collections::HashSet<String>>,
    /// Where requests go; installed once at boot.
    events: Mutex<Option<Sender<UiEvent>>>,
    /// The UI frame waker, so a request arriving while the window idles
    /// still produces a frame.
    waker: Mutex<Option<Arc<Mutex<Option<rune::runtime::Waker>>>>>,
}

#[cfg(feature = "embedded")]
impl ApprovalGate {
    fn new() -> Self {
        Self {
            #[cfg(feature = "embedded")]
            ask: std::sync::atomic::AtomicBool::new(false),
            allowed: Mutex::new(std::collections::HashSet::new()),
            events: Mutex::new(None),
            waker: Mutex::new(None),
        }
    }

    fn install(&self, events: Sender<UiEvent>, waker: Arc<Mutex<Option<rune::runtime::Waker>>>) {
        *self
            .events
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(events);
        *self
            .waker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(waker);
    }

    fn wake(&self) {
        if let Some(waker) = self
            .waker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
        {
            wake(waker);
        }
    }
}

#[cfg(feature = "embedded")]
impl rhema_host_agent::Approval for ApprovalGate {
    fn approve(&self, call: &rhema_core::ToolCall) -> bool {
        if !self.ask.load(std::sync::atomic::Ordering::Relaxed) {
            return true;
        }
        // The gate reads bash-shaped calls; other tools run ungated,
        // the shell being the isolation boundary.
        if call.name != "bash" {
            return true;
        }
        let command = call
            .args
            .get("command")
            .and_then(|c| c.as_str())
            .unwrap_or("")
            .to_owned();
        if command.is_empty() {
            return true;
        }
        {
            let allowed = self
                .allowed
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if allowed.contains(&command) {
                return true;
            }
        }
        let (answer_tx, answer_rx) = std::sync::mpsc::channel::<crate::state::PermissionChoice>();
        {
            let events = self
                .events
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(events) = events.as_ref() else {
                return true;
            };
            // Unbounded send: cannot block, cannot fail while the UI lives.
            if events
                .send(UiEvent::Approval {
                    command: command.clone(),
                    answer: answer_tx,
                })
                .is_err()
            {
                // The UI is gone; fail open rather than hang the turn.
                return true;
            }
        }
        self.wake();
        match answer_rx.recv() {
            Ok(crate::state::PermissionChoice::Allow)
            | Ok(crate::state::PermissionChoice::AllowAlways) => true,
            Ok(crate::state::PermissionChoice::Deny) => false,
            // The answerer dropped (window closed): decline, fail-safe.
            Err(_) => false,
        }
    }
}

/// Starts the worker thread; returns the UI-side ends.
pub fn start(
    cfg: Cfg,
    waker: Arc<Mutex<Option<rune::runtime::Waker>>>,
) -> (
    std::sync::mpsc::Sender<Cmd>,
    std::sync::mpsc::Receiver<UiEvent>,
) {
    let (cmd_tx, cmd_rx) = std::sync::mpsc::channel::<Cmd>();
    let (event_tx, event_rx) = std::sync::mpsc::channel::<UiEvent>();
    #[cfg(feature = "embedded")]
    let gate = Arc::new(ApprovalGate::new());
    #[cfg(feature = "embedded")]
    let worker = Worker {
        cmds: cmd_rx,
        events: event_tx.clone(),
        waker: waker.clone(),
        approval: gate.clone(),
        acp: None,
        generation: 0,
        home: cfg.home.clone(),
        sessions_base: config::sessions_base(&cfg.home),
        cfg,
        checkpoint: None,
        agent: None,
        provider: None,
        listing: None,
        pricing: None,
        context_window: None,
        reasoning_levels: Vec::new(),
        vision: None,
        catalog_cards: Vec::new(),
        model: String::new(),
        thinking: ThinkingEffort::Medium,
        cancel_flag: None,
        queued: Vec::new(),
        busy: false,
        wiring: None,
    };
    #[cfg(not(feature = "embedded"))]
    let worker = Worker {
        cmds: cmd_rx,
        events: event_tx.clone(),
        waker: waker.clone(),
        acp: None,
        generation: 0,
        cfg,
    };
    #[cfg(feature = "embedded")]
    gate.install(event_tx, waker);
    std::thread::Builder::new()
        .name("rhema-agent".into())
        .spawn(move || worker.run())
        .expect("spawn the agent worker");
    (cmd_tx, event_rx)
}

impl Worker {
    fn run(mut self) {
        // The ACP connection and the agent's own turn tasks share the
        // runtime when the subprocess backend runs; four workers keep
        // a parked approval from starving the dispatch.
        let workers = if crate::acp::enabled() { 4 } else { 2 };
        let rt = match tokio::runtime::Builder::new_multi_thread()
            .worker_threads(workers)
            .enable_all()
            .build()
        {
            Ok(rt) => rt,
            Err(err) => {
                let _ = self.events.send(UiEvent::Notice(
                    format!("cannot start the async runtime: {err}"),
                    crate::state::NoticeKind::Error,
                ));
                wake(&self.waker);
                return;
            }
        };

        // The window opened on the light config; resolve the profile
        // with the secret store now and hand the full one to the view.
        match crate::config::Cfg::boot(&self.cfg.workspace) {
            Ok(cfg) => {
                let _ = self.events.send(UiEvent::Booted(Box::new(cfg.clone())));
                self.cfg = cfg;
            }
            Err(err) => {
                let _ = self.events.send(UiEvent::Notice(
                    format!("config: {err:#}"),
                    crate::state::NoticeKind::Error,
                ));
            }
        }
        // The ACP subprocess is the default backend; its handshake
        // emits its own backend and session events. The embedded
        // agent serves when asked (RHEMA_DESKTOP_ACP=0) or as the
        // fallback, when the build carries it.
        if crate::acp::enabled() {
            match self.start_acp(rt.handle()) {
                Ok(handle) => {
                    self.acp = Some(handle);
                    loop {
                        match self.cmds.recv_timeout(crate::state::IDLE_TICK) {
                            Ok(cmd) => self.dispatch(&rt, cmd),
                            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                        }
                        wake(&self.waker);
                    }
                    // The embedded boot below takes over when this
                    // build carries it; without the feature there is
                    // nothing to skip.
                    #[cfg(feature = "embedded")]
                    return;
                }
                Err(err) => {
                    let _ = self.events.send(UiEvent::Notice(
                        format!("ACP agent unavailable ({err:#})"),
                        crate::state::NoticeKind::Error,
                    ));
                    #[cfg(not(feature = "embedded"))]
                    {
                        let _ = self.events.send(UiEvent::BackendFailed(format!(
                            "the ACP agent cannot start ({err:#}); this build has no \
                             embedded agent"
                        )));
                        // Keep draining so Shutdown and the settings
                        // commands still land.
                        loop {
                            match self.cmds.recv_timeout(crate::state::IDLE_TICK) {
                                Ok(cmd) => self.dispatch(&rt, cmd),
                                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                            }
                            wake(&self.waker);
                        }
                    }
                }
            }
        }
        #[cfg(feature = "embedded")]
        {
            let _ = self.events.send(UiEvent::BackendGeneration(0));
            match self.resolve_backend() {
                Ok(info) => {
                    let _ = self.events.send(UiEvent::BackendReady(info));
                }
                Err(err) => {
                    let _ = self.events.send(UiEvent::BackendFailed(format!("{err:#}")));
                }
            }
            self.refresh_sessions();
            wake(&self.waker);

            loop {
                match self.cmds.recv_timeout(crate::state::IDLE_TICK) {
                    Ok(cmd) => self.dispatch(&rt, cmd),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                }
                self.drain_jobs();
                wake(&self.waker);
            }
        }
    }

    /// One command's handling, the loop body.
    fn dispatch(&mut self, rt: &tokio::runtime::Runtime, cmd: Cmd) {
        // Without the embedded feature the ACP backend is the only
        // one; a failed spawn still routes here (it no-ops).
        #[cfg(not(feature = "embedded"))]
        let _ = rt;
        // A live ACP backend takes every command; the embedded engine
        // serves only when the subprocess is absent.
        #[cfg(feature = "embedded")]
        if self.acp.is_none() {
            match cmd {
                Cmd::Submit { prompt, images } => {
                    self.queued.push((prompt, images));
                    // Every queued prompt is its own turn, in order.
                    while let Some((prompt, images)) = self.next_prompt() {
                        self.run_turn(rt, prompt, images);
                    }
                }
                Cmd::Cancel => {
                    self.queued.clear();
                    if let Some(cancel) = self.cancel_flag.clone() {
                        cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                    }
                }
                Cmd::Resume(path) => self.resume(path),
                Cmd::NewSession => self.new_session(),
                Cmd::SetModel(model) => self.set_model(model),
                Cmd::FetchCatalog => self.fetch_catalog(rt),
                Cmd::Mcp(command) => {
                    let _ = self.events.send(UiEvent::McpFailed {
                        error: "MCP settings need the ACP backend in this build".to_owned(),
                        action: command.action(),
                    });
                }
                Cmd::RebuildBackend => {
                    self.queued.clear();
                    let _ = self.events.send(UiEvent::BackendGeneration(0));
                    match self.resolve_backend() {
                        Ok(info) => {
                            let _ = self.events.send(UiEvent::BackendReady(info));
                        }
                        Err(err) => {
                            let _ = self.events.send(UiEvent::BackendFailed(format!("{err:#}")));
                        }
                    }
                    self.refresh_sessions();
                }
                Cmd::AllowAlways(command) => {
                    self.approval
                        .allowed
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .insert(command);
                }
            }
            return;
        }
        self.dispatch_acp(rt, cmd);
    }

    /// A command on the ACP backend: forward it. The agent parks
    /// prompts, and the UI holds queued bubbles until each turn starts.
    /// Actions the embedded path refuses mid-turn stay refused here.
    fn dispatch_acp(&mut self, rt: &tokio::runtime::Runtime, cmd: Cmd) {
        let Some(acp) = self.acp.as_ref() else {
            match cmd {
                Cmd::Mcp(command) => {
                    let _ = self.events.send(UiEvent::McpFailed {
                        error: "the ACP agent is not connected".to_owned(),
                        action: command.action(),
                    });
                }
                Cmd::Submit { .. } => {
                    let _ = self.events.send(UiEvent::TurnDone {
                        ok: false,
                        error: Some("the ACP agent is not connected".to_owned()),
                        cost: 0.0,
                    });
                }
                _ => {
                    let _ = self.events.send(UiEvent::Notice(
                        "the ACP agent is not connected".to_owned(),
                        crate::state::NoticeKind::Error,
                    ));
                }
            }
            wake(&self.waker);
            return;
        };
        match cmd {
            Cmd::Submit { prompt, images } => acp.submit(prompt, images),
            Cmd::Cancel => acp.cancel(),
            Cmd::Resume(_) | Cmd::NewSession | Cmd::SetModel(_) | Cmd::RebuildBackend
                if self.busy_running() =>
            {
                let _ = self.events.send(UiEvent::Notice(
                    "wait for the current turn before changing the session or model".to_owned(),
                    crate::state::NoticeKind::Error,
                ));
                wake(&self.waker);
            }
            Cmd::Resume(path) => acp.resume(path.to_string_lossy().into_owned()),
            Cmd::NewSession => acp.new_session(),
            Cmd::SetModel(qualified) => acp.set_model(qualified),
            Cmd::FetchCatalog => acp.catalog(),
            Cmd::Mcp(command) => acp.mcp(command),
            Cmd::RebuildBackend => self.restart_acp(rt),
            // "Always allow" already rode the wire's answer; the
            // desktop's session set is the embedded gate's.
            Cmd::AllowAlways(_) => {}
        }
    }

    /// Whether a turn is live: the worker's own marker on the
    /// embedded path, the connection's Running/Idle mirror on ACP.
    fn busy_running(&self) -> bool {
        match self.acp.as_ref() {
            Some(acp) => acp.busy.load(std::sync::atomic::Ordering::Relaxed),
            #[cfg(feature = "embedded")]
            None => self.busy,
            #[cfg(not(feature = "embedded"))]
            None => false,
        }
    }

    /// Starts a candidate without publishing its events. Success puts
    /// the generation boundary in the UI queue before the buffered
    /// handshake events; failure leaves the current generation live.
    fn start_acp(
        &mut self,
        handle: &tokio::runtime::Handle,
    ) -> std::result::Result<crate::acp::Acp, anyhow::Error> {
        self.generation += 1;
        let generation = self.generation;
        let acp = crate::acp::Acp::start_generated(
            handle,
            self.cfg.workspace.clone(),
            self.events.clone(),
            self.waker.clone(),
            generation,
        )?;
        let _ = self.events.send(UiEvent::BackendGeneration(generation));
        acp.activate();
        wake(&self.waker);
        Ok(acp)
    }

    /// Spawns and handshakes a fresh ACP subprocess before shutting
    /// down the old one. A failed restart leaves the current client live.
    fn restart_acp(&mut self, rt: &tokio::runtime::Runtime) {
        match self.start_acp(rt.handle()) {
            Ok(new) => {
                if let Some(old) = self.acp.replace(new) {
                    old.shutdown();
                }
            }
            Err(err) => {
                let _ = self.events.send(UiEvent::Notice(
                    format!("ACP agent restart failed ({err:#}); keeping the current session"),
                    crate::state::NoticeKind::Error,
                ));
            }
        }
    }
}

#[cfg(feature = "embedded")]
impl Worker {
    /// Pushes finished-job notices to the UI, whatever turn is
    /// running; the lines stay pending for the steering drain until a
    /// take retires them. While a turn runs, notification lines
    /// belong to the driver's steering, so only the notices land
    /// here.
    fn drain_jobs(&mut self) {
        let Some(wiring) = self.wiring.as_ref() else {
            return;
        };
        let Some(jobs) = wiring.jobs.as_ref() else {
            return;
        };
        for finished in jobs.take_finished() {
            let kind = match finished.exit_code {
                Some(0) => crate::state::NoticeKind::Info,
                _ => crate::state::NoticeKind::Error,
            };
            let _ = self.events.send(UiEvent::Notice(finished.line, kind));
        }
    }

    fn next_prompt(&mut self) -> Option<(String, Vec<rhema_core::message::Image>)> {
        if self.busy {
            return None;
        }
        if self.agent.is_none() && self.build_agent(None).is_err() {
            let err = "no usable provider; open Settings → Providers".to_owned();
            let _ = self
                .events
                .send(UiEvent::Notice(err, crate::state::NoticeKind::Error));
            self.queued.clear();
            return None;
        }
        if self.queued.is_empty() {
            None
        } else {
            Some(self.queued.remove(0))
        }
    }

    fn run_turn(
        &mut self,
        rt: &tokio::runtime::Runtime,
        mut prompt: String,
        images: Vec<rhema_core::message::Image>,
    ) {
        // The idle path for finished background jobs: their
        // notification lines ride as this turn's prompt (the take
        // retires them, so the steering drain will not repeat them
        // mid-turn). While a turn runs, steering owns the lines.
        if let Some(lines) = self
            .wiring
            .as_ref()
            .and_then(|w| w.jobs.as_ref())
            .map(|jobs| jobs.take_notifications())
            .filter(|lines| !lines.is_empty())
        {
            prompt = format!("{}\n\n{}", lines.join("\n"), prompt);
        }
        self.busy = true;
        let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.cancel_flag = Some(cancel.clone());
        let _ = self.events.send(UiEvent::TurnStart);
        let waker = self.waker.clone();
        let events = self.events.clone();
        let agent = self.agent.as_mut().expect("agent built before a turn");
        let result = rt.block_on(async {
            let mut sink = Sink {
                events,
                waker: waker.clone(),
            };
            if images.is_empty() {
                agent.turn_with_cancel(prompt, &mut sink, cancel).await
            } else {
                let message = rhema_core::message::Message::text_with_images(
                    rhema_core::message::Role::User,
                    prompt,
                    images,
                );
                agent
                    .turn_message_with_cancel(message, &mut sink, cancel)
                    .await
            }
        });
        self.busy = false;
        self.cancel_flag = None;
        let (ok, error) = match result {
            Ok(_output) => (true, None),
            Err(err) => (false, Some(format!("{err}"))),
        };
        let cost = self
            .agent
            .as_ref()
            .map(|agent| agent.session().cost_usd)
            .unwrap_or(0.0);
        // Durable before the UI learns of the finish.
        self.save_session();
        let _ = self.events.send(UiEvent::TurnDone { ok, error, cost });
        self.refresh_sessions();
        wake(&self.waker);
    }

    /// Resolves the profile's active instance into a built backend.
    /// The agent build stays with the caller, which decides whether
    /// the running session carries over.
    fn resolve_provider(&mut self) -> Result<BackendInfo> {
        let profile = self.cfg.profile();
        let kind = config::profile_can_serve(&profile, Some(self.secrets().as_ref()))
            .context("no provider with usable credentials; open Settings → Providers")?;
        let key = profile.api_key(&kind, Some(self.secrets().as_ref()));
        let llama_url = profile.llama_cpp_url();
        let (base_url, api, upstream) = match profile.instance_for_provider(&kind) {
            Some((_, instance)) => (
                profile.instance_url(instance),
                instance.api.as_ref().map(|api| api.as_str()),
                instance
                    .upstream
                    .as_ref()
                    .and_then(|up| up.provider_object()),
            ),
            None => (None, None, None),
        };
        let model = profile.model.clone().unwrap_or_default();
        let thinking = match profile.thinking_effort() {
            ThinkingEffort::Default => ThinkingEffort::Medium,
            other => other,
        };
        let built = registry::build(
            &kind,
            key.as_deref(),
            Some(&llama_url),
            base_url.as_deref(),
            api,
            upstream.as_ref(),
        )
        .context("cannot build the provider")?;
        self.provider = Some(Arc::new(rhema_provider::Retrying::new(built.provider)));
        self.listing = Some(built.listing);
        self.model = model.clone();
        self.thinking = thinking;
        self.pricing = None;
        self.context_window = None;
        self.reasoning_levels = Vec::new();
        self.vision = None;
        self.catalog_cards.clear();
        // Fresh knowledge, then the agent on top of it.
        if let Some(listing) = self.listing.clone() {
            let fetched = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .ok()
                .and_then(|rt| rt.block_on(listing.list_models()).ok());
            if let Some(cards) = fetched {
                self.catalog_cards = cards.clone();
                let card = cards.iter().find(|c| c.id == self.model).cloned();
                if let Some(card) = card {
                    self.context_window = card.input_token_limit;
                    self.vision = card.supports_vision;
                    self.reasoning_levels = card.reasoning_levels.clone();
                    self.pricing = card.pricing;
                }
            }
        }
        Ok(BackendInfo {
            kind,
            instance: profile.instance.clone(),
            model: (!model.is_empty()).then_some(model),
            vision: self.vision,
        })
    }

    /// Resolves the profile's provider into a built backend and
    /// rebuilds the agent over it, a fresh conversation.
    fn resolve_backend(&mut self) -> Result<BackendInfo> {
        let info = self.resolve_provider()?;
        self.build_agent(None)?;
        self.allocate_checkpoint();
        Ok(info)
    }

    fn secrets(&self) -> Arc<dyn rhema_config::secrets::SecretStore> {
        self.home.secret_store()
    }

    /// Builds the agent over the current provider and model, on the
    /// full session wiring: jobs, vision, search, decision, MCP, the
    /// environment probe, USER.md, and the subagent tool with the
    /// steering chain. `session` replaces the fresh conversation when
    /// resuming. The wiring is rebuilt whole each time, so a model
    /// switch or a resume rewires the session exactly like the TUI's
    /// own session assembly, and the previous wiring's handles drop
    /// (the old jobs stream closes, the old endpoint socket goes).
    fn build_agent(&mut self, session: Option<Session>) -> Result<()> {
        let provider = self
            .provider
            .clone()
            .context("no provider resolved; nothing to build the agent on")?;
        // The checkpoint exists before the wiring reads its tag, so
        // the jobs tag and the sticky-routing id are stable from the
        // first build.
        self.allocate_checkpoint();
        let tag = self
            .checkpoint
            .as_deref()
            .and_then(wire::tag_from_path)
            .unwrap_or_else(wire::fallback_tag);
        let (config, wiring) = wire::session_wire(wire::SessionSpec {
            provider,
            model: self.model.clone(),
            workspace: self.cfg.workspace.clone(),
            approval: self.approval.clone(),
            thinking: self.thinking,
            reasoning_levels: self.reasoning_levels.clone(),
            supports_vision: self.vision,
            session_id: self.session_id(),
            tag,
            disabled_skills: self.cfg.doc.settings.skills_disabled.clone(),
            disabled_mcp: self.cfg.doc.settings.disabled_mcp_servers.clone(),
            subagent_jobs: self.cfg.doc.settings.subagent_jobs,
            profile: self.cfg.profile(),
            secrets: Some(self.secrets()),
            events: self.events.clone(),
            waker: self.waker.clone(),
        });
        let agent = match session {
            Some(session) => HostAgent::from_session(config, session)
                .context("cannot rebuild the agent over the resumed session")?,
            None => HostAgent::new(config).context("cannot build the agent")?,
        };
        self.agent = Some(agent);
        self.wiring = Some(wiring);
        Ok(())
    }

    fn session_id(&self) -> Option<String> {
        self.checkpoint
            .as_ref()
            .and_then(|path| path.file_stem().map(|s| s.to_string_lossy().into_owned()))
    }

    /// Allocates the checkpoint path before the first turn, so a
    /// session that speaks has a home and the sticky-routing id is
    /// stable from the first request.
    fn allocate_checkpoint(&mut self) {
        if self.checkpoint.is_none() {
            self.checkpoint =
                config::next_session_path(&self.sessions_base, &self.cfg.workspace).ok();
        }
    }

    fn set_model(&mut self, qualified: String) {
        if self.busy {
            let _ = self.events.send(UiEvent::Notice(
                "a turn is running; the model switches after it".into(),
                crate::state::NoticeKind::Error,
            ));
            return;
        }
        let profile = self.cfg.profile().clone();
        let Some((instance, kind, bare)) = split_qualified(&profile, &qualified) else {
            let _ = self.events.send(UiEvent::Notice(
                format!("{qualified} names no logged-in instance"),
                crate::state::NoticeKind::Error,
            ));
            wake(&self.waker);
            return;
        };
        if self.cfg.set_active_model(&instance, &kind, &bare).is_err() {
            let _ = self.events.send(UiEvent::Notice(
                "cannot save the model choice".into(),
                crate::state::NoticeKind::Error,
            ));
        }
        // The provider rebuild keeps the running session: the
        // conversation is the user's, the model is a dial.
        let session = self.agent.as_ref().map(|agent| agent.session().clone());
        self.provider = None;
        self.listing = None;
        let built = self
            .resolve_provider()
            .and_then(|info| self.build_agent(session).map(|()| info));
        let switched = built.is_ok();
        let _ = self.events.send(match built {
            Ok(info) => UiEvent::BackendReady(info),
            Err(err) => UiEvent::Notice(
                format!("cannot switch to {qualified}: {err:#}"),
                crate::state::NoticeKind::Error,
            ),
        });
        if switched {
            let _ = self.events.send(UiEvent::ModelChanged(qualified));
        }
        wake(&self.waker);
    }

    fn fetch_catalog(&mut self, rt: &tokio::runtime::Runtime) {
        let profile = self.cfg.profile().clone();
        if profile.instances.is_empty() {
            let _ = self
                .events
                .send(UiEvent::CatalogFailed("no provider is logged in".into()));
            wake(&self.waker);
            return;
        }
        let current = format!(
            "{}/{}",
            profile.instance.as_deref().unwrap_or(""),
            profile.model.as_deref().unwrap_or("")
        );
        let llama_url = profile.llama_cpp_url();
        let secrets = self.secrets();
        let mut rows: Vec<crate::state::ModelRow> = Vec::new();
        let mut failures: Vec<String> = Vec::new();
        for (name, instance) in &profile.instances {
            let key = instance.api_key.clone().or_else(|| {
                instance
                    .secret_ref
                    .as_deref()
                    .and_then(|id| secrets.get(id).ok().flatten())
            });
            let upstream = instance
                .upstream
                .as_ref()
                .and_then(|up| up.provider_object());
            let built = registry::build(
                &instance.provider,
                key.as_deref(),
                Some(&llama_url),
                instance.base_url.as_deref(),
                instance.api.as_ref().map(|api| api.as_str()),
                upstream.as_ref(),
            );
            let listing = match built {
                Ok(built) => built.listing,
                Err(err) => {
                    failures.push(format!("{name}: {err:#}"));
                    continue;
                }
            };
            match rt.block_on(listing.list_models()) {
                Ok(cards) => {
                    for card in cards {
                        let selected = current == format!("{name}/{}", card.id);
                        rows.push(crate::state::ModelRow {
                            card,
                            instance: name.clone(),
                            selected,
                        });
                    }
                }
                Err(err) => failures.push(format!("{name}: {err:#}")),
            }
        }
        rows.sort_by(|a, b| {
            (&a.instance, &a.card.display_name).cmp(&(&b.instance, &b.card.display_name))
        });
        if rows.is_empty() {
            let text = if failures.is_empty() {
                "no models came back".to_owned()
            } else {
                failures.join("; ")
            };
            let _ = self.events.send(UiEvent::CatalogFailed(text));
        } else {
            let _ = self.events.send(UiEvent::Catalog(rows));
        }
        wake(&self.waker);
    }

    fn refresh_sessions(&self) {
        let active = self.checkpoint.clone();
        let rows = config::list_sessions(&self.sessions_base)
            .into_iter()
            .map(|file| {
                let active_here = active
                    .as_ref()
                    .map(|mine| mine == &file.path)
                    .unwrap_or(false);
                crate::state::SessionRow {
                    path: file.path,
                    title: file.title.unwrap_or_else(|| "Saved session".into()),
                    saved_ms: file.saved_ms,
                    active: active_here,
                }
            })
            .collect();
        let _ = self.events.send(UiEvent::Sessions(rows));
    }

    fn resume(&mut self, path: PathBuf) {
        if self.busy {
            let _ = self.events.send(UiEvent::Notice(
                "a turn is running; wait for it or cancel it".into(),
                crate::state::NoticeKind::Error,
            ));
            return;
        }
        match HostAgent::load_session_from(&path) {
            Ok(session) => {
                let cost = session.cost_usd;
                let usage = last_usage_of(&session);
                self.checkpoint = Some(path.clone());
                match self.build_agent(Some(session)) {
                    Ok(()) => {
                        let rows = crate::transcript::rows_from_history(
                            self.agent.as_ref().expect("built").session(),
                        );
                        let _ = self.events.send(UiEvent::SessionLoaded {
                            rows,
                            checkpoint: Some(path),
                            cost,
                            usage,
                            model: (!self.model.is_empty()).then(|| self.model.clone()),
                            thinking: self.thinking,
                        });
                        self.refresh_sessions();
                    }
                    Err(err) => {
                        self.checkpoint = None;
                        let _ = self.events.send(UiEvent::Notice(
                            format!("resume failed: {err:#}"),
                            crate::state::NoticeKind::Error,
                        ));
                    }
                }
            }
            Err(err) => {
                let _ = self.events.send(UiEvent::Notice(
                    format!("cannot resume {}: {err}", path.display()),
                    crate::state::NoticeKind::Error,
                ));
            }
        }
    }

    fn new_session(&mut self) {
        if self.busy {
            let _ = self.events.send(UiEvent::Notice(
                "a turn is running; wait for it or cancel it".into(),
                crate::state::NoticeKind::Error,
            ));
            return;
        }
        self.checkpoint = None;
        if self.provider.is_some() {
            self.allocate_checkpoint();
            if let Err(err) = self.build_agent(None) {
                let _ = self.events.send(UiEvent::Notice(
                    format!("{err:#}"),
                    crate::state::NoticeKind::Error,
                ));
            }
        }
        let _ = self.events.send(UiEvent::SessionLoaded {
            rows: Vec::new(),
            checkpoint: self.checkpoint.clone(),
            cost: 0.0,
            usage: None,
            model: (!self.model.is_empty()).then(|| self.model.clone()),
            thinking: self.thinking,
        });
        self.refresh_sessions();
    }

    fn save_session(&mut self) {
        self.allocate_checkpoint();
        let Some(path) = self.checkpoint.clone() else {
            return;
        };
        let Some(agent) = self.agent.as_ref() else {
            return;
        };
        if agent.session().history.is_empty() {
            return;
        }
        let _ = agent.save_session_to(&path);
    }
}

/// The turn's event sink: forwards every engine event to the UI and
/// wakes its frame loop.
#[cfg(feature = "embedded")]
struct Sink {
    events: Sender<UiEvent>,
    waker: Arc<Mutex<Option<rune::runtime::Waker>>>,
}

#[cfg(feature = "embedded")]
impl EventSink for Sink {
    fn emit(&mut self, event: Event<'_>) {
        let ui = match event {
            Event::StepStart { iteration } => UiEvent::StepStart { iteration },
            Event::ThinkingDelta(text) => UiEvent::ThinkingDelta(text.to_owned()),
            Event::TextDelta(text) => UiEvent::TextDelta(text.to_owned()),
            Event::ToolCallStart { id, name } => UiEvent::ToolCallStart {
                id: id.to_owned(),
                name: name.to_owned(),
            },
            Event::ToolCallArgsDelta { id, delta } => UiEvent::ToolCallArgsDelta {
                id: id.to_owned(),
                delta: delta.to_owned(),
            },
            Event::ToolOutputDelta { id, chunk } => UiEvent::ToolOutputDelta {
                id: id.to_owned(),
                chunk: chunk.to_owned(),
            },
            Event::ToolStatus { id, status } => UiEvent::ToolStatusNote {
                id: id.to_owned(),
                note: format!("{status:?}"),
            },
            Event::ToolResult {
                id,
                content,
                is_error,
                code,
            } => UiEvent::ToolResult {
                id: id.to_owned(),
                content: content.to_owned(),
                is_error,
                code,
            },
            Event::Usage(usage) => UiEvent::Usage(usage),
            Event::RetryWait {
                error,
                delay,
                attempt,
                total,
            } => UiEvent::RetryWait {
                error: error.to_owned(),
                delay_ms: delay.as_millis() as u64,
                attempt,
                total,
            },
            Event::StepEnd { usage, .. } => UiEvent::StepEnd { usage },
            _ => return,
        };
        let _ = self.events.send(ui);
        wake(&self.waker);
    }
}

#[cfg(feature = "embedded")]
fn last_usage_of(session: &Session) -> Option<Usage> {
    let stats = session.usage_stats.as_object()?;
    let last = stats.get("last_turn")?;
    serde_json::from_value(last.clone()).ok()
}

/// Splits a qualified `instance/model-id` pick into the instance name,
/// its kind, and the bare model id. The instance name matches as a
/// prefix (model ids carry their own slashes); the longest name wins.
/// A bare id falls back to the profile's active instance.
#[cfg(feature = "embedded")]
fn split_qualified(
    profile: &rhema_config::Profile,
    qualified: &str,
) -> Option<(String, String, String)> {
    let mut names: Vec<&String> = profile.instances.keys().collect();
    names.sort_by_key(|name| std::cmp::Reverse(name.len()));
    for name in names {
        let rest = qualified.strip_prefix(name.as_str())?;
        if let Some(bare) = rest.strip_prefix('/') {
            let kind = profile.instances.get(name)?.provider.clone();
            return Some((name.clone(), kind, bare.to_owned()));
        }
    }
    // Bare model id: the profile's active instance serves it.
    let instance = profile.instance.as_deref()?;
    let instance_profile = profile.instances.get(instance)?;
    Some((
        instance.to_owned(),
        instance_profile.provider.clone(),
        qualified.to_owned(),
    ))
}
