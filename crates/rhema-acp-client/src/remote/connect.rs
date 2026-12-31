//! Builds a remote connection and returns it with the socket and remote home.

use super::*;

/// Attaches to an environment and returns its connection, socket, and home.
/// The caller persists the socket beside the environment for diagnostics.
pub fn connect(
    handle: &tokio::runtime::Handle,
    environment: &RemoteEnvironment,
    events: std::sync::mpsc::Sender<crate::state::UiEvent>,
    waker: crate::state::Waker,
    generation: u64,
) -> Result<(RemoteConnection, String, PathBuf)> {
    environment.validate()?;
    let (remote_socket, remote_home) = launch_broker(environment)?;
    let transport = forward(
        handle,
        environment,
        &remote_socket,
        events,
        waker,
        generation,
    )?;
    Ok((transport, remote_socket, remote_home))
}
