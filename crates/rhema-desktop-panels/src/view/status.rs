//! Status bar, effort picker, provider and model indicators, and telemetry formatting.

use super::*;

// --- Status bar ----------------------------------------------------------

/// The full-width bar under the window. The sidebar section shows the
/// current profile; the main section shows the live agent state on the left
/// and the model, thinking effort, and session telemetry on the right.
pub(crate) fn status_bar(s: &App, t: &Theme) -> El {
    let mut right = row()
        .key("status-right")
        .h_full()
        .shrink_by(10.0)
        .min_w(0.0)
        .gap(space::S1)
        .center_y()
        .child(status_model(s, t))
        .children(status_effort(s, t));
    if s.backend.is_some() {
        if let Some(context) = status_context(s, t) {
            right = right.child(context);
        }
        right = right.child(status_cost(s, t));
        if let Some(allowance) = status_allowance(s, t) {
            right = right.child(allowance);
        }
    }

    let left = row()
        .key("status-left")
        .h_full()
        .shrink_by(100.0)
        .min_w(0.0)
        .gap(space::S1)
        .center_y()
        .children(status_state(s, t));

    let main = row()
        .key("status-main")
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .px(space::S3)
        .gap(space::S2)
        .center_y()
        .child(left)
        .child(spacer())
        .child(right);

    let mut bar = row()
        .key("status-bar")
        .w_full()
        .h(STATUS_H)
        .fill(t.surface)
        .border_sides([HAIR, 0.0, 0.0, 0.0], t.border);
    if s.sidebar_open {
        bar = bar.child(
            row()
                .key("status-sidebar")
                .w(SIDEBAR_W)
                .h_full()
                .px(space::S3)
                .center_y()
                .border_sides([0.0, HAIR, 0.0, 0.0], t.border)
                .child(status_profile(s, t)),
        );
    }
    bar.child(main)
}

/// One status bar item: full bar height, a click target that highlights on
/// hover when the caller gives it a press handler.
pub(crate) fn status_item(key: &'static str) -> El {
    row().key(key).h_full().px(space::S2).gap(6.0).center_y()
}

pub(crate) fn capitalize_first(value: &str) -> String {
    let mut chars = value.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// The current profile, shown in the sidebar section of the status bar.
pub(crate) fn status_profile(s: &App, t: &Theme) -> El {
    let name = s.active_profile_name();
    let label = capitalize_first(if name.is_empty() { "local" } else { name });
    status_item("status-profile")
        .role("button")
        .label("Profile settings".to_owned())
        .help(format!("Profile: {label}"))
        .max_w(SIDEBAR_W)
        .shrink_by(2.0)
        .radius(radius::SM)
        .hover(t.elevated)
        .press(t.border)
        .on_press(|s: &mut App| {
            s.settings_open = true;
            s.settings.section = SettingsSection::Profiles;
        })
        .child(
            text(label)
                .font(mono_ui())
                .color(t.text2)
                .min_w(0.0)
                .truncate(),
        )
}

/// The model picker item: provider mark, model name, and a chevron.
/// Clicking it opens the catalog popover above the bar.
pub(crate) fn status_model(s: &App, t: &Theme) -> El {
    let connected = s.backend.is_some();
    let has_model = s
        .backend
        .as_ref()
        .and_then(|backend| backend.model.as_deref())
        .is_some_and(|model| !model.is_empty());
    let qualified = s.model_qualified().unwrap_or_else(|| "no model".to_owned());
    status_item("status-model")
        .role("button")
        .label("Switch model".to_owned())
        .help(format!("Model: {qualified}"))
        .shrink()
        .min_w(0.0)
        .radius(radius::SM)
        .hover(t.elevated)
        .press(t.border)
        .on_press(|s: &mut App| {
            s.effort_picker = false;
            if s.backend.is_some() {
                if s.picker.open {
                    s.picker.open = false;
                } else {
                    s.picker.open_favorites();
                    if matches!(s.catalog, CatalogState::Idle | CatalogState::Failed(_)) {
                        s.catalog = CatalogState::Fetching;
                    }
                    // Refresh every open so a catalog that came up empty
                    // (or a provider added since) heals without a restart.
                    // Cache-ready rows stay visible until the reply lands.
                    if s.cmds.send(crate::state::Cmd::FetchCatalog).is_err()
                        && matches!(s.catalog, CatalogState::Fetching)
                    {
                        s.catalog =
                            CatalogState::Failed("The agent connection is closed.".to_owned());
                    }
                }
            } else {
                s.settings_open = true;
                s.settings.section = SettingsSection::Providers;
            }
        })
        .child(icon(active_provider_icon(s), 13.0).color(if connected { t.text2 } else { t.error }))
        .child(
            text(status_model_label(s))
                .font(mono_ui())
                .color(if has_model { t.text2 } else { t.error })
                .min_w(0.0)
                .truncate(),
        )
        .child(icon(&icons::CHEVRON_DOWN, 11.0).color(if connected { t.text3 } else { t.error }))
}

/// The thinking effort, shown only when the level changes the request.
pub(crate) fn status_effort(s: &App, t: &Theme) -> Option<El> {
    let word = effort_word(s.thinking)?;
    let open = s.effort_picker;
    Some(
        status_item("status-effort")
            .role("button")
            .label("Switch thinking effort".to_owned())
            .help(format!("Thinking effort: {word}"))
            .shrink()
            .min_w(0.0)
            .radius(radius::SM)
            .hover(t.elevated)
            .press(t.border)
            .on_press(move |s: &mut App| {
                s.picker.open = false;
                s.effort_picker = !open;
            })
            .child(icon(&icons::LIGHTBULB, 13.0).color(t.text3))
            .child(text(word).font(mono_ui()).color(t.text3))
            .child(icon(&icons::CHEVRON_DOWN, 11.0).color(t.text3)),
    )
}

/// The named thinking levels the active model offers, in scale order.
/// Older brokers omit the list; offer every named level then.
pub(crate) fn effort_levels(s: &App) -> Vec<rhema_core::request::ThinkingEffort> {
    use rhema_core::request::ThinkingEffort as E;
    s.backend
        .as_ref()
        .map(|backend| backend.reasoning_levels.clone())
        .filter(|levels| !levels.is_empty())
        .unwrap_or_else(|| E::NAMED.to_vec())
}

/// The thinking-effort dropdown above the status bar.
pub(crate) fn effort_popover(s: &App, t: &Theme, k: &rune_kit::Kit, layer: &mut Vec<El>) {
    if !s.effort_picker {
        return;
    }
    let current = s.thinking;
    let rows: Vec<El> = effort_levels(s)
        .into_iter()
        .enumerate()
        .map(|(index, effort)| {
            let word = effort_word(effort).unwrap_or("Default");
            let selected = effort == current;
            row()
                .key(format!("effort-option-{index}"))
                .role("button")
                .label(format!("Use {word} thinking effort"))
                .checked(selected)
                .w_full()
                .px(space::S3)
                .py(7.0)
                .gap(space::S2)
                .center_y()
                .radius(radius::SM)
                .fill(if selected {
                    t.accent.alpha(0.10)
                } else {
                    Color::TRANSPARENT
                })
                .hover(if selected {
                    t.accent.alpha(0.14)
                } else {
                    t.elevated
                })
                .on_press(move |s: &mut App| select_effort(s, effort))
                .child(
                    text(word)
                        .font(mono_ui())
                        .color(if selected { t.accent_text } else { t.text })
                        .grow(1.0),
                )
                .child(if selected {
                    icon(&icons::CHECK, 14.0).color(t.accent_text)
                } else {
                    el()
                })
        })
        .collect();
    rune_kit::Popover::new("effort-picker")
        .anchor_key("status-effort")
        .placement(rune_kit::Placement::TopEnd)
        .open(true)
        .width(200.0)
        .surface_fill(t.surface)
        .on_close(|s: &mut App| s.effort_picker = false)
        .child(
            col()
                .key("effort-picker-body")
                .w_full()
                .gap(2.0)
                .children(rows),
        )
        .build(k, layer);
}

/// The provider mark for the model the active backend serves.
pub(crate) fn active_provider_icon(s: &App) -> &'static rune::Icon {
    let Some(backend) = s.backend.as_ref() else {
        return &icons::BOT;
    };
    if backend.kind != "acp" && !backend.kind.is_empty() {
        return crate::state::provider_icon(&backend.kind);
    }
    let Some(instance) = backend.instance.as_deref().filter(|name| !name.is_empty()) else {
        return &icons::BOT;
    };
    if let Some(icon) = provider_icon_for_instance(s, instance) {
        return icon;
    }
    crate::state::instance_provider_icon(instance).unwrap_or(&icons::BOT)
}

/// ACP names a model's instance by its normalized namespace (`OpenCode Go`
/// becomes `opencode-go`). Match that against the provider rows first, then
/// the local profile, then the catalog kinds.
pub(crate) fn provider_icon_for_instance(s: &App, instance: &str) -> Option<&'static rune::Icon> {
    provider_entry_for_instance(s, instance).map(|entry| entry.icon)
}

/// The catalog entry behind a model row's instance namespace, matching the
/// provider rows first and then the local profile's saved instances.
pub(crate) fn provider_entry_for_instance(
    s: &App,
    instance: &str,
) -> Option<&'static crate::state::ProviderEntry> {
    use crate::state::{lookup_provider_entry, normalize_instance_name};
    let wanted = normalize_instance_name(instance);
    if let Some(rows) = s.provider_rows.as_ref()
        && let Some(row) = rows
            .iter()
            .find(|row| normalize_instance_name(&row.name) == wanted)
        && let Some(entry) = lookup_provider_entry(&row.kind)
    {
        return Some(entry);
    }
    let profile = s.cfg.profile();
    profile
        .instances
        .iter()
        .find(|(name, _)| normalize_instance_name(name) == wanted)
        .and_then(|(_, entry)| lookup_provider_entry(&entry.provider))
}

/// The model name the status bar spells: the catalog's display name when
/// it is loaded for the active model, otherwise the bare model id.
pub(crate) fn status_model_label(s: &App) -> String {
    let Some(backend) = s.backend.as_ref() else {
        return "no model".to_owned();
    };
    let Some(model) = backend.model.as_deref().filter(|model| !model.is_empty()) else {
        return "no model".to_owned();
    };
    if let CatalogState::Ready(rows) = &s.catalog {
        let qualified = s.model_qualified();
        if let Some(row) = rows
            .iter()
            .find(|row| Some(row.qualified()) == qualified)
            .or_else(|| rows.iter().find(|row| row.selected))
            && !row.card.display_name.trim().is_empty()
        {
            return row.card.display_name.clone();
        }
    }
    model.rsplit('/').next().unwrap_or(model).to_owned()
}

/// The context gauge, when a usage figure or a window is known.
pub(crate) fn status_context(s: &App, t: &Theme) -> Option<El> {
    let used = s
        .last_usage
        .map(|usage| u64::from(usage.input_tokens) + u64::from(usage.output_tokens));
    let (label, fraction) = context_status(used, s.context_window)?;
    let color = if fraction >= 0.85 { t.warn } else { t.text3 };
    Some(
        status_item("status-context")
            .help(format!("Context window: {label}"))
            .child(icon(&icons::GAUGE, 13.0).color(color))
            .child(text(label).font(mono_ui()).color(color)),
    )
}

/// The context gauge's label and fill fraction: `14.2k/1.0M (1.4%)`.
pub(crate) fn context_status(used: Option<u64>, limit: Option<u64>) -> Option<(String, f32)> {
    if used.is_none() && limit.is_none() {
        return None;
    }
    let used = used.unwrap_or(0);
    let mut label = format_tokens(Some(used));
    let mut fraction = 0.0;
    if let Some(limit) = limit {
        label.push_str(&format!("/{}", format_tokens(Some(limit))));
        if limit > 0 {
            fraction = (used as f64 / limit as f64).clamp(0.0, 1.0) as f32;
            label.push_str(&format!(" ({:.1}%)", fraction * 100.0));
        }
    }
    Some((label, fraction))
}

/// The session's accumulated cost.
pub(crate) fn status_cost(s: &App, t: &Theme) -> El {
    status_item("status-cost")
        .help("Session cost")
        .child(text(cost_text(s.cost)).font(mono_ui()).color(t.text3))
}

/// The active instance's remaining allowance, when the environment reports
/// one for the profile's active instance.
pub(crate) fn status_allowance(s: &App, t: &Theme) -> Option<El> {
    let instance = s.backend.as_ref()?.instance.as_deref()?;
    let (name, allowance) = allowance_for_instance(&s.provider_allowances, instance)?;
    let mut badge = allowance.amount.clone();
    if !allowance.kind.is_empty() {
        badge.push(' ');
        badge.push_str(&allowance.kind);
    }
    Some(
        status_item("status-allowance")
            .help(format!("{name} allowance: {badge}"))
            .shrink()
            .child(icon(&icons::WALLET, 13.0).color(t.text3))
            .child(
                text(badge)
                    .font(mono_ui())
                    .color(t.text3)
                    .min_w(0.0)
                    .truncate(),
            ),
    )
}

/// The active instance's reported allowance. ACP names the backend
/// instance by its normalized model namespace (`opencode-go`), while the
/// usage map is keyed by the user's instance name (`OpenCode Go`).
pub(crate) fn allowance_for_instance<'a>(
    allowances: &'a std::collections::BTreeMap<String, crate::state::ProviderAllowance>,
    instance: &str,
) -> Option<(&'a str, &'a crate::state::ProviderAllowance)> {
    if let Some((name, allowance)) = allowances.get_key_value(instance)
        && !allowance.amount.trim().is_empty()
    {
        return Some((name.as_str(), allowance));
    }
    let wanted = crate::state::normalize_instance_name(instance);
    if wanted.is_empty() {
        return None;
    }
    allowances
        .iter()
        .find(|(name, allowance)| {
            crate::state::normalize_instance_name(name) == wanted
                && !allowance.amount.trim().is_empty()
        })
        .map(|(name, allowance)| (name.as_str(), allowance))
}

/// The live agent state: connecting, a disconnected remote environment, or
/// the running phase with queued prompts. Idle states show nothing.
pub(crate) fn status_state(s: &App, t: &Theme) -> Option<El> {
    let (label, color, spinning) = if s.environment_connecting {
        ("Connecting…".to_owned(), t.warn, true)
    } else if s.backend.is_none() {
        s.active_environment()?;
        if s.reconnect_due.is_some() {
            ("Reconnecting…".to_owned(), t.warn, false)
        } else {
            ("Disconnected".to_owned(), t.error, false)
        }
    } else if s.turn_pending() {
        let (mut label, color) = if let Some(live) = s.live.as_ref() {
            match live.phase {
                crate::state::LivePhase::Retrying { .. } => ("Retrying".to_owned(), t.error),
                crate::state::LivePhase::Running => ("Running".to_owned(), t.info),
                crate::state::LivePhase::Thinking => ("Thinking".to_owned(), t.running),
            }
        } else if s.running || s.awaiting_turn {
            ("Running".to_owned(), t.info)
        } else {
            ("Queued".to_owned(), t.info)
        };
        if !s.queued.is_empty() {
            label.push_str(&format!(" · {} queued", s.queued.len()));
        }
        (label, color, true)
    } else {
        return None;
    };

    let mut item = status_item("status-state")
        .shrink()
        .min_w(0.0)
        .help(format!("Agent state: {label}"));
    if spinning {
        item = item.child(
            Loader::new()
                .size(12.0)
                .color(color)
                .essential(true)
                .build(&palette::kit(*t)),
        );
    }
    item = item.child(
        text(label)
            .font(mono_ui())
            .color(color)
            .min_w(0.0)
            .truncate(),
    );
    if s.backend.is_none() && s.active_environment().is_some() && !s.environment_connecting {
        item = item.child(
            el().key("status-refresh")
                .role("button")
                .label("Refresh connection")
                .help("Refresh connection")
                .h(20.0)
                .px(space::S2)
                .center_y()
                .gap(5.0)
                .radius(radius::SM)
                .hover(t.elevated)
                .on_press(|s: &mut App| s.refresh_connection())
                .child(icon(&icons::REFRESH_CW, 12.0).color(t.text2))
                .child(text("Refresh").font(type_::LABEL).color(t.text2)),
        );
    }
    Some(item)
}

pub(crate) fn spacer() -> El {
    el().grow(1.0).min_w(0.0)
}

pub(crate) fn folder_label(prefix: &str, parents: &[String], folder: &str) -> String {
    let mut out = String::new();
    if !prefix.is_empty() {
        out.push_str(prefix);
    }
    for parent in parents {
        out.push_str(parent);
        out.push('/');
    }
    out.push_str(folder);
    out
}

pub(crate) fn effort_word(effort: rhema_core::request::ThinkingEffort) -> Option<&'static str> {
    use rhema_core::request::ThinkingEffort as E;
    match effort {
        E::Default => None,
        E::Minimal => Some("Minimal"),
        E::Low => Some("Low"),
        E::Medium => Some("Medium"),
        E::High => Some("High"),
        E::Max => Some("Max"),
    }
}

pub(crate) fn window_title(workspace: &std::path::Path, home: Option<&std::path::Path>) -> String {
    let (prefix, parents, folder) = footer_folder(workspace, home);
    format!(
        "\u{3c1} \u{b7} {}",
        folder_label(&prefix, &parents, &folder)
    )
}

pub(crate) fn format_tokens(tokens: Option<u64>) -> String {
    match tokens {
        None => "?".to_owned(),
        Some(tokens) if tokens >= 1_000_000 => format!("{:.1}M", tokens as f64 / 1_000_000.0),
        Some(tokens) if tokens >= 10_000 => format!("{}k", tokens / 1_000),
        Some(tokens) => format!("{tokens}"),
    }
}

pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|t| t.as_millis() as u64)
        .unwrap_or(0)
}

pub(crate) fn ago_text(saved_ms: u64) -> String {
    let now = now_ms();
    let mins = now.saturating_sub(saved_ms) / 60_000;
    if mins < 1 {
        "just now".to_owned()
    } else if mins < 60 {
        format!("{mins}m ago")
    } else {
        let hours = mins / 60;
        if hours < 24 {
            format!("{hours}h ago")
        } else {
            format!("{}d ago", hours / 24)
        }
    }
}

/// The TUI's footer folder: the home and its `Documents` trimmed, at
/// most two parents kept, `…/` when more fell off.
pub fn footer_folder(
    workspace: &std::path::Path,
    home: Option<&std::path::Path>,
) -> (String, Vec<String>, String) {
    const PARENTS: usize = 2;
    let mut rel = std::path::PathBuf::from(workspace.to_string_lossy().replace('\\', "/"));
    if let Some(home) = home {
        let home = std::path::PathBuf::from(home.to_string_lossy().replace('\\', "/"));
        if let Ok(stripped) = rel.strip_prefix(&home) {
            rel = stripped.to_path_buf();
        }
        if let Ok(stripped) = rel.strip_prefix("Documents") {
            rel = stripped.to_path_buf();
        }
    }
    let text = rel.to_string_lossy();
    let absolute = text.starts_with('/') || text.chars().nth(1) == Some(':');
    let names: Vec<&str> = text
        .split('/')
        .filter(|name| !name.is_empty() && !(name.len() == 2 && name.ends_with(':')))
        .collect();
    let Some(folder) = names.last() else {
        let fallback = workspace
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| "/".to_owned());
        return (String::new(), Vec::new(), fallback);
    };
    let truncated = names.len() > PARENTS + 1;
    let keep = names.len().min(PARENTS + 1);
    let parents: Vec<String> = names[names.len() - keep..names.len() - 1]
        .iter()
        .map(|name| (*name).to_owned())
        .collect();
    let prefix = if truncated {
        "…/".to_owned()
    } else if absolute {
        "/".to_owned()
    } else {
        String::new()
    };
    (prefix, parents, (*folder).to_owned())
}
