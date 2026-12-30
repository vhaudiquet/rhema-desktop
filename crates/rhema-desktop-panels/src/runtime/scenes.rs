//! Deterministic demo scene fixtures for headless captures.

use super::*;

/// The resumed-scene fixture: ACP session ids cannot be inferred from
/// cache file paths, so the scene shows the demo transcript.
pub(crate) fn resume_scene(s: &mut App) {
    demo_rows(s);
}

/// The demo conversation's attached screenshot, encoded once.
pub(crate) fn demo_images() -> Vec<crate::state::SentImage> {
    const DEMO_PNG: &[u8] = include_bytes!("../../assets/demo-screenshot.png");
    use base64::Engine as _;
    let b64 = base64::engine::general_purpose::STANDARD.encode(DEMO_PNG);
    vec![crate::state::SentImage::pending(b64)]
}

pub(crate) fn remote_settings_scene(s: &mut App) {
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
pub(crate) fn demo_capabilities(_s: &mut App) -> crate::capabilities::Snapshot {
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

pub(crate) fn demo_capabilities_scene(s: &mut App, section: crate::state::SettingsSection) {
    demo_rows(s);
    remote_settings_scene(s);
    s.capabilities = Some(demo_capabilities(s));
    s.settings_open = true;
    s.settings.section = section;
}

/// Three starred picks across three providers, for the picker and
/// remote-models fixtures.
pub(crate) fn demo_favorites() -> Vec<String> {
    vec![
        "glm-coding-plan/glm-5.3".to_owned(),
        "opencode-go/deepseek-v4.1-flash".to_owned(),
        "chatgpt/gpt-5.6".to_owned(),
    ]
}

/// A catalog over four instances, for the picker scene's snapshot.
pub(crate) fn fake_catalog() -> Vec<crate::state::ModelRow> {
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
pub(crate) fn session_workspaces_scene(s: &mut App) {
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
pub(crate) fn demo_rows(s: &mut App) {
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
            files: Vec::new(),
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
            files: Vec::new(),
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
pub(crate) fn demo_live_activity(s: &mut App) {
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
/// One named scene setup for a headless capture or demo.
pub type PanelScene = (&'static str, fn(&mut App));

/// The deterministic scene fixtures headless captures and demos use.
pub fn scenes() -> &'static [PanelScene] {
    &[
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
                files: Vec::new(),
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
                files: Vec::new(),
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
        ("file-chips", |s: &mut App| {
            demo_rows(s);
            // The last turn links files, the way a prompt carrying a
            // report and a recording reads. The demo's closing answer
            // makes way for the pair.
            let _ = s.rows.pop();
            s.rows.push(Row::Assistant {
                text: "Resumed with three files linked.".into(),
                streaming: false,
            });
            s.rows.push(Row::User {
                text: "Read the report and the CI log, then watch the recording of the flake."
                    .into(),
                images: Vec::new(),
                files: vec![
                    state::SentFile {
                        name: "retry-analysis.pdf".into(),
                        mime: "application/pdf".into(),
                        size: 1_284_112,
                    },
                    state::SentFile {
                        name: "ci-run-4482.txt".into(),
                        mime: "text/plain".into(),
                        size: 18_422,
                    },
                    state::SentFile {
                        name: "retry-trace.mp4".into(),
                        mime: "video/mp4".into(),
                        size: 41_620_000,
                    },
                ],
            });
        }),
        ("attachments", |s: &mut App| {
            demo_rows(s);
            // A picked image waiting in the composer's strip.
            const DEMO_PNG: &[u8] = include_bytes!("../../assets/demo-screenshot.png");
            use base64::Engine as _;
            let b64 = base64::engine::general_purpose::STANDARD.encode(DEMO_PNG);
            s.pending.push(crate::state::PendingImage {
                name: "screenshot-2.png".into(),
                media: rhema_core::message::ImageMediaType::Png,
                b64: b64.clone(),
                preview: rune::Pixels::new(),
            });
            // A linked file waits beside it, named rather than thumbnailed.
            s.pending_files.push(crate::state::PendingFile {
                name: "retry-trace.mp4".into(),
                path: "/home/dev/recordings/retry-trace.mp4".into(),
                mime: "video/mp4".into(),
                size: 41_620_000,
            });
            // The sent turn's own image renders in the bubble once
            // setup hydrates previews.
            s.rows.insert(
                4,
                Row::User {
                    text: "Here is the screenshot. The dark strip under the title bar should not be there.".into(),
                    images: vec![crate::state::SentImage::pending(b64)],
                    files: vec![state::SentFile {
                        name: "ci-log.txt".into(),
                        mime: "text/plain".into(),
                        size: 18_422,
                    }],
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
        ("provider-form-qengine", |s: &mut App| {
            demo_rows(s);
            s.settings_open = true;
            s.settings.section = crate::state::SettingsSection::Providers;
            let mut add = crate::state::AddProvider::open();
            add.picking = false;
            add.kind = crate::state::PROVIDER_CATALOG
                .iter()
                .position(|entry| entry.kind == "qengine")
                .expect("the catalog lists QEngine");
            s.settings.add = Some(add);
        }),
        ("provider-form-vercel", |s: &mut App| {
            demo_rows(s);
            s.settings_open = true;
            s.settings.section = crate::state::SettingsSection::Providers;
            let mut add = crate::state::AddProvider::open();
            add.picking = false;
            add.kind = crate::state::PROVIDER_CATALOG
                .iter()
                .position(|entry| entry.kind == "vercel")
                .expect("the catalog lists Vercel AI Gateway");
            s.settings.add = Some(add);
        }),
    ]
}
