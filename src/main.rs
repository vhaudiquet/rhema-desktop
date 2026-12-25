//! Rhema Desktop: rhema-code's agent in a Rune window. Boots the
//! shared config, starts the agent worker thread, and runs the UI.

#![forbid(unsafe_code)]

mod commands;
mod gallery;
mod icons;
mod images;
mod intents;
mod palette;
mod settings;
mod slash;
mod state;
mod view;

use rhema_desktop_backend::{agent, broker, capabilities, config, mcp, remote};

use rune::{AppSpec, Key, KeyEvent, Tx};

use state::{App, CatalogState, Cmd, LivePhase, LiveTurn, Row, ToolRow, UiEvent};

/// The `--version` line: the release legs compare it with the tag
/// before publishing a build.
fn version_line() -> String {
    format!("rhema-desktop {}", env!("CARGO_PKG_VERSION"))
}

fn main() {
    if let Some(result) = broker::handle_args() {
        if let Err(err) = result {
            eprintln!("rhema-desktop: {err:#}");
            std::process::exit(1);
        }
        return;
    }

    // `--version` answers before Rune boots, so the release legs can
    // check a built binary against its tag without a display server.
    if let Some(flag) = std::env::args().nth(1)
        && matches!(flag.as_str(), "--version" | "-V")
    {
        println!("{}", version_line());
        return;
    }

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
    let workspace =
        rhema_desktop_backend::files::normalize_path(workspace.canonicalize().unwrap_or(workspace));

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

    let waker = state::Waker::default();
    // Scene captures are deterministic, self-contained UI fixtures.
    // Real headless ACP smoke runs do not pass --scene and keep the worker.
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    let scene = args
        .iter()
        .position(|arg| arg == "--scene")
        .and_then(|index| args.get(index + 1))
        .map(String::as_str);
    let scene_capture = rune::is_headless() && scene.is_some();
    let (cmds, events, worker) = if scene_capture {
        let (cmds, events) = agent::offline();
        (cmds, events, None)
    } else {
        let (cmds, events, worker) = agent::start(cfg.clone(), prefs.clone(), waker.clone(), None);
        (cmds, events, Some(worker))
    };

    // The headless test hook: a prompt submitted through the composer's
    // own path once the frame loop runs, so a real turn can be watched
    // end to end.
    let test_prompt = std::env::var("RHEMA_DESKTOP_PROMPT")
        .ok()
        .filter(|p| !p.is_empty());

    let state = initial_state(cfg.clone(), prefs.clone(), cmds, events, waker, test_prompt);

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
        ("environments", |s: &mut App| {
            s.settings_open = true;
            s.settings.section = crate::state::SettingsSection::Environments;
        }),
        ("environment-edit", |s: &mut App| {
            let environment = crate::remote::RemoteEnvironment {
                name: "k6".to_owned(),
                icon: "server".to_owned(),
                host: "dev@example.com".to_owned(),
                ..crate::remote::RemoteEnvironment::empty()
            };
            s.prefs.active_environment = Some(environment.name.clone());
            s.prefs.environments = vec![environment.clone()];
            s.cfg.workspace = "/home/dev/prjs/rhema".into();
            s.workspace_home = Some("/home/dev".into());
            s.settings_open = true;
            s.settings.section = crate::state::SettingsSection::Environments;
            s.settings.environment_add =
                Some(crate::state::AddEnvironment::from_environment(&environment));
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
        ("colors", |s: &mut App| {
            s.settings_open = true;
            s.settings.section = crate::state::SettingsSection::Appearance;
            s.settings.colors_picker = true;
        }),
        ("colors-light", |s: &mut App| {
            s.appearance = palette::Appearance::Light;
            s.settings_open = true;
            s.settings.section = crate::state::SettingsSection::Appearance;
            s.settings.colors_picker = true;
        }),
        ("dracula", |s: &mut App| {
            s.colors = palette::Palette::Dracula;
        }),
        ("settings-about", |s: &mut App| {
            s.settings_open = true;
            s.settings.section = crate::state::SettingsSection::About;
        }),
        ("settings-light", |s: &mut App| {
            s.appearance = palette::Appearance::Light;
            s.settings_open = true;
            s.settings.section = crate::state::SettingsSection::Appearance;
        }),
        ("resume", resume_scene),
        ("session-workspaces", session_workspaces_scene),
        ("workspace-picker", |s: &mut App| {
            session_workspaces_scene(s);
            s.workspace_picker.open = true;
        }),
        ("new-session-menu", |s: &mut App| {
            session_workspaces_scene(s);
            s.new_session_menu = true;
        }),
        ("remote-project", |s: &mut App| {
            remote_settings_scene(s);
            let mut path = rune::TextEdit::default();
            path.text = "~/pro".to_owned();
            s.remote_folders.insert(
                remote_folders_cache_key("k6", "/home/dev"),
                vec![
                    ".config".to_owned(),
                    "Downloads".to_owned(),
                    "notes".to_owned(),
                    "project-notes".to_owned(),
                    "projects".to_owned(),
                    "prototypes".to_owned(),
                    "scratch".to_owned(),
                ],
            );
            s.remote_folders.insert(
                remote_folders_cache_key("k6", "/home/dev/projects"),
                vec!["new-app".to_owned(), "rhema".to_owned()],
            );
            s.remote_project = Some(state::RemoteProject {
                path,
                ..Default::default()
            });
        }),
        ("environment-picker", |s: &mut App| {
            remote_settings_scene(s);
            let now = now_ms();
            s.active_session = Some("local-active".into());
            s.multi_session = true;
            s.active.title = Some("Add workspace groups to the session sidebar".into());
            s.sessions = vec![state::SessionRow {
                path: "local-active".into(),
                title: "Add workspace groups to the session sidebar".into(),
                saved_ms: now.saturating_sub(65_000),
                active: true,
                workspace: Some("/home/dev/prjs/rhema".into()),
            }];
            s.prefs.environments.push(crate::remote::RemoteEnvironment {
                name: "box".into(),
                icon: "laptop".into(),
                host: "box@example.com".into(),
                ..crate::remote::RemoteEnvironment::empty()
            });
            s.environment_picker = true;
        }),
        ("session-concurrency", |s: &mut App| {
            demo_rows(s);
            let now = now_ms();
            s.workspace_home = Some("/home/dev".into());
            s.cfg.workspace = "/home/dev/prjs/rhema-desktop".into();
            s.active_session = Some("local-active".into());
            s.multi_session = true;
            s.active.title = Some("Add workspace groups to the session sidebar".into());
            s.sessions = vec![
                state::SessionRow {
                    path: "local-active".into(),
                    title: "Add workspace groups to the session sidebar".into(),
                    saved_ms: now.saturating_sub(65_000),
                    active: true,
                    workspace: Some("/home/dev/prjs/rhema-desktop".into()),
                },
                state::SessionRow {
                    path: "remote-running".into(),
                    title: "Keep the remote broker alive across reconnects".into(),
                    saved_ms: now.saturating_sub(3_600_000),
                    active: false,
                    workspace: Some("/home/dev/prjs/rhema".into()),
                },
                state::SessionRow {
                    path: "local-older".into(),
                    title: "Space titles after the macOS traffic lights".into(),
                    saved_ms: now.saturating_sub(86_400_000),
                    active: false,
                    workspace: Some("/home/dev/prjs/rhema-desktop".into()),
                },
            ];
            let mut hidden = state::SessionView {
                workspace: "/home/dev/prjs/rhema".into(),
                running: true,
                awaiting_turn: true,
                ..state::SessionView::default()
            };
            hidden.rows.push(Row::User {
                text: "Keep the remote broker alive across reconnects".into(),
                images: Vec::new(),
            });
            s.open_sessions.insert("remote-running".into(), hidden);
        }),
        ("light", |s: &mut App| {
            s.appearance = palette::Appearance::Light;
        }),
        ("onboard", |s: &mut App| {
            s.backend = None;
        }),
        ("demo", demo_rows),
        ("markdown-image", |s: &mut App| {
            s.cfg.workspace = env!("CARGO_MANIFEST_DIR").into();
            s.rows = vec![Row::Assistant {
                text: "Here is the demo screenshot:\n\n![Demo screenshot](assets/demo-screenshot.png)\n\nClick the picture to enlarge it.".into(),
                streaming: false,
            }];
        }),
        ("see-image", |s: &mut App| {
            s.cfg.workspace = env!("CARGO_MANIFEST_DIR").into();
            s.rows = vec![
                Row::Assistant {
                    text: "Let me look at the screenshot.".into(),
                    streaming: false,
                },
                Row::Tool(ToolRow {
                    id: "see-1".into(),
                    name: "bash".into(),
                    title: None,
                    args: r#"{"command":"see assets/demo-screenshot.png"}"#.into(),
                    output: "exit code 0\n--- stdout ---\n[image staged for viewing: assets/demo-screenshot.png]\n--- stderr ---\n".into(),
                    exit: Some(0),
                    error: false,
                    running: false,
                }),
                Row::Assistant {
                    text: "The dark strip under the title bar is still there.".into(),
                    streaming: false,
                },
            ];
        }),
        ("markdown-remote", |s: &mut App| {
            s.rows = vec![Row::Assistant {
                text: "Here is a remote picture:\n\n![Remote picture](https://httpbin.org/image/png)\n\nIt loads over HTTPS and opens in the preview on click.".into(),
                streaming: false,
            }];
        }),
        ("markdown-linked", |s: &mut App| {
            s.cfg.workspace = env!("CARGO_MANIFEST_DIR").into();
            s.rows = vec![Row::Assistant {
                text:
                    "Preview shots: [light](assets/logo.png), [dark](assets/demo-screenshot.png)."
                        .into(),
                streaming: false,
            }];
        }),
        ("markdown-gallery", |s: &mut App| {
            s.cfg.workspace = env!("CARGO_MANIFEST_DIR").into();
            let mut text = String::new();
            for n in 0..10 {
                let path = if n % 2 == 0 {
                    "assets/logo.png"
                } else {
                    "assets/demo-screenshot.png"
                };
                let alt = format!("picture {}", n + 1);
                text.push_str(&format!(
                    "![{alt}]({path}) [{alt}](https://example.com/{n})\n\n"
                ));
            }
            s.rows = vec![Row::Assistant {
                text,
                streaming: false,
            }];
        }),
        ("tiny-resume", |s: &mut App| {
            // The resumed tail's first rows, verbatim: a long user
            // prompt, two tool calls, one prose paragraph.
            let raw_command = "git -C /tmp/rune rev-parse HEAD; echo ===; curl -s https://crates.io/api/v1/crates/rhema-core | jq -r '.versions[0].version'".to_owned();
            s.rows = vec![
                Row::Meta("resumed · 6 messages · 1 turn".into()),
                Row::Tool(crate::state::ToolRow { id: "t1".into(), name: "bash".into(), title: None, args: raw_command.to_string(), output: String::new(), exit: Some(0), error: false, running: false }),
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
                id: 1,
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
        ("settings-profiles", |s: &mut App| {
            s.settings_open = true;
            s.settings.section = crate::state::SettingsSection::Profiles;
            s.cfg.profile_name = "personal".into();
            s.profiles = Some(vec![
                state::ProfileRow {
                    name: "personal".into(),
                    provider: Some("chatgpt".into()),
                    model: Some("gpt-5.6".into()),
                    usable: true,
                },
                state::ProfileRow {
                    name: "work".into(),
                    provider: Some("anthropic".into()),
                    model: Some("claude-sonnet-4-5".into()),
                    usable: true,
                },
                state::ProfileRow {
                    name: "local".into(),
                    provider: Some("llama-cpp".into()),
                    model: Some("qwen3-coder".into()),
                    usable: true,
                },
                state::ProfileRow {
                    name: "side".into(),
                    provider: None,
                    model: None,
                    usable: false,
                },
            ]);
        }),
        ("add-profile", |s: &mut App| {
            s.settings_open = true;
            s.settings.section = crate::state::SettingsSection::Profiles;
            s.cfg.profile_name = "personal".into();
            s.profiles = Some(vec![
                state::ProfileRow {
                    name: "personal".into(),
                    provider: Some("chatgpt".into()),
                    model: Some("gpt-5.6".into()),
                    usable: true,
                },
                state::ProfileRow {
                    name: "work".into(),
                    provider: Some("anthropic".into()),
                    model: Some("claude-sonnet-4-5".into()),
                    usable: true,
                },
            ]);
            let mut add = state::AddProfile::open();
            add.name.text = "side".into();
            add.error = Some("A profile named personal already exists.".into());
            s.settings.profile_add = Some(add);
        }),
        ("settings-remote-profiles", |s: &mut App| {
            remote_settings_scene(s);
            s.profile_name = Some("work".into());
            s.profiles = Some(vec![
                state::ProfileRow {
                    name: "personal".into(),
                    provider: Some("mistral".into()),
                    model: Some("mistral-large".into()),
                    usable: true,
                },
                state::ProfileRow {
                    name: "work".into(),
                    provider: Some("openai".into()),
                    model: Some("gpt-5.6".into()),
                    usable: true,
                },
            ]);
            s.settings_open = true;
            s.settings.section = crate::state::SettingsSection::Profiles;
        }),
        ("settings-remote-providers", |s: &mut App| {
            remote_settings_scene(s);
            s.settings_open = true;
            s.settings.section = crate::state::SettingsSection::Providers;
        }),
        ("settings-remote-models", |s: &mut App| {
            remote_settings_scene(s);
            s.settings_open = true;
            s.settings.section = crate::state::SettingsSection::Models;
            s.catalog = CatalogState::Ready(fake_catalog());
            s.prefs.favorite_models = demo_favorites();
        }),
        ("picker", |s: &mut App| {
            demo_rows(s);
            s.picker.open = true;
            s.catalog = CatalogState::Ready(fake_catalog());
            s.prefs.favorite_models = demo_favorites();
        }),
        ("effort-picker", |s: &mut App| {
            demo_rows(s);
            s.thinking = rhema_core::request::ThinkingEffort::High;
            s.effort_picker = true;
        }),
        ("command-palette", |s: &mut App| {
            session_workspaces_scene(s);
            s.palette.show();
        }),
        ("command-palette-filtered", |s: &mut App| {
            session_workspaces_scene(s);
            s.palette.show();
            s.palette.filter.replace_text("settings");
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
                    title: None,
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
                    name: "tool".into(),
                    title: Some("Ran a command 'cargo build --release'".into()),
                    args: "{\"command\":\"cargo build --release\"}".into(),
                    output: "error: linker failed".into(),
                    exit: Some(101),
                    error: true,
                    running: false,
                }),
            );
        }),
        ("settings-sandbox", |s: &mut App| {
            demo_capabilities_scene(s, crate::state::SettingsSection::Sandbox);
        }),
        ("settings-skills", |s: &mut App| {
            demo_capabilities_scene(s, crate::state::SettingsSection::Skills);
        }),
        ("settings-subagents", |s: &mut App| {
            demo_capabilities_scene(s, crate::state::SettingsSection::Subagents);
        }),
        ("settings-websearch", |s: &mut App| {
            demo_capabilities_scene(s, crate::state::SettingsSection::WebSearch);
        }),
        ("settings-decision", |s: &mut App| {
            demo_capabilities_scene(s, crate::state::SettingsSection::Decision);
        }),
        ("sandbox-form", |s: &mut App| {
            demo_capabilities_scene(s, crate::state::SettingsSection::Sandbox);
            s.settings.sandbox_add = Some(crate::state::AddSandboxInstance::open());
        }),
        ("websearch-form", |s: &mut App| {
            demo_capabilities_scene(s, crate::state::SettingsSection::WebSearch);
            s.settings.websearch_add = Some(crate::state::AddWebSearch::open());
        }),
        ("decision-form", |s: &mut App| {
            demo_capabilities_scene(s, crate::state::SettingsSection::Decision);
            s.settings.decision_add = Some(crate::state::AddDecision::open());
        }),
        ("subagent-model-picker", |s: &mut App| {
            demo_capabilities_scene(s, crate::state::SettingsSection::Subagents);
            s.settings.subagent_model_picker = true;
            s.catalog = CatalogState::Ready(fake_catalog());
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
            add.kind = crate::state::PROVIDER_CATALOG
                .iter()
                .position(|entry| entry.kind == "anthropic")
                .expect("the catalog lists Anthropic");
            s.settings.add = Some(add);
        }),
        ("provider-form-strata", |s: &mut App| {
            demo_rows(s);
            s.settings_open = true;
            s.settings.section = crate::state::SettingsSection::Providers;
            let mut add = crate::state::AddProvider::open();
            add.picking = false;
            add.kind = crate::state::PROVIDER_CATALOG
                .iter()
                .position(|entry| entry.kind == "strata")
                .expect("the catalog lists Strata");
            s.settings.add = Some(add);
        }),
    ];

    let app = rune::App::new_with(spec, move || state).on_network_change(on_network_change);
    let app = app
        .titlebar(rune::Titlebar::new(view::TITLEBAR_H))
        .chrome(rune::Chrome {
            full_size_content: true,
            traffic_lights: None,
            drag_regions: true,
        });
    // `cargo run` launches a bare executable, not an .app bundle, so macOS has no
    // Info.plist icon to draw. Give the Dock, taskbar and window an icon at runtime.
    rune::set_app_icon(include_bytes!("../assets/app-icon.png"))
        .expect("the bundled app icon decodes");
    app.run();
    if let Some(worker) = worker {
        worker.join();
    }
}

/// Whether composer text or pending attachments count as an unsent draft.
fn has_draft_content(text: &str, pending: &[state::PendingImage]) -> bool {
    !text.trim().is_empty() || !pending.is_empty()
}

/// Converts one saved draft into the window's composer state.
fn draft_from_saved(saved: config::SavedDraft) -> state::ComposerDraft {
    let mut composer = rune::TextEdit::default();
    composer.replace_text(saved.text);
    let pending = saved
        .images
        .into_iter()
        .map(|image| state::PendingImage {
            name: image.name,
            media: image.media,
            b64: image.b64,
            preview: rune::Pixels::new(),
        })
        .collect();
    state::ComposerDraft {
        composer,
        pending,
        workspace: saved.workspace,
    }
}

/// Serializes composer text and pending attachments for disk.
fn saved_from_parts(
    text: &str,
    pending: &[state::PendingImage],
    workspace: Option<std::path::PathBuf>,
) -> config::SavedDraft {
    config::SavedDraft {
        text: text.to_owned(),
        images: pending
            .iter()
            .map(|image| config::SavedDraftImage {
                name: image.name.clone(),
                media: image.media,
                b64: image.b64.clone(),
            })
            .collect(),
        workspace,
    }
}

/// Every unsent draft the sidebar can show: hidden sessions plus the
/// active composer under its session id.
fn saved_drafts(s: &App) -> std::collections::BTreeMap<String, config::SavedDraft> {
    let mut drafts = std::collections::BTreeMap::new();
    for (id, draft) in &s.drafts {
        if has_draft_content(&draft.composer.text, &draft.pending) {
            drafts.insert(
                id.clone(),
                saved_from_parts(
                    &draft.composer.text,
                    &draft.pending,
                    draft.workspace.clone(),
                ),
            );
        }
    }
    if has_draft_content(&s.composer.text, &s.pending) {
        let key = s.active_session.clone().or_else(|| s.active_draft.clone());
        if let Some(id) = key {
            let workspace = state::is_temp_draft_key(&id).then(|| {
                if s.active.workspace.as_os_str().is_empty() {
                    s.cfg.workspace.clone()
                } else {
                    s.active.workspace.clone()
                }
            });
            drafts.insert(
                id,
                saved_from_parts(&s.composer.text, &s.pending, workspace),
            );
        }
    }
    drafts
}

/// Writes the unsent drafts to disk so they survive a restart and
/// show again when their session is opened. Only this window's changes
/// merge into the shared file, keeping another window's drafts.
pub(crate) fn persist_drafts(s: &mut App) {
    let current = saved_drafts(s);
    let _merged = config::merge_drafts(&s.cfg.home, &s.saved_drafts_on_disk, &current);
    s.saved_drafts_on_disk = current;
}

fn initial_state(
    cfg: config::Cfg,
    prefs: config::Prefs,
    cmds: std::sync::mpsc::Sender<Cmd>,
    events: std::sync::mpsc::Receiver<UiEvent>,
    waker: state::Waker,
    test_prompt: Option<String>,
) -> App {
    let sidebar_open = prefs.sidebar_open.unwrap_or(true);
    let appearance = prefs.appearance.unwrap_or(palette::Appearance::Dark);
    let colors = palette::initial_palette(prefs.colors.as_deref(), &cfg.doc.rest);
    let content_size = prefs.content_size.unwrap_or(view::CONTENT_SIZE_DEFAULT);
    let saved_drafts_on_disk = config::load_drafts(&cfg.home);
    let drafts = saved_drafts_on_disk
        .clone()
        .into_iter()
        .filter_map(|(id, saved)| {
            let draft = draft_from_saved(saved);
            has_draft_content(&draft.composer.text, &draft.pending).then_some((id, draft))
        })
        .collect();
    let backend_state = state::BackendState::new(cfg, prefs);
    let markdown_images =
        crate::images::MarkdownImages::new(waker.clone()).with_commands(cmds.clone());
    markdown_images.set_scope(backend_state.prefs.active_environment.clone());
    App {
        backend_state,
        events,
        cmds,
        waker,
        test_prompt,
        sidebar_open,
        sidebar_active_only: false,
        appearance,
        colors,
        composer: rune::TextEdit::default(),
        settings_open: false,
        settings: state::SettingsUi {
            size_field: rune_kit::NumberFieldState::new(Some(f64::from(content_size))),
            ..Default::default()
        },
        login: None,
        picker: state::ModelPicker::default(),
        effort_picker: false,
        workspace_picker: state::WorkspacePicker::default(),
        new_session_menu: false,
        environment_picker: false,
        palette: state::CommandPalette::default(),
        slash: state::SlashMenu::default(),
        pending: Vec::new(),
        drafts,
        active_draft: Some(state::new_draft_key()),
        saved_drafts_on_disk,
        images: None,
        previews: std::collections::HashMap::new(),
        markdown_images,
        gallery_pages: std::collections::HashMap::new(),
        image_zoom: rune_kit::ImageZoom::new(),
        viewing: None,
        session_menu: None,
        renaming_session: None,
        window_title: None,
        focused_once: false,
        reconnect_attempt: 0,
        reconnect_due: None,
        network_online: None,
        project_error: None,
        remote_project: None,
        remote_folders: std::collections::HashMap::new(),
        remote_folder_listing: rune::Latest::default()
            .debounce(std::time::Duration::from_millis(220)),
    }
}

/// The resumed-scene fixture: ACP session ids cannot be inferred from
/// cache file paths, so the scene shows the demo transcript.
fn resume_scene(s: &mut App) {
    demo_rows(s);
}

/// The demo conversation's attached screenshot, encoded once.
fn demo_images() -> Vec<crate::state::SentImage> {
    const DEMO_PNG: &[u8] = include_bytes!("../assets/demo-screenshot.png");
    use base64::Engine as _;
    let b64 = base64::engine::general_purpose::STANDARD.encode(DEMO_PNG);
    vec![crate::state::SentImage::pending(b64)]
}

fn remote_settings_scene(s: &mut App) {
    demo_rows(s);
    let environment = crate::remote::RemoteEnvironment {
        name: "k6".to_owned(),
        icon: "server".to_owned(),
        host: "dev@example.com".to_owned(),
        ..crate::remote::RemoteEnvironment::empty()
    };
    s.prefs.active_environment = Some(environment.name.clone());
    s.prefs.environments = vec![environment];
    s.cfg.workspace = "/home/dev/prjs/rhema".into();
    s.workspace_home = Some("/home/dev".into());
    s.provider_rows = Some(vec![
        crate::state::InstanceRow {
            name: "personal".to_owned(),
            kind: "mistral".to_owned(),
            has_key: true,
        },
        crate::state::InstanceRow {
            name: "work".to_owned(),
            kind: "openai".to_owned(),
            has_key: true,
        },
    ]);
    s.provider_allowances.insert(
        "personal".to_owned(),
        crate::state::ProviderAllowance {
            amount: "$12.34".to_owned(),
            kind: String::new(),
        },
    );
}

/// A remote capabilities fixture with one entry per page.
fn demo_capabilities(_s: &mut App) -> crate::capabilities::Snapshot {
    use crate::capabilities::{
        DecisionPage, DecisionRow, SandboxPage, SandboxRow, SkillRow, SkillsPage, Snapshot,
        SubagentsPage, WebsearchPage, WebsearchRow,
    };
    Snapshot {
        profile: "personal".to_owned(),
        sandbox: SandboxPage {
            kind: "docker".to_owned(),
            active: Some("dev".to_owned()),
            bwrap_host: Some("ro".to_owned()),
            bwrap_network: Some(true),
            instances: vec![
                SandboxRow {
                    name: "dev".to_owned(),
                    kind: "docker".to_owned(),
                    target: Some("rhema-dev".to_owned()),
                    vm: false,
                    bwrap_host: None,
                    bwrap_network: None,
                    active: true,
                },
                SandboxRow {
                    name: "light".to_owned(),
                    kind: "bwrap".to_owned(),
                    target: None,
                    vm: false,
                    bwrap_host: Some("none".to_owned()),
                    bwrap_network: Some(false),
                    active: false,
                },
            ],
        },
        skills: SkillsPage {
            global_dir: Some("/home/dev/.config/rhema/skills".to_owned()),
            workspace_dir: "/home/dev/prjs/rhema/.rhema/skills".to_owned(),
            skills: vec![
                SkillRow {
                    name: "commit".to_owned(),
                    description: "Write a good commit message from the staged diff.".to_owned(),
                    license: Some("MIT".to_owned()),
                    source: "global".to_owned(),
                    enabled: true,
                },
                SkillRow {
                    name: "review".to_owned(),
                    description: "Review a change for bugs and missing tests.".to_owned(),
                    license: None,
                    source: "workspace".to_owned(),
                    enabled: false,
                },
            ],
        },
        subagents: SubagentsPage {
            max_running: 4,
            configured: None,
            default_max: 4,
            min: 1,
            max: 32,
            model: Some("opencode-go/deepseek-v4.1-flash".to_owned()),
        },
        websearch: WebsearchPage {
            enabled: true,
            instances: vec![
                WebsearchRow {
                    name: "brave-work".to_owned(),
                    kind: "brave".to_owned(),
                    ordered: true,
                    position: Some(1),
                },
                WebsearchRow {
                    name: "local".to_owned(),
                    kind: "searxng".to_owned(),
                    ordered: true,
                    position: Some(2),
                },
                WebsearchRow {
                    name: "exa".to_owned(),
                    kind: "exa".to_owned(),
                    ordered: false,
                    position: None,
                },
            ],
        },
        decision: DecisionPage {
            enabled: true,
            instances: vec![
                DecisionRow {
                    name: "clef-work".to_owned(),
                    kind: "clef".to_owned(),
                    model: "clef".to_owned(),
                    base_url: None,
                    keyed: true,
                    default: true,
                },
                DecisionRow {
                    name: "jev-fast".to_owned(),
                    kind: "jev".to_owned(),
                    model: "jev-latest".to_owned(),
                    base_url: Some("https://api.typesafe.example/v1".to_owned()),
                    keyed: false,
                    default: false,
                },
            ],
        },
    }
}

fn demo_capabilities_scene(s: &mut App, section: crate::state::SettingsSection) {
    demo_rows(s);
    remote_settings_scene(s);
    s.capabilities = Some(demo_capabilities(s));
    s.settings_open = true;
    s.settings.section = section;
}

/// Three starred picks across three providers, for the picker and
/// remote-models fixtures.
fn demo_favorites() -> Vec<String> {
    vec![
        "glm-coding-plan/glm-5.3".to_owned(),
        "opencode-go/deepseek-v4.1-flash".to_owned(),
        "chatgpt/gpt-5.6".to_owned(),
    ]
}

/// A catalog over four instances, for the picker scene's snapshot.
fn fake_catalog() -> Vec<crate::state::ModelRow> {
    let card = |id: &str,
                name: &str,
                limit: u64,
                price: Option<(f64, f64)>|
     -> rhema_provider::ModelCard {
        rhema_provider::ModelCard {
            id: id.into(),
            display_name: name.into(),
            description: String::new(),
            input_token_limit: Some(limit),
            output_token_limit: Some(8192),
            supports_vision: Some(true),
            supports_chat: true,
            pricing: price.map(
                |(input_per_mtok, output_per_mtok)| rhema_provider::Pricing {
                    input_per_mtok,
                    output_per_mtok,
                    cached_input_per_mtok: None,
                },
            ),
            family: None,
            release_date: None,
            reasoning_levels: Vec::new(),
        }
    };
    let mut rows = Vec::new();
    for (instance, picks) in [
        (
            "glm-coding-plan",
            [
                (
                    "glm-5.3-flash",
                    "GLM 5.3 Flash",
                    204_000,
                    Some((0.15, 0.60)),
                ),
                ("glm-5.3", "GLM 5.3", 204_000, Some((0.80, 2.40))),
                ("glm-4.9-air", "GLM 4.9 Air", 132_000, Some((0.20, 0.90))),
            ],
        ),
        (
            "opencode-go",
            [
                (
                    "deepseek-v4.1-flash",
                    "DeepSeek V4.1 Flash",
                    168_000,
                    Some((0.28, 0.42)),
                ),
                (
                    "deepseek-v4.1",
                    "DeepSeek V4.1",
                    168_000,
                    Some((0.55, 2.19)),
                ),
                ("kimi-k3", "Kimi K3", 262_000, Some((0.60, 2.50))),
            ],
        ),
        (
            "chatgpt",
            [
                ("gpt-5.6", "GPT-5.6", 400_000, None),
                ("gpt-5.1-codex", "GPT-5.1 Codex", 400_000, None),
                ("gpt-5.1", "GPT-5.1", 400_000, None),
            ],
        ),
    ] {
        for (id, name, limit, price) in picks {
            rows.push(crate::state::ModelRow {
                card: card(id, name, limit, price),
                instance: instance.into(),
                selected: id == "glm-5.3-flash" && instance == "glm-coding-plan",
            });
        }
    }
    rows
}

/// Sidebar sessions spread across three workspaces for the workspace scenes.
fn session_workspaces_scene(s: &mut App) {
    demo_rows(s);
    let now = now_ms();
    s.workspace_home = Some("/home/dev".into());
    s.cfg.workspace = "/home/dev/prjs/rhema-desktop".into();
    s.sessions = vec![
        state::SessionRow {
            path: "local-active".into(),
            title: "Add workspace groups to the session sidebar".into(),
            saved_ms: now.saturating_sub(65_000),
            active: true,
            workspace: Some("/home/dev/prjs/rhema-desktop".into()),
        },
        state::SessionRow {
            path: "remote-rhema".into(),
            title: "Keep the remote broker alive across reconnects".into(),
            saved_ms: now.saturating_sub(3_600_000),
            active: false,
            workspace: Some("/home/dev/prjs/rhema".into()),
        },
        state::SessionRow {
            path: "local-older".into(),
            title: "Space titles after the macOS traffic lights".into(),
            saved_ms: now.saturating_sub(86_400_000),
            active: false,
            workspace: Some("/home/dev/prjs/rhema-desktop".into()),
        },
        state::SessionRow {
            path: "remote-krane".into(),
            title: "Trace the duplicate session list rows".into(),
            saved_ms: now.saturating_sub(172_800_000),
            active: false,
            workspace: Some("/home/dev/prjs/krane".into()),
        },
    ];
}

/// The demo scene: a believable transcript for headless snapshots.
fn demo_rows(s: &mut App) {
    use rhema_core::output::Usage;
    s.backend = Some(state::BackendInfo {
        kind: "mistral".into(),
        instance: Some("personal".into()),
        model: Some("glm-5.3-flash".into()),
        vision: Some(true),
        reasoning_levels: rhema_core::request::ThinkingEffort::NAMED.to_vec(),
    });
    s.provider_allowances.insert(
        "personal".into(),
        state::ProviderAllowance {
            amount: "$12.34".into(),
            kind: String::new(),
        },
    );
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
            title: None,
            args: r#"{"command":"cat src/parser/retry.rs"}"#.into(),
            output: "fn enter(&mut self, attempt: u32) {\n    self.attempt = attempt;\n}\n\nfn retry(&mut self, f: impl Fn() -> bool) -> bool {\n    f() || (self.attempt < MAX && retry(self))\n}".into(),
            exit: Some(0),
            error: false,
            running: false,
        }),
        Row::Tool(ToolRow {
            id: "t1".into(),
            name: "bash".into(),
            title: None,
            args: r#"{"command":"cargo test -p parser -- --nocapture"}"#.into(),
            output: "running 12 tests\ntest parser::tests::greedy_match ... FAILED\n\nfailures: greedy_match asserted Some(3) == None".into(),
            exit: Some(0),
            error: false,
            running: false,
        }),
        Row::Tool(ToolRow {
            id: "te".into(),
            name: "bash".into(),
            title: None,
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
            title: None,
            args: r#"{"command":"cargo test -p parser"}"#.into(),
            output: "running 12 tests\n...\ntest result: ok. 12 passed; 0 failed".into(),
            exit: Some(0),
            error: false,
            running: false,
        }),
        Row::Tool(ToolRow {
            id: "t3".into(),
            name: "bash".into(),
            title: None,
            args: r#"{"command":"printf 'ahoy\\n' > hello.txt && git add hello.txt"}"#.into(),
            output: "".into(),
            exit: Some(0),
            error: false,
            running: false,
        }),
        Row::Tool(ToolRow {
            id: "t4".into(),
            name: "bash".into(),
            title: None,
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
    let frame_waker = waker.clone();
    s.waker.set(move || frame_waker());
    s.images = Some(std::sync::Arc::new(rune::ImageCache::new(waker.clone())));
    s.remote_folder_listing.set_waker(waker.clone());
    crate::view::hydrate_previews(s);
    crate::view::hydrate_pending_previews(s);
    // A saved remote environment attaches when the window opens. The
    // worker leaves that connection to this startup refresh so the same
    // attempt, retry ladder, and progress state as the Refresh button run.
    s.refresh_connection_on_startup();
    waker();
}

/// Drains the worker's event feed before every frame's input routes.
fn poll(s: &mut App, elapsed: f64, tx: &mut Tx) -> bool {
    let mut changed = false;
    if s.markdown_images.poll() {
        changed = true;
    }
    if poll_remote_folders(s) {
        changed = true;
    }
    if s.image_zoom.poll(elapsed, tx) {
        changed = true;
    }
    while let Ok(event) = s.events.try_recv() {
        apply_window_event(s, event);
        changed = true;
    }
    let had_reconnect = s.reconnect_due.is_some();
    if let Some(wait) = s.poll_reconnect(std::time::Instant::now()) {
        tx.wake_after(wait);
    } else if had_reconnect {
        changed = true;
    }
    s.markdown_images
        .set_scope(s.prefs.active_environment.clone());
    if crate::settings::poll_login(s, tx) {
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
        && !s.environment_connecting
        && let Some(prompt) = s.test_prompt.take()
    {
        crate::view::submit_text(s, prompt);
    }
    // The window title reads like the TUI's terminal title: mark, then
    // the workspace folder the footer spells.
    let mut title = view::window_title(&s.cfg.workspace, s.workspace_home.as_deref());
    if let Some(environment) = s.active_environment() {
        title = format!("{} · {title}", environment.name);
    }
    if s.window_title.as_deref() != Some(title.as_str()) {
        tx.set_title(title.clone());
        s.window_title = Some(title);
        changed = true;
    }
    changed
}

/// Refreshes a disconnected remote attachment once the host network is
/// online, including the initial status reported at startup.
fn on_network_change(s: &mut App, status: rune::NetworkStatus, _tx: &mut Tx) {
    let online = status.is_online();
    s.network_online = Some(online);
    if online
        && s.active_environment().is_some()
        && s.backend.is_none()
        && !s.environment_connecting
    {
        s.refresh_connection();
    }
}

/// Routes one worker event: scoped events pass the generation fence,
/// remote image bytes reach the image cache, and the rest reduce into
/// the window state.
fn apply_window_event(s: &mut App, event: UiEvent) {
    match event {
        UiEvent::ScopedBackendEvent(generation, event) => {
            if generation == s.backend_generation {
                apply_window_event(s, *event);
            }
        }
        UiEvent::ImageData {
            request,
            data,
            error,
        } => {
            if let Some(cache) = s.images.clone() {
                s.markdown_images.complete(&cache, request, data, error);
            }
        }
        event => apply_event(s, event),
    }
}

/// Why a new conversation cannot start right now, when it cannot.
fn new_session_block(s: &App) -> Option<&'static str> {
    if s.backend.is_none() || s.environment_connecting {
        Some(if s.environment_connecting {
            "Wait for the environment switch to finish before starting a session."
        } else {
            "The agent is not connected."
        })
    } else {
        None
    }
}

/// Lets the user pick a folder for a fresh conversation in another project.
pub(crate) fn open_new_project(s: &mut App, tx: &mut Tx) {
    s.project_error = None;
    if let Some(text) = new_session_block(s) {
        s.project_error = Some(text.to_owned());
        s.notices.push(state::Notice {
            text: text.to_owned(),
            kind: state::NoticeKind::Info,
        });
        return;
    }
    if s.active_environment().is_some() {
        open_remote_project_dialog(s);
        return;
    }
    let options = rune::FileDialogOptions {
        title: "Open a new project".into(),
        directory: Some(s.cfg.workspace.clone()),
        ..Default::default()
    };
    tx.open_folder(options, |s: &mut App, result, _tx| match result {
        Ok(Some(folder)) => {
            let folder = rhema_desktop_backend::files::normalize_path(
                folder.canonicalize().unwrap_or(folder),
            );
            open_new_session(s, Some(folder));
        }
        Ok(None) => {}
        Err(err) => {
            let text = format!("cannot open the folder picker: {err}");
            s.project_error = Some(text.clone());
            s.notices.push(state::Notice {
                text,
                kind: state::NoticeKind::Error,
            });
        }
    });
}

/// Joins one segment onto a remote POSIX path without the desktop's
/// platform separator, so a Windows desktop still sends `/home/dev/x`.
fn remote_join(home: &std::path::Path, rest: &str) -> std::path::PathBuf {
    let home = home.to_string_lossy();
    let home = home.trim_end_matches('/');
    let rest = rest.trim_start_matches('/');
    if rest.is_empty() {
        std::path::PathBuf::from(home)
    } else if home.is_empty() {
        std::path::PathBuf::from(format!("/{rest}"))
    } else {
        std::path::PathBuf::from(format!("{home}/{rest}"))
    }
}

/// Resolves the path typed in the remote project dialog. `~` expands to the
/// active environment's home; every other path is sent to the remote agent as
/// typed.
fn remote_project_path(
    input: &str,
    home: Option<&std::path::Path>,
) -> Result<std::path::PathBuf, String> {
    let input = input.trim();
    if input.is_empty() {
        return Err("Enter a project path on the remote machine.".to_owned());
    }
    let Some(rest) = input.strip_prefix('~') else {
        return Ok(std::path::PathBuf::from(input));
    };
    if !rest.is_empty() && !rest.starts_with('/') {
        return Ok(std::path::PathBuf::from(input));
    }
    let home = home.ok_or_else(|| {
        "The remote home folder is not known yet. Enter an absolute path.".to_owned()
    })?;
    let rest = rest.trim_start_matches('/');
    Ok(remote_join(home, rest))
}

/// The path fragment the folder suggestions complete and the directory they
/// list on the remote machine.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RemoteFolderQuery {
    /// Expanded directory sent to the remote folder listing.
    directory: String,
    /// Parent path as typed, with its trailing slash.
    raw_parent: String,
    /// Last path segment used to filter folder names.
    prefix: String,
}

/// Splits a typed path into the remote directory to list and the folder name
/// prefix to match. Empty input lists the remote home.
fn remote_folder_query(input: &str, home: Option<&std::path::Path>) -> Option<RemoteFolderQuery> {
    let input = input.trim();
    let (raw_parent, prefix) = if input.is_empty() || input == "~" {
        ("~/".to_owned(), String::new())
    } else if input.ends_with('/') {
        (input.to_owned(), String::new())
    } else if let Some((parent, segment)) = input.rsplit_once('/') {
        let parent = if parent.is_empty() {
            "/".to_owned()
        } else {
            format!("{parent}/")
        };
        (parent, segment.to_owned())
    } else if input.starts_with('~') {
        return None;
    } else {
        ("~/".to_owned(), input.to_owned())
    };
    let directory = if raw_parent == "~/" {
        home?.to_path_buf()
    } else if let Some(rest) = raw_parent.strip_prefix("~/") {
        let rest = rest.strip_suffix('/').unwrap_or(rest);
        remote_join(home?, rest)
    } else if raw_parent.starts_with('/') {
        let trimmed = raw_parent.trim_end_matches('/');
        std::path::PathBuf::from(if trimmed.is_empty() { "/" } else { trimmed })
    } else {
        return None;
    };
    Some(RemoteFolderQuery {
        directory: directory.to_string_lossy().into_owned(),
        raw_parent,
        prefix,
    })
}

/// The cache key for one remote directory listing.
fn remote_folders_cache_key(environment: &str, directory: &str) -> String {
    format!("{environment}\0{directory}")
}

/// At most this many folder suggestions show under the path field.
const REMOTE_FOLDER_SUGGESTIONS: usize = 8;

/// One folder suggestion and the path text it completes to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RemoteSuggestion {
    pub name: String,
    pub completion: String,
}

/// The folder suggestions and status shown under the remote path field.
#[derive(Debug, Clone, Default)]
pub(crate) struct RemoteProjectAssist {
    pub suggestions: Vec<RemoteSuggestion>,
    pub loading: bool,
    pub error: Option<String>,
    pub unmatched: bool,
}

fn filter_remote_suggestions(names: &[String], query: &RemoteFolderQuery) -> Vec<RemoteSuggestion> {
    let show_hidden = query.prefix.starts_with('.');
    names
        .iter()
        .filter(|name| show_hidden || !name.starts_with('.'))
        .filter(|name| name.starts_with(&query.prefix))
        .take(REMOTE_FOLDER_SUGGESTIONS)
        .map(|name| RemoteSuggestion {
            name: name.clone(),
            completion: format!("{}{name}/", query.raw_parent),
        })
        .collect()
}

/// Builds the folder suggestions for the open remote-project dialog from the
/// cached directory listing.
pub(crate) fn remote_project_assist(s: &App) -> RemoteProjectAssist {
    let Some(dialog) = s.remote_project.as_ref() else {
        return RemoteProjectAssist::default();
    };
    let Some(environment) = s.active_environment() else {
        return RemoteProjectAssist::default();
    };
    let Some(query) = remote_folder_query(&dialog.path.text, s.workspace_home.as_deref()) else {
        return RemoteProjectAssist::default();
    };
    let key = remote_folders_cache_key(&environment.name, &query.directory);
    let current = dialog.requested.as_deref() == Some(key.as_str());
    if let Some(names) = s.remote_folders.get(&key) {
        let suggestions = filter_remote_suggestions(names, &query);
        return RemoteProjectAssist {
            unmatched: suggestions.is_empty() && !query.prefix.is_empty(),
            suggestions,
            loading: false,
            error: None,
        };
    }
    RemoteProjectAssist {
        loading: current && dialog.loading,
        error: (current && dialog.failed)
            .then(|| dialog.completion_error.clone())
            .flatten(),
        ..Default::default()
    }
}

/// Completes the path field with one folder suggestion and keeps the caret
/// at its end.
pub(crate) fn complete_remote_project(s: &mut App, completion: &str) {
    let Some(dialog) = s.remote_project.as_mut() else {
        return;
    };
    dialog.path.replace_text(completion);
    dialog.path.set_caret(completion.len());
    dialog.active = None;
    dialog.error = None;
}

/// Folder suggestion keys while the path field is focused. Enter still opens
/// the typed path; Up and Down choose a row and Tab completes it.
pub(crate) fn remote_project_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let assist = remote_project_assist(s);
    if assist.suggestions.is_empty() {
        return false;
    }
    let count = assist.suggestions.len();
    match ev.key {
        Key::Up => {
            let next = match s.remote_project.as_ref().and_then(|dialog| dialog.active) {
                None => count - 1,
                Some(0) => count - 1,
                Some(index) => index.min(count - 1).saturating_sub(1),
            };
            if let Some(dialog) = s.remote_project.as_mut() {
                dialog.active = Some(next);
            }
            true
        }
        Key::Down => {
            let next = match s.remote_project.as_ref().and_then(|dialog| dialog.active) {
                None => 0,
                Some(index) => (index + 1) % count,
            };
            if let Some(dialog) = s.remote_project.as_mut() {
                dialog.active = Some(next);
            }
            true
        }
        Key::Tab => {
            let index = s
                .remote_project
                .as_ref()
                .and_then(|dialog| dialog.active)
                .unwrap_or(0)
                .min(count - 1);
            let completion = assist.suggestions[index].completion.clone();
            complete_remote_project(s, &completion);
            tx.focus("remote-project-path", false);
            true
        }
        _ => false,
    }
}

/// Takes a landed folder listing, then schedules the listing for the current
/// remote path when it is not cached yet.
fn poll_remote_folders(s: &mut App) -> bool {
    let mut changed = false;
    if let Some(listing) = s.remote_folder_listing.take() {
        let cache_key = listing.cache_key;
        let current = s
            .remote_project
            .as_ref()
            .is_some_and(|dialog| dialog.requested.as_deref() == Some(cache_key.as_str()));
        match listing.result {
            Ok(names) => {
                s.remote_folders.insert(cache_key, names);
                if current {
                    if let Some(dialog) = s.remote_project.as_mut() {
                        dialog.loading = false;
                        dialog.failed = false;
                        dialog.completion_error = None;
                    }
                    changed = true;
                }
            }
            Err(error) => {
                if current {
                    if let Some(dialog) = s.remote_project.as_mut() {
                        dialog.loading = false;
                        dialog.failed = true;
                        dialog.completion_error = Some(error);
                        dialog.active = None;
                    }
                    changed = true;
                }
            }
        }
    }
    if s.remote_project.is_none() {
        return changed;
    }
    let environment = s.active_environment().cloned();
    let home = s.workspace_home.clone();
    let Some(dialog) = s.remote_project.as_mut() else {
        return changed;
    };
    let input = dialog.path.text.trim().to_owned();
    if dialog.completion_input != input {
        dialog.completion_input = input.clone();
        dialog.active = None;
        if dialog.failed {
            dialog.failed = false;
            dialog.requested = None;
            dialog.completion_error = None;
        }
        changed = true;
    }
    let Some(environment) = environment else {
        if dialog.requested.take().is_some() {
            s.remote_folder_listing.cancel();
            dialog.loading = false;
            dialog.failed = false;
            dialog.completion_error = None;
            changed = true;
        }
        return changed;
    };
    let Some(query) = remote_folder_query(&input, home.as_deref()) else {
        if dialog.requested.take().is_some() {
            s.remote_folder_listing.cancel();
            dialog.loading = false;
            dialog.failed = false;
            dialog.completion_error = None;
            changed = true;
        } else if dialog.loading {
            dialog.loading = false;
            changed = true;
        }
        return changed;
    };
    let cache_key = remote_folders_cache_key(&environment.name, &query.directory);
    if s.remote_folders.contains_key(&cache_key) {
        if dialog.requested.take().is_some() {
            s.remote_folder_listing.cancel();
            dialog.loading = false;
            dialog.failed = false;
            dialog.completion_error = None;
            changed = true;
        } else if dialog.loading {
            dialog.loading = false;
            changed = true;
        }
        return changed;
    }
    if dialog.requested.as_deref() == Some(cache_key.as_str()) {
        return changed;
    }
    let directory = query.directory.clone();
    let request_environment = environment.clone();
    let request_key = cache_key.clone();
    s.remote_folder_listing
        .request_if_changed(&cache_key, move |_| {
            let result = crate::remote::list_folders(&request_environment, &directory)
                .map_err(|error| format!("{error:#}"));
            state::RemoteFolderListing {
                cache_key: request_key,
                result,
            }
        });
    dialog.requested = Some(cache_key);
    dialog.loading = true;
    dialog.failed = false;
    dialog.completion_error = None;
    dialog.active = None;
    changed = true;
    changed
}

/// Opens the remote-project path dialog with a fresh folder cache.
pub(crate) fn open_remote_project_dialog(s: &mut App) {
    s.remote_folders.clear();
    s.remote_folder_listing.cancel();
    s.remote_project = Some(state::RemoteProject::default());
}

/// Closes the remote-project dialog and drops any pending folder listing.
pub(crate) fn close_remote_project(s: &mut App) {
    s.remote_folder_listing.cancel();
    s.remote_folders.clear();
    s.remote_project = None;
}

/// Opens the project typed in the remote project dialog on the active SSH
/// environment.
pub(crate) fn open_remote_project(s: &mut App) {
    let Some(dialog) = s.remote_project.as_ref() else {
        return;
    };
    let path = match remote_project_path(&dialog.path.text, s.workspace_home.as_deref()) {
        Ok(path) => path,
        Err(error) => {
            if let Some(dialog) = s.remote_project.as_mut() {
                dialog.error = Some(error);
            }
            return;
        }
    };
    close_remote_project(s);
    if let Some(text) = new_session_block(s) {
        s.project_error = Some(text.to_owned());
        s.notices.push(state::Notice {
            text: text.to_owned(),
            kind: state::NoticeKind::Info,
        });
        return;
    }
    open_new_session(s, Some(path));
}

/// Switches to a new conversation draft in the current project or the
/// given workspace. The backend creates no agent session until the first
/// prompt is sent.
pub(crate) fn open_new_session(s: &mut App, workspace: Option<std::path::PathBuf>) {
    if let Some(text) = new_session_block(s) {
        s.notices.push(state::Notice {
            text: text.to_owned(),
            kind: state::NoticeKind::Info,
        });
        return;
    }
    let target = workspace.unwrap_or_else(|| s.cfg.workspace.clone());
    if s.active_session.is_none() {
        // Already on a draft: keep its text under its own temporary key and
        // start a fresh draft without waiting for the backend round trip.
        let before = s.view_key();
        let current_workspace = s.cfg.workspace.clone();
        stash_draft(s, before.as_deref(), &current_workspace);
        let key = state::new_draft_key();
        s.active_draft = Some(key.clone());
        restore_draft(s, Some(&key));
        persist_drafts(s);
    } else {
        // apply_event sees the selected session become None and stashes the
        // old composer under the session id while restoring this new draft.
        s.active_draft = Some(state::new_draft_key());
    }
    apply_event(
        s,
        UiEvent::SessionDraft {
            workspace: target.clone(),
        },
    );
    if s.cmds.send(Cmd::NewSessionIn(target)).is_err() {
        s.notices.push(state::Notice {
            text: "The agent connection is closed.".to_owned(),
            kind: state::NoticeKind::Error,
        });
    }
}

/// Switches to one of this window's local temporary new-conversation
/// drafts, preserving the current composer under its own key.
pub(crate) fn switch_to_draft(s: &mut App, key: &str) {
    if s.active_session.is_none() && s.active_draft.as_deref() == Some(key) {
        return;
    }
    let workspace = s
        .drafts
        .get(key)
        .and_then(|draft| draft.workspace.clone())
        .unwrap_or_else(|| s.cfg.workspace.clone());
    if s.active_session.is_none() {
        let before = s.view_key();
        let current_workspace = s.cfg.workspace.clone();
        stash_draft(s, before.as_deref(), &current_workspace);
        s.active_draft = Some(key.to_owned());
        restore_draft(s, Some(key));
        persist_drafts(s);
    } else {
        s.active_draft = Some(key.to_owned());
    }
    apply_event(
        s,
        UiEvent::SessionDraft {
            workspace: workspace.clone(),
        },
    );
    if s.cmds.send(Cmd::NewSessionIn(workspace)).is_err() {
        s.notices.push(state::Notice {
            text: "The agent connection is closed.".to_owned(),
            kind: state::NoticeKind::Error,
        });
    }
    crate::view::hydrate_pending_previews(s);
}

/// Records the transcript side of an accepted prompt in the shared state.
pub(crate) fn record_submission(
    s: &mut App,
    prompt: String,
    sent: Vec<state::SentImage>,
    defer: bool,
    id: u64,
) {
    rhema_desktop_backend::reduce::record_submission_with_id(
        &mut s.backend_state,
        prompt,
        sent,
        defer,
        id,
    );
}

/// The event inside any session or generation envelope.
fn event_payload(event: &UiEvent) -> &UiEvent {
    match event {
        UiEvent::SessionEvent { event, .. } | UiEvent::ScopedBackendEvent(_, event) => {
            event_payload(event)
        }
        event => event,
    }
}

/// Whether an event applies to the session the window is showing (or
/// makes a new session shown, as a load does).
fn event_targets_active(s: &App, event: &UiEvent) -> bool {
    match event {
        UiEvent::SessionEvent { session, event } => {
            matches!(event.as_ref(), UiEvent::SessionLoaded { .. })
                || s.active_session.as_deref() == Some(session.as_str())
        }
        UiEvent::ScopedBackendEvent(_, event) => event_targets_active(s, event),
        _ => true,
    }
}

fn stash_draft(s: &mut App, id: Option<&str>, current_workspace: &std::path::Path) {
    let Some(id) = id else {
        return;
    };
    if !has_draft_content(&s.composer.text, &s.pending) {
        s.drafts.remove(id);
        return;
    }
    let workspace = state::is_temp_draft_key(id).then(|| {
        s.drafts
            .get(id)
            .and_then(|draft| draft.workspace.clone())
            .unwrap_or_else(|| current_workspace.to_path_buf())
    });
    s.drafts.insert(
        id.to_owned(),
        state::ComposerDraft {
            composer: std::mem::take(&mut s.composer),
            pending: std::mem::take(&mut s.pending),
            workspace,
        },
    );
}

fn restore_draft(s: &mut App, id: Option<&str>) {
    let draft = id.and_then(|id| s.drafts.remove(id)).unwrap_or_default();
    s.composer = draft.composer;
    s.pending = draft.pending;
    crate::view::hydrate_pending_previews(s);
}

/// Shows or hides the session sidebar and persists the choice.
pub(crate) fn toggle_sidebar(s: &mut App) {
    s.sidebar_open = !s.sidebar_open;
    if !s.sidebar_open {
        s.session_menu = None;
        s.new_session_menu = false;
    }
    s.prefs.sidebar_open = Some(s.sidebar_open);
    save_ui_prefs(s);
}

/// Switches to another already-open session without a worker round trip.
pub(crate) fn switch_to_open_session(s: &mut App, key: &str) -> bool {
    let before = s.view_key();
    let before_workspace = s.cfg.workspace.clone();
    if !s.switch_session(key) {
        return false;
    }
    s.loading_session = false;
    s.loading_session_target = None;
    s.active_draft = None;
    stash_draft(s, before.as_deref(), &before_workspace);
    let after = s.view_key();
    restore_draft(s, after.as_deref());
    persist_drafts(s);
    let _ = s.cmds.send(Cmd::SelectSession(after.clone()));
    if s.settings_open && s.settings.section == state::SettingsSection::Mcp {
        crate::settings::send_mcp(s, crate::mcp::Command::List);
    }
    crate::view::hydrate_previews(s);
    true
}

/// Applies backend changes, then performs the reactions owned by this window.
fn apply_event(s: &mut App, event: UiEvent) {
    let active_target = event_targets_active(s, &event);
    let mut hydrate = false;
    let mut refresh_mcp = false;
    let before_session = s.active_session.clone();
    let before_view = s.view_key();
    let before_workspace = s.cfg.workspace.clone();
    let inner = event_payload(&event);
    let connection_restored = matches!(
        inner,
        UiEvent::EnvironmentChanged { .. } | UiEvent::BackendReady(_) | UiEvent::BackendSnapshot(_)
    );
    let environment_connecting = matches!(inner, UiEvent::EnvironmentConnecting(true));
    let backend_failed = matches!(inner, UiEvent::BackendFailed(_));
    let failed_target = match inner {
        UiEvent::EnvironmentFailed { target, .. } => Some(target.clone()),
        _ => None,
    };
    let restore_scoped_model = active_target
        && match inner {
            UiEvent::BackendReady(_) => true,
            UiEvent::BackendSnapshot(snapshot) => snapshot.restore_model,
            _ => false,
        };
    let preserve_catalog = active_target
        && match inner {
            UiEvent::PromptSubmitted { .. }
            | UiEvent::BackendSnapshot(_)
            | UiEvent::SessionLoaded { .. } => {
                hydrate = true;
                false
            }
            UiEvent::McpSupport(false) => {
                s.settings.mcp_add = None;
                false
            }
            UiEvent::Mcp {
                action: crate::mcp::Action::Put,
                ..
            } => {
                s.settings.mcp_add = None;
                false
            }
            UiEvent::McpFailed {
                error,
                action: crate::mcp::Action::Put,
            } => {
                if let Some(add) = s.settings.mcp_add.as_mut() {
                    add.error = Some(error.clone());
                    s.mcp.loading = false;
                }
                false
            }
            UiEvent::ModelChanged(_) => {
                s.picker.open = false;
                s.effort_picker = false;
                false
            }
            UiEvent::ThinkingChanged(_) => {
                s.effort_picker = false;
                false
            }
            UiEvent::EnvironmentChanged { .. } => {
                s.settings.environment_error = None;
                false
            }
            UiEvent::EnvironmentFailed { error, .. } => {
                s.settings.environment_error = Some(error.clone());
                false
            }
            UiEvent::BackendReady(_) => {
                s.picker.open
                    || (s.settings_open && s.settings.section == state::SettingsSection::Models)
            }
            _ => false,
        };
    if active_target
        && matches!(inner, UiEvent::SessionLoaded { .. })
        && s.settings_open
        && s.settings.section == state::SettingsSection::Mcp
    {
        refresh_mcp = true;
    }
    // Image previews belong to the window, so hidden-session rows need
    // them too before a switch shows that transcript.
    if matches!(
        inner,
        UiEvent::PromptSubmitted { .. }
            | UiEvent::BackendSnapshot(_)
            | UiEvent::SessionLoaded { .. }
    ) {
        hydrate = true;
    }
    rhema_desktop_backend::reduce::apply_event_with_options(
        &mut s.backend_state,
        event,
        preserve_catalog,
    );
    let after_session = s.active_session.clone();
    if before_session != after_session {
        if after_session.is_some() {
            s.active_draft = None;
        } else if s.active_draft.is_none() {
            s.active_draft = Some(state::new_draft_key());
        }
    }
    let after_view = s.view_key();
    if before_view != after_view {
        stash_draft(s, before_view.as_deref(), &before_workspace);
        restore_draft(s, after_view.as_deref());
        persist_drafts(s);
    } else if before_session != after_session {
        persist_drafts(s);
    }
    if connection_restored {
        s.cancel_reconnect();
    }
    if environment_connecting {
        s.reconnect_due = None;
    }
    if (backend_failed || failed_target.is_some())
        && s.backend.is_none()
        && s.active_environment().is_some()
    {
        let retry = match &failed_target {
            Some(target) => target.as_deref() == s.prefs.active_environment.as_deref(),
            None => true,
        };
        if retry {
            s.schedule_reconnect();
        }
    }
    if restore_scoped_model && let Some(model) = s.saved_default_switch() {
        let _ = s.cmds.send(Cmd::SetDefaultModel(model));
    }
    if hydrate {
        crate::view::hydrate_previews(s);
    }
    if refresh_mcp {
        crate::settings::send_mcp(s, crate::mcp::Command::List);
    }
}

#[cfg(test)]
use rhema_desktop_backend::reduce::{
    fold_live_text, push_text_delta, resume_live_turn, reveal_user_bubble, set_qualified_model,
    steer_transcript, submit_transcript,
};

/// Merges this window's changed preference fields into the shared prefs
/// file under the cross-process lock, then sends the merged snapshot to
/// the worker, which merges its live environment metadata and models.
pub(crate) fn save_ui_prefs(s: &mut App) {
    let merged = config::merge_prefs(&s.cfg.home, &s.prefs_base, &s.prefs);
    s.prefs = merged.clone();
    s.prefs_base = merged.clone();
    let _ = s.cmds.send(Cmd::PrefsChanged(Box::new(merged)));
}

/// Switches the color palette and saves the choice beside the config.
pub(crate) fn set_colors(s: &mut App, colors: palette::Palette) {
    if s.colors == colors {
        return;
    }
    s.colors = colors;
    let mut prefs = s.prefs.clone();
    prefs.colors = Some(colors.stored_name().to_owned());
    s.prefs = prefs;
    save_ui_prefs(s);
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|t| t.as_millis() as u64)
        .unwrap_or(0)
}

/// Global keys: esc cancels a running turn, Ctrl+N a new conversation,
/// Ctrl+, opens settings, Ctrl+B the sidebar, Ctrl+K the command palette.
fn on_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let settings_subfolders = s.settings.add.is_some()
        || s.settings.mcp_add.is_some()
        || s.settings.sandbox_add.is_some()
        || s.settings.websearch_add.is_some()
        || s.settings.decision_add.is_some()
        || s.settings.environment_add.is_some()
        || s.settings.profile_add.is_some();
    match ev.key {
        // `/` and Cmd+/ move keyboard focus to the settings search field
        // while no overlay form or text field is taking the keys.
        Key::Text(ref text)
            if text == "/"
                && s.settings_open
                && !s.palette.open
                && !settings_subfolders
                && !tx.text_focused() =>
        {
            tx.focus("settings-search", true);
            true
        }
        Key::Command('/') if s.settings_open && !s.palette.open && !settings_subfolders => {
            tx.focus("settings-search", true);
            true
        }
        Key::Escape if s.palette.open => {
            s.palette.close();
            true
        }
        Key::Escape if s.renaming_session.is_some() => {
            s.cancel_session_rename();
            true
        }
        Key::Escape if s.turn_pending() => {
            if let Some(cancel) = s.cancel.clone() {
                cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            }
            crate::view::cancel(s);
            true
        }
        Key::Command('k') => {
            s.palette.toggle();
            if s.palette.open {
                s.picker.open = false;
                s.effort_picker = false;
                s.workspace_picker.open = false;
                s.environment_picker = false;
                s.session_menu = None;
                s.new_session_menu = false;
            }
            true
        }
        Key::Command('n') => {
            open_new_session(s, None);
            true
        }
        Key::Command(',') => {
            if s.settings_open {
                crate::settings::close_settings(s);
            } else {
                s.settings_open = true;
            }
            true
        }
        Key::Command('b') => {
            toggle_sidebar(s);
            true
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_line_names_the_package_version() {
        assert_eq!(
            version_line(),
            format!("rhema-desktop {}", env!("CARGO_PKG_VERSION"))
        );
    }

    #[test]
    fn saved_drafts_restore_text_and_attachments() {
        let saved = config::SavedDraft {
            text: "remember this".to_owned(),
            images: vec![config::SavedDraftImage {
                name: "shot.png".to_owned(),
                media: rhema_core::message::ImageMediaType::Png,
                b64: "aGVsbG8=".to_owned(),
            }],
            workspace: None,
        };
        let draft = draft_from_saved(saved.clone());

        assert_eq!(draft.composer.text, "remember this");
        assert_eq!(draft.pending.len(), 1);
        assert_eq!(draft.pending[0].name, "shot.png");
        assert_eq!(
            saved_from_parts(&draft.composer.text, &draft.pending, None),
            saved
        );
    }

    #[test]
    fn submitted_prompts_keep_their_bubbles_and_queue_order() {
        let mut rows = Vec::new();
        let mut awaiting = false;
        let mut queued = Vec::new();
        submit_transcript(
            &mut rows,
            &mut awaiting,
            &mut queued,
            "first".into(),
            Vec::new(),
            false,
        );
        submit_transcript(
            &mut rows,
            &mut awaiting,
            &mut queued,
            "second".into(),
            Vec::new(),
            true,
        );
        assert!(awaiting);
        assert_eq!(queued.len(), 1);
        assert!(matches!(
            rows.as_slice(),
            [Row::User { text, .. }] if text == "first"
        ));
        assert_eq!(queued[0].prompt, "second");
    }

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
            id: 0,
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
                id: 0,
            },
            state::QueuedPrompt {
                prompt: "parked".to_owned(),
                sent: Vec::new(),
                id: 0,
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
    fn a_resumed_answer_continues_in_one_live_row() {
        let mut rows = vec![
            Row::User {
                text: "question".to_owned(),
                images: Vec::new(),
            },
            Row::Assistant {
                text: "hel".to_owned(),
                streaming: false,
            },
        ];
        let mut live = None;
        let mut running = false;
        let mut awaiting = false;
        resume_live_turn(
            &mut rows,
            &mut live,
            &mut running,
            &mut awaiting,
            Some("hel".to_owned()),
        );
        assert!(running);
        assert_eq!(rows.len(), 1);
        push_text_delta(&mut rows, &mut live, "lo".to_owned());
        fold_live_text(&mut rows, live.take().unwrap());
        assert!(matches!(
            rows.as_slice(),
            [
                Row::User { .. },
                Row::Assistant { text, streaming: false }
            ] if text == "hello"
        ));
    }

    #[test]
    fn the_footer_keeps_the_acp_instance_and_slashed_model_id() {
        let mut backend = state::BackendInfo {
            kind: "acp".to_owned(),
            instance: Some("rhema".to_owned()),
            model: Some("old-model".to_owned()),
            vision: None,
            reasoning_levels: Vec::new(),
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

    #[test]
    fn remote_folder_queries_split_the_typed_path() {
        let home = std::path::Path::new("/home/dev");
        let query = remote_folder_query("~/pro", Some(home)).unwrap();
        assert_eq!(query.directory, "/home/dev");
        assert_eq!(query.raw_parent, "~/");
        assert_eq!(query.prefix, "pro");

        let query = remote_folder_query("", Some(home)).unwrap();
        assert_eq!(query.directory, "/home/dev");
        assert_eq!(query.raw_parent, "~/");
        assert_eq!(query.prefix, "");

        let query = remote_folder_query("~", Some(home)).unwrap();
        assert_eq!(query.directory, "/home/dev");
        assert_eq!(query.raw_parent, "~/");
        assert_eq!(query.prefix, "");

        let query = remote_folder_query("~/prjs/", Some(home)).unwrap();
        assert_eq!(query.directory, "/home/dev/prjs");
        assert_eq!(query.raw_parent, "~/prjs/");
        assert_eq!(query.prefix, "");

        let query = remote_folder_query("~/prjs/rhe", Some(home)).unwrap();
        assert_eq!(query.directory, "/home/dev/prjs");
        assert_eq!(query.raw_parent, "~/prjs/");
        assert_eq!(query.prefix, "rhe");

        let query = remote_folder_query("/srv/pri", Some(home)).unwrap();
        assert_eq!(query.directory, "/srv");
        assert_eq!(query.raw_parent, "/srv/");
        assert_eq!(query.prefix, "pri");

        let query = remote_folder_query("/", Some(home)).unwrap();
        assert_eq!(query.directory, "/");
        assert_eq!(query.raw_parent, "/");
        assert_eq!(query.prefix, "");

        let query = remote_folder_query("proj", Some(home)).unwrap();
        assert_eq!(query.directory, "/home/dev");
        assert_eq!(query.raw_parent, "~/");
        assert_eq!(query.prefix, "proj");

        assert_eq!(remote_folder_query("~/pro", None), None);
        assert_eq!(remote_folder_query("~other/x", Some(home)), None);
        assert_eq!(remote_folder_query("other/x", Some(home)), None);
    }

    #[test]
    fn remote_folder_suggestions_filter_and_complete_paths() {
        let home = std::path::Path::new("/home/dev");
        let names: Vec<String> = [
            ".config",
            "Downloads",
            "Notes",
            "Projects",
            "projects",
            "projects-old",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        let query = remote_folder_query("~/pro", Some(home)).unwrap();
        assert_eq!(
            filter_remote_suggestions(&names, &query),
            vec![
                RemoteSuggestion {
                    name: "projects".to_owned(),
                    completion: "~/projects/".to_owned(),
                },
                RemoteSuggestion {
                    name: "projects-old".to_owned(),
                    completion: "~/projects-old/".to_owned(),
                },
            ]
        );

        let hidden = remote_folder_query("~/.c", Some(home)).unwrap();
        assert_eq!(
            filter_remote_suggestions(&names, &hidden),
            vec![RemoteSuggestion {
                name: ".config".to_owned(),
                completion: "~/.config/".to_owned(),
            }]
        );

        let all = remote_folder_query("~/", Some(home)).unwrap();
        let completions: Vec<String> = filter_remote_suggestions(&names, &all)
            .into_iter()
            .map(|suggestion| suggestion.completion)
            .collect();
        assert_eq!(
            completions,
            [
                "~/Downloads/",
                "~/Notes/",
                "~/Projects/",
                "~/projects/",
                "~/projects-old/",
            ]
        );
    }

    #[test]
    fn remote_project_paths_expand_the_remote_home() {
        let home = std::path::Path::new("/home/dev");
        assert_eq!(
            remote_project_path("  ~/prjs/rhema  ", Some(home)).unwrap(),
            std::path::PathBuf::from("/home/dev/prjs/rhema")
        );
        assert_eq!(
            remote_project_path("~", Some(home)).unwrap(),
            std::path::PathBuf::from("/home/dev")
        );
        assert_eq!(
            remote_project_path("/srv/projects/app", Some(home)).unwrap(),
            std::path::PathBuf::from("/srv/projects/app")
        );
        assert!(remote_project_path("   ", Some(home)).is_err());
        assert!(remote_project_path("~/prjs/rhema", None).is_err());
    }
}
