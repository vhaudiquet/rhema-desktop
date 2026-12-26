//! Local SSH forwarding endpoint and its process lifecycle.

use super::*;

/// The local end of one SSH forward. On Unix it is a socket path in a
/// private temp directory; Windows forwards a loopback TCP port because
/// std has no Unix socket type there.
pub(crate) struct ForwardEndpoint {
    #[cfg(unix)]
    // TempDir creates a mode-0700 parent. The forwarded socket therefore
    // cannot be opened by another local user while the attachment is live.
    _local_dir: tempfile::TempDir,
    #[cfg(unix)]
    socket: PathBuf,
    #[cfg(windows)]
    address: std::net::SocketAddr,
}

impl ForwardEndpoint {
    pub(crate) fn new() -> Result<Self> {
        #[cfg(unix)]
        {
            let local_dir = private_tempdir()?;
            let socket = local_dir.path().join("broker.sock");
            Ok(Self {
                _local_dir: local_dir,
                socket,
            })
        }
        #[cfg(windows)]
        {
            // Hold the port only long enough to learn a free one; SSH binds
            // it next. A lost race shows up as a forward exit and reconnect.
            let listener = std::net::TcpListener::bind(("127.0.0.1", 0))
                .context("cannot pick a local port for the SSH forward")?;
            let address = listener
                .local_addr()
                .context("cannot read the local forward port")?;
            drop(listener);
            Ok(Self { address })
        }
    }

    /// The forwarding specification for `ssh -L`.
    fn forwarding(&self, remote_socket: &str) -> String {
        #[cfg(unix)]
        let local = self.socket.to_string_lossy().into_owned();
        #[cfg(windows)]
        let local = self.address.to_string();
        format!("{local}:{remote_socket}")
    }

    fn connect(&self) -> std::io::Result<Stream> {
        #[cfg(unix)]
        {
            Stream::connect(&self.socket)
        }
        #[cfg(windows)]
        {
            Stream::connect_tcp(self.address)
        }
    }

    fn cleanup(&self) {
        #[cfg(unix)]
        let _ = std::fs::remove_file(&self.socket);
    }
}

/// Owns one local SSH forward. Drop closes only this attachment.
pub(crate) struct Forward {
    pub(crate) child: Mutex<Option<Child>>,
    pub(crate) local: ForwardEndpoint,
    pub(crate) stderr: Arc<Mutex<String>>,
    pub(crate) stderr_drain: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl Forward {
    fn stderr(&self) -> String {
        // The exit may be observed before the reader thread has drained
        // the pipe. Give it a short moment so the reported error is not
        // empty; an inherited pipe that never closes only costs the wait.
        {
            let mut slot = self
                .stderr_drain
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if let Some(handle) = slot.as_ref() {
                let deadline = Instant::now() + Duration::from_millis(200);
                while !handle.is_finished() && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(5));
                }
                if handle.is_finished()
                    && let Some(handle) = slot.take()
                {
                    let _ = handle.join();
                }
            }
        }
        self.stderr
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl Drop for Forward {
    fn drop(&mut self) {
        if let Ok(mut slot) = self.child.lock()
            && let Some(mut child) = slot.take()
        {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.local.cleanup();
    }
}
/// A random mode-0700 directory keeps the local forward private even on
/// tempfile versions whose default directory mode is 0777 minus the umask.
#[cfg(any(unix, test))]
pub(crate) fn private_tempdir() -> Result<tempfile::TempDir> {
    let mut builder = tempfile::Builder::new();
    builder.prefix("rhema-desktop-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    builder
        .tempdir()
        .context("cannot create a private directory for the SSH forward")
}

/// Builds the forward without letting SSH config clear its explicit `-L`.
pub(crate) fn forward_command(environment: &RemoteEnvironment, forwarding: &str) -> Command {
    let mut command = ssh_command(environment);
    command
        .arg("-N")
        .arg("-o")
        .arg("ClearAllForwardings=no")
        .arg("-o")
        .arg("StreamLocalBindUnlink=yes")
        .arg("-L")
        .arg(forwarding)
        .arg(&environment.host);
    command
}

/// Starts the forward and waits until its local socket accepts broker bytes.
pub(crate) fn forward(
    environment: &RemoteEnvironment,
    remote_socket: &str,
    events: std::sync::mpsc::Sender<crate::state::UiEvent>,
    waker: crate::state::Waker,
    generation: u64,
) -> Result<RemoteConnection> {
    let local = ForwardEndpoint::new()?;
    let mut child = forward_command(environment, &local.forwarding(remote_socket))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .context("cannot start the SSH forward")?;
    let stderr = Arc::new(Mutex::new(String::new()));
    let mut pipe = child.stderr.take().expect("the forward pipes stderr");
    let captured = stderr.clone();
    let drain = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = pipe.read_to_end(&mut bytes);
        *captured.lock().unwrap_or_else(PoisonError::into_inner) =
            String::from_utf8_lossy(&bytes).into_owned();
    });
    let forward = Arc::new(Forward {
        child: Mutex::new(Some(child)),
        local,
        stderr,
        stderr_drain: Mutex::new(Some(drain)),
    });
    let started = Instant::now();
    loop {
        match forward.local.connect() {
            Ok(stream) => {
                return RemoteConnection::new(
                    stream,
                    forward,
                    events.clone(),
                    waker.clone(),
                    generation,
                );
            }
            Err(err) => {
                let exited = forward
                    .child
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .as_mut()
                    .and_then(|child| child.try_wait().ok().flatten());
                if let Some(status) = exited {
                    bail!("the SSH forward exited ({status}): {}", forward.stderr());
                }
                if started.elapsed() >= FORWARD_TIMEOUT {
                    bail!(
                        "the remote broker did not accept connections at {remote_socket}: {err}. \
                         Check the remote rhema-broker install; see {}",
                        environment.log_path()
                    );
                }
                std::thread::sleep(Duration::from_millis(60));
            }
        }
    }
}
