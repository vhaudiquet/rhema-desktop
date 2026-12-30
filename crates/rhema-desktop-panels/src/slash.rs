//! The composer's slash commands: the desktop's side of the table
//! rhema-code's `commands.rs` owns in the terminal. Two sources feed
//! one list: this table, which runs window actions the way the
//! terminal's rows run app effects, and the commands the live agent
//! advertises over ACP (`available_commands`), which the composer
//! completes and sends as the prompt for the agent to route. A name
//! both know belongs to the desktop, whose row carries the richer UI;
//! an agent-only name still completes, and the text goes to the agent
//! like any prompt.

use rhema_core::request::ThinkingEffort;
use rune::tok::{radius, space, type_};
use rune::{Color, El, Key, KeyEvent, Tx, col, row, text};
use rune_kit::Kit;

use crate::palette::Theme;
use crate::state::{App, Cmd, Notice, NoticeKind, Row, SettingsSection, TurnOutcome};

/// How the text after a command's name is interpreted, as the
/// terminal's table puts it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Argument {
    /// No argument; one present is an error.
    None,
    /// A free-form word the desktop resolves (`instance/model`).
    Optional,
    /// One of a fixed set of words; the popup completes them.
    Choice(&'static [Choice]),
    /// One reasoning-effort word per level the model advertises.
    Levels,
}

/// One word an [`Argument::Choice`] argument takes: the value the
/// command runs on and the line the popup shows beside it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Choice {
    /// The word as typed and run.
    pub name: &'static str,
    /// What the popup says about the word.
    pub description: &'static str,
}

/// The two states `/search` and `/decide` take, as the terminal words them.
const ON_OFF: &[Choice] = &[
    Choice {
        name: "on",
        description: "wire it for this profile",
    },
    Choice {
        name: "off",
        description: "leave it out; the providers stay stored",
    },
];

/// What `/thinking` says beside a level, as the terminal does.
fn thinking_description(effort: ThinkingEffort) -> &'static str {
    match effort {
        ThinkingEffort::Default => "the provider decides",
        ThinkingEffort::Minimal => "the least effort, the fastest answers",
        ThinkingEffort::Low => "less effort, faster answers, smaller problems",
        ThinkingEffort::Medium => "the default effort, adapted for most",
        ThinkingEffort::High => "the most effort, slower answers, bigger problems",
        ThinkingEffort::Max => "the most effort a model offers, slowest answers",
    }
}

/// One row of the desktop's command table. Deliberately not `Eq`: the
/// handler is a function pointer, and addresses compare by accident.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Spec {
    /// The name as typed, with the slash.
    name: &'static str,
    /// What it does, shown in the popup.
    description: &'static str,
    /// How the argument after the name is handled.
    argument: Argument,
    /// The implementation.
    handler: fn(&mut App, Option<&str>, &mut Tx),
}

/// Every desktop command, in popup order. Aliases are separate rows
/// sharing a handler (`/exit`, `/quit`; `/resume`, `/r`), as in the
/// terminal. `/system` is absent: the system prompt belongs to the
/// agent, and ACP carries no way to read it yet.
const COMMANDS: &[Spec] = &[
    Spec {
        name: "/model",
        description: "set the default model for new conversations",
        argument: Argument::Optional,
        handler: model,
    },
    Spec {
        name: "/switch",
        description: "switch model for this conversation only",
        argument: Argument::Optional,
        handler: switch,
    },
    Spec {
        name: "/thinking",
        description: "reasoning effort (type for suggestions)",
        argument: Argument::Levels,
        handler: thinking,
    },
    Spec {
        name: "/profile",
        description: "switch profile (work, personal)",
        argument: Argument::Optional,
        handler: profile,
    },
    Spec {
        name: "/sandbox",
        description: "where bash runs (an instance name)",
        argument: Argument::Optional,
        handler: sandbox,
    },
    Spec {
        name: "/search",
        description: "web search on or off",
        argument: Argument::Choice(ON_OFF),
        handler: search,
    },
    Spec {
        name: "/decide",
        description: "decision models on or off",
        argument: Argument::Choice(ON_OFF),
        handler: decide,
    },
    Spec {
        name: "/login",
        description: "add a provider, key, or server",
        argument: Argument::None,
        handler: login,
    },
    Spec {
        name: "/settings",
        description: "open settings",
        argument: Argument::None,
        handler: settings,
    },
    Spec {
        name: "/skills",
        description: "skills on and off (the Skills page)",
        argument: Argument::None,
        handler: skills,
    },
    Spec {
        name: "/subagents",
        description: "subagent limits and default model",
        argument: Argument::None,
        handler: subagents,
    },
    Spec {
        name: "/mcp",
        description: "this session's MCP servers (add, mute, remove)",
        argument: Argument::None,
        handler: mcp,
    },
    Spec {
        name: "/retry",
        description: "re-send the failed turn",
        argument: Argument::None,
        handler: retry,
    },
    Spec {
        name: "/clear",
        description: "fresh conversation",
        argument: Argument::None,
        handler: clear,
    },
    Spec {
        name: "/new",
        description: "fresh conversation",
        argument: Argument::None,
        handler: clear,
    },
    Spec {
        name: "/resume",
        description: "continue a saved session",
        argument: Argument::None,
        handler: resume,
    },
    Spec {
        name: "/r",
        description: "continue a saved session",
        argument: Argument::None,
        handler: resume,
    },
    Spec {
        name: "/update",
        description: "the desktop runs the rhema binary; `rhema update` installs a newer one",
        argument: Argument::None,
        handler: update,
    },
    Spec {
        name: "/exit",
        description: "quit",
        argument: Argument::None,
        handler: exit,
    },
    Spec {
        name: "/quit",
        description: "quit",
        argument: Argument::None,
        handler: exit,
    },
];

/// One completable row: what Enter runs, what it reads as, and where it
/// came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SlashRow {
    /// The text Enter submits and Tab completes to, slash included.
    pub completion: String,
    /// The display name, with the slash.
    pub name: String,
    /// What the row does or means.
    pub description: String,
    /// The argument hint, when the command takes one.
    pub input: Option<String>,
    /// Whether the agent advertises this one over ACP.
    pub agent: bool,
}

/// The outcome of parsing one chat input, as the terminal's `Parsed`.
#[derive(Debug, Clone)]
pub(crate) enum Parsed {
    /// Not a slash input, or a multi-line one: a prompt for the model.
    Prompt,
    /// A desktop-table command, with its argument when one was typed.
    Command(&'static Spec, Option<String>),
    /// A slash input that resolves to a command the agent advertises:
    /// the caller sends the text as the prompt and the agent routes it.
    #[allow(dead_code)]
    Agent(String),
    /// A slash input nothing knows; the caller declines it in-band.
    Unknown(String),
}

/// Splits a single-line slash input into the name and the argument.
fn split(input: &str) -> (&str, Option<&str>) {
    let body = &input[1..];
    match body.split_once(' ') {
        Some((name, argument)) => (name, Some(argument.trim())),
        None => (body, None),
    }
}

/// Whether an input is a single-line slash command candidate, the same
/// shape the terminal parses: one line, starting with `/`.
pub fn is_slash_input(input: &str) -> bool {
    input.starts_with('/') && !input.contains('\n')
}

/// Parses one chat input through the desktop table and the agent's
/// advertised names.
pub fn parse(s: &App, input: &str) -> Parsed {
    if !is_slash_input(input) {
        return Parsed::Prompt;
    }
    let (name, argument) = split(input);
    let argument = argument.map(|a| a.to_owned()).filter(|a| !a.is_empty());
    if let Some(spec) = COMMANDS.iter().find(|spec| &spec.name[1..] == name) {
        if spec.argument == Argument::None && argument.is_some() {
            return Parsed::Unknown(input.to_owned());
        }
        return Parsed::Command(spec, argument);
    }
    if agent_has(s, name) {
        return Parsed::Agent(input.to_owned());
    }
    Parsed::Unknown(input.to_owned())
}

/// Whether the live agent advertises one command name (no slash).
fn agent_has(s: &App, name: &str) -> bool {
    s.active.commands.iter().any(|command| command.name == name)
}

/// The popup's rows for an input: table rows and agent-advertised rows
/// whose name starts with the typed token, exact names first; past the
/// name, the fixed choices and the effort levels. At most nine rows,
/// the height the popup fits without scrolling.
pub fn candidates(s: &App, input: &str) -> Vec<SlashRow> {
    if !is_slash_input(input) {
        return Vec::new();
    }
    let mut rows = Vec::new();
    let (name, argument) = split(input);
    match argument {
        None => {
            let needle = format!("/{name}");
            let mut specs: Vec<&Spec> = COMMANDS
                .iter()
                .filter(|spec| spec.name.starts_with(needle.as_str()))
                .collect();
            specs.sort_by_key(|spec| spec.name != needle.as_str());
            rows.extend(specs.into_iter().map(spec_row));
            for command in &s.active.commands {
                let slashed = format!("/{}", command.name);
                if slashed.starts_with(needle.as_str())
                    && !COMMANDS.iter().any(|spec| spec.name == slashed)
                {
                    rows.push(SlashRow {
                        completion: format!("{slashed} "),
                        name: slashed,
                        description: command.description.clone(),
                        input: command.input.clone(),
                        agent: true,
                    });
                }
            }
            rows.sort_by_key(|row: &SlashRow| row.name != needle);
        }
        Some(typed) => {
            let Some(spec) = COMMANDS.iter().find(|spec| &spec.name[1..] == name) else {
                return Vec::new();
            };
            match spec.argument {
                Argument::Choice(choices) => {
                    rows.extend(
                        choices
                            .iter()
                            .filter(|choice| choice.name.starts_with(typed))
                            .map(|choice| SlashRow {
                                completion: format!("{} {}", spec.name, choice.name),
                                name: spec.name.to_owned(),
                                description: choice.description.to_owned(),
                                input: Some(choice.name.to_owned()),
                                agent: false,
                            }),
                    );
                }
                Argument::Levels => {
                    rows.extend(
                        crate::view::effort_levels(s)
                            .into_iter()
                            .filter(|level| level.as_str().starts_with(typed))
                            .map(|level| SlashRow {
                                completion: format!("{} {}", spec.name, level.as_str()),
                                name: spec.name.to_owned(),
                                description: thinking_description(level).to_owned(),
                                input: Some(level.as_str().to_owned()),
                                agent: false,
                            }),
                    );
                }
                // Free-form arguments carry no fixed rows; the hint in
                // the command row says what to type.
                Argument::None | Argument::Optional => {}
            }
        }
    }
    rows.truncate(9);
    rows
}

/// The table row for one spec. An argument command completes with the
/// space that opens its argument rows, as the terminal's Tab does.
fn spec_row(spec: &Spec) -> SlashRow {
    SlashRow {
        completion: match spec.argument {
            Argument::None => spec.name.to_owned(),
            _ => format!("{} ", spec.name),
        },
        name: spec.name.to_owned(),
        description: spec.description.to_owned(),
        input: match spec.argument {
            Argument::Levels => Some("minimal, low, medium, high, or max".to_owned()),
            Argument::Choice(_) => Some("on or off".to_owned()),
            _ => None,
        },
        agent: false,
    }
}

/// The completion of the row the popup highlights, when it has rows and
/// the user has not dismissed it. Enter runs this instead of the raw
/// input, exactly as the terminal's highlighted palette row does.
pub fn highlighted_completion(s: &App) -> Option<String> {
    if s.slash.dismissed {
        return None;
    }
    let rows = candidates(s, &s.composer.text);
    rows.get(s.slash.active.min(rows.len().saturating_sub(1)))
        .map(|row| row.completion.clone())
}

/// Runs a parsed slash input. `true` when this call consumed it: a
/// desktop row ran, or an unknown name was declined. `false` leaves the
/// input to the caller, which sends it to the agent (a routed command
/// or an ordinary prompt).
pub fn dispatch(s: &mut App, input: &str, tx: &mut Tx) -> bool {
    match parse(s, input) {
        Parsed::Command(spec, argument) => {
            (spec.handler)(s, argument.as_deref(), tx);
            true
        }
        Parsed::Unknown(name) => {
            s.notices.push(Notice {
                text: format!("unknown command {name}; type / for commands"),
                kind: NoticeKind::Info,
            });
            true
        }
        Parsed::Agent(_) | Parsed::Prompt => false,
    }
}

/// The popup's keys while the composer is focused: the list owns the
/// vertical arrows, Tab completes, Escape dismisses. Everything else
/// falls through to the text field.
pub fn key(s: &mut App, ev: &KeyEvent, _tx: &mut Tx) -> bool {
    let rows = candidates(s, &s.composer.text);
    if rows.is_empty() {
        return false;
    }
    match ev.key {
        Key::Up if !s.slash.dismissed => {
            s.slash.dismissed = false;
            s.slash.active = s.slash.active.saturating_sub(1).min(rows.len() - 1);
            true
        }
        Key::Down if !s.slash.dismissed => {
            s.slash.dismissed = false;
            s.slash.active = (s.slash.active + 1).min(rows.len() - 1);
            true
        }
        Key::Tab if !s.slash.dismissed => {
            complete(s, &rows[s.slash.active.min(rows.len() - 1)].completion);
            true
        }
        Key::Escape if !s.slash.dismissed => {
            s.slash.dismissed = true;
            true
        }
        _ => false,
    }
}

/// Replaces the composer's text with a completion, caret at the end.
fn complete(s: &mut App, completion: &str) {
    s.composer.replace_text(completion);
    s.composer.set_caret(completion.len());
    s.slash.active = 0;
    s.slash.dismissed = false;
}

/// A composer edit happened: the list restarts at its first row and an
/// Escape dismissal lapses, so typing re-opens it.
pub fn edited(s: &mut App) {
    s.slash.active = 0;
    s.slash.dismissed = false;
}

// --- Handlers ---
// Private on purpose, one per table row. Notices mirror the terminal's
// wording where the terminal guards the same command.

fn model(s: &mut App, argument: Option<&str>, _tx: &mut Tx) {
    match argument {
        None => crate::settings::open_section(s, SettingsSection::Models),
        Some(id) => {
            s.cmds.send(Cmd::SetModel(id.to_owned())).ok();
            s.cmds.send(Cmd::SetDefaultModel(id.to_owned())).ok();
        }
    }
}

fn switch(s: &mut App, argument: Option<&str>, _tx: &mut Tx) {
    match argument {
        None => crate::commands::switch_model(s),
        Some(id) => {
            s.cmds.send(Cmd::SetModel(id.to_owned())).ok();
        }
    }
}

fn thinking(s: &mut App, argument: Option<&str>, _tx: &mut Tx) {
    match argument {
        None => {
            s.picker.open = false;
            s.effort_picker = true;
        }
        Some(word) => match ThinkingEffort::parse(word) {
            Some(effort) => {
                s.cmds.send(Cmd::SetEffort(effort)).ok();
            }
            None => s.notices.push(Notice {
                text: format!("unknown effort {word:?}"),
                kind: NoticeKind::Info,
            }),
        },
    }
}

fn profile(s: &mut App, argument: Option<&str>, _tx: &mut Tx) {
    match argument {
        None => crate::settings::open_section(s, SettingsSection::Profiles),
        Some(name) => {
            s.cmds.send(Cmd::SelectProfile(name.to_owned())).ok();
        }
    }
}

fn sandbox(s: &mut App, argument: Option<&str>, _tx: &mut Tx) {
    match argument {
        None => crate::settings::open_section(s, SettingsSection::Sandbox),
        Some(name) => {
            s.cmds
                .send(Cmd::Capabilities(
                    crate::capabilities::Command::ActivateSandboxInstance {
                        name: name.to_owned(),
                    },
                ))
                .ok();
        }
    }
}

fn search(s: &mut App, argument: Option<&str>, _tx: &mut Tx) {
    capability(s, argument, SettingsSection::WebSearch, |enabled| {
        rhema_acp_client::capabilities::Command::SetWebsearchEnabled { enabled }
    });
}

fn decide(s: &mut App, argument: Option<&str>, _tx: &mut Tx) {
    capability(s, argument, SettingsSection::Decision, |enabled| {
        rhema_acp_client::capabilities::Command::SetDecisionEnabled { enabled }
    });
}

/// The on/off body `/search` and `/decide` share: a word switches the
/// capability, no word opens its settings page.
fn capability(
    s: &mut App,
    argument: Option<&str>,
    section: SettingsSection,
    command: fn(bool) -> crate::capabilities::Command,
) {
    match argument {
        Some("on") => {
            s.cmds.send(Cmd::Capabilities(command(true))).ok();
        }
        Some("off") => {
            s.cmds.send(Cmd::Capabilities(command(false))).ok();
        }
        Some(other) => s.notices.push(Notice {
            text: format!(
                "unknown state {other:?}; use /{} on or /{} off",
                section_slug(section),
                section_slug(section)
            ),
            kind: NoticeKind::Info,
        }),
        None => crate::settings::open_section(s, section),
    }
}

/// The settings sidebar slug of a section, for the on/off usage notice.
fn section_slug(section: SettingsSection) -> &'static str {
    match section {
        SettingsSection::WebSearch => "search",
        SettingsSection::Decision => "decide",
        _ => "settings",
    }
}

fn login(s: &mut App, _argument: Option<&str>, _tx: &mut Tx) {
    crate::settings::open_section(s, SettingsSection::Providers);
}

fn settings(s: &mut App, _argument: Option<&str>, _tx: &mut Tx) {
    crate::settings::open_section(s, SettingsSection::Providers);
}

fn skills(s: &mut App, _argument: Option<&str>, _tx: &mut Tx) {
    crate::settings::open_section(s, SettingsSection::Skills);
}

fn subagents(s: &mut App, _argument: Option<&str>, _tx: &mut Tx) {
    crate::settings::open_section(s, SettingsSection::Subagents);
}

fn mcp(s: &mut App, _argument: Option<&str>, _tx: &mut Tx) {
    crate::settings::open_section(s, SettingsSection::Mcp);
}

fn retry(s: &mut App, _argument: Option<&str>, _tx: &mut Tx) {
    if s.turn_pending() {
        s.notices.push(Notice {
            text: "a turn is running; /retry waits for it to finish".to_owned(),
            kind: NoticeKind::Info,
        });
        return;
    }
    if s.active.outcome != Some(TurnOutcome::Failed) {
        s.notices.push(Notice {
            text: "no failed turn to retry".to_owned(),
            kind: NoticeKind::Info,
        });
        return;
    }
    let prompt = s.active.rows.iter().rev().find_map(|row| match row {
        Row::User { text, .. } => Some(text.clone()),
        _ => None,
    });
    match prompt {
        Some(text) if !text.trim().is_empty() => crate::view::submit_text(s, text),
        _ => s.notices.push(Notice {
            text: "no failed turn to retry".to_owned(),
            kind: NoticeKind::Info,
        }),
    }
}

fn clear(s: &mut App, _argument: Option<&str>, _tx: &mut Tx) {
    crate::open_new_session(s, None);
}

fn resume(s: &mut App, _argument: Option<&str>, _tx: &mut Tx) {
    if !s.sidebar_open {
        s.sidebar_open = true;
        s.prefs.sidebar_open = Some(true);
        crate::save_ui_prefs(s);
    }
}

fn update(s: &mut App, _argument: Option<&str>, _tx: &mut Tx) {
    s.notices.push(Notice {
        text: "the desktop runs the rhema binary from your PATH; update it in a terminal with `rhema update`".to_owned(),
        kind: NoticeKind::Info,
    });
}

fn exit(s: &mut App, _argument: Option<&str>, tx: &mut Tx) {
    let _ = s;
    tx.quit();
}

/// Builds the completion popup above the composer, when the input has
/// rows to show and Escape has not dismissed it.
pub fn popup(s: &App, t: &Theme, _k: &Kit) -> Option<El> {
    if s.slash.dismissed {
        return None;
    }
    let rows = candidates(s, &s.composer.text);
    if rows.is_empty() {
        return None;
    }
    let active = s.slash.active.min(rows.len() - 1);
    let mut list = Vec::new();
    for (index, entry) in rows.iter().enumerate() {
        let selected = index == active;
        let completion = entry.completion.clone();
        let mut line = row()
            .key(format!("slash-row-{index}"))
            .role("button")
            .label(entry.name.clone())
            .w_full()
            .h(26.0)
            .px(space::S2)
            .gap(space::S2)
            .center_y()
            .radius(radius::SM)
            .fill(if selected {
                t.accent.alpha(0.12)
            } else {
                Color::TRANSPARENT
            })
            .hover(if selected {
                t.accent.alpha(0.16)
            } else {
                t.elevated
            })
            .on_hover(move |s: &mut App| s.slash.active = index)
            // A click completes and hands the caret back to the input,
            // exactly as Tab does.
            .on_press(move |s: &mut App, tx: &mut Tx| {
                complete(s, &completion);
                tx.focus("composer-input", false);
            })
            .child(
                text(entry.name.clone())
                    .font(type_::MONO_CAPTION.mono())
                    .color(if selected { t.accent_text } else { t.text }),
            )
            .child(
                text(entry.description.clone())
                    .font(type_::SECTION)
                    .color(t.text2)
                    .truncate()
                    .grow(1.0)
                    .min_w(0.0),
            );
        let tag = if entry.agent {
            "agent"
        } else {
            entry.input.as_deref().unwrap_or("")
        };
        if !tag.is_empty() {
            line = line.child(text(tag.to_owned()).font(type_::SECTION).color(t.text3));
        }
        list.push(line);
    }
    list.push(
        row()
            .key("slash-footer")
            .w_full()
            .h(22.0)
            .px(space::S2)
            .gap(space::S3)
            .center_y()
            .border_sides([1.0, 0.0, 0.0, 0.0], t.border)
            .child(text("Up/Down choose").font(type_::SECTION).color(t.text3))
            .child(text("Tab complete").font(type_::SECTION).color(t.text3))
            .child(text("Enter run").font(type_::SECTION).color(t.text3))
            .child(text("Esc dismiss").font(type_::SECTION).color(t.text3)),
    );
    Some(
        col()
            .key("slash-popup")
            .w_full()
            .fill(t.elevated)
            .border(1.0, t.border)
            .radius(radius::SM)
            .py(space::S1)
            .gap(2.0)
            .children(list),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::AgentCommand;

    /// A window with no backend, one session, and the commands an agent
    /// pass supplies. The config home is a throwaway path: nothing reads
    /// or writes it here.
    fn app(commands: &[(&str, &str)]) -> App {
        let (cmds, _cmds_rx) = std::sync::mpsc::channel();
        let (_events_tx, events) = std::sync::mpsc::channel();
        let cfg = rhema_acp_client::config::Cfg {
            home: rhema_acp_client::config::Home::under_home(std::path::Path::new(
                "/tmp/rhema-slash-test",
            )),
            doc: Default::default(),
            profile_name: String::new(),
            workspace: std::path::PathBuf::from("/tmp/rhema-slash-test"),
        };
        let mut s = crate::initial_state(
            cfg,
            Default::default(),
            cmds,
            events,
            crate::state::Waker::default(),
            None,
        );
        s.active.commands = commands
            .iter()
            .map(|(name, description)| AgentCommand {
                name: (*name).to_owned(),
                description: (*description).to_owned(),
                input: None,
            })
            .collect();
        s
    }

    fn names(rows: &[SlashRow]) -> Vec<&str> {
        rows.iter().map(|row| row.name.as_str()).collect()
    }

    #[test]
    fn prompts_prose_and_multiline_inputs_stay_prompts() {
        let s = app(&[]);
        assert!(matches!(parse(&s, "fix the parser tests"), Parsed::Prompt));
        assert!(matches!(
            parse(&s, "/etc/hosts says\nwhat?"),
            Parsed::Prompt
        ));
        assert!(!is_slash_input("/clear\nthen stop"));
        assert!(!is_slash_input("talk / model"));
    }

    #[test]
    fn table_rows_win_and_reject_arguments_they_do_not_take() {
        let s = app(&[]);
        let Parsed::Command(spec, argument) = parse(&s, "/clear") else {
            panic!("/clear parses to a row");
        };
        assert_eq!(spec.name, "/clear");
        assert_eq!(argument, None);
        let Parsed::Command(spec, argument) = parse(&s, "/model openai/gpt-5") else {
            panic!("/model parses to a row");
        };
        assert_eq!(spec.name, "/model");
        assert_eq!(argument.as_deref(), Some("openai/gpt-5"));
        assert!(matches!(parse(&s, "/clear now"), Parsed::Unknown(_)));
    }

    #[test]
    fn agent_advertised_names_route_and_unknown_names_decline() {
        let s = app(&[("review", "review the working tree")]);
        assert!(matches!(
            parse(&s, "/review the diff"),
            Parsed::Agent(text) if text == "/review the diff"
        ));
        assert!(matches!(parse(&s, "/nope"), Parsed::Unknown(_)));
    }

    #[test]
    fn prefixes_list_rows_exact_names_first() {
        let s = app(&[]);
        // `/r` prefixes three rows; the exact name leads, the rest keep
        // their table order.
        assert_eq!(names(&candidates(&s, "/r")), ["/r", "/retry", "/resume"]);
        assert_eq!(names(&candidates(&s, "/sw")), ["/switch"]);
        assert_eq!(names(&candidates(&s, "/qu")), ["/quit"]);
        assert!(candidates(&s, "fix it").is_empty());
    }

    #[test]
    fn agent_rows_join_the_list_and_desktop_rows_shadow_them() {
        // rhema acp advertises model and thinking; both have desktop
        // rows, so the list shows the desktop's once.
        let s = app(&[
            ("model", "Switch the model"),
            ("thinking", "Switch the effort"),
            ("review", "review"),
        ]);
        let rows = candidates(&s, "/m");
        assert_eq!(names(&rows), ["/model", "/mcp"]);
        assert!(!rows[0].agent);
        let rows = candidates(&s, "/re");
        assert_eq!(names(&rows), ["/retry", "/resume", "/review"]);
        assert!(!rows[0].agent && !rows[1].agent);
        assert!(rows[2].agent, "the agent's /review completes too");
        let rows = candidates(&s, "/review");
        assert_eq!(names(&rows), ["/review"]);
        assert!(rows[0].agent);
        // An agent row completes with the space that opens its text input.
        assert_eq!(rows[0].completion, "/review ");
    }

    #[test]
    fn choice_rows_follow_the_argument() {
        let s = app(&[]);
        assert_eq!(names(&candidates(&s, "/search ")), ["/search", "/search"]);
        assert_eq!(
            candidates(&s, "/search o").len(),
            2,
            "o prefixes on and off"
        );
        let rows = candidates(&s, "/search on");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].completion, "/search on");
        assert_eq!(rows[0].description, "wire it for this profile");
        assert!(candidates(&s, "/search later").is_empty());
    }

    #[test]
    fn level_rows_follow_the_argument() {
        let s = app(&[]);
        let rows = candidates(&s, "/thinking m");
        assert_eq!(
            rows.iter()
                .map(|row| row.input.as_deref())
                .collect::<Vec<_>>(),
            [Some("minimal"), Some("medium"), Some("max")]
        );
        assert_eq!(rows[0].completion, "/thinking minimal");
    }

    #[test]
    fn enter_runs_the_highlighted_row() {
        let mut s = app(&[]);
        s.composer.replace_text("/sw");
        assert_eq!(
            highlighted_completion(&s).as_deref(),
            Some("/switch "),
            "the argument command completes with its space"
        );
        s.composer.replace_text("/r");
        assert_eq!(highlighted_completion(&s).as_deref(), Some("/r"));
        // Escape dismisses the list; Enter falls back to the raw input.
        s.slash.dismissed = true;
        assert_eq!(highlighted_completion(&s), None);
    }

    #[test]
    fn keys_own_the_list_while_it_shows() {
        let mut s = app(&[]);
        s.composer.replace_text("/r");
        let event = |key: Key| KeyEvent {
            key,
            mods: Default::default(),
        };
        // Three rows: /r highlighted first, Down moves to /retry, and a
        // second Down stops at /resume, the last row.
        assert!(key(&mut s, &event(Key::Down), &mut Tx::default()));
        assert_eq!(highlighted_completion(&s).as_deref(), Some("/retry"));
        assert!(key(&mut s, &event(Key::Down), &mut Tx::default()));
        assert_eq!(
            highlighted_completion(&s).as_deref(),
            Some("/resume"),
            "clamped at the last row"
        );
        assert!(key(&mut s, &event(Key::Tab), &mut Tx::default()));
        assert_eq!(s.composer.text, "/resume");
        s.composer.replace_text("/r");
        assert!(key(&mut s, &event(Key::Escape), &mut Tx::default()));
        assert!(s.slash.dismissed);
        // A non-slash input leaves every key to the text field.
        s.composer.replace_text("hello");
        s.slash.dismissed = false;
        assert!(!key(&mut s, &event(Key::Tab), &mut Tx::default()));
    }

    #[test]
    fn dispatch_runs_locals_declines_unknown_and_routes_agents() {
        let mut s = app(&[("review", "review")]);
        let mut tx = Tx::default();
        // An unknown name is declined in-band, as the terminal does.
        assert!(dispatch(&mut s, "/nope", &mut tx));
        assert!(
            s.notices
                .last()
                .is_some_and(|notice| notice.text.contains("unknown command /nope"))
        );
        // An agent-only name is not ours: the caller sends the prompt.
        assert!(!dispatch(&mut s, "/review the diff", &mut tx));
        // A desktop row runs.
        assert!(dispatch(&mut s, "/resume", &mut tx));
        assert!(s.sidebar_open);
    }

    #[test]
    fn editing_restarts_the_list() {
        let mut s = app(&[]);
        s.composer.replace_text("/sw");
        s.slash.active = 0;
        s.slash.dismissed = true;
        edited(&mut s);
        assert!(!s.slash.dismissed);
    }

    #[test]
    fn retry_rewords_the_terminal_guards() {
        use crate::state::TurnOutcome;
        let mut s = app(&[]);
        let mut tx = Tx::default();
        // No failed turn: the terminal's notice, in a desktop notice.
        dispatch(&mut s, "/retry", &mut tx);
        assert!(
            s.notices
                .last()
                .is_some_and(|notice| notice.text.contains("no failed turn"))
        );
        // A failed turn re-sends its prompt through the composer path.
        s.active.outcome = Some(TurnOutcome::Failed);
        s.active.rows.push(crate::state::Row::User {
            text: "run the parser tests".to_owned(),
            images: Vec::new(),
            files: Vec::new(),
        });
        dispatch(&mut s, "/retry", &mut tx);
        assert!(matches!(
            s.active.rows.last(),
            Some(crate::state::Row::User { text, .. }) if text == "run the parser tests"
        ));
    }
}
