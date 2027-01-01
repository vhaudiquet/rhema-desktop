//! SSH command execution and remote broker launch, stop and install.
//! Uses the native russh client instead of shelling out to the ssh binary.

use super::*;
use ssh_client::{SshClient, block_on_ssh};

/// Runs one remote command over a native SSH connection.
/// Optional input is streamed to stdin on the same authenticated connection.
pub(crate) fn run_ssh(
    environment: &RemoteEnvironment,
    script: &str,
    input: Option<Vec<u8>>,
    timeout: Duration,
    operation: &str,
) -> Result<Output> {
    block_on_ssh(async {
        let client = SshClient::connect_bounded(environment).await?;
        let result = client.exec(script, input, timeout, operation).await;
        let _ = client.disconnect().await;
        result
    })
}

/// Runs the short remote launcher with a hard local deadline.
pub(crate) fn launch_broker_once(environment: &RemoteEnvironment) -> Result<Output> {
    run_ssh(
        environment,
        &launcher_script(environment),
        None,
        SSH_TIMEOUT,
        "the SSH launcher",
    )
}

pub(crate) fn launcher_success(output: &Output) -> Result<()> {
    if !output.status.success() {
        bail!(
            "the SSH launcher failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

pub(crate) fn launcher_socket(output: &Output) -> Result<String> {
    launcher_success(output)?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout
        .lines()
        .rev()
        .find(|line| !line.trim().is_empty())
        .map(str::trim)
        .filter(|line| line.starts_with('/') && !line.contains(':'))
        .map(str::to_owned)
        .context("the remote launcher did not print an absolute socket path")
}

pub(crate) fn launcher_home(output: &Output) -> Result<PathBuf> {
    launcher_success(output)?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout
        .lines()
        .find_map(|line| line.strip_prefix("RHEMA_DESKTOP_HOME="))
        .filter(|home| home.starts_with('/'))
        .map(PathBuf::from)
        .context("the remote launcher did not print its home")
}

pub(crate) fn launch_broker(environment: &RemoteEnvironment) -> Result<(String, PathBuf)> {
    let mut output = launch_broker_once(environment)?;
    let code = output.status.code();
    if matches!(
        code,
        Some(BROKER_NOT_INSTALLED | BROKER_OUTDATED | BROKER_WIRE_MISMATCH)
    ) {
        if code != Some(BROKER_WIRE_MISMATCH) {
            install_broker(environment)?;
        }
        if matches!(code, Some(BROKER_OUTDATED | BROKER_WIRE_MISMATCH)) {
            stop_broker(environment)?;
        }
        output = launch_broker_once(environment)?;
    }
    let home = launcher_home(&output)?;
    Ok((launcher_socket(&output)?, home))
}

/// Stops a persistent broker whose wire build predates the uploaded one.
/// It is detached and not our child, so wait on its PID instead of `wait`.
pub(crate) fn stop_broker(environment: &RemoteEnvironment) -> Result<()> {
    let socket_name = shell_quote(&format!("{}.sock", environment.name));
    let script = format!(
        "set -eu\n\
         dir=\"$HOME/.cache/rhema/desktop\"\n\
         socket=\"$dir\"/{socket_name}\n\
         pids=$(ps -A -o pid=,comm=,args= | awk -v s=\"--socket $socket\" '($2 == \"rhema-broker\" || substr($2, length($2) - 12) == \"/rhema-broker\") && index($0, s) {{print $1}}')\n\
         if [ -n \"$pids\" ]; then\n\
           kill $pids 2>/dev/null || true\n\
           i=0\n\
           while [ \"$i\" -lt 50 ]; do\n\
             alive=0\n\
             for pid in $pids; do\n\
               if kill -0 \"$pid\" 2>/dev/null; then alive=1; fi\n\
             done\n\
             [ \"$alive\" -eq 0 ] && break\n\
             sleep 0.1\n\
             i=$((i + 1))\n\
           done\n\
         fi\n"
    );
    let output = run_ssh(
        environment,
        &script,
        None,
        SSH_TIMEOUT,
        "stopping the old remote broker",
    )?;
    if !output.status.success() {
        bail!(
            "cannot stop the old remote broker: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

/// The distribution channel base remote broker installers fetch from.
/// `RHEMA_DIST_BASE` overrides it, matching the installers, so tests,
/// mirrors, and airgapped caches point the app at the same host.
pub(crate) fn dist_base() -> String {
    let base = std::env::var("RHEMA_DIST_BASE")
        .ok()
        .filter(|base| !base.is_empty())
        .unwrap_or_else(|| "https://get.rhema.rs".to_owned());
    base.trim_end_matches('/').to_owned()
}

pub(crate) fn install_broker(environment: &RemoteEnvironment) -> Result<()> {
    if let Some(path) = std::env::var_os("RHEMA_DESKTOP_BROKER").filter(|path| !path.is_empty()) {
        let path = PathBuf::from(path);
        let bytes = std::fs::read(&path).with_context(|| {
            format!(
                "cannot read the rhema-broker named by RHEMA_DESKTOP_BROKER at {}",
                path.display()
            )
        })?;
        return upload_broker(environment, &bytes);
    }
    install_broker_with(environment, &dist_base())
}

pub(crate) fn install_broker_with(environment: &RemoteEnvironment, base: &str) -> Result<()> {
    let output = run_ssh(
        environment,
        &broker_installer_script(base),
        None,
        INSTALL_TIMEOUT,
        "the rhema-broker install",
    )?;
    if !output.status.success() {
        bail!(
            "cannot install rhema-broker on {}: {}",
            environment.host,
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

pub(crate) fn upload_broker(environment: &RemoteEnvironment, bytes: &[u8]) -> Result<()> {
    let output = run_ssh(
        environment,
        &install_script(),
        Some(bytes.to_vec()),
        INSTALL_TIMEOUT,
        "the rhema-broker upload",
    )?;
    if !output.status.success() {
        bail!(
            "cannot install rhema-broker in remote ~/.local/bin: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}
