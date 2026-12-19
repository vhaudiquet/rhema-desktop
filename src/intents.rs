//! Bash commands as UI sentences: the intent system rhema-code's
//! transcript uses, reading a command's effects and naming the icon
//! that fits them. `cat README.md` reads as "Read file README.md"
//! under a document glyph; `rm -rf build/` reads as "Removed build/
//! (recursive, force)" under a trash glyph.

use bash_intent_filter::{
    analyze, DirIntent, EnvIntent, FileIntent, GitIntent, IntentKind, NetworkIntent, ProcessIntent,
};
use rune::Icon;

use crate::icons;

/// The sentence and icon for a bash command's effects. `None` when the
/// command line does not parse; the caller falls back to the raw
/// command. The count covers the effects past the first, so a
/// two-effect line can say so. `true` when any effect runs under
/// `sudo`, `doas`, or `su`, the elevated call rhema-code marks.
pub fn summary(command: &str) -> Option<(&'static Icon, String, usize, bool)> {
    let report = analyze(command).ok()?;
    let first = report.intents.first()?;
    // A command with no modeled effect ("Ran cargo test") would only
    // repeat the command line beneath it, so it falls back.
    if let IntentKind::Unknown(_) = first.kind {
        return None;
    }
    let icon = icon_for(first.kind.clone());
    let more = report.intents.len() - 1;
    let elevated = report.intents.iter().any(|intent| intent.elevated);
    Some((icon, first.describe(), more, elevated))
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
            GitIntent::Status { .. } | GitIntent::Log | GitIntent::Diff { .. } => {
                &icons::GIT_BRANCH
            }
            _ => &icons::GIT_BRANCH,
        },
        _ => &icons::SQUARE_TERMINAL,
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
    fn an_unmodeled_command_falls_back_to_the_raw_form() {
        assert!(summary("cargo test -p parser").is_none());
    }

    #[test]
    fn a_broken_command_falls_back() {
        assert!(summary("if (( ").is_none() || summary("'unclosed").is_none());
    }
}
