//! Remote launcher and broker installer shell scripts.

use super::*;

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
pub(crate) fn launcher_script(environment: &RemoteEnvironment) -> String {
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
/// Downloads the broker channel's installer on the remote host and runs
/// it there. The installer detects the remote OS and architecture, reads
/// the broker channel's manifest, and verifies and installs the artifact
/// itself, so the desktop never guesses the remote platform or fetches
/// the artifact itself. Its `RHEMA_DIST_BASE` is pinned to this base so a
/// mirror or cache serves the installer and the artifact it fetches.
pub(crate) fn broker_installer_script(base: &str) -> String {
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
/// Installs an explicitly supplied broker beside the user's other local
/// executables. The new file is run before the atomic rename, so an
/// incompatible upload never replaces a working broker and a failed upload
/// leaves no partial executable behind. Like the launcher, compatibility
/// is the wire build rather than the package version.
pub(crate) fn install_script() -> String {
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
