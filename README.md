# Rhema Desktop

Rhema Code as a desktop app. The same agent, config, and sessions as
the `rhema` terminal, drawn by the Rune UI framework (Rust, GPU
rendered) instead of a terminal grid.

## What works

- **Turns** stream live: assistant text renders as markdown with
  highlighted code blocks (long lines wrap), prompts sit in chat
  bubbles, and a spinner strip shows the thinking phase with the
  reasoning tail. Markdown images (`![alt](path)`) resolve from the
  active environment's workspace, local or remote, or an `http(s)` URL
  and draw inline; click one to
  open it in a full-window preview that zooms, pans and closes on
  Escape. Images attached to prompts enlarge the same way. Text sent
  during a turn steers the active generation;
  commands and image prompts keep their arrival order. Esc cancels the
  running turn. Resumed sessions keep their full history; the transcript
  builds and lays out only the rows around the viewport, so scrolling
  back stays at full frame rate.
- **Tool calls** read as sentences: `cat README.md` renders as "Read
  file README.md" under a Lucide document glyph, `rg` as "Grepped
  'pattern' in src/", `printf > file` as "Write file x". The labels
  come from the same bash-intent-filter crate rhema-code's transcript
  uses; unmodeled commands render as "Ran command <command>". Every row
  carries its exit code and expands to the full output. When a bash `see`
  views image files, the same pictures draw under the row and open in
  the full-window preview on click.
- **Icons** use Lucide for controls and environment glyphs. Provider
  marks come from OpenCode's provider sprite, except the SubQ mark from
  SubQ's brand symbol, the llama.cpp mark from llama.app, the Strata
  mark from Strata's three-bar logo, and the Fireworks mark from
  Fireworks' logo. The Providers page, add-provider catalog, and form
  all draw them as SVG tinted by the element color.
- **Startup** opens the window immediately on a light config; the
  secret store, backend, and session list resolve in the background
  and fill in.
- **Status bar**: a full-width bar under the window shows the current
  profile in the sidebar section when the sidebar is open; click it to
  open the Profiles settings page. The main section shows the spinner
  and live agent state on the left, and the model picker (provider
  mark, model name, and chevron), thinking effort, context gauge,
  session cost, and remaining allowance on the right. The model item
  opens the catalog above the bar and switches only the conversation
  on screen.
- **Command palette**: Cmd+K on macOS and Ctrl+K on Windows and Linux
  opens a filterable list of window actions: new conversation, cancel the
  running turn, attach images, switch model, thinking effort, theme,
  settings pages, projects, open a new project, and saved sessions.
  Type to filter, Up and Down move the highlight, Enter runs the command,
  and Escape or the same shortcut closes it.
- **Slash commands**: typing `/` in the composer opens the completion
  list above the input, fed by the desktop's own command table and by
  the commands the live agent advertises over ACP
  (`available_commands`). Up and Down choose, Tab or a click
  completes, Enter runs the highlighted row, Escape dismisses; typing
  filters and re-opens. Desktop rows open the surfaces the terminal's
  commands do: `/model` the default-model page (an argument switches
  and persists), `/switch` the session picker (an argument switches
  this conversation), `/thinking` the effort dropdown or a direct
  switch, `/profile`, `/sandbox`, `/search on|off`, `/decide on|off`,
  `/login`, `/settings`, `/skills`, `/subagents`, `/mcp`, `/retry`
  (re-sends the failed turn), `/clear` and `/new` (fresh
  conversation), `/resume` and `/r` (the session sidebar), and
  `/exit` and `/quit`. A name only the agent advertises completes and
  goes out as the prompt for the agent to route: `rhema acp` routes
  `/thinking` and `/model` in its sessions today, and anything else it
  advertises later shows up here without a desktop change. An unknown
  name declines in-band, as the terminal's does.

- **Profiles** live in the shared config's `profiles` map. The Profiles
  settings page lists each profile with its provider, model, key state,
  and the active one. Switch rebuilds the backend on the selected
  profile, records it as this workspace's last profile, and clears the
  environment's saved default so the profile's own model applies.
  Creating a profile adds an empty entry and leaves the active profile
  alone; add its provider on the Providers page after switching.
- **Sessions** save to the same cache rhema-code uses
  (`$XDG_CACHE_HOME/rhema/sessions`), so a conversation started here
  resumes in the terminal and the other way around. The sidebar groups
  every saved session under its workspace. The "+" button at the top of
  the sidebar opens a menu: "In current project" starts a new
  conversation in the current project, and "Open a new project" picks
  a folder and starts a new conversation there. Each project heading
  shows its name, and hovering it reveals a "+" button that starts a
  new conversation in that project and a chevron that folds its
  sessions. Click a session to resume it, right-click one to rename it,
  or open the project menu in the title bar to jump to another
  workspace or choose "Open a new project". The environment switcher
  sits beside it, and when the active session has a title (a custom
  name or a title the local model generated) the title bar shows it
  after the project. Each workspace shows sessions saved in the last
  day; when all its sessions are older, it shows the day of its newest
  session, and a toggle reveals the rest. Custom names save in the
  desktop preferences.
- **Providers** come from the active environment's shared config
  (`~/.config/rhema/config.yaml` on that machine) and its encrypted
  secret store. The "+" button in the settings sheet opens a dialog
  that lists every provider kind with its icon, filters by name and by
  access kind (subscription, api, local), and asks for what the pick
  needs; ChatGPT and GitHub Copilot sign in through the browser
  instead of asking for a key, and saving rebuilds the backend
  without a restart. Fifteen kinds are supported, from Anthropic and
  OpenAI to local llama.cpp and Strata servers. SubQ is listed for both
  its subscription plans and its pay-as-you-go API.
- **Models** come from the active environment's live session selects
  across every provider instance. In Settings → Models, click a row to
  set the default for new sessions in that environment; the desktop
  saves it per environment and reapplies it when the environment
  attaches, while open conversations keep their models. The status bar
  picker switches only the current conversation. The picker opens on
  favorites across every provider, searches by name or id, filters by
  provider from its left rail, and stars favorites, which save in the
  desktop prefs and sort above the rest. Existing sessions keep the
  model they started with unless the status bar picker changes it.
  Pricing, context window, and the vision verdict follow the agent's
  model metadata.
- **MCP** settings live in the same store as the terminal. The
  settings sheet lists stdio and HTTP servers, adds and removes them,
  and mutes them without exposing environment or header values.
- **Capabilities** settings cover sandbox, skills, subagents, web search,
  and decision models under one sidebar group. The Sandbox page lists
  local, bubblewrap, and stored instances, activates one, and adds or
  removes instances. The Skills page discovers the four skill tiers and
  toggles each skill through the shared `skills_disabled` set. The
  Subagents page sets the parallel job cap and picks a default subagent
  model from the catalog. The Web search and Decision models pages switch
  each macro on or off, add and remove provider instances, order the
  search chain, and pick the default decision model. Keys go to the
  encrypted secret store when it accepts them. Changes persist to the
  shared config and rebuild the local backend.
- **Background work** pins running subagents and up to four shells below
  the transcript, with phase, context, cost, and age where the agent knows
  them. Rows refresh once per second through a status request with its own
  timeout, so an unresponsive agent cannot block Cancel. The activity region
  scrolls when many subagents are running, and rows stay after the foreground
  turn. Finished work arrives as job and subagent cards, including cards
  recovered when a session resumes.
- **Skills** load from the same four tiers as the terminal (workspace,
  config dir, `.agents` dirs). A trigger match reads its own SKILL.md
  through bash, exactly as rhema-code does.
- **Approvals** are automatic. Active-session permission requests select
  the agent's allow option. There is no approval dialog.
- **Three faces, one job each**: Inter for the chrome (sidebar,
  buttons, settings), Plus Jakarta Sans for the conversation (user
  prompts, model replies), JetBrains Mono for tool calls and code
  blocks. All three are embedded and licensed in `assets/fonts/`.
  **Appearance** also switches between the Jadeite dark and light
  themes, the terminal's palette, ported color for color, and the
  message face can be swapped for any font installed on the machine
  (a filterable picker, each name shown in its own face) with any
  whole-pixel size from 10 to 28, both live.
- **Remote environments** attach over SSH to a persistent, standalone
  broker. The broker owns the remote `rhema acp` subprocess and keeps
  the conversation state between window attachments. Providers,
  Profiles, Models, and capability settings follow the selected
  environment: its broker exposes its profiles and capability snapshot
  in the state snapshot and applies the commands to its own config. Settings stores the host,
  icon, port, identity file, and the learned session without storing SSH
  secrets. Closing the window detaches only its SSH forward;
  the remote turn and its jobs keep running.
- **Native chrome**: on macOS the traffic lights keep the leading edge
  of the titlebar (Rune's chrome insets); the full-screen menu bar
  push-down is honored too.
- **Text selection** works across the conversation: drag through
  replies and user messages as one text (a selection group), copy
  with the platform shortcut.
- **Scroll bar**: the transcript carries a scroll bar themed to the
  palette, always up while the conversation overflows, draggable and
  track-clickable.

## Running

The agent runs as an ACP subprocess: the desktop spawns
`rhema acp --protocol v2` (the `rhema` binary on the PATH, override
with `RHEMA_DESKTOP_ACP_COMMAND`) and renders what the wire carries.
The agent owns the sessions and the providers, so the conversation
survives the window: quit, reopen, and the sidebar still lists it.

Optional Rhema extensions are negotiated during initialize. A baseline
ACP agent without them still runs turns: the desktop queues prompts
locally until each turn ends, skips unadvertised auth and status calls,
and marks MCP settings unavailable. Image attachments follow the
agent's prompt capabilities, and unknown metadata is ignored.

The workspace is the current directory; pass a path to open another
one:

    cargo run --release -- ~/Documents/prjs/some-project

## Remote environments

Open **Settings**, then **Environments**, and add a name and SSH host. The host
uses OpenSSH syntax such as `user@example.com`. Port and identity file are
optional. SSH keys and agent forwarding stay in OpenSSH's own configuration and
stores. The launcher finds `rhema-broker` and `rhema` with `command -v` using
the remote SSH session's `PATH`, in its existing order. The automatically
installed `~/.local/bin/rhema-broker` is a fallback when `PATH` has no broker.
SSH commands skip interactive shell profiles, so when the SSH `PATH` has no
`rhema` the launcher runs the user's login shell to read the `PATH` from its
startup files and searches that too. Each saved
environment has an Edit button for its fields and title-bar icon. Icon edits
keep the current attachment. Name, SSH, and identity-file edits reconnect an
active environment; a new name or SSH destination does not inherit the old
endpoint's saved session.

The environment belongs to the SSH host and port, not to one project. Duplicate
destinations are rejected. Its sidebar groups sessions from every workspace
under workspace headings. The folder picker behind "Open a new project"
browses this machine only. Resume sends the session's directory back to ACP.
After a resume, a new conversation starts in the same workspace. Before the
first resume, it starts in the remote home.

Environments is the first settings section. The title bar also lists This
machine and every saved environment behind the environment switcher.
Providers and Models follow the selected environment. Provider edits run
through that environment's broker; an older broker keeps the Providers
page read-only until it is updated.

Build the server binary without the desktop or Rune:

    cargo build --release -p rhema-desktop-backend --bin rhema-broker

Keep `target/release/rhema-broker` beside the desktop executable. When
the remote broker is missing or reports another `--version`
wire build, the desktop uploads that standalone binary over SSH and
installs it as `~/.local/bin/rhema-broker`. It checks the uploaded
binary with `--version` before atomically moving it into place, then
stops the old broker so the next launch starts the new one. Set
`RHEMA_DESKTOP_BROKER` to use a different local broker path, including
in a packaged app. The desktop app is not needed on the server.

The uploaded broker must match the remote OS and architecture; the
install stops without replacing the destination when it cannot run
there. Provide a matching binary through `RHEMA_DESKTOP_BROKER`, or
install it manually for cross-platform attachments. A compatible
`rhema` binary must also be installed on the server. Use the same Rhema
Desktop release for the local app and remote broker. Environments saved
by older versions remain readable; their workspace and executable fields
are ignored.

The desktop starts a broker with the equivalent of:

    rhema-broker \
      --socket "$HOME/.cache/rhema/desktop/<name>.sock" \
      --workspace "$HOME"

The broker starts `rhema acp --protocol v2` itself. It owns that agent,
the session state, and the live event stream. A window attaches to the
broker through a private Unix socket forwarded by SSH. The broker wire
protocol is internal to Rhema Desktop; ACP still runs only between the
broker and `rhema`.

The launcher checks the broker's `--version` and probes the socket
before starting a process, so reopening an environment reuses a live,
matching broker. When no broker is running, it
passes the learned session id with `--resume-session`; the new broker
restores that transcript before the window attaches. Attaching to a
live broker never sends another resume into its running turn. The
socket directory is private, and the desktop passes an explicit forward
that SSH config cannot clear. Closing the window closes only the SSH
client. The remote broker keeps the session, running turn, and jobs
alive; reopening the environment attaches to the current transcript,
including its prompts, partial answer, and running indicator. A dropped
connection retries automatically three times after 10 ms, 1 s, and 3 s,
and the status bar's Refresh button retries immediately. When the host
network returns while the active environment is disconnected, the
desktop retries too. Removing the active environment returns to this
machine. Quitting a local window still stops its local agent subprocess.
The desktop waits for the worker and transport to close before exiting.

## Keys

| Key | Action |
| --- | --- |
| enter | send the prompt (shift+enter makes a newline) |
| esc | cancel the running turn and clear queued prompts |
| ctrl+n | new conversation |
| ctrl+b | toggle the session sidebar |
| ctrl+, | open settings |
| cmd+k / ctrl+k | open the command palette |

## Layout

`backend/` contains the headless worker, transcript reducer, SSH
transport, broker protocol, and the `rhema-broker` binary. It has no
Rune dependency. `src/` contains the Rune window, settings, and image
preview cache, and uses `backend/` as a library.

The agent runs on a worker thread behind one interface: it drains a
command channel (`Cmd`) and streams `UiEvent`s
back over an unbounded mpsc channel, waking the UI thread per event;
the UI polls the channel at the start of every frame and never blocks
on the worker. The ACP connection lives on the same runtime. Permission
requests are answered on the SDK's dispatch loop without waiting for UI
input. A remote window runs
the same worker against a broker attachment instead of a local ACP
transport. The remote broker runs a second worker that owns the local
ACP connection on that machine.

## Status

The ACP backend owns providers, sessions, MCP, jobs, subagents,
vision, search, and decision wiring. The desktop renders their streamed
updates. Remote SSH attachment uses the persistent broker described
above; quitting the window stops only a local agent subprocess.
