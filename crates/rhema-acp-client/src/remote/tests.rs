//! Tests for remote launchers, broker installs, forwarding, clock rebasing and folder listing.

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
        String::from_utf8_lossy(&output.stderr).contains("remote rhema is not installed: rhema"),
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
        files: Vec::new(),
        defer: false,
        id: 0,
    });
    shared.observe(&UiEvent::TurnStart);
    shared.observe(&UiEvent::PromptSubmitted {
        prompt: "parked".into(),
        sent: Vec::new(),
        files: Vec::new(),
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
                files: Vec::new(),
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
            files: Vec::new(),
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
