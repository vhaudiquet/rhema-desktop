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
            })
            .collect(),
    )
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

/// A native tool call rendered in the transcript's work-log style.
/// `zoom` reads as a zoom into older messages, with its range as the
/// detail instead of the raw JSON arguments.
pub fn native_summary(name: &str, args: &str) -> Option<(&'static Icon, String)> {
    if name != "zoom" {
        return None;
    }
    let parsed: serde_json::Value = serde_json::from_str(args).unwrap_or(serde_json::Value::Null);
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
    fn a_zoom_call_reads_as_a_message_range() {
        let (icon, label) = native_summary("zoom", r#"{"id": 3}"#).expect("native call");
        assert!(std::ptr::eq(icon, &icons::ZOOM_IN));
        assert_eq!(label, "Zoomed · message 3");

        let (_, label) =
            native_summary("zoom", r#"{"id": 3, "n": 2, "at": 4096}"#).expect("native call");
        assert_eq!(label, "Zoomed · messages 3–4 (2) · at 4096");

        let (_, label) = native_summary("zoom", "{}").expect("native call");
        assert_eq!(label, "Zoomed");
        assert!(native_summary("subagent", "{}").is_none());
    }
}
