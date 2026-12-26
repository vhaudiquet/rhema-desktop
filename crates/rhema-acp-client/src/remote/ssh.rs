//! SSH command execution and remote broker launch, stop and install.

use super::*;

/// The SSH executable, overridable for tests and nonstandard installations.
pub(crate) fn ssh_binary() -> PathBuf {
    std::env::var_os("RHEMA_DESKTOP_SSH")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("ssh"))
}

/// Applies the noninteractive options shared by the launcher and forward.
pub(crate) fn ssh_command(environment: &RemoteEnvironment) -> Command {
    ssh_command_using(&ssh_binary(), environment)
}

pub(crate) fn ssh_command_using(ssh: &Path, environment: &RemoteEnvironment) -> Command {
    let mut command = Command::new(ssh);
    command
        .arg("-T")
        .arg("-o")
        .arg("BatchMode=yes")
        .arg("-o")
        .arg("ConnectTimeout=10")
        .arg("-o")
        .arg("ExitOnForwardFailure=yes")
        .arg("-o")
        .arg("ServerAliveInterval=15")
        .arg("-o")
        .arg("ServerAliveCountMax=3");
    if let Some(port) = environment.port {
        command.arg("-p").arg(port.to_string());
    }
    if let Some(identity) = &environment.identity_file {
        command.arg("-i").arg(identity);
    }
    command
}

/// Runs one remote command without letting a blocked pipe hold the worker.
/// Optional input is streamed to stdin, which keeps the upload on the same
/// authenticated SSH connection and avoids a separate scp dependency.
pub(crate) fn run_ssh(
    environment: &RemoteEnvironment,
    script: &str,
    input: Option<Vec<u8>>,
    timeout: Duration,
    operation: &str,
) -> Result<Output> {
    run_ssh_using(
        &ssh_binary(),
        environment,
        script,
        input,
        timeout,
        operation,
    )
}

pub(crate) fn run_ssh_using(
    ssh: &Path,
    environment: &RemoteEnvironment,
    script: &str,
    input: Option<Vec<u8>>,
    timeout: Duration,
    operation: &str,
) -> Result<Output> {
    let mut command = ssh_command_using(ssh, environment);
    command
        .arg("-o")
        .arg("ClearAllForwardings=yes")
        .arg(&environment.host)
        .arg(script)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if input.is_some() {
        command.stdin(Stdio::piped());
    } else {
        command.stdin(Stdio::null());
    }
    let mut child = command
        .spawn()
        .context("cannot run ssh; install OpenSSH or set RHEMA_DESKTOP_SSH")?;
    let input_thread = match (child.stdin.take(), input) {
        (Some(mut stdin), Some(bytes)) => Some(std::thread::spawn(move || stdin.write_all(&bytes))),
        (stdin, _) => {
            drop(stdin);
            None
        }
    };
    let stdout = child
        .stdout
        .take()
        .expect("the remote command pipes stdout");
    let stderr = child
        .stderr
        .take()
        .expect("the remote command pipes stderr");
    let out_thread = std::thread::spawn(move || read_bytes(stdout));
    let err_thread = std::thread::spawn(move || read_bytes(stderr));
    let started = Instant::now();
    let status = loop {
        if let Some(status) = child
            .try_wait()
            .with_context(|| format!("cannot wait for {operation}"))?
        {
            break status;
        }
        if started.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            let _ = out_thread.join();
            let _ = err_thread.join();
            if let Some(thread) = input_thread {
                let _ = thread.join();
            }
            bail!("{operation} timed out");
        }
        std::thread::sleep(Duration::from_millis(40));
    };
    let stdout = out_thread.join().unwrap_or_default();
    let stderr = err_thread.join().unwrap_or_default();
    let input_error = input_thread
        .and_then(|thread| thread.join().ok())
        .and_then(|result| result.err());
    if status.success()
        && let Some(error) = input_error
    {
        bail!("{operation} could not send its input: {error}");
    }
    Ok(Output {
        status,
        stdout,
        stderr,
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
    install_broker_using(&ssh_binary(), environment)
}

/// Installs the broker on the remote host. A host with no broker (or one
/// from an incompatible wire build) is provisioned by running the broker
/// channel's installer there, which detects the host's platform and
/// installs `rhema` too when it is missing. `RHEMA_DESKTOP_BROKER` names
/// an explicit file (a local build or an airgapped copy); the desktop
/// uploads that binary instead for hosts the channel cannot reach.
pub(crate) fn install_broker_using(ssh: &Path, environment: &RemoteEnvironment) -> Result<()> {
    if let Some(path) = std::env::var_os("RHEMA_DESKTOP_BROKER").filter(|path| !path.is_empty()) {
        let path = PathBuf::from(path);
        let bytes = std::fs::read(&path).with_context(|| {
            format!(
                "cannot read the rhema-broker named by RHEMA_DESKTOP_BROKER at {}",
                path.display()
            )
        })?;
        return upload_broker(ssh, environment, &bytes);
    }
    install_broker_with(ssh, environment, &dist_base())
}

pub(crate) fn install_broker_with(
    ssh: &Path,
    environment: &RemoteEnvironment,
    base: &str,
) -> Result<()> {
    let output = run_ssh_using(
        ssh,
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

pub(crate) fn upload_broker(
    ssh: &Path,
    environment: &RemoteEnvironment,
    bytes: &[u8],
) -> Result<()> {
    let output = run_ssh_using(
        ssh,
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
pub(crate) fn read_bytes(mut reader: impl std::io::Read) -> Vec<u8> {
    let mut bytes = Vec::new();
    let _ = reader.read_to_end(&mut bytes);
    bytes
}
