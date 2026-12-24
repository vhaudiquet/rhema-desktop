//! Bash commands as UI sentences: the intent system rhema-code's
//! transcript uses, reading a command's effects and naming the icon
//! that fits them. `cat README.md` reads as "Read file README.md"
//! under a document glyph; `rm -rf build/` reads as "Removed build/
//! (recursive, force)" under a trash glyph.

use std::sync::OnceLock;

use bash_intent_filter::{
    CustomIntent, DirIntent, EnvIntent, FileIntent, FlagSpec, GitIntent, IntentKind, NetworkIntent,
    ProcessIntent, ProgramCall, Registry, Span, Target, Word, analyze_with, parse_args,
};
use rune::Icon;

use crate::icons;

/// One modeled effect of a bash command: its icon, sentence, and
/// whether it runs under `sudo`, `doas`, or `su`.
#[derive(Debug, Clone)]
pub struct Interpretation {
    pub icon: &'static Icon,
    pub label: String,
    pub elevated: bool,
    /// The image file a `see` call viewed, when its argument names one.
    pub image: Option<String>,
}

/// Every modeled effect of a bash command, in command order. `None`
/// when the command line does not parse or names no modeled effect;
/// the caller falls back to the raw command.
pub fn interpretations(command: &str) -> Option<Vec<Interpretation>> {
    let report = analyze_with(command, registry()).ok()?;
    let first = report.intents.first()?;
    // A command with no modeled effect ("Ran cargo test") would only
    // repeat the command line beneath it, so it falls back.
    if let IntentKind::Unknown(_) = first.kind {
        return None;
    }
    Some(
        report
            .intents
            .iter()
            .map(|intent| Interpretation {
                icon: icon_for(intent.kind.clone()),
                label: label_for(intent),
                elevated: intent.elevated,
                image: seen_image(&intent.kind),
            })
            .collect(),
    )
}

/// The image path one `see` intent names: a literal argument that the
/// parser can resolve. Stdin (`see < file`) and paths carrying globs or
/// expansions have no fixed file to display.
fn seen_image(kind: &IntentKind) -> Option<String> {
    let IntentKind::Custom(intent) = kind else {
        return None;
    };
    if intent.action != "see" {
        return None;
    }
    let target = intent.targets.first()?;
    let path = target.text.trim();
    (!path.is_empty() && !target.glob && !target.dynamic).then(|| path.to_owned())
}

/// The image files a `see` call showed the model. Marker lines in the
/// call's output name every staged file with the path the shell
/// expanded; a successful call with no marker falls back to the literal
/// paths in its command line.
pub fn shown_images(command: &str, output: &str, succeeded: bool) -> Vec<String> {
    let staged: Vec<String> = output.lines().filter_map(staged_image).collect();
    if !staged.is_empty() {
        return unique(staged);
    }
    if !succeeded {
        return Vec::new();
    }
    let images = interpretations(command)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|interpretation| interpretation.image)
        .collect();
    unique(images)
}

/// Drops repeated paths while keeping the order they were first shown.
fn unique(paths: Vec<String>) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    paths
        .into_iter()
        .filter(|path| seen.insert(path.clone()))
        .collect()
}

/// The path a `see` staging marker names, ignoring the stdin form whose
/// marker carries a byte count instead.
fn staged_image(line: &str) -> Option<String> {
    let path = line
        .trim()
        .strip_prefix("[image staged for viewing: ")?
        .strip_suffix(']')?
        .trim();
    if path.is_empty() {
        return None;
    }
    if let Some(bytes) = path.strip_suffix(" bytes")
        && !bytes.is_empty()
        && bytes.chars().all(|ch| ch.is_ascii_digit())
    {
        return None;
    }
    Some(path.to_owned())
}

/// The first sentence and icon for a bash command's effects. The count
/// covers the effects past the first, so a two-effect line can say so.
/// `true` when any effect runs under `sudo`, `doas`, or `su`, the
/// elevated call rhema-code marks.
#[cfg(test)]
pub fn summary(command: &str) -> Option<(&'static Icon, String, usize, bool)> {
    let all = interpretations(command)?;
    let first = all.first()?;
    let more = all.len() - 1;
    let elevated = all.iter().any(|intent| intent.elevated);
    Some((first.icon, first.label.clone(), more, elevated))
}

/// The sentence for one intent. Commit messages keep only their first
/// non-empty line, so a subject followed by body paragraphs does not
/// turn the tool row into a wall of text.
fn label_for(intent: &bash_intent_filter::Intent) -> String {
    let IntentKind::Git(GitIntent::Commit {
        message: Some(message),
        amend,
        all,
    }) = &intent.kind
    else {
        return intent.describe();
    };
    let Some(subject) = message
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .and_then(|line| line.split(" / ").next())
        .map(str::trim)
        .filter(|line| !line.is_empty())
    else {
        return intent.describe();
    };
    let base = if *amend {
        "Amended last commit"
    } else if *all {
        "Committed all changes"
    } else {
        "Committed changes"
    };
    format!("{base}: {subject}")
}

/// The icon for one intent's kind.
fn icon_for(kind: IntentKind) -> &'static Icon {
    match kind {
        IntentKind::File(intent) => match intent {
            FileIntent::Read { .. } => &icons::FILE_TEXT,
            FileIntent::Write { .. } | FileIntent::Append { .. } => &icons::FILE_PLUS,
            FileIntent::Edit { .. } => &icons::FILE_PEN,
            FileIntent::Extract { .. } => &icons::FOLDER_OPEN,
            FileIntent::Remove { .. } => &icons::TRASH_2,
            FileIntent::Copy { .. } | FileIntent::Link { .. } => &icons::COPY,
            FileIntent::Move { .. } | FileIntent::SetMode { .. } => &icons::FILE_PEN,
            _ => &icons::FILE_PEN,
        },
        IntentKind::Dir(intent) => match intent {
            DirIntent::Create { .. } => &icons::FOLDER_PLUS,
            DirIntent::Remove { .. } => &icons::TRASH_2,
            DirIntent::ChangeInto { .. } => &icons::FOLDER_OPEN,
            DirIntent::ListFiles { .. } => &icons::FOLDER_SEARCH,
            _ => &icons::FOLDER_OPEN,
        },
        IntentKind::Process(intent) => match intent {
            ProcessIntent::Signal { .. } => &icons::CIRCLE_X,
            _ => &icons::PLAY,
        },
        IntentKind::Network(intent) => match intent {
            NetworkIntent::Download { .. } => &icons::DOWNLOAD,
            NetworkIntent::Browse { .. } => &icons::GLOBE,
            NetworkIntent::Upload { .. } => &icons::UPLOAD,
            _ => &icons::GLOBE,
        },
        IntentKind::Env(intent) => match intent {
            EnvIntent::Set { .. } | EnvIntent::Unset { .. } => &icons::VARIABLE,
            _ => &icons::VARIABLE,
        },
        IntentKind::Code(_) => &icons::CODE,
        IntentKind::Search(_) => &icons::TEXT_SEARCH,
        IntentKind::Git(intent) => match intent {
            GitIntent::Commit { .. } | GitIntent::Stage { .. } | GitIntent::StageAll => {
                &icons::GIT_BRANCH
            }
            GitIntent::Status | GitIntent::Log | GitIntent::Diff { .. } => &icons::GIT_BRANCH,
            _ => &icons::GIT_BRANCH,
        },
        IntentKind::Custom(intent) => match intent.action.as_str() {
            "search" => &icons::SEARCH,
            "see" | "see_stdin" => &icons::EYE,
            _ => &icons::SQUARE_TERMINAL,
        },
        _ => &icons::SQUARE_TERMINAL,
    }
}

/// The filter registry for Rhema's shell macros. `search` and `see`
/// are shell functions, so the built-in rules cannot know them.
fn registry() -> &'static Registry {
    static REGISTRY: OnceLock<Registry> = OnceLock::new();
    REGISTRY.get_or_init(|| {
        let mut registry = Registry::new();
        registry.register("search", search_intents);
        registry.register("see", see_intents);
        registry
    })
}

/// One custom intent with its action name, sentence, and targets.
fn custom(action: &str, text: String, targets: Vec<Target>) -> IntentKind {
    IntentKind::Custom(CustomIntent::new(action, text).with_targets(targets))
}

/// The `search` macro: `search [-n N] [--news] QUERY...`.
fn search_intents(call: &ProgramCall<'_>) -> Vec<IntentKind> {
    let args = parse_args(
        call.args,
        FlagSpec {
            short_values: &['n'],
            ..FlagSpec::default()
        },
    );
    if args.operands.is_empty() {
        return Vec::new();
    }
    let query = joined_target(&args.operands);
    let text = format!("Searched the web for {}", query.text);
    vec![custom("search", text, vec![query])]
}

/// The `see` macro: image paths to view, or stdin when called without
/// one.
fn see_intents(call: &ProgramCall<'_>) -> Vec<IntentKind> {
    if call.args.is_empty() {
        return vec![custom(
            "see_stdin",
            "Viewed image from stdin".to_owned(),
            Vec::new(),
        )];
    }
    call.args
        .iter()
        .map(|word| {
            custom(
                "see",
                format!("Viewed image {}", word.text),
                vec![word.as_target()],
            )
        })
        .collect()
}

/// Joins shell words into one target, keeping the outer span and whether
/// any word is a glob or a runtime expansion.
fn joined_target(words: &[Word]) -> Target {
    let first = &words[0];
    let span = words
        .iter()
        .fold(first.span, |span, word| Span::join(span, word.span));
    Target::new(
        words
            .iter()
            .map(|word| word.text.as_str())
            .collect::<Vec<_>>()
            .join(" "),
        span,
        words.iter().any(|word| word.glob),
        words.iter().any(|word| word.dynamic),
    )
}

/// The label a started subagent call shows, shared by the transcript row
/// and the live activity row above the prompt bar.
pub fn subagent_label(id: &str) -> String {
    format!("Started subagent {id}")
}

/// The job id a background `subagent` start result names: the tool
/// answers `started a subagent as job-3 in the background...`.
fn subagent_job_id(output: &str) -> Option<&str> {
    let rest = output.strip_prefix("started a subagent as ")?;
    rest.split_whitespace().next()
}

/// A native tool call rendered in the transcript's work-log style.
/// `zoom` reads as a zoom into older messages, with its range as the
/// detail instead of the raw JSON arguments. `subagent` reads as the
/// delegation it performs, with the job id a start result names.
pub fn native_summary(name: &str, args: &str, output: &str) -> Option<(&'static Icon, String)> {
    let parsed: serde_json::Value = serde_json::from_str(args).unwrap_or(serde_json::Value::Null);
    match name {
        "zoom" => {
            let number_arg = |key: &str| parsed.get(key).and_then(serde_json::Value::as_u64);
            let mut label = "Zoomed".to_owned();
            if let Some(id) = number_arg("id") {
                let n = number_arg("n").unwrap_or(1).max(1);
                label.push_str(" · ");
                if n == 1 {
                    label.push_str(&format!("message {id}"));
                } else {
                    label.push_str(&format!("messages {id}–{} ({n})", id.saturating_add(n - 1)));
                }
                if let Some(at) = number_arg("at")
                    && at > 0
                {
                    label.push_str(&format!(" · at {at}"));
                }
            }
            Some((&icons::ZOOM_IN, label))
        }
        "subagent" => {
            let id_arg = parsed.get("id").and_then(serde_json::Value::as_str);
            let prompt = parsed.get("prompt").and_then(serde_json::Value::as_str);
            let label = match (id_arg, prompt) {
                (Some(id), Some(_)) => format!("Sent follow-up to subagent {id}"),
                (Some(id), None) => format!("Fetched subagent report {id}"),
                (None, Some(_)) => match subagent_job_id(output) {
                    Some(id) => subagent_label(id),
                    None => "Started subagent".to_owned(),
                },
                (None, None) => "Subagent".to_owned(),
            };
            Some((&icons::BETA, label))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_read_reads_as_a_read() {
        let (icon, label, more, _) = summary("cat README.md").expect("parses");
        assert!(std::ptr::eq(icon, &icons::FILE_TEXT));
        assert_eq!(label, "Read file README.md");
        assert_eq!(more, 0);
    }

    #[test]
    fn a_remove_reads_as_a_remove() {
        let (_, label, _, _) = summary("rm -rf build/").expect("parses");
        assert_eq!(label, "Removed build/ (recursive, force)");
    }

    #[test]
    fn a_sequence_counts_its_effects() {
        let (_, _, more, _) =
            summary("printf 'ahoy' > hello.txt && git add hello.txt").expect("parses");
        assert_eq!(more, 1);
    }

    #[test]
    fn a_sequence_keeps_every_interpretation() {
        let all =
            interpretations("printf 'ahoy' > hello.txt && git add hello.txt").expect("parses");
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].label, "Write file hello.txt");
        assert!(std::ptr::eq(all[0].icon, &icons::FILE_PLUS));
        assert!(std::ptr::eq(all[1].icon, &icons::GIT_BRANCH));
    }

    #[test]
    fn a_commit_shows_only_its_short_message() {
        let all = interpretations(
            "git commit -m 'Show every shell command interpretation as its own line' -m 'Render all modeled effects of a bash command as separate rows.'",
        )
        .expect("parses");
        assert_eq!(
            all[0].label,
            "Committed changes: Show every shell command interpretation as its own line"
        );
    }

    #[test]
    fn a_multiline_commit_shows_only_its_subject() {
        let all =
            interpretations("git commit -m 'Short subject\n\nLong body line'").expect("parses");
        assert_eq!(all[0].label, "Committed changes: Short subject");
    }

    #[test]
    fn an_unmodeled_command_falls_back_to_the_raw_form() {
        assert!(summary("cargo test -p parser").is_none());
    }

    #[test]
    fn a_negated_redirected_command_parses() {
        assert!(summary("! ls 2>/dev/null").is_some());
        assert!(summary("! ls 2>/dev/null | head").is_some());
    }

    #[test]
    fn a_broken_command_falls_back() {
        assert!(summary("if (( ").is_none() || summary("'unclosed").is_none());
    }

    #[test]
    fn a_search_macro_reads_as_a_web_search() {
        let (icon, label, more, _) =
            summary("search -n 5 --news 'rust 1.90 release'").expect("parses");
        assert!(std::ptr::eq(icon, &icons::SEARCH));
        assert_eq!(label, "Searched the web for rust 1.90 release");
        assert_eq!(more, 0);

        let (icon, label, more, _) =
            summary(r#"search -n 5 '"Globe" "MacBook"' 2>/dev/null | head -n 80 || true"#)
                .expect("parses");
        assert!(std::ptr::eq(icon, &icons::SEARCH));
        assert_eq!(label, r#"Searched the web for "Globe" "MacBook""#);
        assert_eq!(more, 0);
    }

    #[test]
    fn a_see_macro_reads_as_an_image_view() {
        let (icon, label, more, _) = summary("see screenshot.png").expect("parses");
        assert!(std::ptr::eq(icon, &icons::EYE));
        assert_eq!(label, "Viewed image screenshot.png");
        assert_eq!(more, 0);

        let (icon, label, more, _) = summary("see").expect("parses");
        assert!(std::ptr::eq(icon, &icons::EYE));
        assert_eq!(label, "Viewed image from stdin");
        assert_eq!(more, 0);

        let (icon, label, more, _) = summary("see a.png b.png").expect("parses");
        assert!(std::ptr::eq(icon, &icons::EYE));
        assert_eq!(label, "Viewed image a.png");
        assert_eq!(more, 1);
    }

    #[test]
    fn a_see_call_keeps_the_image_path() {
        let all = interpretations("see screenshot.png").expect("parses");
        assert_eq!(all[0].image.as_deref(), Some("screenshot.png"));

        let all = interpretations("see 'a shot.png' b.png").expect("parses");
        assert_eq!(all[0].image.as_deref(), Some("a shot.png"));
        assert_eq!(all[1].image.as_deref(), Some("b.png"));

        let all = interpretations("see").expect("parses");
        assert_eq!(all[0].image, None);

        let all = interpretations("see $SHOT").expect("parses");
        assert_eq!(all[0].image, None);

        let all = interpretations("see *.png").expect("parses");
        assert_eq!(all[0].image, None);
    }

    #[test]
    fn shown_images_read_staged_markers_before_the_command_line() {
        let output = "exit code 0\n--- stdout ---\n[image staged for viewing: /tmp/a.png]\n[image staged for viewing: 512 bytes]\n--- stderr ---\n";
        assert_eq!(
            shown_images(r#"see "$SHOT""#, output, true),
            vec!["/tmp/a.png".to_owned()]
        );

        // A failed call with no marker staged nothing.
        assert!(shown_images("see missing.png", "exit code 2\n--- stdout ---\n", false).is_empty());

        // A success with no marker still shows its literal arguments.
        assert_eq!(
            shown_images("see a.png a.png", "", true),
            vec!["a.png".to_owned()]
        );
        assert_eq!(
            shown_images("see a.png 2>/dev/null && true", "", true),
            vec!["a.png".to_owned()]
        );
        assert!(shown_images("see", "", true).is_empty());
    }

    #[test]
    fn a_zoom_call_reads_as_a_message_range() {
        let (icon, label) = native_summary("zoom", r#"{"id": 3}"#, "").expect("native call");
        assert!(std::ptr::eq(icon, &icons::ZOOM_IN));
        assert_eq!(label, "Zoomed · message 3");

        let (_, label) =
            native_summary("zoom", r#"{"id": 3, "n": 2, "at": 4096}"#, "").expect("native call");
        assert_eq!(label, "Zoomed · messages 3–4 (2) · at 4096");

        let (_, label) = native_summary("zoom", "{}", "").expect("native call");
        assert_eq!(label, "Zoomed");
        assert!(native_summary("bash", "{}", "").is_none());
    }

    #[test]
    fn a_subagent_call_reads_as_delegation() {
        let (icon, label) = native_summary(
            "subagent",
            r#"{"prompt": "review the parser"}"#,
            "started a subagent as job-1 in the background. When its report is announced, fetch it.",
        )
        .expect("native call");
        assert!(std::ptr::eq(icon, &icons::BETA));
        assert_eq!(label, "Started subagent job-1");

        let (_, label) = native_summary("subagent", r#"{"prompt": "review the parser"}"#, "")
            .expect("native call");
        assert_eq!(label, "Started subagent");

        let (_, label) = native_summary("subagent", r#"{"id": "job-2"}"#, "").expect("native call");
        assert_eq!(label, "Fetched subagent report job-2");

        let (_, label) =
            native_summary("subagent", r#"{"id": "job-2", "prompt": "try again"}"#, "")
                .expect("native call");
        assert_eq!(label, "Sent follow-up to subagent job-2");

        let (_, label) = native_summary("subagent", "{}", "").expect("native call");
        assert_eq!(label, "Subagent");
    }
}
