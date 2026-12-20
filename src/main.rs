//! Rhema Desktop: rhema-code's agent in a Rune window. Boots the
//! shared config, starts the agent worker thread, and runs the UI.

#![forbid(unsafe_code)]

mod acp;
mod agent;
mod config;
mod icons;
mod intents;
mod mcp;
mod palette;
mod settings;
mod state;
#[cfg(feature = "embedded")]
mod transcript;
mod view;
#[cfg(feature = "embedded")]
mod wire;

use std::sync::Arc;
use std::sync::Mutex;

use rune::{AppSpec, Key, KeyEvent, Tx};

use state::{
    App, CatalogState, Cmd, LivePhase, LiveTurn, McpUi, Notice, NoticeKind, Row, ToolRow, UiEvent,
};

fn main() {
    // A workspace arrives as a bare path argument; anything else in the
    // extras is a flag value the app does not know, and must not
    // become one.
    let workspace = rune::extra_args()
        .iter()
        .find(|arg| !arg.starts_with('-') && std::path::Path::new(arg.as_str()).is_dir())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."))
        });
    let workspace = workspace.canonicalize().unwrap_or(workspace);

    // The light config keeps the keychain off the startup path: the
    // window opens on it, the worker boots fully and reports back.
    let cfg = match config::Cfg::boot_light(&workspace) {
        Ok(cfg) => cfg,
        Err(err) => {
            eprintln!("rhema-desktop: {err:#}");
            std::process::exit(1);
        }
    };
    let prefs = config::load_prefs(&cfg.home);

    // The three faces of the app, embedded and registered at boot. A
    // non-empty `fonts` list replaces the built-ins entirely, so the
    // three Inter cuts ride along to keep the chrome exactly as it
    // was; the sans slot is Inter, the mono slot is JetBrains Mono
    // (tool rows, code blocks, captions), and message text names Plus
    // Jakarta Sans through `content_style`.
    static EMBEDDED: &[&[u8]] = &[
        include_bytes!("../assets/fonts/Inter-Regular.ttf"),
        include_bytes!("../assets/fonts/Inter-Medium.ttf"),
        include_bytes!("../assets/fonts/Inter-SemiBold.ttf"),
        include_bytes!("../assets/fonts/PlusJakartaSans-VF.ttf"),
        include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf"),
        include_bytes!("../assets/fonts/JetBrainsMono-Medium.ttf"),
        include_bytes!("../assets/fonts/JetBrainsMono-Bold.ttf"),
    ];

    let waker: Arc<Mutex<Option<rune::runtime::Waker>>> = Arc::new(Mutex::new(None));
    // Scene captures are deterministic, self-contained UI fixtures.
    // Real headless ACP smoke runs do not pass --scene and keep the worker.
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    let scene = args
        .iter()
        .position(|arg| arg == "--scene")
        .and_then(|index| args.get(index + 1))
        .map(String::as_str);
    let scene_capture = rune::is_headless() && scene.is_some();
    let (cmds, events) = if scene_capture {
        agent::offline()
    } else {
        agent::start(cfg.clone(), waker.clone())
    };

    // The headless test hook: a prompt submitted through the composer's
    // own path once the frame loop runs, so a real turn can be watched
    // end to end.
    let test_prompt = std::env::var("RHEMA_DESKTOP_PROMPT")
        .ok()
        .filter(|p| !p.is_empty());

    let state = App {
        events,
        cmds,
        waker,
        test_prompt,
        cfg: cfg.clone(),
        backend: None,
        backend_generation: 0,
        catalog: CatalogState::Idle,
        mcp: McpUi::default(),
        notices: Vec::new(),
        rows: Vec::new(),
        live: None,
        activity: state::LiveActivity::default(),
        running: false,
        awaiting_turn: false,
        queued: Vec::new(),
        cancel: None,
        thinking: cfg.profile().thinking_effort(),
        cost: 0.0,
        last_usage: None,
        context_window: None,
        checkpoint: None,
        sessions: Vec::new(),
        loading_session: false,
        sidebar_open: prefs.sidebar_open.unwrap_or(true),
        appearance: prefs.appearance.unwrap_or(palette::Appearance::Dark),
        composer: rune::TextEdit::default(),
        settings_open: false,
        settings: state::SettingsUi {
            size_field: rune_kit::NumberFieldState::new(Some(f64::from(
                prefs.content_size.unwrap_or(view::CONTENT_SIZE_DEFAULT),
            ))),
            ..Default::default()
        },
        picker: state::ModelPicker::default(),
        pending: Vec::new(),
        images: None,
        prefs,
        window_title: None,
        focused_once: false,
    };

    let mut spec = AppSpec::without_init("Rhema", (1180.0, 760.0), view::view);
    spec.min_size = Some((760.0, 520.0));
    spec.fonts = EMBEDDED;
    spec.families = ("Inter", "JetBrains Mono");
    spec.setup = Some(setup);
    spec.poll = Some(poll);
    spec.on_key = Some(on_key);
    spec.scenes = &[
        ("settings", |s: &mut App| {
            s.settings_open = true;
        }),
        ("appearance", |s: &mut App| {
            s.settings_open = true;
            s.settings.section = crate::state::SettingsSection::Appearance;
        }),
        ("font-picker", |s: &mut App| {
            s.settings_open = true;
            s.settings.section = crate::state::SettingsSection::Appearance;
            s.settings.font_picker = true;
        }),
        ("resume", resume_scene),
        ("light", |s: &mut App| {
            s.appearance = palette::Appearance::Light;
        }),
        ("onboard", |s: &mut App| {
            s.backend = None;
        }),
        ("demo", demo_rows),
        ("tiny-resume", |s: &mut App| {
            // The resumed tail's first rows, verbatim: a long user
            // prompt, two tool calls, one prose paragraph.
            let raw_command = "git -C /tmp/rune rev-parse HEAD; echo ===; curl -s https://crates.io/api/v1/crates/rhema-core | jq -r '.versions[0].version'".to_owned();
            s.rows = vec![
                Row::Meta("resumed · 6 messages · 1 turn".into()),
                Row::Tool(crate::state::ToolRow { id: "t1".into(), name: "bash".into(), args: raw_command.to_string(), output: String::new(), exit: Some(0), error: false, running: false }),
                Row::Assistant { text: "Empty workspace, so I'm building from scratch. Let me explore the sibling projects to understand what \"Rhema\" looks like and what frameworks are available.".into(), streaming: false },
            ];
        }),
        ("resume-sync", resume_scene),
        ("running", |s: &mut App| {
            demo_rows(s);
            s.running = true;
            s.live = Some(LiveTurn {
                text: String::new(),
                thinking_raw: String::new(),
                thinking_tail: "skimming the parser module for the flaky retry path".into(),
                started_ms: now_ms().saturating_sub(7_000),
                phase: LivePhase::Thinking,
            });
        }),
        ("queued", |s: &mut App| {
            demo_rows(s);
            s.running = true;
            s.live = Some(LiveTurn {
                text: "The retry ladder now keeps its attempt counter across re-entry.".into(),
                started_ms: now_ms().saturating_sub(7_000),
                phase: LivePhase::Running,
                ..LiveTurn::default()
            });
            s.queued.push(state::QueuedPrompt {
                prompt: "Now run the parser tests and show me the result.".into(),
                sent: Vec::new(),
            });
        }),
        ("live-activity", |s: &mut App| {
            demo_rows(s);
            s.running = true;
            s.live = Some(LiveTurn {
                thinking_tail: "checking the parser retry boundary".into(),
                started_ms: now_ms().saturating_sub(7_000),
                phase: LivePhase::Thinking,
                ..LiveTurn::default()
            });
            demo_live_activity(s);
        }),
        ("live-activity-idle", |s: &mut App| {
            demo_rows(s);
            demo_live_activity(s);
        }),
        ("live-activity-many", |s: &mut App| {
            demo_rows(s);
            s.running = true;
            s.live = Some(LiveTurn {
                thinking_tail: "checking the parser retry boundary".into(),
                started_ms: now_ms().saturating_sub(7_000),
                phase: LivePhase::Thinking,
                ..LiveTurn::default()
            });
            s.activity.subagents = (0..12)
                .map(|index| state::LiveSubagent {
                    id: format!("job-{index}"),
                    name: format!("reviewer-{index}"),
                    phase: "thinking".into(),
                    started_ms: now_ms().saturating_sub(65_000),
                    context_tokens: Some(84_200),
                    context_window: Some(200_000),
                    cost_usd: Some(0.0042),
                })
                .collect();
            s.activity.jobs = (0..4)
                .map(|index| state::LiveJob {
                    id: format!("shell-{index}"),
                    run_key: None,
                    command: format!("cargo test --workspace --all-features --job {index}"),
                    status: "running".into(),
                    started_ms: now_ms().saturating_sub(12_000),
                })
                .collect();
        }),
        ("settings-models", |s: &mut App| {
            demo_rows(s);
            s.settings_open = true;
            s.settings.section = crate::state::SettingsSection::Models;
            s.catalog = CatalogState::Ready(fake_catalog());
        }),
        ("picker", |s: &mut App| {
            demo_rows(s);
            s.picker.open = true;
            s.catalog = CatalogState::Ready(fake_catalog());
        }),
        ("attachments", |s: &mut App| {
            demo_rows(s);
            // A picked image waiting in the composer's strip.
            const DEMO_PNG: &[u8] = include_bytes!("../assets/demo-screenshot.png");
            use base64::Engine as _;
            let b64 = base64::engine::general_purpose::STANDARD.encode(DEMO_PNG);
            s.pending.push(crate::state::PendingImage {
                name: "screenshot-2.png".into(),
                media: rhema_core::message::ImageMediaType::Png,
                b64: b64.clone(),
                preview: rune::Pixels::new(),
            });
            // The sent turn's own image renders in the bubble once
            // setup hydrates previews.
            s.rows.insert(
                4,
                Row::User {
                    text: "Here is the screenshot. The dark strip under the title bar should not be there.".into(),
                    images: vec![crate::state::SentImage::pending(b64)],
                },
            );
            // A multi-line command shows as one ellipsized line.
            s.rows.insert(
                5,
                Row::Tool(crate::state::ToolRow {
                    id: "tm".into(),
                    name: "bash".into(),
                    args: "{\"command\":\"cat > /tmp/notes.txt <<'EOF'\\nfirst line of notes\\nsecond line of notes\\nEOF\\nwc -l /tmp/notes.txt\"}".into(),
                    output: String::new(),
                    exit: Some(0),
                    error: false,
                    running: false,
                }),
            );
            // A failing call turns the icon red, no status badge.
            s.rows.insert(
                6,
                Row::Tool(crate::state::ToolRow {
                    id: "tf".into(),
                    name: "bash".into(),
                    args: "{\"command\":\"cargo build --release\"}".into(),
                    output: "error: linker failed".into(),
                    exit: Some(101),
                    error: true,
                    running: false,
                }),
            );
        }),
        ("settings-mcp", |s: &mut App| {
            demo_rows(s);
            s.settings_open = true;
            s.settings.section = crate::state::SettingsSection::Mcp;
            s.mcp.snapshot = Some(crate::mcp::Snapshot {
                servers: std::collections::BTreeMap::from_iter([
                    (
                        "jira".to_owned(),
                        crate::mcp::ServerEntry {
                            description: "Read and update Jira issues".to_owned(),
                            command: Some(vec![
                                "npx".to_owned(),
                                "-y".to_owned(),
                                "jira-mcp".to_owned(),
                            ]),
                            env: std::collections::BTreeMap::from_iter([(
                                "JIRA_TOKEN".to_owned(),
                                "secret".to_owned(),
                            )]),
                            ..crate::mcp::ServerEntry::default()
                        },
                    ),
                    (
                        "docs".to_owned(),
                        crate::mcp::ServerEntry {
                            description: "Search the product documentation".to_owned(),
                            url: Some("https://docs.example.com/mcp".to_owned()),
                            ..crate::mcp::ServerEntry::default()
                        },
                    ),
                ]),
                disabled: std::collections::BTreeSet::from_iter(["docs".to_owned()]),
                notices: Vec::new(),
                prompt: Some("MCP servers installed".to_owned()),
            });
        }),
        ("mcp-form", |s: &mut App| {
            demo_rows(s);
            s.settings_open = true;
            s.settings.section = crate::state::SettingsSection::Mcp;
            s.mcp.snapshot = Some(crate::mcp::Snapshot::default());
            s.settings.mcp_add = Some(crate::state::AddMcpServer::default());
        }),
        ("add-provider", |s: &mut App| {
            demo_rows(s);
            s.settings_open = true;
            s.settings.section = crate::state::SettingsSection::Providers;
            s.settings.add = Some(crate::state::AddProvider::open());
        }),
        ("provider-form", |s: &mut App| {
            demo_rows(s);
            s.settings_open = true;
            s.settings.section = crate::state::SettingsSection::Providers;
            let mut add = crate::state::AddProvider::open();
            add.picking = false;
            add.kind = 5; // Anthropic, the first api-key entry.
            s.settings.add = Some(add);
        }),
    ];

    let app = rune::App::new_with(spec, move || state);
    let app = app
        .titlebar(rune::Titlebar::new(view::TITLEBAR_H))
        .chrome(rune::Chrome {
            full_size_content: true,
            traffic_lights: None,
            drag_regions: true,
        });
    app.run();
}

/// Loads the newest saved session without a worker round-trip in embedded
/// builds. Default ACP builds use the deterministic resumed transcript:
/// their opaque session ids cannot be inferred from cache file paths.
fn resume_scene(s: &mut App) {
    #[cfg(feature = "embedded")]
    {
        if let Some(file) = config::list_sessions(&config::sessions_base(&s.cfg.home))
            .into_iter()
            .next()
            && let Ok(session) = rhema_host_agent::HostAgent::load_session_from(&file.path)
        {
            s.rows = crate::transcript::rows_from_history(&session);
        }
    }
    #[cfg(not(feature = "embedded"))]
    demo_rows(s);
}

/// The demo conversation's attached screenshot, encoded once.
fn demo_images() -> Vec<crate::state::SentImage> {
    const DEMO_PNG: &[u8] = include_bytes!("../assets/demo-screenshot.png");
    use base64::Engine as _;
    let b64 = base64::engine::general_purpose::STANDARD.encode(DEMO_PNG);
    vec![crate::state::SentImage::pending(b64)]
}

/// A catalog over two instances, for the picker scene's snapshot.
fn fake_catalog() -> Vec<crate::state::ModelRow> {
    let card = |id: &str, name: &str, limit: u64| rhema_provider::ModelCard {
        id: id.into(),
        display_name: name.into(),
        description: String::new(),
        input_token_limit: Some(limit),
        output_token_limit: Some(8192),
        supports_vision: Some(true),
        supports_chat: true,
        pricing: None,
        family: None,
        release_date: None,
        reasoning_levels: Vec::new(),
    };
    let mut rows = Vec::new();
    for (instance, picks) in [
        (
            "glm-coding-plan",
            [
                ("glm-5.3-flash", "GLM 5.3 Flash", 204_000),
                ("glm-5.3", "GLM 5.3", 204_000),
                ("glm-4.9-air", "GLM 4.9 Air", 132_000),
            ],
        ),
        (
            "opencode-go",
            [
                ("deepseek-v4.1-flash", "DeepSeek V4.1 Flash", 168_000),
                ("deepseek-v4.1", "DeepSeek V4.1", 168_000),
                ("kimi-k3", "Kimi K3", 262_000),
            ],
        ),
    ] {
        for (id, name, limit) in picks {
            rows.push(crate::state::ModelRow {
                card: card(id, name, limit),
                instance: instance.into(),
                selected: id == "glm-5.3-flash" && instance == "glm-coding-plan",
            });
        }
    }
    rows
}

/// The demo scene: a believable transcript for headless snapshots.
fn demo_rows(s: &mut App) {
    use rhema_core::output::Usage;
    s.backend = Some(state::BackendInfo {
        kind: "mistral".into(),
        instance: Some("personal".into()),
        model: Some("glm-5.3-flash".into()),
        vision: Some(true),
    });
    s.rows = vec![
        Row::Meta("resumed \u{b7} 12 messages \u{b7} 3 turns".into()),
        Row::User {
            text: "The parser test flakes on CI about one run in five, and it only shows up when the runner is slow enough that the retry countdown reaches zero before the assertion lands. Find it and fix it.".into(),
            images: demo_images(),
        },
        Row::Assistant {
            text: "Looking at the retry ladder first, then the test itself.".into(),
            streaming: false,
        },
        Row::Tool(ToolRow {
            id: "t0".into(),
            name: "bash".into(),
            args: r#"{"command":"cat src/parser/retry.rs"}"#.into(),
            output: "fn enter(&mut self, attempt: u32) {\n    self.attempt = attempt;\n}\n\nfn retry(&mut self, f: impl Fn() -> bool) -> bool {\n    f() || (self.attempt < MAX && retry(self))\n}".into(),
            exit: Some(0),
            error: false,
            running: false,
        }),
        Row::Tool(ToolRow {
            id: "t1".into(),
            name: "bash".into(),
            args: r#"{"command":"cargo test -p parser -- --nocapture"}"#.into(),
            output: "running 12 tests\ntest parser::tests::greedy_match ... FAILED\n\nfailures: greedy_match asserted Some(3) == None".into(),
            exit: Some(0),
            error: false,
            running: false,
        }),
        Row::Tool(ToolRow {
            id: "te".into(),
            name: "bash".into(),
            args: r#"{"command":"sudo cp target/release/rhema-desktop /usr/local/bin/"}"#.into(),
            output: String::new(),
            exit: Some(0),
            error: false,
            running: false,
        }),
        Row::Assistant {
            text: "The greedy matcher re-enters the retry ladder while the ladder is still counting down, so a slow CI runner lands on the stale attempt. The fix is to **hold the ladder's attempt counter** across the re-entry:\n\n```rust\nfn enter(&mut self, attempt: u32) {\n    self.attempt = attempt.max(self.attempt);\n}\n```\n\nOne line, and the counter never goes backwards.".into(),
            streaming: false,
        },
        Row::Tool(ToolRow {
            id: "t2".into(),
            name: "bash".into(),
            args: r#"{"command":"cargo test -p parser"}"#.into(),
            output: "running 12 tests\n...\ntest result: ok. 12 passed; 0 failed".into(),
            exit: Some(0),
            error: false,
            running: false,
        }),
        Row::Tool(ToolRow {
            id: "t3".into(),
            name: "bash".into(),
            args: r#"{"command":"printf 'ahoy\\n' > hello.txt && git add hello.txt"}"#.into(),
            output: "".into(),
            exit: Some(0),
            error: false,
            running: false,
        }),
        Row::Tool(ToolRow {
            id: "t4".into(),
            name: "bash".into(),
            args: r#"{"command":"rg \"attempt\" -n src/parser/"}"#.into(),
            output: "src/parser/retry.rs:12:    self.attempt = attempt.max(self.attempt);\nsrc/parser/retry.rs:31:    self.attempt < MAX".into(),
            exit: Some(0),
            error: false,
            running: false,
        }),
        Row::User {
            text: "Ship it.".into(),
            images: Vec::new(),
        },
        Row::Assistant {
            text: "Committed as `parser: hold the retry attempt across re-entry` \u{2014} the flake was the stale attempt, the fix one line.".into(),
            streaming: false,
        },
    ];
    s.cost = 0.0134;
    s.last_usage = Some(Usage {
        input_tokens: 14_233,
        output_tokens: 1_216,
        cached_input_tokens: 9_122,
        cost_usd: Some(0.0134),
    });
    s.context_window = Some(1_000_000);
}

/// Background rows shared by the running and idle scene captures.
fn demo_live_activity(s: &mut App) {
    s.activity = state::LiveActivity {
        subagents: vec![state::LiveSubagent {
            id: "job-3".into(),
            name: "reviewer".into(),
            phase: "thinking".into(),
            started_ms: now_ms().saturating_sub(65_000),
            context_tokens: Some(84_200),
            context_window: Some(200_000),
            cost_usd: Some(0.0042),
        }],
        jobs: vec![
            state::LiveJob {
                id: "shell-1".into(),
                run_key: None,
                command: "cargo test --workspace --all-features".into(),
                status: "running".into(),
                started_ms: now_ms().saturating_sub(12_000),
            },
            state::LiveJob {
                id: "shell-2".into(),
                run_key: None,
                command: "python3 -m http.server 8080".into(),
                status: "running".into(),
                started_ms: now_ms().saturating_sub(125_000),
            },
        ],
    };
}

/// The startup hook: installs the frame waker and flushes whatever the
/// worker already queued.
fn setup(s: &mut App, waker: rune::runtime::Waker) {
    *s.waker
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(waker.clone());
    s.images = Some(rune::ImageCache::new(waker.clone()));
    crate::view::hydrate_previews(s);
    waker();
}

/// Drains the worker's event feed before every frame's input routes.
fn poll(s: &mut App, _elapsed: f64, tx: &mut Tx) -> bool {
    let mut changed = false;
    while let Ok(event) = s.events.try_recv() {
        match event {
            UiEvent::BackendGeneration(generation) => {
                s.backend_generation = generation;
            }
            UiEvent::ScopedBackendEvent(generation, event)
                if generation == s.backend_generation =>
            {
                apply_event(s, *event);
            }
            UiEvent::ScopedBackendEvent(_, _) => {}
            event => apply_event(s, event),
        }
        changed = true;
    }
    // The composer takes focus once, so the window opens ready to type.
    if !s.focused_once {
        s.focused_once = true;
        tx.focus("composer-input", false);
    }
    // The test hook fires on the UI thread, through the same submit the
    // composer presses.
    if s.backend.is_some()
        && let Some(prompt) = s.test_prompt.take()
    {
        crate::view::submit_text(s, prompt);
    }
    // The window title reads like the TUI's terminal title: mark, then
    // the workspace folder the footer spells.
    let title = view::window_title(&s.cfg.workspace, &s.cfg.home.home);
    if s.window_title.as_deref() != Some(title.as_str()) {
        tx.set_title(title.clone());
        s.window_title = Some(title);
        changed = true;
    }
    changed
}

fn begin_turn(s: &mut App, automatic: bool) {
    // Running is a state snapshot as well as an edge. A repeated one
    // must not close the live row or reset its spinner.
    if s.running {
        return;
    }
    if !automatic {
        reveal_user_bubble(&mut s.rows, &mut s.awaiting_turn, &mut s.queued);
    }
    if s.live.is_some() {
        s.running = true;
        return;
    }
    s.live = Some(LiveTurn {
        started_ms: now_ms(),
        phase: LivePhase::Thinking,
        ..LiveTurn::default()
    });
    s.running = true;
}

/// Moves the bubble whose own Running generation arrived into the
/// permanent rows. Later prompts stay visible in the pending queue.
fn reveal_user_bubble(
    rows: &mut Vec<Row>,
    awaiting_turn: &mut bool,
    queued: &mut Vec<state::QueuedPrompt>,
) {
    if *awaiting_turn {
        // The first prompt's bubble was drawn at submit time.
        *awaiting_turn = false;
    } else if !queued.is_empty() {
        let next = queued.remove(0);
        rows.push(Row::User {
            text: next.prompt,
            images: next.sent,
        });
    }
}

/// Folds the interrupted generation before the accepted steering bubble.
/// The agent's repeated Running carries this marker only when the old
/// generation has stopped, so later chunks belong below the new bubble.
fn steer_turn(s: &mut App) {
    if steer_transcript(
        &mut s.rows,
        &mut s.live,
        &mut s.awaiting_turn,
        &mut s.queued,
    ) {
        s.running = true;
    }
}

fn steer_transcript(
    rows: &mut Vec<Row>,
    live: &mut Option<LiveTurn>,
    awaiting_turn: &mut bool,
    queued: &mut Vec<state::QueuedPrompt>,
) -> bool {
    let first_pending = *awaiting_turn;
    let next = (!queued.is_empty()).then(|| queued.remove(0));
    // A cancel may have removed the bubble while the marker was in flight.
    if !first_pending && next.is_none() {
        return false;
    }
    if let Some(previous) = live.take() {
        fold_live_text(rows, previous);
    }
    *awaiting_turn = false;
    if let Some(next) = next {
        rows.push(Row::User {
            text: next.prompt,
            images: next.sent,
        });
    }
    *live = Some(LiveTurn {
        started_ms: now_ms(),
        phase: LivePhase::Thinking,
        ..LiveTurn::default()
    });
    true
}

fn finish_turn(s: &mut App, _ok: bool, error: Option<String>, cost: f64, automatic: bool) {
    s.running = false;
    s.cancel = None;
    if let Some(live) = s.live.take() {
        finish_live_text(s, live);
    }
    if !automatic {
        s.awaiting_turn = false;
    }
    s.cost = cost;
    if let Some(err) = error {
        s.rows.push(Row::TurnError(err));
    }
}

fn set_qualified_model(backend: &mut state::BackendInfo, qualified: &str) {
    let (instance, model) = crate::acp::model_parts(qualified);
    backend.instance = instance;
    backend.model = Some(model);
}

fn apply_event(s: &mut App, event: UiEvent) {
    match event {
        UiEvent::TurnStart => begin_turn(s, false),
        UiEvent::Steered => steer_turn(s),
        UiEvent::AutomaticTurnStart => begin_turn(s, true),
        UiEvent::PromptFailed { prompt, error } => {
            if let Some(index) = s.queued.iter().position(|queued| queued.prompt == prompt) {
                s.queued.remove(index);
            } else if s.awaiting_turn
                && matches!(s.rows.last(), Some(Row::User { text, .. }) if text == &prompt)
            {
                s.awaiting_turn = false;
                s.rows.pop();
            }
            s.rows.push(Row::TurnError(error));
        }
        UiEvent::StepStart { iteration: _ } => {
            if let Some(live) = s.live.as_mut() {
                live.phase = LivePhase::Thinking;
            }
        }
        UiEvent::ThinkingDelta(text) => {
            if let Some(live) = s.live.as_mut() {
                live.thinking_raw.push_str(&text);
                let tail = live
                    .thinking_raw
                    .lines()
                    .rev()
                    .find(|line| !line.trim().is_empty())
                    .unwrap_or("")
                    .chars()
                    .rev()
                    .take(140)
                    .collect::<String>();
                live.thinking_tail = tail.chars().rev().collect();
            }
        }
        UiEvent::TextDelta(text) => push_text_delta(&mut s.rows, &mut s.live, text),
        UiEvent::ToolCallStart { id, name } => {
            // A late announce can repeat a pending call. Upsert by id.
            let known = s
                .rows
                .iter()
                .any(|row| matches!(row, Row::Tool(tool) if tool.id == id));
            if !known {
                if let Some(mut live) = s.live.take() {
                    finish_live_text(s, std::mem::take(&mut live));
                    s.live = Some(live);
                }
                s.rows.push(Row::Tool(ToolRow {
                    id: id.clone(),
                    name: name.clone(),
                    args: String::new(),
                    output: String::new(),
                    exit: None,
                    error: false,
                    running: true,
                }));
            } else if let Some(tool) = state::tool_row_mut(&mut s.rows, &id) {
                // The permission subject carries no name. Keep the name
                // the call's own pending update supplied.
                if name != "tool" && !name.trim().is_empty() {
                    tool.name = name;
                }
                tool.running = true;
            }
            if let Some(live) = s.live.as_mut() {
                live.phase = LivePhase::Running;
            }
        }
        UiEvent::ToolCallName { id, name } => {
            if !name.trim().is_empty()
                && let Some(tool) = state::tool_row_mut(&mut s.rows, &id)
            {
                tool.name = name;
            }
        }
        UiEvent::ToolCallArgsDelta { id, delta } => {
            if let Some(tool) = state::tool_row_mut(&mut s.rows, &id) {
                tool.args.push_str(&delta);
            }
        }
        UiEvent::ToolOutputDelta { id, chunk } => {
            if let Some(tool) = state::tool_row_mut(&mut s.rows, &id) {
                tool.output.push_str(&chunk);
                // The running tail stays bounded.
                if tool.output.lines().count() > 60 {
                    let keep: Vec<&str> = tool
                        .output
                        .lines()
                        .skip(tool.output.lines().count() - 60)
                        .collect();
                    tool.output = keep.join("\n");
                }
            }
        }
        UiEvent::ToolStatusNote { id: _, note: _ } => {}
        UiEvent::ToolResult {
            id,
            content,
            is_error,
            code,
        } => {
            if let Some(tool) = state::tool_row_mut(&mut s.rows, &id) {
                tool.output = content;
                tool.error = is_error;
                tool.exit = code;
                tool.running = false;
            }
        }
        UiEvent::Usage(usage) => {
            s.last_usage = Some(usage);
        }
        UiEvent::RetryWait {
            error,
            delay_ms,
            attempt,
            total,
        } => {
            if let Some(live) = s.live.as_mut() {
                live.phase = LivePhase::Retrying {
                    error,
                    attempt,
                    total,
                    deadline_ms: now_ms() + delay_ms,
                };
            }
        }
        UiEvent::StepEnd { usage } => {
            s.last_usage = Some(usage);
            if let Some(mut live) = s.live.take() {
                finish_live_text(s, std::mem::take(&mut live));
                live.phase = LivePhase::Thinking;
                s.live = Some(live);
            }
        }
        UiEvent::TurnDone { ok, error, cost } => finish_turn(s, ok, error, cost, false),
        UiEvent::AutomaticTurnDone { ok, error, cost } => {
            finish_turn(s, ok, error, cost, true);
        }
        UiEvent::BackendGeneration(generation) => {
            s.backend_generation = generation;
        }
        UiEvent::ScopedBackendEvent(generation, event) => {
            if generation == s.backend_generation {
                apply_event(s, *event);
            }
        }
        UiEvent::Catalog(rows) => {
            s.catalog = CatalogState::Ready(rows);
        }
        UiEvent::CatalogFailed(err) => {
            s.catalog = CatalogState::Failed(err);
        }
        UiEvent::McpSupport(supported) => {
            s.mcp.supported = Some(supported);
            if !supported {
                s.mcp.loading = false;
                s.mcp.error = None;
                s.settings.mcp_add = None;
            }
        }
        UiEvent::Mcp { snapshot, action } => {
            s.mcp.supported = Some(true);
            s.mcp.snapshot = Some(snapshot);
            s.mcp.loading = false;
            s.mcp.error = None;
            if action == crate::mcp::Action::Put {
                s.settings.mcp_add = None;
            }
            if action == crate::mcp::Action::Remove {
                s.mcp.remove = None;
            }
        }
        UiEvent::McpFailed { error, action } => {
            s.mcp.loading = false;
            if action == crate::mcp::Action::Put
                && let Some(add) = s.settings.mcp_add.as_mut()
            {
                add.error = Some(error);
            } else {
                s.mcp.error = Some(error.clone());
                s.notices.push(Notice {
                    text: error,
                    kind: NoticeKind::Error,
                });
            }
        }
        UiEvent::ModelChanged(qualified) => {
            let qualified = qualified.strip_prefix('/').unwrap_or(&qualified).to_owned();
            if let Some(backend) = s.backend.as_mut() {
                set_qualified_model(backend, &qualified);
            }
            if let CatalogState::Ready(rows) = &mut s.catalog {
                for row in rows {
                    row.selected = row.qualified() == qualified;
                }
            }
            s.picker.open = false;
        }
        UiEvent::ThinkingChanged(thinking) => {
            s.thinking = thinking;
        }
        UiEvent::LiveActivity(activity) => {
            s.activity = activity;
        }
        UiEvent::Automatic(text) => {
            if let Some(live) = s.live.as_mut() {
                let pending = std::mem::take(&mut live.text);
                if !pending.trim().is_empty() {
                    s.rows.push(Row::Assistant {
                        text: pending,
                        streaming: false,
                    });
                }
            }
            s.rows.push(Row::Automatic(text));
        }
        UiEvent::Notice(text, kind) => {
            s.notices.push(Notice {
                text: text.clone(),
                kind: kind.clone(),
            });
            s.rows.push(Row::Meta(match kind {
                NoticeKind::Error => format!("error · {text}"),
                NoticeKind::Info => text,
            }));
            s.notices.truncate(8);
        }
        UiEvent::Booted(cfg) => {
            let cfg = *cfg;
            s.thinking = cfg.profile().thinking_effort();
            s.cfg = cfg;
        }
        UiEvent::BackendReady(info) => {
            // A changed provider invalidates the catalog; a rebuild of
            // the same one keeps it.
            let changed = match &s.backend {
                Some(current) => current.kind != info.kind || current.instance != info.instance,
                None => true,
            };
            s.backend = Some(info);
            // A catalog the user is looking at keeps its rows; the
            // next open or refresh re-fetches against the new instance.
            let watching = s.picker.open
                || (s.settings_open && s.settings.section == crate::state::SettingsSection::Models);
            if changed && !watching {
                s.catalog = CatalogState::Idle;
            }
        }
        UiEvent::BackendFailed(err) => {
            s.backend = None;
            if let Some(live) = s.live.take() {
                finish_live_text(s, live);
            }
            s.running = false;
            s.awaiting_turn = false;
            s.queued.clear();
            s.cancel = None;
            s.notices.push(Notice {
                text: err.clone(),
                kind: NoticeKind::Error,
            });
            s.rows.push(Row::Meta(format!("error · {err}")));
            s.activity = state::LiveActivity::default();
        }
        UiEvent::SessionLoaded {
            rows,
            checkpoint,
            cost,
            usage,
            model,
            thinking,
        } => {
            s.rows = rows;
            s.activity = state::LiveActivity::default();
            s.mcp.snapshot = None;
            if s.settings_open && s.settings.section == state::SettingsSection::Mcp {
                crate::settings::send_mcp(s, crate::mcp::Command::List);
            }
            crate::view::hydrate_previews(s);
            s.live = None;
            s.running = false;
            s.awaiting_turn = false;
            s.queued.clear();
            s.loading_session = false;
            s.cost = cost;
            s.last_usage = usage;
            s.checkpoint = checkpoint;
            s.thinking = thinking;
            if let Some(model) = model
                && let Some(backend) = s.backend.as_mut()
            {
                backend.model = Some(model);
            }
        }
        UiEvent::Sessions(rows) => {
            s.sessions = rows;
        }
    }
}

/// Appends a text chunk to the live turn, or to a standalone assistant
/// row when the agent answers outside a Running/Idle pair (a slash
/// command, for example). Adjacent chunks must never disappear or
/// each become a separate row.
fn push_text_delta(rows: &mut Vec<Row>, live: &mut Option<LiveTurn>, text: String) {
    if let Some(live) = live.as_mut() {
        live.text.push_str(&text);
    } else if let Some(Row::Assistant {
        text: previous,
        streaming: false,
    }) = rows.last_mut()
    {
        previous.push_str(&text);
    } else {
        rows.push(Row::Assistant {
            text,
            streaming: false,
        });
    }
}

/// Folds the live turn's streamed text into a settled assistant row.
fn finish_live_text(s: &mut App, live: LiveTurn) {
    fold_live_text(&mut s.rows, live);
}

fn fold_live_text(rows: &mut Vec<Row>, live: LiveTurn) {
    if !live.text.trim().is_empty() {
        rows.push(Row::Assistant {
            text: live.text,
            streaming: false,
        });
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|t| t.as_millis() as u64)
        .unwrap_or(0)
}

/// Global keys: esc cancels a running turn, Ctrl+N a new conversation,
/// Ctrl+, opens settings, Ctrl+B the sidebar.
fn on_key(s: &mut App, ev: &KeyEvent, _tx: &mut Tx) -> bool {
    match ev.key {
        Key::Escape if s.turn_pending() => {
            if let Some(cancel) = s.cancel.clone() {
                cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            crate::view::cancel(s);
            true
        }
        Key::Command('n') => {
            s.cmds.send(Cmd::NewSession).ok();
            true
        }
        Key::Command(',') => {
            s.settings_open = !s.settings_open;
            true
        }
        Key::Command('b') => {
            s.sidebar_open = !s.sidebar_open;
            let mut prefs = s.prefs.clone();
            prefs.sidebar_open = Some(s.sidebar_open);
            config::save_prefs(&s.cfg.home, &prefs);
            true
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queued_bubbles_follow_the_answer_before_them() {
        let mut rows = vec![Row::User {
            text: "first".to_owned(),
            images: Vec::new(),
        }];
        let mut awaiting = true;
        let mut queued = vec![state::QueuedPrompt {
            prompt: "second".to_owned(),
            sent: Vec::new(),
        }];

        reveal_user_bubble(&mut rows, &mut awaiting, &mut queued);
        assert_eq!(queued.len(), 1);
        assert_eq!(rows.len(), 1);
        rows.push(Row::Assistant {
            text: "first answer".to_owned(),
            streaming: false,
        });
        reveal_user_bubble(&mut rows, &mut awaiting, &mut queued);

        assert!(queued.is_empty());
        assert!(matches!(
            rows.as_slice(),
            [
                Row::User { text: first, .. },
                Row::Assistant { text: answer, .. },
                Row::User { text: second, .. }
            ] if first == "first" && answer == "first answer" && second == "second"
        ));
    }

    #[test]
    fn steering_folds_the_old_answer_before_its_bubble() {
        let mut rows = vec![Row::User {
            text: "first".to_owned(),
            images: Vec::new(),
        }];
        let mut live = Some(LiveTurn {
            text: "first answer".to_owned(),
            ..LiveTurn::default()
        });
        let mut awaiting = false;
        let mut queued = vec![
            state::QueuedPrompt {
                prompt: "steer".to_owned(),
                sent: Vec::new(),
            },
            state::QueuedPrompt {
                prompt: "parked".to_owned(),
                sent: Vec::new(),
            },
        ];

        assert!(steer_transcript(
            &mut rows,
            &mut live,
            &mut awaiting,
            &mut queued
        ));
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0].prompt, "parked");
        assert!(!awaiting);
        assert!(matches!(
            rows.as_slice(),
            [
                Row::User { text: first, .. },
                Row::Assistant { text: answer, .. },
                Row::User { text: steering, .. }
            ] if first == "first" && answer == "first answer" && steering == "steer"
        ));
        push_text_delta(&mut rows, &mut live, "steered answer".to_owned());
        assert_eq!(rows.len(), 3);
        assert!(live.is_some_and(|live| live.text == "steered answer"));
    }

    #[test]
    fn a_stale_steering_marker_does_not_split_the_answer() {
        let mut rows = Vec::new();
        let mut live = Some(LiveTurn {
            text: "still current".to_owned(),
            ..LiveTurn::default()
        });
        let mut awaiting = false;
        let mut queued = Vec::new();

        assert!(!steer_transcript(
            &mut rows,
            &mut live,
            &mut awaiting,
            &mut queued
        ));
        assert!(rows.is_empty());
        assert!(live.is_some_and(|live| live.text == "still current"));
    }

    #[test]
    fn the_footer_keeps_the_acp_instance_and_slashed_model_id() {
        let mut backend = state::BackendInfo {
            kind: "acp".to_owned(),
            instance: Some("rhema".to_owned()),
            model: Some("old-model".to_owned()),
            vision: None,
        };
        set_qualified_model(&mut backend, "glm-coding-plan/glm-5.3-flash");
        assert_eq!(
            backend.qualified_model().as_deref(),
            Some("glm-coding-plan/glm-5.3-flash")
        );

        set_qualified_model(&mut backend, "openrouter/vendor/model");
        assert_eq!(
            backend.qualified_model().as_deref(),
            Some("openrouter/vendor/model")
        );

        set_qualified_model(&mut backend, "plain-model");
        assert_eq!(backend.qualified_model().as_deref(), Some("plain-model"));
    }

    #[test]
    fn standalone_text_chunks_form_one_assistant_row() {
        let mut rows = Vec::new();
        let mut live = None;
        push_text_delta(&mut rows, &mut live, "Reasoning is now".to_owned());
        push_text_delta(&mut rows, &mut live, " medium.".to_owned());
        assert_eq!(rows.len(), 1);
        assert!(matches!(
            &rows[0],
            Row::Assistant { text, streaming: false } if text == "Reasoning is now medium."
        ));
    }
}
