//! Browser sign-in flows for provider accounts.
//!
//! The UI starts a session from a worker thread, drains its updates once
//! per frame, and cancels it when the settings dialog closes. The flow
//! construction and its tokio runtime stay here, away from the panels.

use rhema_provider::{InteractiveLogin, LoginSink};

pub use rhema_provider::{LoginInstruction, LoginUpdate};

/// A running browser sign-in, owned by the window that started it.
/// Dropping the session cancels the flow.
pub struct LoginSession {
    updates: std::sync::mpsc::Receiver<LoginUpdate>,
    cancel: Option<tokio::sync::oneshot::Sender<()>>,
}

impl LoginSession {
    /// The next update from the sign-in thread, if one is ready.
    pub fn try_recv(&self) -> Result<LoginUpdate, std::sync::mpsc::TryRecvError> {
        self.updates.try_recv()
    }

    /// Stops the flow. The receiver resolves, so the login task selects
    /// the cancellation branch and drops the flow future.
    pub fn cancel(&mut self) {
        self.cancel.take();
    }
}

/// Starts the picked provider's browser sign-in on a worker thread.
pub fn start_provider_login(
    kind: &str,
    host_id: Option<String>,
    waker: crate::state::Waker,
) -> Result<LoginSession, String> {
    if !matches!(kind, "chatgpt" | "copilot") {
        return Err(format!("{kind} has no browser sign-in"));
    }
    let (tx, updates) = std::sync::mpsc::channel();
    let (cancel_tx, cancel_rx) = tokio::sync::oneshot::channel();
    let flow_kind = kind.to_owned();
    let spawned = std::thread::Builder::new()
        .name("rhema-provider-login".to_owned())
        .spawn(move || run_provider_login(flow_kind, host_id, tx, cancel_rx, waker));
    match spawned {
        Ok(_) => Ok(LoginSession {
            updates,
            cancel: Some(cancel_tx),
        }),
        Err(err) => Err(format!("Cannot start sign in: {err}")),
    }
}

/// The ChatGPT account's agent host id, when the stored credential carries
/// one. The settings flow saves it outside the provider record.
pub fn chatgpt_host_id(credential: &str) -> Option<String> {
    rhema_provider_chatgpt::ChatGptCredential::parse(credential).ext_agent_host_id
}

fn run_provider_login(
    kind: String,
    host_id: Option<String>,
    tx: std::sync::mpsc::Sender<LoginUpdate>,
    cancel: tokio::sync::oneshot::Receiver<()>,
    waker: crate::state::Waker,
) {
    struct ChannelSink {
        tx: std::sync::mpsc::Sender<LoginUpdate>,
        waker: crate::state::Waker,
        terminal: bool,
    }
    impl LoginSink for ChannelSink {
        fn update(&mut self, update: LoginUpdate) {
            if matches!(update, LoginUpdate::Completed(_) | LoginUpdate::Failed(_)) {
                self.terminal = true;
            }
            let _ = self.tx.send(update);
            crate::state::wake(&self.waker);
        }
    }
    let flow: Box<dyn InteractiveLogin> = match kind.as_str() {
        "chatgpt" => {
            let mut login = rhema_provider_chatgpt::ChatGptLogin::new().with_open_browser(false);
            if let Some(host_id) = host_id {
                login = login.with_ext_agent_host_id(host_id);
            }
            Box::new(login)
        }
        "copilot" => Box::new(rhema_provider_copilot::CopilotLogin::new()),
        other => {
            let _ = tx.send(LoginUpdate::Failed(format!(
                "{other} has no browser sign-in"
            )));
            crate::state::wake(&waker);
            return;
        }
    };
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(err) => {
            let _ = tx.send(LoginUpdate::Failed(format!(
                "cannot start the sign-in runtime: {err}"
            )));
            crate::state::wake(&waker);
            return;
        }
    };
    let mut sink = ChannelSink {
        tx,
        waker,
        terminal: false,
    };
    let mut cancel = cancel;
    let cancelled = runtime.block_on(async {
        tokio::select! {
            _ = &mut cancel => true,
            _ = flow.run(&mut sink) => false,
        }
    });
    if !cancelled && !sink.terminal {
        sink.update(LoginUpdate::Failed(
            "the sign-in ended without returning a credential".to_owned(),
        ));
    }
}
