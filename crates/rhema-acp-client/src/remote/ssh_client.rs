//! Native SSH client using russh, replacing shell-outs to the ssh binary.
//!
//! Authentication tries, in order: the environment's explicit identity
//! file, `IdentityFile` entries from ~/.ssh/config, the SSH agent
//! (`IdentityAgent` or `SSH_AUTH_SOCK`), then default key paths. Host
//! keys are checked against known_hosts with accept-new semantics.
//! SSH config resolution (Host blocks, HostName, User, Port, IdentityFile,
//! IdentityAgent, Include, Match) is delegated to the `ssh2-config` crate.

use super::*;
use std::sync::Arc;

use russh::client::{self, Handle, Msg};
use russh::keys::{self, PrivateKeyWithHashAlg};
use russh::{Channel, ChannelMsg, Disconnect};
use ssh2_config::{ParseRule, SshConfig};

/// SSH client handler: verifies server host keys against known_hosts.
/// Unknown keys are learned (accept-new), changed keys are rejected.
struct ClientHandler {
    host: String,
    port: u16,
}

impl client::Handler for ClientHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &russh::keys::PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let public_key = server_public_key.public_key();
        match keys::known_hosts::check_known_hosts(&self.host, self.port, &public_key) {
            Ok(true) => Ok(true),
            Ok(false) => {
                let _ = keys::known_hosts::learn_known_hosts(&self.host, self.port, &public_key);
                Ok(true)
            }
            Err(keys::Error::KeyChanged { .. }) => Ok(false),
            Err(_) => Ok(true),
        }
    }
}

/// A resolved SSH destination: user, host, port, identity files, and the
/// agent socket path, merged from the environment record, ~/.ssh/config,
/// and defaults.
struct Destination {
    user: String,
    host: String,
    port: u16,
    identity_files: Vec<PathBuf>,
    /// SSH agent socket path. Only read by `try_agent`, which is
    /// Unix-only (russh's agent client uses Unix domain sockets).
    #[cfg(unix)]
    identity_agent: Option<String>,
}

impl Destination {
    /// Resolves `user@host`, `host`, or an SSH config alias. The
    /// environment's explicit `port` and `identity_file` take priority
    /// over ~/.ssh/config, which takes priority over defaults.
    fn resolve(environment: &RemoteEnvironment) -> Result<Self> {
        let (user_part, host_part) = match environment.host.split_once('@') {
            Some((user, rest)) => (Some(user.to_owned()), rest),
            None => (None, environment.host.as_str()),
        };
        let (host_str, port_str) = match host_part.split_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (host_part, None),
        };

        // Load ~/.ssh/config if present. Unreadable or missing files are
        // not errors; we fall back to defaults.
        let config = SshConfig::parse_default_file(ParseRule::ALLOW_UNKNOWN_FIELDS).ok();
        let params = config.as_ref().map(|c| c.query(host_str));

        let host = params
            .as_ref()
            .and_then(|p| p.host_name.clone())
            .unwrap_or_else(|| host_str.to_owned());
        let port = environment
            .port
            .or_else(|| port_str.and_then(|p| p.parse::<u16>().ok()))
            .or_else(|| params.as_ref().and_then(|p| p.port))
            .unwrap_or(22);
        let user = user_part
            .or_else(|| params.as_ref().and_then(|p| p.user.clone()))
            .or_else(|| std::env::var("USER").ok())
            .unwrap_or_else(|| "root".to_owned());

        // Identity files: the environment's explicit choice first, then
        // every IdentityFile from matching config blocks.
        let mut identity_files = Vec::new();
        if let Some(identity) = &environment.identity_file {
            identity_files.push(identity.clone());
        }
        if let Some(params) = &params
            && let Some(files) = &params.identity_file
        {
            for file in files {
                let expanded = expand_tilde(file);
                if !identity_files.contains(&expanded) {
                    identity_files.push(expanded);
                }
            }
        }

        #[cfg(unix)]
        let identity_agent = params
            .as_ref()
            .and_then(|p| p.identity_agent.clone())
            .map(|a| expand_tilde_str(&a));

        Ok(Self {
            user,
            host,
            port,
            identity_files,
            #[cfg(unix)]
            identity_agent,
        })
    }
}

/// Expands a leading `~` in a path against the home directory.
fn expand_tilde(path: &Path) -> PathBuf {
    PathBuf::from(expand_tilde_str(&path.to_string_lossy()))
}

fn expand_tilde_str(s: &str) -> String {
    if let Some(rest) = s.strip_prefix("~/")
        && let Ok(home) = std::env::var("HOME")
    {
        return format!("{home}/{rest}");
    }
    s.to_owned()
}

/// A native SSH client connection over russh.
pub(crate) struct SshClient {
    handle: Handle<ClientHandler>,
}

impl SshClient {
    /// Connects to the remote environment and authenticates.
    pub(crate) async fn connect(environment: &RemoteEnvironment) -> Result<Self> {
        let dest = Destination::resolve(environment)?;
        let mut config = client::Config::default();
        // Mirror the old shell-out's ServerAliveInterval=15 with
        // ServerAliveCountMax=3: send a keepalive when the connection is
        // idle and drop it only after 3 probes go unanswered. Never set
        // inactivity_timeout here; it hard-closes the transport after 60
        // seconds of idle silence, which tore down live remote sessions
        // whenever no data flowed for a minute.
        config.inactivity_timeout = None;
        config.keepalive_interval = Some(Duration::from_secs(15));
        config.keepalive_max = 3;
        config.nodelay = true;
        let config = Arc::new(config);
        let handler = ClientHandler {
            host: dest.host.clone(),
            port: dest.port,
        };
        let addr = (dest.host.as_str(), dest.port);
        let mut handle = client::connect(config, addr, handler)
            .await
            .context("cannot connect to the SSH server")?;

        if !Self::authenticate(&mut handle, &dest).await? {
            bail!(
                "SSH authentication failed for {}; check your keys, agent, and SSH config",
                environment.host
            );
        }
        Ok(Self { handle })
    }

    /// Connects with [`SSH_CONNECT_TIMEOUT`] on the whole dial: resolution,
    /// TCP, banner, and auth round trips. A dead route must fail the attach
    /// or reconnect attempt in seconds so the agent worker — which runs
    /// those attempts on its command thread — never stalls on it.
    pub(crate) async fn connect_bounded(environment: &RemoteEnvironment) -> Result<Self> {
        match tokio::time::timeout(SSH_CONNECT_TIMEOUT, Self::connect(environment)).await {
            Ok(result) => result,
            Err(_) => bail!(
                "cannot reach {} within {SSH_CONNECT_TIMEOUT:?}; check the network and the SSH host",
                environment.host
            ),
        }
    }

    /// Tries each authentication source in order: resolved identity files,
    /// the SSH agent, then default key paths.
    async fn authenticate(handle: &mut Handle<ClientHandler>, dest: &Destination) -> Result<bool> {
        // 1. Identity files (environment override + config IdentityFile).
        for path in &dest.identity_files {
            if let Ok(key) = keys::load_secret_key(path, None) {
                let hash_alg = handle.best_supported_rsa_hash().await?.flatten();
                if let Ok(auth) = handle
                    .authenticate_publickey(
                        dest.user.clone(),
                        PrivateKeyWithHashAlg::new(Arc::new(key), hash_alg),
                    )
                    .await
                    && auth.success()
                {
                    return Ok(true);
                }
            }
        }

        // 2. SSH agent.
        #[cfg(unix)]
        {
            if Self::try_agent(handle, dest).await? {
                return Ok(true);
            }
        }

        // 3. Default key paths.
        let home = std::env::var("HOME").unwrap_or_default();
        for name in ["id_ed25519", "id_rsa", "id_ecdsa"] {
            let path = PathBuf::from(&home).join(".ssh").join(name);
            if !path.exists() || dest.identity_files.contains(&path) {
                continue;
            }
            if let Ok(key) = keys::load_secret_key(&path, None) {
                let hash_alg = handle.best_supported_rsa_hash().await?.flatten();
                if let Ok(auth) = handle
                    .authenticate_publickey(
                        dest.user.clone(),
                        PrivateKeyWithHashAlg::new(Arc::new(key), hash_alg),
                    )
                    .await
                    && auth.success()
                {
                    return Ok(true);
                }
            }
        }

        Ok(false)
    }

    /// Attempts authentication through the SSH agent. Uses the
    /// `IdentityAgent` config directive when set, otherwise `SSH_AUTH_SOCK`.
    /// `AgentClient` implements `russh::Signer`, so it can be passed
    /// directly to `authenticate_publickey_with`.
    #[cfg(unix)]
    async fn try_agent(handle: &mut Handle<ClientHandler>, dest: &Destination) -> Result<bool> {
        use keys::agent::client::AgentClient;

        let mut agent = match &dest.identity_agent {
            Some(socket) if socket != "none" => match AgentClient::connect_uds(socket).await {
                Ok(client) => client,
                Err(_) => return Ok(false),
            },
            _ => match AgentClient::connect_env().await {
                Ok(client) => client,
                Err(_) => return Ok(false),
            },
        };

        let identities = match agent.request_identities().await {
            Ok(identities) => identities,
            Err(_) => return Ok(false),
        };

        for identity in &identities {
            let public_key = match identity {
                keys::agent::AgentIdentity::PublicKey { key, .. } => key.clone(),
                keys::agent::AgentIdentity::Certificate { certificate, .. } => {
                    keys::PublicKey::new(certificate.public_key().clone(), "")
                }
            };
            let hash_alg = handle.best_supported_rsa_hash().await?.flatten();
            if let Ok(auth) = handle
                .authenticate_publickey_with(dest.user.clone(), public_key, hash_alg, &mut agent)
                .await
                && auth.success()
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Runs a remote command, optionally streaming `input` to stdin, and
    /// captures stdout, stderr, and the exit status.
    pub(crate) async fn exec(
        &self,
        command: &str,
        input: Option<Vec<u8>>,
        timeout: Duration,
        operation: &str,
    ) -> Result<Output> {
        let mut channel = self
            .handle
            .channel_open_session()
            .await
            .context("cannot open SSH session channel")?;
        channel
            .exec(true, command)
            .await
            .context("cannot send SSH exec request")?;

        if let Some(bytes) = input {
            channel
                .data(&bytes[..])
                .await
                .context("cannot send stdin to the remote command")?;
        }
        let _ = channel.eof().await;

        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let mut exit_status: u32 = 0;

        let collect = async {
            loop {
                let Some(msg) = channel.wait().await else {
                    break;
                };
                match msg {
                    ChannelMsg::Data { data } => stdout.extend_from_slice(&data),
                    ChannelMsg::ExtendedData { data, ext } => {
                        if ext == 1 {
                            stderr.extend_from_slice(&data);
                        }
                    }
                    ChannelMsg::ExitStatus {
                        exit_status: status,
                    } => exit_status = status,
                    ChannelMsg::Close => break,
                    _ => {}
                }
            }
        };

        if tokio::time::timeout(timeout, collect).await.is_err() {
            let _ = channel.close().await;
            bail!("{operation} timed out");
        }

        let status = exit_status_to_status(exit_status);
        Ok(Output {
            status,
            stdout,
            stderr,
        })
    }

    /// Opens a direct-streamlocal channel to a remote Unix socket.
    pub(crate) async fn open_streamlocal(&self, socket_path: &str) -> Result<Channel<Msg>> {
        self.handle
            .channel_open_direct_streamlocal(socket_path)
            .await
            .context("cannot open direct-streamlocal channel to the remote socket")
    }

    /// Disconnects the SSH session.
    pub(crate) async fn disconnect(self) -> Result<()> {
        let _ = self
            .handle
            .disconnect(Disconnect::ByApplication, "", "English")
            .await;
        Ok(())
    }
}

/// Converts an SSH exit status code to a `std::process::ExitStatus`.
fn exit_status_to_status(code: u32) -> std::process::ExitStatus {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        std::process::ExitStatus::from_raw((code as i32) << 8)
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::ExitStatusExt;
        std::process::ExitStatus::from_raw(code)
    }
}

/// Runs an async SSH operation from a synchronous context. Uses the
/// current tokio runtime when called from within one; otherwise creates
/// a short-lived current-thread runtime.
pub(crate) fn block_on_ssh<F: std::future::Future>(future: F) -> F::Output {
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        return tokio::task::block_in_place(|| handle.block_on(future));
    }
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("cannot create the SSH runtime");
    rt.block_on(future)
}
