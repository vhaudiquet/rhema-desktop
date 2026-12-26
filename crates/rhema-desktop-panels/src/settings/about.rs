//! About pane: the agent binary command and version probe.

use super::*;

// --- About ---------------------------------------------------------------

/// The agent binary the ACP worker spawns; overridable for tests and
/// alternative installs.
pub(super) fn rhema_command() -> String {
    std::env::var("RHEMA_DESKTOP_ACP_COMMAND").unwrap_or_else(|_| "rhema".to_owned())
}

/// The version `rhema --version` prints, or `None` while the background
/// probe has not answered yet. The probe runs once in its own thread and
/// wakes the window when it finishes.
pub(super) fn rhema_version(waker: &crate::state::Waker) -> Option<Option<String>> {
    static VERSION: std::sync::OnceLock<std::sync::Mutex<Option<Option<String>>>> =
        std::sync::OnceLock::new();
    static STARTED: std::sync::Once = std::sync::Once::new();
    let slot = VERSION.get_or_init(|| std::sync::Mutex::new(None));
    STARTED.call_once(|| {
        let waker = waker.clone();
        std::thread::spawn(move || {
            let version = probe_rhema_version();
            *slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(version);
            crate::state::wake(&waker);
        });
    });
    slot.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// Runs `rhema --version` and extracts the bare version number.
pub(super) fn probe_rhema_version() -> Option<String> {
    let output = std::process::Command::new(rhema_command())
        .arg("--version")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_rhema_version(&stdout).or_else(|| {
        let stderr = String::from_utf8_lossy(&output.stderr);
        parse_rhema_version(&stderr)
    })
}

/// Turns a `rhema --version` line such as `rhema v0.6.5+1f959524` into
/// the bare version number.
pub(super) fn parse_rhema_version(output: &str) -> Option<String> {
    let line = output
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())?;
    let rest = match line.strip_prefix("rhema") {
        Some(after) if after.is_empty() || after.starts_with(char::is_whitespace) => after.trim(),
        _ => line,
    };
    let version = rest.strip_prefix('v').unwrap_or(rest).trim();
    (!version.is_empty()).then(|| version.to_owned())
}

pub(super) fn about_pane(s: &App, t: &Theme) -> El {
    let brand = col()
        .key("about-brand")
        .w_full()
        .padding(16.0)
        .gap(space::S3)
        .radius(radius::LG)
        .fill(t.surface)
        .border(1.0, t.border)
        .child(
            row()
                .w_full()
                .gap(space::S3)
                .center_y()
                .child(el().size(44.0, 44.0).shrink().pixels(&crate::view::logo()))
                .child(
                    col()
                        .gap(2.0)
                        .child(text("Rhema Desktop").font(CARD_TITLE).color(t.text))
                        .child(
                            text(format!(
                                "v{} \u{b7} {} \u{b7} the Rune UI framework",
                                env!("CARGO_PKG_VERSION"),
                                match rhema_version(&s.waker) {
                                    Some(Some(version)) => format!("rhema {version}"),
                                    Some(None) => "rhema unavailable".to_owned(),
                                    None => "checking the rhema version".to_owned(),
                                }
                            ))
                            .font(crate::view::mono_ui())
                            .color(t.text3),
                        ),
                ),
        );
    let description = col()
        .key("about-description")
        .w_full()
        .padding(16.0)
        .gap(4.0)
        .radius(radius::LG)
        .fill(t.surface)
        .border(1.0, t.border)
        .child(
            text("The same sessions, config, and secret store as rhema-code: a conversation saved here resumes in the terminal and the other way around.")
                .font(type_::BODY)
                .color(t.text2)
                .wrap(),
        );
    col().key("about-pane").w_full().h_full().min_h(0.0).child(
        scroll_body()
            .pt(space::S6)
            .child(section(t, "About", vec![brand, description])),
    )
}
