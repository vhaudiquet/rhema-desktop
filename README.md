# Rhema Desktop

Rhema Code as a desktop app. The same agent, config, and sessions as
the `rhema` terminal, drawn by the Rune UI framework (Rust, GPU
rendered) instead of a terminal grid.

## What works

- **Turns** stream live: assistant text renders as markdown with
  highlighted code blocks (long lines wrap), prompts sit in chat
  bubbles, and a spinner strip shows the thinking phase with the
  reasoning tail. Esc cancels the running turn. Sessions past 400
  rows render the tail with a note marking the cut, so huge resumed
  histories stay at full frame rate.
- **Tool calls** read as sentences: `cat README.md` renders as "Read
  file README.md" under a Lucide document glyph, `rg` as "Grepped
  'pattern' in src/", `printf > file` as "Write file x". The labels
  come from the same bash-intent-filter crate rhema-code's transcript
  uses; unmodeled commands keep the plain `$ command` form. Every row
  carries its exit code and expands to the full output.
- **Icons** are Lucide throughout, one SVG set at a 24 view box,
  stroke drawn, tinted per element.
- **Startup** opens the window immediately on a light config; the
  secret store, backend, and session list resolve in the background
  and fill in.
- **Sessions** save to the same cache rhema-code uses
  (`$XDG_CACHE_HOME/rhema/sessions`), so a conversation started here
  resumes in the terminal and the other way around. The sidebar lists
  every saved session; click to resume.
- **Providers** come from the shared config
  (`~/.config/rhema/config.yaml`) and its encrypted secret store. The
  "+" button in the settings sheet opens a dialog that lists every
  provider kind with its icon, filters by name and by access kind
  (subscription, api, local), and asks for what the pick needs; saving
  rebuilds the backend without a restart. Twelve kinds are supported,
  from Anthropic and OpenAI to a local llama.cpp server.
- **Models** come from the live session's selects across every
  provider instance. Click a row to switch; pricing, context window,
  and the vision verdict follow the agent's model metadata.
- **MCP** settings live in the same store as the terminal. The
  settings sheet lists stdio and HTTP servers, adds and removes them,
  and mutes them without exposing environment or header values.
- **Background work** from the agent arrives as job and subagent cards
  in the transcript, including cards recovered when a session resumes.
- **Skills** load from the same four tiers as the terminal (workspace,
  config dir, `.agents` dirs). A trigger match reads its own SKILL.md
  through bash, exactly as rhema-code does.
- **Approvals** are off by default (the terminal's own default: the
  sandbox is the boundary). A pending bash call shows as a card with
  deny, allow, and an "Always" answer that approves the command for
  the rest of the session.
- **Three faces, one job each**: Inter for the chrome (sidebar,
  buttons, settings), Plus Jakarta Sans for the conversation (user
  prompts, model replies), JetBrains Mono for tool calls and code
  blocks. All three are embedded and licensed in `assets/fonts/`.
  **Appearance** also switches between the Jadeite dark and light
  themes, the terminal's palette, ported color for color, and the
  message face can be swapped for any font installed on the machine
  (a filterable picker, each name shown in its own face) with any
  whole-pixel size from 10 to 28, both live.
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

The agent runs as an ACP subprocess by default: the desktop spawns
`rhema acp --protocol v2` (the `rhema` binary on the PATH, override
with `RHEMA_DESKTOP_ACP_COMMAND`) and renders what the wire carries.
The agent owns the sessions and the providers, so the conversation
survives the window: quit, reopen, and the sidebar still lists it.
`RHEMA_DESKTOP_ACP=0` serves the agent in-process instead, when the
binary is built with the feature:

    cargo run --release --features embedded

The workspace is the current directory; pass a path to open another
one:

    cargo run --release -- ~/Documents/prjs/some-project

## Keys

| Key | Action |
| --- | --- |
| enter | send the prompt (shift+enter makes a newline) |
| esc | cancel the running turn, deny the pending approval |
| ctrl+n | new conversation |
| ctrl+b | toggle the session sidebar |
| ctrl+, | open settings |

## Layout

The agent runs on a worker thread behind one interface: it drains a
command channel (`Cmd`) and streams `UiEvent`s
back over an unbounded mpsc channel, waking the UI thread per event;
the UI polls the channel at the start of every frame and never blocks
on the worker. The ACP connection lives on the same runtime (the
dispatch loop is the SDK's; a permission request hands its responder
to a blocking task instead of parking the loop). The embedded
backend's approval gate follows the same rule: the hook parks on a
std channel while the UI answers from a button, the pairing
rhema-code's own bridge doc spells out.

## Status

The default ACP backend owns providers, sessions, MCP, jobs, subagents,
vision, search, and decision wiring. The desktop renders their streamed
updates and approval requests. Remote SSH attachment is not implemented
yet; quitting the window stops the local agent subprocess.
