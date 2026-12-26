//! Remote environments reached through OpenSSH socket forwarding.
//! Unix desktops forward from a local Unix socket; Windows forwards
//! from a loopback TCP port to the remote Unix socket.
//!
//! A remote `rhema-broker` owns the ACP client and conversation.
//! This module starts that broker and carries one desktop-protocol attachment.
//! Dropping the attachment kills the local `ssh` forward, not the broker.

#![forbid(unsafe_code)]

use std::io::{BufReader, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

use crate::state::{BackendSnapshot, LiveActivity, LivePhase, SessionRow, UiEvent};
use crate::transport::Stream;

/// How long the remote launcher and the forwarded socket each get. The
/// launcher allows `ConnectTimeout=10`, short `timeout 3` probes, and a
/// 20-second bind wait, so its own deadline must sit comfortably above that.
const SSH_TIMEOUT: Duration = Duration::from_secs(45);
/// One more second than the launcher leaves for the broker's first listen.
const FORWARD_TIMEOUT: Duration = Duration::from_secs(30);
/// Uploading a broker can take longer than the short launcher probe.
const INSTALL_TIMEOUT: Duration = Duration::from_secs(120);
/// The launcher's distinct status for a missing remote executable.
const BROKER_NOT_INSTALLED: i32 = 42;
/// The launcher's status for a remote broker from another wire build.
const BROKER_OUTDATED: i32 = 43;
/// The launcher's status for a live socket from another wire build.
const BROKER_WIRE_MISMATCH: i32 = crate::wire::PROBE_WIRE_MISMATCH;
/// A peer that stops reading cannot hold a desktop worker indefinitely.
const WRITE_TIMEOUT: Duration = Duration::from_secs(20);
/// Folder suggestions wait less than a connection so typing stays responsive.
const FOLDER_LIST_TIMEOUT: Duration = Duration::from_secs(8);
/// The most folder names returned for one directory.
const FOLDER_LIST_LIMIT: usize = 512;

/// The Lucide names offered by the desktop's environment editor.
pub const ENVIRONMENT_ICONS: &[&str] = &[
    "globe",
    "server",
    "cloud",
    "laptop",
    "hard-drive",
    "pc-case",
    "monitor",
];

/// Icons saved by earlier versions of the environment editor.
const LEGACY_ENVIRONMENT_ICONS: &[&str] = &[
    "square-terminal",
    "code",
    "git-branch",
    "folder-open",
    "cpu",
    "bot",
    "plane",
];
/// The icon used by environments saved before icons were configurable.
pub const DEFAULT_ENVIRONMENT_ICON: &str = "globe";

fn default_environment_icon() -> String {
    DEFAULT_ENVIRONMENT_ICON.to_owned()
}

fn is_default_environment_icon(icon: &str) -> bool {
    icon == DEFAULT_ENVIRONMENT_ICON
}

/// One saved SSH environment. Credentials stay in the user's SSH config,
/// agent, and key files; none are copied into this record.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RemoteEnvironment {
    /// The desktop's display name and remote socket's file stem.
    pub name: String,
    /// The Lucide icon shown beside this environment in the title bar.
    #[serde(
        default = "default_environment_icon",
        skip_serializing_if = "is_default_environment_icon"
    )]
    pub icon: String,
    /// An OpenSSH destination or config alias, optionally `user@host`.
    pub host: String,
    /// A port override. None uses the destination's SSH config.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// An optional identity file passed to `ssh -i`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_file: Option<PathBuf>,
    /// The live session to resume on the next attachment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// The absolute remote socket learned from the launcher.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub socket_path: Option<String>,
}

impl RemoteEnvironment {
    /// A form-ready record with the default icon.
    pub fn empty() -> Self {
        Self {
            name: String::new(),
            icon: default_environment_icon(),
            host: String::new(),
            port: None,
            identity_file: None,
            session_id: None,
            socket_path: None,
        }
    }

    /// Rejects values OpenSSH or the remote shell could misparse.
    pub fn validate(&self) -> Result<()> {
        if self.name.is_empty()
            || !self.name.bytes().all(|byte| {
                byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'_')
            })
        {
            bail!(
                "Use lowercase letters, digits, hyphens, or underscores for the environment name."
            );
        }
        if !ENVIRONMENT_ICONS.contains(&self.icon.as_str())
            && !LEGACY_ENVIRONMENT_ICONS.contains(&self.icon.as_str())
        {
            bail!("Choose an icon from the environment editor.");
        }
        if self.host.trim().is_empty()
            || self.host.starts_with('-')
            || self.host.chars().any(char::is_whitespace)
        {
            bail!("Enter an SSH destination such as user@example.com or an SSH config alias.");
        }
        if self.port == Some(0) {
            bail!("The SSH port must be between 1 and 65535.");
        }
        for (label, value) in [
            ("host", self.host.as_str()),
            ("session id", self.session_id.as_deref().unwrap_or_default()),
        ] {
            if value
                .chars()
                .any(|ch| ch == '\0' || ch == '\n' || ch == '\r')
            {
                bail!("The {label} contains an unsupported control character.");
            }
        }
        if let Some(socket) = &self.socket_path
            && (!socket.starts_with('/') || socket.contains([':', '\n', '\r']))
        {
            bail!("The remote socket must be an absolute path without a colon.");
        }
        Ok(())
    }

    /// The remote log the launcher appends to.
    pub fn log_path(&self) -> String {
        format!("$HOME/.cache/rhema/desktop/{}.log", self.name)
    }
}

/// Quotes one word for the POSIX shell SSH runs on the remote machine.
pub fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

/// The idempotent remote launcher. Starting a second broker while one is
/// live is harmless: the listener keeps its socket and the new process exits.
/// The launcher prints the remote home and the absolute socket path.
/// Both executables are found on the remote PATH in order. The installed
/// broker at ~/.local/bin is only a fallback when PATH has no rhema-broker.
/// SSH commands skip interactive shell profiles, so when PATH has no rhema
/// the launcher asks the user's login shell for its PATH (login interactive
/// first, then interactive) and searches that too.
///
/// The broker resolves `~/.local/bin/rhema-broker` before `PATH`: that is
/// where the broker installer and [`install_script`] put the binary, so a
/// stale copy earlier on `PATH` cannot shadow it and loop forever.
///
/// Compatibility is the wire build, not the package version: a broker
/// installed from the channel's current stable manifest may come from a
/// newer release than this desktop (or a remote host may keep a broker
/// from an earlier release), and the wire version is the contract that
/// says whether their messages are understood.
fn launcher_script(environment: &RemoteEnvironment) -> String {
    let acp_args = shell_quote("acp --protocol v2");
    let socket_name = shell_quote(&format!("{}.sock", environment.name));
    let log_name = shell_quote(&format!("{}.log", environment.name));
    let expected_wire = crate::wire::WIRE_VERSION;
    let resume = environment
        .session_id
        .as_deref()
        .filter(|id| !id.is_empty())
        .map(|id| format!(" --resume-session {}", shell_quote(id)))
        .unwrap_or_default();
    format!(
        "set -eu\n\
         printf 'RHEMA_DESKTOP_HOME=%s\\n' \"$HOME\"\n\
         PATH=\"${{PATH:-/usr/bin:/bin}}\"\n\
         export PATH\n\
         broker='rhema-broker'\n\
         if [ -x \"$HOME/.local/bin/rhema-broker\" ]; then\n\
           broker=\"$HOME/.local/bin/rhema-broker\"\n\
         elif command -v \"$broker\" >/dev/null 2>&1; then\n\
           broker=$(command -v \"$broker\")\n\
         else\n\
           printf 'remote broker is not installed: %s\\n' \"$broker\" >&2\n\
           exit {BROKER_NOT_INSTALLED}\n\
         fi\n\
         installed=$(\"$broker\" --version 2>/dev/null || true)\n\
         case \"$installed\" in\n\
           \"rhema-broker \"*\" wire {expected_wire}\") ;;\n\
           *)\n\
             printf 'remote broker is outdated: %s (this desktop speaks wire %s)\\n' \"$installed\" \"{expected_wire}\" >&2\n\
             exit {BROKER_OUTDATED}\n\
             ;;\n\
         esac\n\
         dir=\"$HOME/.cache/rhema/desktop\"\n\
         mkdir -p -m 700 \"$dir\"\n\
         socket=\"$dir\"/{socket_name}\n\
         log=\"$dir\"/{log_name}\n\
         probe_status=0\n\
         \"$broker\" --probe-socket \"$socket\" >/dev/null 2>&1 || probe_status=$?\n\
         if [ \"$probe_status\" -eq 0 ]; then\n\
           printf '%s\\n' \"$socket\"\n\
           exit 0\n\
         fi\n\
         if [ \"$probe_status\" -eq {BROKER_WIRE_MISMATCH} ]; then\n\
           printf 'remote broker speaks another wire build; retiring it\\n' >&2\n\
           exit {BROKER_WIRE_MISMATCH}\n\
         fi\n\
         rhema_command='rhema'\n\
         if command -v \"$rhema_command\" >/dev/null 2>&1; then\n\
           rhema_command=$(command -v \"$rhema_command\")\n\
         else\n\
           shell=\n\
           for candidate in \"${{SHELL:-}}\" /bin/bash /usr/bin/bash /bin/zsh /usr/bin/zsh /bin/sh; do\n\
             [ -n \"$candidate\" ] || continue\n\
             case \"$candidate\" in\n\
               */*) ;;\n\
               *) candidate=$(command -v \"$candidate\" 2>/dev/null || true) ;;\n\
             esac\n\
             if [ -n \"$candidate\" ] && [ -x \"$candidate\" ]; then\n\
               shell=$candidate\n\
               break\n\
             fi\n\
           done\n\
           found=\n\
           if [ -n \"$shell\" ]; then\n\
             case \"${{shell##*/}}\" in\n\
               fish) probe='string join : -- $PATH' ;;\n\
               *) probe='printf \"%s\\n\" \"$PATH\"' ;;\n\
             esac\n\
             nl='\n'\n\
             for flags in -ilc -ic; do\n\
               if command -v timeout >/dev/null 2>&1; then\n\
                 shell_path=$(timeout 3 \"$shell\" \"$flags\" \"$probe\" </dev/null 2>/dev/null || true)\n\
               else\n\
                 shell_path=$(\"$shell\" \"$flags\" \"$probe\" </dev/null 2>/dev/null || true)\n\
               fi\n\
               shell_path=${{shell_path##*\"$nl\"}}\n\
               case \"$shell_path\" in\n\
                 /*) ;;\n\
                 *) continue ;;\n\
               esac\n\
               old_ifs=$IFS\n\
               IFS=:\n\
               for entry in $shell_path; do\n\
                 [ -n \"$entry\" ] || continue\n\
                 [ \"$entry\" = / ] || entry=${{entry%/}}\n\
                 if [ -x \"$entry/$rhema_command\" ] && [ ! -d \"$entry/$rhema_command\" ]; then\n\
                   rhema_command=\"$entry/$rhema_command\"\n\
                   PATH=\"$shell_path\"\n\
                   export PATH\n\
                   found=1\n\
                   break\n\
                 fi\n\
               done\n\
               IFS=$old_ifs\n\
               [ -z \"$found\" ] || break\n\
             done\n\
           fi\n\
           if [ -z \"$found\" ]; then\n\
             printf 'remote rhema is not installed: %s\\n' \"$rhema_command\" >&2\n\
             exit 1\n\
           fi\n\
         fi\n\
         nohup env RHEMA_DESKTOP_ACP_COMMAND=\"$rhema_command\" RHEMA_DESKTOP_ACP_ARGS={acp_args} \\\n\"$broker\" --broker --socket \"$socket\" --workspace \"$HOME\"{resume} \\\n>>\"$log\" 2>&1 </dev/null &\n\
         broker_pid=$!\n\
         i=0\n\
         while ! \"$broker\" --probe-socket \"$socket\" >/dev/null 2>&1; do\n\
           if ! kill -0 \"$broker_pid\" 2>/dev/null; then\n\
             printf 'remote broker exited; see %s\\n' \"$log\" >&2\n\
             exit 1\n\
           fi\n\
           if [ \"$i\" -ge 200 ]; then\n\
             printf 'remote broker did not bind %s; see %s\\n' \"$socket\" \"$log\" >&2\n\
             exit 1\n\
           fi\n\
           sleep 0.1\n\
           i=$((i + 1))\n\
         done\n\
         printf '%s\\n' \"$socket\"\n"
    )
}

/// The SSH executable, overridable for tests and nonstandard installations.
fn ssh_binary() -> PathBuf {
    std::env::var_os("RHEMA_DESKTOP_SSH")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("ssh"))
}

/// Applies the noninteractive options shared by the launcher and forward.
fn ssh_command(environment: &RemoteEnvironment) -> Command {
    ssh_command_using(&ssh_binary(), environment)
}

fn ssh_command_using(ssh: &Path, environment: &RemoteEnvironment) -> Command {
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
fn run_ssh(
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

fn run_ssh_using(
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
fn launch_broker_once(environment: &RemoteEnvironment) -> Result<Output> {
    run_ssh(
        environment,
        &launcher_script(environment),
        None,
        SSH_TIMEOUT,
        "the SSH launcher",
    )
}

fn launcher_success(output: &Output) -> Result<()> {
    if !output.status.success() {
        bail!(
            "the SSH launcher failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

fn launcher_socket(output: &Output) -> Result<String> {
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

fn launcher_home(output: &Output) -> Result<PathBuf> {
    launcher_success(output)?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    stdout
        .lines()
        .find_map(|line| line.strip_prefix("RHEMA_DESKTOP_HOME="))
        .filter(|home| home.starts_with('/'))
        .map(PathBuf::from)
        .context("the remote launcher did not print its home")
}

fn launch_broker(environment: &RemoteEnvironment) -> Result<(String, PathBuf)> {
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
fn stop_broker(environment: &RemoteEnvironment) -> Result<()> {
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
fn dist_base() -> String {
    let base = std::env::var("RHEMA_DIST_BASE")
        .ok()
        .filter(|base| !base.is_empty())
        .unwrap_or_else(|| "https://get.rhema.rs".to_owned());
    base.trim_end_matches('/').to_owned()
}

/// Downloads the broker channel's installer on the remote host and runs
/// it there. The installer detects the remote OS and architecture, reads
/// the broker channel's manifest, and verifies and installs the artifact
/// itself, so the desktop never guesses the remote platform or fetches
/// the artifact itself. Its `RHEMA_DIST_BASE` is pinned to this base so a
/// mirror or cache serves the installer and the artifact it fetches.
fn broker_installer_script(base: &str) -> String {
    let base = shell_quote(base.trim_end_matches('/'));
    format!(
        "set -eu\n\
         base={base}\n\
         tmp=$(mktemp \"${{TMPDIR:-/tmp}}/rhema-broker-install.XXXXXX\")\n\
         trap 'rm -f \"$tmp\"' EXIT\n\
         if command -v curl >/dev/null 2>&1; then\n\
           curl -fsSL \"$base/broker.sh\" -o \"$tmp\"\n\
         elif command -v wget >/dev/null 2>&1; then\n\
           wget -qO \"$tmp\" \"$base/broker.sh\"\n\
         else\n\
           printf 'curl or wget is required to install rhema-broker\\n' >&2\n\
           exit 1\n\
         fi\n\
         RHEMA_DIST_BASE=\"$base\" sh \"$tmp\"\n"
    )
}

fn install_broker(environment: &RemoteEnvironment) -> Result<()> {
    install_broker_using(&ssh_binary(), environment)
}

/// Installs the broker on the remote host. A host with no broker (or one
/// from an incompatible wire build) is provisioned by running the broker
/// channel's installer there, which detects the host's platform and
/// installs `rhema` too when it is missing. `RHEMA_DESKTOP_BROKER` names
/// an explicit file (a local build or an airgapped copy); the desktop
/// uploads that binary instead for hosts the channel cannot reach.
fn install_broker_using(ssh: &Path, environment: &RemoteEnvironment) -> Result<()> {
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

fn install_broker_with(ssh: &Path, environment: &RemoteEnvironment, base: &str) -> Result<()> {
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

fn upload_broker(ssh: &Path, environment: &RemoteEnvironment, bytes: &[u8]) -> Result<()> {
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

/// Installs an explicitly supplied broker beside the user's other local
/// executables. The new file is run before the atomic rename, so an
/// incompatible upload never replaces a working broker and a failed upload
/// leaves no partial executable behind. Like the launcher, compatibility
/// is the wire build rather than the package version.
fn install_script() -> String {
    let expected_wire = crate::wire::WIRE_VERSION;
    format!(
        "set -eu\n\
         umask 077\n\
         dir=\"$HOME/.local/bin\"\n\
         mkdir -p \"$dir\"\n\
         tmp=$(mktemp \"$dir/.rhema-broker.XXXXXX\")\n\
         trap 'rm -f \"$tmp\"' EXIT\n\
         trap 'exit 1' HUP INT TERM\n\
         cat >\"$tmp\"\n\
         chmod 700 \"$tmp\"\n\
         if ! actual=$(\"$tmp\" --version 2>/dev/null); then\n\
           printf 'the rhema-broker cannot run on %s/%s; it is not built for this host\\n' \"$(uname -s)\" \"$(uname -m)\" >&2\n\
           exit 1\n\
         fi\n\
         case \"$actual\" in\n\
           \"rhema-broker \"*\" wire {expected_wire}\") ;;\n\
           *)\n\
             printf 'the uploaded rhema-broker reported %s instead of rhema-broker wire {expected_wire}\\n' \"$actual\" >&2\n\
             exit 1\n\
             ;;\n\
         esac\n\
         mv -f \"$tmp\" \"$dir/rhema-broker\"\n\
         trap - EXIT HUP INT TERM\n\
         printf 'installed %s to %s\\n' \"$actual\" \"$dir/rhema-broker\"\n"
    )
}

fn read_bytes(mut reader: impl std::io::Read) -> Vec<u8> {
    let mut bytes = Vec::new();
    let _ = reader.read_to_end(&mut bytes);
    bytes
}

fn local_epoch_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|time| time.as_millis() as u64)
        .unwrap_or(0)
}

/// Positive when the broker clock is ahead of this desktop's clock.
/// A zero hello timestamp comes from an older broker and disables rebasing.
fn clock_offset(broker_ms: u64) -> i128 {
    if broker_ms == 0 {
        0
    } else {
        broker_ms as i128 - local_epoch_ms() as i128
    }
}

fn local_timestamp(broker_ms: u64, offset: i128) -> u64 {
    if broker_ms == 0 {
        return 0;
    }
    (broker_ms as i128 - offset).clamp(0, u64::MAX as i128) as u64
}

fn rebase_activity(activity: &mut LiveActivity, offset: i128) {
    for subagent in &mut activity.subagents {
        subagent.started_ms = local_timestamp(subagent.started_ms, offset);
    }
    for job in &mut activity.jobs {
        job.started_ms = local_timestamp(job.started_ms, offset);
    }
}

fn rebase_sessions(sessions: &mut [SessionRow], offset: i128) {
    for session in sessions {
        session.saved_ms = local_timestamp(session.saved_ms, offset);
    }
}

fn rebase_live(live: &mut crate::state::LiveTurn, offset: i128) {
    live.started_ms = local_timestamp(live.started_ms, offset);
    if let LivePhase::Retrying { deadline_ms, .. } = &mut live.phase {
        *deadline_ms = local_timestamp(*deadline_ms, offset);
    }
}

fn rebase_snapshot(snapshot: &mut BackendSnapshot, offset: i128) {
    if let Some(live) = snapshot.live.as_mut() {
        rebase_live(live, offset);
    }
    rebase_activity(&mut snapshot.activity, offset);
    for view in snapshot.open_sessions.values_mut() {
        if let Some(live) = view.live.as_mut() {
            rebase_live(live, offset);
        }
        rebase_activity(&mut view.activity, offset);
    }
    rebase_sessions(&mut snapshot.sessions, offset);
}

fn rebase_event(event: &mut UiEvent, offset: i128) {
    match event {
        UiEvent::LiveActivity(activity) => rebase_activity(activity, offset),
        UiEvent::Sessions(sessions) => rebase_sessions(sessions, offset),
        UiEvent::ScopedBackendEvent(_, event) | UiEvent::SessionEvent { event, .. } => {
            rebase_event(event, offset)
        }
        _ => {}
    }
}

/// The local end of one SSH forward. On Unix it is a socket path in a
/// private temp directory; Windows forwards a loopback TCP port because
/// std has no Unix socket type there.
struct ForwardEndpoint {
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
    fn new() -> Result<Self> {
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
struct Forward {
    child: Mutex<Option<Child>>,
    local: ForwardEndpoint,
    stderr: Arc<Mutex<String>>,
    stderr_drain: Mutex<Option<std::thread::JoinHandle<()>>>,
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

/// One window's attachment to a persistent remote broker.
pub struct RemoteConnection {
    writer: Mutex<Option<std::sync::mpsc::Sender<crate::state::Cmd>>>,
    writer_thread: Mutex<Option<std::thread::JoinHandle<()>>>,
    /// An independent clone lets close interrupt a blocked writer.
    shutdown: Stream,
    reader: Mutex<Option<std::thread::JoinHandle<()>>>,
    shared: Arc<RemoteShared>,
    closed: Arc<AtomicBool>,
    pub busy: Arc<AtomicBool>,
    _forward: Arc<Forward>,
}

#[derive(Default)]
struct RemoteGate {
    active: bool,
    pending: Vec<crate::state::UiEvent>,
}

#[derive(Default)]
struct RemoteSessionState {
    accepted: usize,
    turn_open: bool,
    automatic: bool,
    steered: usize,
}

impl RemoteSessionState {
    fn busy(&self) -> bool {
        self.turn_open || self.accepted > 0
    }
}

#[derive(Default)]
struct RemoteCore {
    sessions: std::collections::HashMap<String, RemoteSessionState>,
    selected: Option<String>,
    /// Draft prompts still waiting for the broker to create their session.
    pending_new: usize,
}

impl RemoteCore {
    fn session(&mut self, id: &str) -> &mut RemoteSessionState {
        self.sessions.entry(id.to_owned()).or_default()
    }

    fn busy(&self) -> bool {
        self.pending_new > 0 || self.sessions.values().any(RemoteSessionState::busy)
    }
}

struct RemoteShared {
    generation: u64,
    gate: Mutex<RemoteGate>,
    core: Mutex<RemoteCore>,
    events: std::sync::mpsc::Sender<crate::state::UiEvent>,
    waker: crate::state::Waker,
    busy: Arc<AtomicBool>,
    failed: AtomicBool,
}

impl RemoteShared {
    fn emit(&self, event: crate::state::UiEvent) {
        if matches!(event, crate::state::UiEvent::BackendFailed(_))
            && self.failed.swap(true, Ordering::AcqRel)
        {
            return;
        }
        let mut gate = self.gate.lock().unwrap_or_else(PoisonError::into_inner);
        if !gate.active {
            gate.pending.push(event);
            return;
        }
        drop(gate);
        self.send(event);
    }

    fn send(&self, event: crate::state::UiEvent) {
        let event = if self.generation == 0 {
            event
        } else {
            crate::state::UiEvent::ScopedBackendEvent(self.generation, Box::new(event))
        };
        let _ = self.events.send(event);
        crate::state::wake(&self.waker);
    }

    fn activate(&self) {
        self.activate_inner(|| {});
    }

    /// Older pending events stay ahead of new emissions throughout the
    /// flush. A fresh turn cannot overtake the snapshot that preceded it.
    fn activate_inner(&self, before_flush: impl FnOnce()) {
        let mut gate = self.gate.lock().unwrap_or_else(PoisonError::into_inner);
        gate.active = true;
        let pending = std::mem::take(&mut gate.pending);
        before_flush();
        for event in pending {
            self.send(event);
        }
        drop(gate);
    }

    fn retire(&self) {
        let mut gate = self.gate.lock().unwrap_or_else(PoisonError::into_inner);
        gate.active = false;
        gate.pending.clear();
        drop(gate);
        let mut core = self.core.lock().unwrap_or_else(PoisonError::into_inner);
        core.sessions.clear();
        core.selected = None;
        core.pending_new = 0;
        drop(core);
        self.busy.store(false, Ordering::Relaxed);
    }

    fn fail(&self, message: String) {
        let mut core = self.core.lock().unwrap_or_else(PoisonError::into_inner);
        for session in core.sessions.values_mut() {
            session.accepted = 0;
            session.turn_open = false;
            session.automatic = false;
            session.steered = 0;
        }
        core.pending_new = 0;
        drop(core);
        self.busy.store(false, Ordering::Relaxed);
        self.emit(crate::state::UiEvent::BackendFailed(message));
    }

    fn observe_snapshot(&self, snapshot: &crate::state::BackendSnapshot) {
        let mut core = self.core.lock().unwrap_or_else(PoisonError::into_inner);
        core.sessions.clear();
        core.pending_new = 0;
        let selected = snapshot.active_session.clone().or_else(|| {
            snapshot
                .checkpoint
                .as_ref()
                .map(|path| path.to_string_lossy().into_owned())
        });
        core.selected = selected.clone();
        let active_key = selected.unwrap_or_default();
        let active = core.session(&active_key);
        active.accepted =
            snapshot.queued.len() + usize::from(snapshot.running || snapshot.awaiting_turn);
        active.turn_open = snapshot.running;
        active.automatic = false;
        active.steered = 0;
        for (id, view) in &snapshot.open_sessions {
            let entry = core.session(id);
            entry.accepted = view.queued.len() + usize::from(view.running || view.awaiting_turn);
            entry.turn_open = view.running;
            entry.automatic = false;
            entry.steered = 0;
        }
        let busy = core.busy();
        drop(core);
        self.busy.store(busy, Ordering::Relaxed);
    }

    fn observe(&self, event: &crate::state::UiEvent) {
        use crate::state::UiEvent;
        let (key, inner) = match event {
            UiEvent::ScopedBackendEvent(_, event) => return self.observe(event),
            UiEvent::SessionEvent { session, event } => (Some(session.clone()), event.as_ref()),
            event => (None, event),
        };
        let mut core = self.core.lock().unwrap_or_else(PoisonError::into_inner);
        let id = key
            .clone()
            .or_else(|| core.selected.clone())
            .unwrap_or_default();
        match inner {
            UiEvent::PromptSubmitted { .. } => {
                if id.is_empty() {
                    core.pending_new += 1;
                } else {
                    core.session(&id).accepted += 1;
                }
            }
            UiEvent::PromptsCancelled => {
                if id.is_empty() {
                    core.pending_new = 0;
                } else {
                    let entry = core.session(&id);
                    let old_chain = entry.turn_open && !entry.automatic;
                    entry.accepted = if old_chain { entry.steered + 1 } else { 0 };
                }
            }
            UiEvent::TurnStart => {
                let entry = core.session(&id);
                entry.turn_open = true;
                entry.automatic = false;
                entry.steered = 0;
                entry.accepted = entry.accepted.max(1);
            }
            UiEvent::AutomaticTurnStart => {
                let entry = core.session(&id);
                entry.turn_open = true;
                entry.automatic = true;
                entry.steered = 0;
            }
            UiEvent::Steered => {
                let entry = core.session(&id);
                entry.turn_open = true;
                entry.steered += 1;
                if !entry.automatic {
                    entry.accepted = entry.accepted.max(1);
                }
            }
            UiEvent::ResumedTurn { automatic, .. } => {
                let entry = core.session(&id);
                entry.turn_open = true;
                entry.automatic = *automatic;
                if !automatic {
                    entry.accepted = entry.accepted.max(1);
                }
            }
            UiEvent::TurnDone { .. } | UiEvent::AutomaticTurnDone { .. } => {
                let entry = core.session(&id);
                let consumed = entry.steered + usize::from(!entry.automatic);
                entry.accepted = entry.accepted.saturating_sub(consumed);
                entry.turn_open = false;
                entry.automatic = false;
                entry.steered = 0;
            }
            UiEvent::PromptFailed { .. } => {
                if id.is_empty() {
                    core.pending_new = core.pending_new.saturating_sub(1);
                } else {
                    let entry = core.session(&id);
                    entry.accepted = entry.accepted.saturating_sub(1);
                }
            }
            UiEvent::SessionLoaded { checkpoint, .. } => {
                let transferred = std::mem::take(&mut core.pending_new);
                let entry = core.session(&id);
                entry.accepted = transferred;
                entry.turn_open = false;
                entry.automatic = false;
                entry.steered = 0;
                if key.is_some() {
                    core.selected = Some(id.clone());
                } else if let Some(path) = checkpoint {
                    core.selected = Some(path.to_string_lossy().into_owned());
                }
            }
            UiEvent::SessionLoadedBackground { .. } => {
                // A background first-prompt session is still the draft's
                // session: transfer its pending accounting without pulling
                // the window's selected session over.
                let transferred = std::mem::take(&mut core.pending_new);
                let entry = core.session(&id);
                entry.accepted = transferred;
                entry.turn_open = false;
                entry.automatic = false;
                entry.steered = 0;
            }
            UiEvent::SessionDraft { .. } => {
                core.selected = None;
            }
            UiEvent::BackendFailed(_) => {
                core.pending_new = 0;
                for entry in core.sessions.values_mut() {
                    entry.accepted = 0;
                    entry.turn_open = false;
                    entry.automatic = false;
                    entry.steered = 0;
                }
            }
            _ => {}
        }
        let busy = core.busy();
        drop(core);
        self.busy.store(busy, Ordering::Relaxed);
    }
}

/// Writes commands off the agent worker's thread. A peer that stops reading
/// can therefore delay its own writer without delaying commands, environment
/// switches, or window shutdown.
fn spawn_writer(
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
    fn new(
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

    fn close(&self) {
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

/// A random mode-0700 directory keeps the local forward private even on
/// tempfile versions whose default directory mode is 0777 minus the umask.
#[cfg(any(unix, test))]
fn private_tempdir() -> Result<tempfile::TempDir> {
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
fn forward_command(environment: &RemoteEnvironment, forwarding: &str) -> Command {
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
fn forward(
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

/// Attaches to an environment and returns its connection, socket, and home.
/// The caller persists the socket beside the environment for diagnostics.
pub fn connect(
    environment: &RemoteEnvironment,
    events: std::sync::mpsc::Sender<crate::state::UiEvent>,
    waker: crate::state::Waker,
    generation: u64,
) -> Result<(RemoteConnection, String, PathBuf)> {
    environment.validate()?;
    let (remote_socket, remote_home) = launch_broker(environment)?;
    let transport = forward(environment, &remote_socket, events, waker, generation)?;
    Ok((transport, remote_socket, remote_home))
}

/// Lists the folder names directly inside `directory` on a remote environment.
/// The output is NUL-separated so names with newlines, quotes, and spaces survive.
fn folder_list_script(directory: &str) -> String {
    format!(
        "set -eu\n\
         dir={}\n\
         if [ ! -d \"$dir\" ]; then exit 0; fi\n\
         for entry in \"$dir\"/* \"$dir\"/.[!.]* \"$dir\"/..?*; do\n\
           [ -d \"$entry\" ] || continue\n\
           printf '%s\\0' \"${{entry##*/}}\"\n\
         done\n",
        shell_quote(directory)
    )
}

fn list_folders_using(
    ssh: &Path,
    environment: &RemoteEnvironment,
    directory: &str,
) -> Result<Vec<String>> {
    let output = run_ssh_using(
        ssh,
        environment,
        &folder_list_script(directory),
        None,
        FOLDER_LIST_TIMEOUT,
        "the remote folder listing",
    )?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let message = stderr.trim();
        if message.is_empty() {
            bail!("the remote shell exited with {}", output.status);
        }
        bail!("{message}");
    }
    let mut folders: Vec<String> = output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
        .filter_map(|name| std::str::from_utf8(name).ok().map(str::to_owned))
        .collect();
    folders.sort_by(|a, b| {
        a.to_lowercase()
            .cmp(&b.to_lowercase())
            .then_with(|| a.cmp(b))
    });
    folders.truncate(FOLDER_LIST_LIMIT);
    Ok(folders)
}

/// Lists the folder names directly inside `directory` on a remote environment.
pub fn list_folders(environment: &RemoteEnvironment, directory: &str) -> Result<Vec<String>> {
    environment.validate()?;
    list_folders_using(&ssh_binary(), environment, directory)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Between fork and exec, a child holds its parent's socket peers open.
    // Keep process creation from racing the closed-peer write assertion.
    static PROCESS_SPAWN_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn process_spawn_test_guard() -> std::sync::MutexGuard<'static, ()> {
        PROCESS_SPAWN_TEST_LOCK
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn environment() -> RemoteEnvironment {
        RemoteEnvironment {
            name: "box-1".to_owned(),
            icon: default_environment_icon(),
            host: "dev@example.com".to_owned(),
            port: Some(2222),
            identity_file: None,
            session_id: None,
            socket_path: None,
        }
    }

    #[cfg(unix)]
    fn write_executable(path: &Path, contents: &str) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(path, contents).unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[cfg(unix)]
    fn write_broker_mock(path: &Path) {
        write_broker_mock_reporting(
            path,
            &rhema_broker_protocol::version_string(env!("CARGO_PKG_VERSION")),
        );
    }

    #[cfg(unix)]
    fn write_broker_mock_reporting(path: &Path, version: &str) {
        let version = shell_quote(version);
        write_executable(
            path,
            &format!(
                r#"#!/bin/sh
if [ "${{1:-}}" = "--version" ]; then
    printf '%s\n' {version}
    exit 0
fi
if [ "${{1:-}}" = "--probe-socket" ]; then
    if [ -f "$2" ]; then
        exit 0
    fi
    exit 1
fi
if [ "${{1:-}}" != "--broker" ]; then
    exit 2
fi
shift
socket=
while [ "$#" -gt 0 ]; do
    if [ "$1" = "--socket" ]; then
        socket=$2
        shift 2
    else
        shift
    fi
done
printf '%s\n' "$0" > "$HOME/selected-broker"
printf '%s\n' "$RHEMA_DESKTOP_ACP_COMMAND" > "$HOME/selected-rhema"
printf '%s\n' "$PATH" > "$HOME/launcher-path"
: > "$socket"
"#,
                version = version,
            ),
        );
    }

    #[cfg(unix)]
    fn link_launcher_utilities(directory: &Path) {
        for name in ["env", "mkdir", "nohup", "sleep"] {
            let source = [Path::new("/bin"), Path::new("/usr/bin")]
                .into_iter()
                .map(|dir| dir.join(name))
                .find(|path| path.is_file())
                .unwrap();
            std::os::unix::fs::symlink(source, directory.join(name)).unwrap();
        }
    }

    /// Executes the requested remote script with an isolated HOME. Options
    /// are shifted away until only the SSH destination and script remain.
    #[cfg(unix)]
    fn fake_ssh(directory: &Path, remote_home: &Path) -> PathBuf {
        fake_ssh_with_path(directory, remote_home, "/usr/bin:/bin")
    }

    #[cfg(unix)]
    fn fake_ssh_with_path(directory: &Path, remote_home: &Path, path: &str) -> PathBuf {
        let ssh = directory.join("ssh-wrapper");
        write_executable(
            &ssh,
            &format!(
                "#!/bin/sh\nwhile [ \"$#\" -gt 2 ]; do shift; done\nHOME={}\nPATH={}\nSHELL=/bin/bash\nexport HOME PATH SHELL\nexec /bin/sh -c \"$2\"\n",
                shell_quote(&remote_home.to_string_lossy()),
                shell_quote(path)
            ),
        );
        ssh
    }

    #[test]
    fn shell_quotes_one_word_without_eval() {
        assert_eq!(shell_quote("a b"), "'a b'");
        assert_eq!(shell_quote("a'b"), "'a'\"'\"'b'");
        assert_eq!(shell_quote("$(touch /tmp/no)"), "'$(touch /tmp/no)'");
    }

    #[test]
    fn the_launcher_detaches_all_standard_streams() {
        let script = launcher_script(&environment());
        assert!(script.contains("nohup env RHEMA_DESKTOP_ACP_COMMAND=\"$rhema_command\""));
        assert!(script.contains("PATH=\"${PATH:-/usr/bin:/bin}\""));
        assert!(script.contains("broker='rhema-broker'"));
        assert!(script.contains("broker=\"$HOME/.local/bin/rhema-broker\""));
        assert!(script.contains("rhema_command=$(command -v \"$rhema_command\")"));
        assert!(script.contains("\"$broker\" --broker --socket"));
        assert!(script.contains("exit 42"));
        assert!(script.contains("exit 43"));
        assert!(script.contains("exit 44"));
        assert!(script.contains("--version"));
        assert!(script.contains("remote broker is outdated"));
        assert!(script.contains("--probe-socket"));
        assert!(!script.contains("--resume-session"));
        assert!(script.contains(">>\"$log\" 2>&1 </dev/null &"));
        assert!(!script.contains("acp --listen"));
        assert!(script.contains("printf '%s\\n' \"$socket\""));
        assert!(script.contains("printf 'RHEMA_DESKTOP_HOME=%s\\n' \"$HOME\""));
        assert!(script.contains("mkdir -p -m 700"));
        assert!(!script.contains("chmod"));
        assert!(!script.contains("dev@example.com"));
    }

    #[cfg(unix)]
    #[test]
    fn the_launcher_home_and_socket_are_read_from_the_same_output() {
        let output = Command::new("/bin/sh")
            .arg("-c")
            .arg("printf 'RHEMA_DESKTOP_HOME=%s\n%s\n' '/home/remote user' '/tmp/k6.sock'")
            .output()
            .unwrap();
        assert_eq!(
            launcher_home(&output).unwrap(),
            PathBuf::from("/home/remote user")
        );
        assert_eq!(launcher_socket(&output).unwrap(), "/tmp/k6.sock");
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_launcher_reports_its_ssh_error_instead_of_a_missing_home() {
        let output = Command::new("/bin/sh")
            .arg("-c")
            .arg("printf 'Permission denied (publickey).\n' >&2; exit 255")
            .output()
            .unwrap();
        let home_error = launcher_home(&output).unwrap_err().to_string();
        let socket_error = launcher_socket(&output).unwrap_err().to_string();
        for error in [home_error, socket_error] {
            assert!(
                error.contains("the SSH launcher failed: Permission denied"),
                "{error}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_launcher_searches_path_in_order_for_both_executables() {
        let _spawn_guard = process_spawn_test_guard();
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("remote home");
        let first = temp.path().join("path first");
        let second = temp.path().join("path second");
        let local = home.join(".local/bin");
        for directory in [&first, &second] {
            std::fs::create_dir_all(directory).unwrap();
            write_broker_mock(&directory.join("rhema-broker"));
            write_executable(&directory.join("rhema"), "#!/bin/sh\nexit 0\n");
        }
        std::fs::create_dir_all(&local).unwrap();
        write_executable(&local.join("rhema"), "#!/bin/sh\nexit 0\n");
        link_launcher_utilities(&first);
        let path = format!("{}:{}", first.display(), second.display());
        let ssh = fake_ssh_with_path(temp.path(), &home, &path);
        let environment = environment();

        let output = run_ssh_using(
            &ssh,
            &environment,
            &launcher_script(&environment),
            None,
            Duration::from_secs(5),
            "the test launcher",
        )
        .unwrap();

        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            std::fs::read_to_string(home.join("selected-broker")).unwrap(),
            format!("{}\n", first.join("rhema-broker").display())
        );
        assert_eq!(
            std::fs::read_to_string(home.join("selected-rhema")).unwrap(),
            format!("{}\n", first.join("rhema").display())
        );
        assert_eq!(
            std::fs::read_to_string(home.join("launcher-path")).unwrap(),
            format!("{path}\n")
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_installed_broker_wins_over_a_stale_one_on_path() {
        let _spawn_guard = process_spawn_test_guard();
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("remote home");
        let path_dir = temp.path().join("path");
        let local = home.join(".local/bin");
        std::fs::create_dir_all(&path_dir).unwrap();
        std::fs::create_dir_all(&local).unwrap();
        // Auto-installs and upgrades land in ~/.local/bin, so that copy
        // must be the one the launcher runs even when PATH has an older one.
        write_broker_mock(&path_dir.join("rhema-broker"));
        write_broker_mock(&local.join("rhema-broker"));
        write_executable(&path_dir.join("rhema"), "#!/bin/sh\nexit 0\n");
        link_launcher_utilities(&path_dir);
        let path = path_dir.to_string_lossy().into_owned();
        let ssh = fake_ssh_with_path(temp.path(), &home, &path);
        let environment = environment();

        let output = run_ssh_using(
            &ssh,
            &environment,
            &launcher_script(&environment),
            None,
            Duration::from_secs(5),
            "the test launcher",
        )
        .unwrap();

        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            std::fs::read_to_string(home.join("selected-broker")).unwrap(),
            format!("{}\n", local.join("rhema-broker").display())
        );
        assert_eq!(
            std::fs::read_to_string(home.join("selected-rhema")).unwrap(),
            format!("{}\n", path_dir.join("rhema").display())
        );
    }

    #[cfg(unix)]
    #[test]
    fn the_launcher_finds_rhema_through_the_users_shell_path() {
        let _spawn_guard = process_spawn_test_guard();
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("remote home");
        let path_dir = temp.path().join("path");
        let shell_bin = temp.path().join("shell bin");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::create_dir_all(&path_dir).unwrap();
        std::fs::create_dir_all(&shell_bin).unwrap();
        write_broker_mock(&path_dir.join("rhema-broker"));
        link_launcher_utilities(&path_dir);
        write_executable(&shell_bin.join("rhema"), "#!/bin/sh\nexit 0\n");
        std::fs::write(
            home.join(".profile"),
            "if [ -n \"$BASH_VERSION\" ] && [ -f \"$HOME/.bashrc\" ]; then . \"$HOME/.bashrc\"; fi\n",
        )
        .unwrap();
        std::fs::write(
            home.join(".bashrc"),
            format!(
                "case $- in\n  *i*) ;;\n  *) return ;;\nesac\nexport PATH=\"$PATH:{}\"\n",
                shell_bin.display()
            ),
        )
        .unwrap();
        let path = path_dir.to_string_lossy().into_owned();
        let ssh = fake_ssh_with_path(temp.path(), &home, &path);
        let environment = environment();

        let output = run_ssh_using(
            &ssh,
            &environment,
            &launcher_script(&environment),
            None,
            Duration::from_secs(5),
            "the test launcher",
        )
        .unwrap();

        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(
            std::fs::read_to_string(home.join("selected-rhema")).unwrap(),
            format!("{}\n", shell_bin.join("rhema").display())
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_missing_rhema_is_reported_before_the_broker_starts() {
        let _spawn_guard = process_spawn_test_guard();
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("remote home");
        let path_dir = temp.path().join("path");
        std::fs::create_dir_all(&path_dir).unwrap();
        write_broker_mock(&path_dir.join("rhema-broker"));
        link_launcher_utilities(&path_dir);
        let path = path_dir.to_string_lossy().into_owned();
        let ssh = fake_ssh_with_path(temp.path(), &home, &path);
        let environment = environment();

        let output = run_ssh_using(
            &ssh,
            &environment,
            &launcher_script(&environment),
            None,
            Duration::from_secs(5),
            "the test launcher",
        )
        .unwrap();

        assert_eq!(output.status.code(), Some(1));
        assert!(
            String::from_utf8_lossy(&output.stderr)
                .contains("remote rhema is not installed: rhema"),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!home.join("selected-broker").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_missing_broker_has_a_distinct_launcher_status() {
        let _spawn_guard = process_spawn_test_guard();
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("remote home");
        let ssh = fake_ssh(temp.path(), &home);
        let environment = environment();
        let output = run_ssh_using(
            &ssh,
            &environment,
            &launcher_script(&environment),
            None,
            Duration::from_secs(5),
            "the test launcher",
        )
        .unwrap();
        assert_eq!(
            output.status.code(),
            Some(BROKER_NOT_INSTALLED),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stderr).contains("not installed"));
    }

    #[cfg(unix)]
    #[test]
    fn an_outdated_broker_has_a_distinct_launcher_status() {
        let _spawn_guard = process_spawn_test_guard();
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("remote home");
        let path_dir = temp.path().join("path");
        std::fs::create_dir_all(&path_dir).unwrap();
        write_executable(
            &path_dir.join("rhema-broker"),
            "#!/bin/sh\nif [ \"${1:-}\" = \"--version\" ]; then printf '%s\\n' 'rhema-broker 0.1.0'; exit 0; fi\nexit 0\n",
        );
        write_executable(&path_dir.join("rhema"), "#!/bin/sh\nexit 0\n");
        link_launcher_utilities(&path_dir);
        let path = path_dir.to_string_lossy().into_owned();
        let ssh = fake_ssh_with_path(temp.path(), &home, &path);
        let environment = environment();
        let output = run_ssh_using(
            &ssh,
            &environment,
            &launcher_script(&environment),
            None,
            Duration::from_secs(5),
            "the test launcher",
        )
        .unwrap();
        assert_eq!(output.status.code(), Some(BROKER_OUTDATED));
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("remote broker is outdated"),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_broker_from_another_release_on_the_same_wire_is_reused() {
        let _spawn_guard = process_spawn_test_guard();
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("remote home");
        let path_dir = temp.path().join("path");
        std::fs::create_dir_all(&path_dir).unwrap();
        let version = format!("rhema-broker 9.9.9 wire {}", crate::wire::WIRE_VERSION);
        write_broker_mock_reporting(&path_dir.join("rhema-broker"), &version);
        write_executable(&path_dir.join("rhema"), "#!/bin/sh\nexit 0\n");
        link_launcher_utilities(&path_dir);
        let path = path_dir.to_string_lossy().into_owned();
        let ssh = fake_ssh_with_path(temp.path(), &home, &path);
        let environment = environment();
        let output = run_ssh_using(
            &ssh,
            &environment,
            &launcher_script(&environment),
            None,
            Duration::from_secs(5),
            "the test launcher",
        )
        .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(home.join("selected-broker").exists());
    }

    #[cfg(unix)]
    #[test]
    fn a_live_broker_from_another_wire_has_a_distinct_launcher_status() {
        let _spawn_guard = process_spawn_test_guard();
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("remote home");
        let path_dir = temp.path().join("path");
        std::fs::create_dir_all(&path_dir).unwrap();
        let version = rhema_broker_protocol::version_string(env!("CARGO_PKG_VERSION"));
        let probe_status = crate::wire::PROBE_WIRE_MISMATCH;
        write_executable(
            &path_dir.join("rhema-broker"),
            &format!(
                "#!/bin/sh\nif [ \"${{1:-}}\" = \"--version\" ]; then printf '%s\\n' {}; exit 0; fi\nif [ \"${{1:-}}\" = \"--probe-socket\" ]; then exit {}; fi\nexit 0\n",
                shell_quote(&version),
                probe_status
            ),
        );
        write_executable(&path_dir.join("rhema"), "#!/bin/sh\nexit 0\n");
        link_launcher_utilities(&path_dir);
        let path = path_dir.to_string_lossy().into_owned();
        let ssh = fake_ssh_with_path(temp.path(), &home, &path);
        let environment = environment();
        let output = run_ssh_using(
            &ssh,
            &environment,
            &launcher_script(&environment),
            None,
            Duration::from_secs(5),
            "the test launcher",
        )
        .unwrap();
        assert_eq!(output.status.code(), Some(BROKER_WIRE_MISMATCH));
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("another wire build"),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_missing_broker_is_uploaded_to_remote_local_bin() {
        let _spawn_guard = process_spawn_test_guard();
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("remote home");
        let ssh = fake_ssh(temp.path(), &home);
        let version = format!("rhema-broker 0.0.0 wire {}", crate::wire::WIRE_VERSION);
        let source = format!("#!/bin/sh\nprintf '%s\\n' '{version}'\n");

        upload_broker(&ssh, &environment(), source.as_bytes()).unwrap();

        let installed = home.join(".local/bin/rhema-broker");
        assert_eq!(std::fs::read_to_string(&installed).unwrap(), source);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_ne!(
                installed.metadata().unwrap().permissions().mode() & 0o111,
                0
            );
        }
        assert_eq!(
            std::fs::read_dir(installed.parent().unwrap())
                .unwrap()
                .count(),
            1,
            "the temporary upload was not left behind"
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_incompatible_upload_is_not_installed() {
        let _spawn_guard = process_spawn_test_guard();
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("remote home");
        let ssh = fake_ssh(temp.path(), &home);

        let error = upload_broker(&ssh, &environment(), b"#!/bin/sh\nexit 1\n")
            .unwrap_err()
            .to_string();

        assert!(error.contains("cannot run on"), "{error}");
        assert!(!home.join(".local/bin/rhema-broker").exists());
        assert_eq!(
            std::fs::read_dir(home.join(".local/bin")).unwrap().count(),
            0,
            "the failed temporary upload was not cleaned up"
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_upload_from_another_wire_is_not_installed() {
        let _spawn_guard = process_spawn_test_guard();
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("remote home");
        let ssh = fake_ssh(temp.path(), &home);
        let version = format!("rhema-broker 0.0.0 wire {}", crate::wire::WIRE_VERSION + 1);
        let source = format!("#!/bin/sh\nprintf '%s\\n' '{version}'\n");

        let error = upload_broker(&ssh, &environment(), source.as_bytes())
            .unwrap_err()
            .to_string();

        assert!(error.contains("instead of rhema-broker wire"), "{error}");
        assert!(!home.join(".local/bin/rhema-broker").exists());
    }

    #[cfg(unix)]
    #[test]
    fn the_broker_installer_is_fetched_and_run_on_the_remote_host() {
        let _spawn_guard = process_spawn_test_guard();
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("remote home");
        std::fs::create_dir_all(&home).unwrap();
        let dist = temp.path().join("dist");
        std::fs::create_dir_all(&dist).unwrap();
        write_executable(
            &dist.join("broker.sh"),
            "#!/bin/sh\nprintf '%s\\n' \"$RHEMA_DIST_BASE\" > \"$HOME/installer-base\"\n",
        );
        let base = format!("file://{}", dist.display());
        let ssh = fake_ssh(temp.path(), &home);

        install_broker_with(&ssh, &environment(), &base).unwrap();

        assert_eq!(
            std::fs::read_to_string(home.join("installer-base")).unwrap(),
            format!("{base}\n")
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_broker_installer_is_reported_with_its_error() {
        let _spawn_guard = process_spawn_test_guard();
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("remote home");
        std::fs::create_dir_all(&home).unwrap();
        let dist = temp.path().join("dist");
        std::fs::create_dir_all(&dist).unwrap();
        write_executable(
            &dist.join("broker.sh"),
            "#!/bin/sh\nprintf 'no prebuilt rhema-broker binary is published for FreeBSD/amd64\\n' >&2\nexit 1\n",
        );
        let base = format!("file://{}", dist.display());
        let ssh = fake_ssh(temp.path(), &home);

        let error = install_broker_with(&ssh, &environment(), &base)
            .unwrap_err()
            .to_string();

        assert!(
            error.contains("cannot install rhema-broker on dev@example.com"),
            "{error}"
        );
        assert!(
            error.contains("no prebuilt rhema-broker binary is published for FreeBSD/amd64"),
            "{error}"
        );
    }

    #[test]
    fn saved_records_with_removed_fields_remain_readable() {
        let saved = br#"{
            "name": "box-1",
            "host": "dev@example.com",
            "workspace": "/work/project",
            "desktop_path": "/opt/rhema-desktop",
            "rhema_path": "/opt/rhema"
        }"#;
        let environment: RemoteEnvironment = serde_json::from_slice(saved).unwrap();
        environment.validate().unwrap();
        let encoded = serde_json::to_value(&environment).unwrap();
        assert!(encoded.get("desktop_path").is_none());
        assert!(encoded.get("workspace").is_none());
        assert!(encoded.get("rhema_path").is_none());
        assert_eq!(environment.icon, DEFAULT_ENVIRONMENT_ICON);
        assert!(encoded.get("icon").is_none());
    }

    #[test]
    fn a_configured_environment_icon_round_trips() {
        let mut env = environment();
        env.icon = "server".to_owned();
        let encoded = serde_json::to_value(&env).unwrap();
        assert_eq!(encoded["icon"], "server");
        let decoded: RemoteEnvironment = serde_json::from_value(encoded).unwrap();
        assert_eq!(decoded.icon, "server");
        decoded.validate().unwrap();

        env.icon = "square-terminal".to_owned();
        env.validate().unwrap();

        env.icon = "not-an-icon".to_owned();
        assert!(env.validate().is_err());
    }

    #[test]
    fn a_host_only_environment_uses_the_remote_home() {
        let env: RemoteEnvironment = serde_json::from_value(serde_json::json!({
            "name": "box-1",
            "host": "dev@example.com"
        }))
        .unwrap();
        env.validate().unwrap();
        let script = launcher_script(&env);
        assert!(script.contains("--workspace \"$HOME\""));
    }

    #[test]
    fn a_new_broker_receives_the_saved_session_id() {
        let mut env = environment();
        env.session_id = Some("session '42".to_owned());
        let script = launcher_script(&env);
        assert!(script.contains("--resume-session 'session '\"'\"'42'"));
    }

    #[test]
    fn validation_rejects_shell_and_option_injection() {
        let mut env = environment();
        env.host = "-oProxyCommand=touch /tmp/no".to_owned();
        assert!(env.validate().is_err());
        let mut env = environment();
        env.name = "bad;touch /tmp/no".to_owned();
        assert!(env.validate().is_err());
        let mut env = environment();
        env.port = Some(0);
        assert!(env.validate().is_err());
    }

    #[test]
    fn the_forward_cannot_be_cleared_by_ssh_config() {
        let command = forward_command(
            &environment(),
            "/tmp/rhema-local.sock:/home/dev/.cache/rhema/desktop/box-1.sock",
        );
        let args: Vec<String> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert!(
            args.windows(2)
                .any(|pair| pair == ["-o", "ClearAllForwardings=no"])
        );
        assert!(!args.iter().any(|arg| arg == "ClearAllForwardings=yes"));
        assert!(
            args.windows(2)
                .any(|pair| pair == ["-o", "StreamLocalBindUnlink=yes"])
        );
        assert!(args.iter().any(|arg| arg == "-L"));
    }

    #[test]
    fn private_forward_directories_are_not_shared() {
        let first = private_tempdir().unwrap();
        let second = private_tempdir().unwrap();
        assert_ne!(first.path(), second.path());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                first.path().metadata().unwrap().permissions().mode() & 0o777,
                0o700
            );
        }
    }
    fn test_shared() -> (
        Arc<RemoteShared>,
        std::sync::mpsc::Receiver<UiEvent>,
        Arc<AtomicBool>,
    ) {
        let (events, rx) = std::sync::mpsc::channel();
        let busy = Arc::new(AtomicBool::new(false));
        let shared = Arc::new(RemoteShared {
            generation: 0,
            gate: Mutex::new(RemoteGate::default()),
            core: Mutex::new(RemoteCore::default()),
            events,
            waker: crate::state::Waker::default(),
            busy: busy.clone(),
            failed: AtomicBool::new(false),
        });
        (shared, rx, busy)
    }

    fn snapshot() -> BackendSnapshot {
        BackendSnapshot {
            workspace: PathBuf::from("/work/project"),
            backend: None,
            default_model: None,
            catalog: crate::state::CatalogState::Idle,
            mcp_snapshot: None,
            mcp_supported: None,
            mcp_error: None,
            notices: Vec::new(),
            rows: Vec::new(),
            live: None,
            activity: LiveActivity::default(),
            running: false,
            awaiting_turn: false,
            awaiting_prompt_id: 0,
            queued: Vec::new(),
            active_saved_ms: 0,
            active_write_ms: 0,
            thinking: rhema_core::request::ThinkingEffort::Medium,
            cost: 0.0,
            last_usage: None,
            context_window: None,
            checkpoint: None,
            sessions: Vec::new(),
            providers: None,
            profiles: None,
            capabilities: None,
            profile_name: None,
            provider_allowances: Default::default(),
            restore_model: true,
            commands: Vec::new(),
            active_session: None,
            open_sessions: Default::default(),
        }
    }

    #[test]
    fn provider_rows_round_trip_and_old_snapshots_remain_read_only() {
        let mut current = snapshot();
        current.restore_model = false;
        current.default_model = Some("work/gpt-5.6".to_owned());
        current.providers = Some(vec![crate::state::InstanceRow {
            name: "work".into(),
            kind: "openai".into(),
            has_key: true,
        }]);
        current.profiles = Some(vec![crate::state::ProfileRow {
            name: "work".into(),
            provider: Some("openai".into()),
            model: Some("gpt-5.6".into()),
            usable: true,
        }]);
        current.profile_name = Some("work".into());
        let encoded = serde_json::to_value(&current).unwrap();
        let decoded: BackendSnapshot = serde_json::from_value(encoded.clone()).unwrap();
        assert!(!decoded.restore_model);
        assert_eq!(decoded.default_model.as_deref(), Some("work/gpt-5.6"));
        let rows = decoded.providers.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, "work");
        assert!(rows[0].has_key);
        assert_eq!(decoded.profile_name.as_deref(), Some("work"));
        assert_eq!(decoded.profiles.unwrap()[0].name, "work");

        let mut old = encoded;
        let object = old.as_object_mut().unwrap();
        object.remove("providers");
        object.remove("profiles");
        object.remove("profile_name");
        object.remove("restore_model");
        object.remove("default_model");
        let decoded: BackendSnapshot = serde_json::from_value(old).unwrap();
        assert!(decoded.providers.is_none());
        assert!(decoded.profiles.is_none());
        assert!(decoded.profile_name.is_none());
        assert!(decoded.default_model.is_none());
        assert!(decoded.restore_model);
    }

    #[test]
    fn activation_flushes_the_snapshot_before_a_new_turn() {
        let (shared, rx, _) = test_shared();
        shared.emit(UiEvent::BackendSnapshot(Box::new(snapshot())));
        assert!(rx.try_recv().is_err(), "the snapshot must buffer");

        let barrier = Arc::new(std::sync::Barrier::new(2));
        let contender_barrier = barrier.clone();
        let (done_tx, done_rx) = std::sync::mpsc::channel();
        let contender = {
            let shared = shared.clone();
            std::thread::spawn(move || {
                contender_barrier.wait();
                shared.emit(UiEvent::TurnStart);
                done_tx.send(()).unwrap();
            })
        };

        shared.activate_inner(|| {
            barrier.wait();
            assert!(matches!(
                shared.gate.try_lock(),
                Err(std::sync::TryLockError::WouldBlock)
            ));
            assert!(rx.try_recv().is_err(), "the flush has not started");
            assert!(matches!(
                done_rx.recv_timeout(Duration::from_millis(25)),
                Err(std::sync::mpsc::RecvTimeoutError::Timeout)
            ));
        });
        contender.join().unwrap();

        assert!(matches!(rx.try_recv(), Ok(UiEvent::BackendSnapshot(_))));
        assert!(matches!(rx.try_recv(), Ok(UiEvent::TurnStart)));
    }

    #[test]
    fn another_windows_submit_and_cancel_update_busy_accounting() {
        let (shared, _rx, busy) = test_shared();
        shared
            .core
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .selected = Some("s".to_owned());
        shared.observe(&UiEvent::PromptSubmitted {
            prompt: "first".into(),
            sent: Vec::new(),
            defer: false,
            id: 0,
        });
        shared.observe(&UiEvent::TurnStart);
        shared.observe(&UiEvent::PromptSubmitted {
            prompt: "parked".into(),
            sent: Vec::new(),
            defer: true,
            id: 0,
        });
        assert_eq!(
            shared
                .core
                .lock()
                .unwrap()
                .sessions
                .values()
                .map(|s| s.accepted)
                .sum::<usize>(),
            2
        );
        assert!(busy.load(Ordering::Relaxed));

        shared.observe(&UiEvent::PromptsCancelled);
        assert_eq!(
            shared
                .core
                .lock()
                .unwrap()
                .sessions
                .values()
                .map(|s| s.accepted)
                .sum::<usize>(),
            1
        );
        assert!(busy.load(Ordering::Relaxed));

        shared.observe(&UiEvent::TurnDone {
            ok: true,
            error: None,
            cost: 0.0,
        });
        assert_eq!(
            shared
                .core
                .lock()
                .unwrap()
                .sessions
                .values()
                .map(|s| s.accepted)
                .sum::<usize>(),
            0
        );
        assert!(!busy.load(Ordering::Relaxed));
    }

    #[test]
    fn broker_timestamps_are_rebased_to_the_desktop_clock() {
        let mut snapshot = snapshot();
        snapshot.live = Some(crate::state::LiveTurn {
            started_ms: 95_000,
            phase: LivePhase::Retrying {
                error: "wait".into(),
                attempt: 1,
                total: 3,
                deadline_ms: 105_000,
            },
            ..crate::state::LiveTurn::default()
        });
        snapshot.activity = LiveActivity {
            subagents: vec![crate::state::LiveSubagent {
                id: "sub-1".into(),
                name: "worker".into(),
                phase: "running".into(),
                started_ms: 92_000,
                context_tokens: None,
                context_window: None,
                cost_usd: None,
            }],
            jobs: vec![crate::state::LiveJob {
                id: "job-1".into(),
                run_key: None,
                command: "sleep 10".into(),
                status: "running".into(),
                started_ms: 97_000,
            }],
        };
        snapshot.sessions = vec![SessionRow {
            path: PathBuf::from("session-1"),
            title: "Saved".into(),
            saved_ms: 90_000,
            active: true,
            workspace: Some(PathBuf::from("/work/project")),
        }];

        rebase_snapshot(&mut snapshot, 5_000);
        let live = snapshot.live.unwrap();
        assert_eq!(live.started_ms, 90_000);
        let LivePhase::Retrying { deadline_ms, .. } = live.phase else {
            panic!("expected a retry deadline");
        };
        assert_eq!(deadline_ms, 100_000);
        assert_eq!(snapshot.activity.subagents[0].started_ms, 87_000);
        assert_eq!(snapshot.activity.jobs[0].started_ms, 92_000);
        assert_eq!(snapshot.sessions[0].saved_ms, 85_000);

        let mut event = UiEvent::LiveActivity(LiveActivity {
            jobs: vec![crate::state::LiveJob {
                id: "job-2".into(),
                run_key: None,
                command: "sleep 20".into(),
                status: "running".into(),
                started_ms: 95_000,
            }],
            ..LiveActivity::default()
        });
        rebase_event(&mut event, -5_000);
        let UiEvent::LiveActivity(activity) = event else {
            panic!("expected live activity");
        };
        assert_eq!(activity.jobs[0].started_ms, 100_000);
        assert_eq!(local_timestamp(0, -5_000), 0);
        assert_eq!(clock_offset(0), 0);
    }

    #[cfg(unix)]
    #[test]
    fn folder_listing_reads_only_remote_directories() {
        let _spawn_guard = process_spawn_test_guard();
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("remote home");
        for directory in [".hidden", "a b", "it's ok", "projects", "Zeta"] {
            std::fs::create_dir_all(home.join(directory)).unwrap();
        }
        std::fs::write(home.join("file.txt"), "not a folder").unwrap();
        let quoted = temp.path().join("weird ' dir");
        std::fs::create_dir_all(quoted.join("child")).unwrap();
        let ssh = fake_ssh(temp.path(), &home);
        let environment = environment();

        let names = list_folders_using(&ssh, &environment, &home.to_string_lossy()).unwrap();
        assert_eq!(names, [".hidden", "a b", "it's ok", "projects", "Zeta"]);

        let children = list_folders_using(&ssh, &environment, &quoted.to_string_lossy()).unwrap();
        assert_eq!(children, ["child"]);

        let missing = home.join("missing").to_string_lossy().into_owned();
        assert!(
            list_folders_using(&ssh, &environment, &missing)
                .unwrap()
                .is_empty()
        );
    }

    fn test_connection(
        writer: Stream,
        shared: Arc<RemoteShared>,
        busy: Arc<AtomicBool>,
    ) -> Arc<RemoteConnection> {
        let shutdown = writer.try_clone().unwrap();
        let forward = Arc::new(Forward {
            child: Mutex::new(None),
            local: ForwardEndpoint::new().unwrap(),
            stderr: Arc::new(Mutex::new(String::new())),
            stderr_drain: Mutex::new(None),
        });
        let (writer_tx, writer_rx) = std::sync::mpsc::channel();
        let closed = Arc::new(AtomicBool::new(false));
        let writer_thread = spawn_writer(
            writer,
            writer_rx,
            shared.clone(),
            closed.clone(),
            shutdown.try_clone().unwrap(),
        )
        .unwrap();
        Arc::new(RemoteConnection {
            writer: Mutex::new(Some(writer_tx)),
            writer_thread: Mutex::new(Some(writer_thread)),
            shutdown,
            reader: Mutex::new(None),
            shared,
            closed,
            busy,
            _forward: forward,
        })
    }

    #[test]
    fn close_interrupts_a_queued_writer_to_a_peer_that_is_not_reading() {
        let (writer, _peer) = Stream::pair().unwrap();
        let (shared, _rx, busy) = test_shared();
        let connection = test_connection(writer, shared, busy);

        let (sent_tx, sent_rx) = std::sync::mpsc::channel();
        let sender = {
            let connection = connection.clone();
            std::thread::spawn(move || {
                let sent = connection.send(crate::state::Cmd::Submit {
                    prompt: "x".repeat(16 * 1024 * 1024),
                    images: Vec::new(),
                    session: None,
                    prompt_id: 0,
                    generation: None,
                });
                sent_tx.send(sent).unwrap();
            })
        };
        // The application worker only queues the command. It must not wait
        // for this peer's socket buffers to drain.
        let queued = sent_rx.recv_timeout(Duration::from_secs(2));
        std::thread::sleep(Duration::from_millis(50));

        let (closed_tx, closed_rx) = std::sync::mpsc::channel();
        let closer = {
            let connection = connection.clone();
            std::thread::spawn(move || {
                connection.close();
                closed_tx.send(()).unwrap();
            })
        };
        assert!(
            closed_rx.recv_timeout(Duration::from_secs(2)).is_ok(),
            "close waited for the blocked writer"
        );
        closer.join().unwrap();
        sender.join().unwrap();
        assert!(
            matches!(queued, Ok(true)),
            "the worker blocked instead of queueing the write"
        );
    }

    #[test]
    fn a_write_failure_and_reader_wakeup_emit_one_failure() {
        let _spawn_guard = process_spawn_test_guard();
        let (writer, peer) = Stream::pair().unwrap();
        let (shared, rx, busy) = test_shared();
        shared.activate();
        let connection = test_connection(writer, shared.clone(), busy);
        drop(peer);

        // A closed loopback TCP peer on Windows may accept one write
        // before its reset arrives, so keep sending until the writer sees
        // the failure instead of assuming the first write fails.
        let mut first = None;
        for _ in 0..16 {
            let _ = connection.send(crate::state::Cmd::Submit {
                prompt: "hello".into(),
                images: Vec::new(),
                session: None,
                prompt_id: 0,
                generation: None,
            });
            if let Ok(event) = rx.recv_timeout(Duration::from_millis(200)) {
                first = Some(event);
                break;
            }
        }
        let first = first
            .or_else(|| rx.recv_timeout(Duration::from_secs(2)).ok())
            .expect("the writer reported the closed peer");
        assert!(matches!(
            first,
            UiEvent::BackendFailed(ref message) if message.contains("cannot send")
        ));
        // The socket shutdown wakes the reader, which reports the same
        // terminal failure through this path.
        shared.fail("the remote broker connection failed".into());
        assert!(rx.try_recv().is_err(), "duplicate BackendFailed event");
        connection.close();
    }
}
