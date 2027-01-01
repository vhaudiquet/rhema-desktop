//! Local SSH forwarding endpoint and its lifecycle, using a native SSH
//! client instead of spawning `ssh -L`.

use super::*;
use ssh_client::SshClient;
use std::sync::atomic::{AtomicBool, Ordering};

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
            let listener = std::net::TcpListener::bind(("127.0.0.1", 0))
                .context("cannot pick a local port for the SSH forward")?;
            let address = listener
                .local_addr()
                .context("cannot read the local forward port")?;
            drop(listener);
            Ok(Self { address })
        }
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
    pub(crate) local: ForwardEndpoint,
    /// The background task bridging the local listener to the SSH channel.
    /// Aborting it drops the task's `Arc<SshClient>`, closing the connection.
    pub(crate) bridge_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// Set when the forward should shut down.
    pub(crate) shutdown: Arc<AtomicBool>,
    /// Captured error from the bridge task.
    pub(crate) error: Arc<Mutex<String>>,
}

impl Forward {
    fn error(&self) -> String {
        self.error
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl Drop for Forward {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        if let Ok(mut slot) = self.bridge_task.lock()
            && let Some(task) = slot.take()
        {
            task.abort();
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

/// Starts the native SSH forward and waits until its local socket accepts
/// broker bytes. A background task on the caller's runtime accepts one local
/// connection and bridges it to a direct-streamlocal channel on the remote
/// socket.
pub(crate) fn forward(
    handle: &tokio::runtime::Handle,
    environment: &RemoteEnvironment,
    remote_socket: &str,
    events: std::sync::mpsc::Sender<crate::state::UiEvent>,
    waker: crate::state::Waker,
    generation: u64,
) -> Result<RemoteConnection> {
    let local = ForwardEndpoint::new()?;
    let shutdown = Arc::new(AtomicBool::new(false));
    let error = Arc::new(Mutex::new(String::new()));

    handle.block_on(async {
        let client = Arc::new(SshClient::connect_bounded(environment).await?);

        // Bind the local listener.
        #[cfg(unix)]
        let listener = {
            let _ = std::fs::remove_file(&local.socket);
            tokio::net::UnixListener::bind(&local.socket)
                .context("cannot bind the local forward socket")?
        };
        #[cfg(windows)]
        let listener = tokio::net::TcpListener::bind(local.address)
            .await
            .context("cannot bind the local forward port")?;

        let remote_socket_for_task = remote_socket.to_owned();
        let client_clone = client.clone();
        let shutdown_clone = shutdown.clone();
        let error_clone = error.clone();

        let bridge_task = tokio::spawn(async move {
            if shutdown_clone.load(Ordering::Acquire) {
                return;
            }
            // Accept one local connection.
            let accepted = tokio::time::timeout(FORWARD_TIMEOUT, listener.accept()).await;
            let stream = match accepted {
                Ok(Ok((stream, _))) => stream,
                Ok(Err(err)) => {
                    *error_clone.lock().unwrap_or_else(PoisonError::into_inner) =
                        format!("local forward accept failed: {err}");
                    return;
                }
                Err(_) => {
                    *error_clone.lock().unwrap_or_else(PoisonError::into_inner) =
                        "local forward accept timed out".to_owned();
                    return;
                }
            };

            // Open the direct-streamlocal channel to the remote socket.
            let channel = match client_clone.open_streamlocal(&remote_socket_for_task).await {
                Ok(channel) => channel,
                Err(err) => {
                    *error_clone.lock().unwrap_or_else(PoisonError::into_inner) =
                        format!("cannot open remote socket forward: {err:#}");
                    return;
                }
            };

            // Bridge bytes bidirectionally between the local stream and the
            // SSH channel until either side closes or shutdown is signalled.
            let (mut channel_read, channel_write) = channel.split();
            let (mut local_read, mut local_write) = tokio::io::split(stream);

            let local_to_remote = async {
                let mut buf = vec![0u8; 65536];
                loop {
                    match tokio::io::AsyncReadExt::read(&mut local_read, &mut buf).await {
                        Ok(0) => {
                            let _ = channel_write.eof().await;
                            break;
                        }
                        Ok(n) => {
                            if channel_write.data(&buf[..n]).await.is_err() {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
            };

            let remote_to_local = async {
                loop {
                    let Some(msg) = channel_read.wait().await else {
                        break;
                    };
                    match msg {
                        russh::ChannelMsg::Data { data } => {
                            if tokio::io::AsyncWriteExt::write_all(&mut local_write, &data)
                                .await
                                .is_err()
                            {
                                break;
                            }
                        }
                        russh::ChannelMsg::Eof | russh::ChannelMsg::Close => break,
                        _ => {}
                    }
                }
            };

            tokio::select! {
                _ = local_to_remote => {}
                _ = remote_to_local => {}
                _ = async {
                    while !shutdown_clone.load(Ordering::Acquire) {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                } => {}
            }
        });

        let forward = Arc::new(Forward {
            local,
            bridge_task: Mutex::new(Some(bridge_task)),
            shutdown: shutdown.clone(),
            error,
        });

        // Wait until the local socket accepts broker bytes.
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
                    if shutdown.load(Ordering::Acquire) {
                        bail!("the SSH forward was shut down: {}", forward.error());
                    }
                    let err_msg = forward.error();
                    if !err_msg.is_empty() {
                        bail!("the SSH forward failed: {err_msg}");
                    }
                    if started.elapsed() >= FORWARD_TIMEOUT {
                        bail!(
                            "the remote broker did not accept connections at {remote_socket}: {err}. \
                             Check the remote rhema-broker install; see {}",
                            environment.log_path()
                        );
                    }
                    tokio::time::sleep(Duration::from_millis(60)).await;
                }
            }
        }
    })
}
