//! Session sidebar, workspace groups, session menu and workspace/remote project popovers.

use super::*;

// --- Sidebar -------------------------------------------------------------

pub(crate) fn sidebar(s: &App, t: &Theme, k: &rune_kit::Kit) -> El {
    let sessions = s.sidebar_sessions();
    let archived = &s.prefs.archived_sessions;
    let in_window = default_window(&sessions, now_ms(), archived);
    let mut list = col()
        .key("session-list")
        .w_full()
        .gap(space::S3)
        .scroll(ScrollSpec::default())
        .grow(1.0)
        .min_h(0.0)
        .px(space::S2)
        .pb(space::S2);
    if s.sidebar_active_only {
        let active = active_session_indices(
            &sessions,
            |key| s.is_session_open(key),
            |session, key| s.session_busy(key) || (session.active && s.turn_pending()),
        );
        if active.is_empty() {
            list = list.child(
                text("No active sessions")
                    .font(type_::LABEL)
                    .color(t.text3)
                    .px(space::S2)
                    .pt(space::S2),
            );
        } else {
            let mut rows = col().key("active-sessions").w_full().gap(space::S1);
            for index in active {
                rows = rows.child(session_row(s, t, k, &sessions, index, true));
            }
            list = list.child(rows);
        }
    } else {
        for (group_index, group) in workspace_groups(&sessions).iter().enumerate() {
            let workspace = group.workspace.as_deref();
            let active_workspace = group.sessions.iter().any(|&index| sessions[index].active)
                || workspace.is_some_and(|workspace| workspace == s.cfg.workspace.as_path());
            let key = workspace_key(workspace);
            let collapsed = s.workspace_collapsed(&key);
            let show_older = s.older_sessions_shown(&key);
            let mut hidden = 0;
            let mut rows = Vec::new();
            for &index in &group.sessions {
                let row_key = sessions[index].path.to_string_lossy();
                let filed = archived.iter().any(|entry| *entry == row_key);
                let visible = !filed && (in_window[index] || s.is_session_open(&row_key));
                if visible {
                    rows.push(session_row(s, t, k, &sessions, index, false));
                } else {
                    hidden += 1;
                    if show_older {
                        rows.push(session_row(s, t, k, &sessions, index, false));
                    }
                }
            }
            let mut block = col()
                .key(format!("workspace-group-{group_index}"))
                .w_full()
                .gap(space::S1)
                .child(workspace_header(
                    t,
                    group_index,
                    &key,
                    workspace,
                    &workspace_label(workspace, s.workspace_home.as_deref()),
                    active_workspace,
                    collapsed,
                ));
            if !collapsed {
                for row in rows {
                    block = block.child(row);
                }
                if hidden > 0 {
                    block =
                        block.child(older_sessions_row(t, group_index, &key, hidden, show_older));
                }
            }
            list = list.child(block);
        }
        if sessions.is_empty() {
            list = list.child(
                text(if s.loading_session {
                    "Loading…"
                } else {
                    "No saved sessions yet"
                })
                .font(type_::LABEL)
                .color(t.text3)
                .px(space::S2)
                .pt(space::S2),
            );
        }
    }

    col()
        .key("sidebar")
        .w(SIDEBAR_W)
        .h_full()
        .pt(TITLEBAR_H + HAIR)
        .fill(t.surface)
        .child(list)
}

/// One workspace's saved sessions, in the order they arrived from the
/// worker (newest first). Groups follow their newest session, so the
/// workspace with the latest save leads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorkspaceGroup {
    pub(crate) workspace: Option<std::path::PathBuf>,
    pub(crate) sessions: Vec<usize>,
}

/// The open sessions as one flat list, running sessions first. Each
/// project keeps its own order from the sidebar list.
pub(crate) fn active_session_indices(
    sessions: &[crate::state::SessionRow],
    mut is_open: impl FnMut(&str) -> bool,
    mut is_running: impl FnMut(&crate::state::SessionRow, &str) -> bool,
) -> Vec<usize> {
    let mut running = Vec::new();
    let mut idle = Vec::new();
    for (index, session) in sessions.iter().enumerate() {
        let key = session.path.to_string_lossy();
        let running_now = is_running(session, &key);
        if session.active || is_open(&key) || running_now {
            if running_now {
                running.push(index);
            } else {
                idle.push(index);
            }
        }
    }
    running.extend(idle);
    running
}

pub(crate) fn workspace_groups(sessions: &[crate::state::SessionRow]) -> Vec<WorkspaceGroup> {
    let mut groups: Vec<WorkspaceGroup> = Vec::new();
    for (index, session) in sessions.iter().enumerate() {
        let workspace = session.workspace.clone();
        if let Some(group) = groups.iter_mut().find(|group| group.workspace == workspace) {
            group.sessions.push(index);
        } else {
            groups.push(WorkspaceGroup {
                workspace,
                sessions: vec![index],
            });
        }
    }
    groups
}

/// How far back a workspace shows its sessions before the older ones
/// collapse behind a toggle.
pub(crate) const SESSION_RECENT_MS: u64 = 24 * 60 * 60 * 1000;

/// The local calendar day of an epoch-millisecond timestamp.
pub(crate) fn local_day(saved_ms: u64) -> Option<chrono::NaiveDate> {
    let timestamp = i64::try_from(saved_ms).ok()?;
    chrono::DateTime::from_timestamp_millis(timestamp)
        .map(|utc| utc.with_timezone(&chrono::Local).date_naive())
}

/// Which sessions each workspace shows before its older toggle. A
/// workspace shows sessions saved in the last day, or the day of its
/// newest session when every session is older than that. Archived
/// sessions never count: the sidebar files them behind the toggle
/// whatever their date, and the window covers the rest as if the
/// archived ones were not there.
pub(crate) fn default_window(
    sessions: &[crate::state::SessionRow],
    now_ms: u64,
    archived: &[String],
) -> Vec<bool> {
    let mut shown = vec![false; sessions.len()];
    for group in workspace_groups(sessions) {
        let kept: Vec<usize> = group
            .sessions
            .iter()
            .copied()
            .filter(|&index| {
                !archived
                    .iter()
                    .any(|key| *key == sessions[index].path.to_string_lossy())
            })
            .collect();
        let recent: Vec<usize> = kept
            .iter()
            .copied()
            .filter(|&index| now_ms.saturating_sub(sessions[index].saved_ms) < SESSION_RECENT_MS)
            .collect();
        if !recent.is_empty() {
            for index in recent {
                shown[index] = true;
            }
            continue;
        }
        let Some(newest) = kept
            .iter()
            .copied()
            .max_by_key(|&index| sessions[index].saved_ms)
        else {
            continue;
        };
        let day = local_day(sessions[newest].saved_ms);
        for &index in &kept {
            if local_day(sessions[index].saved_ms) == day {
                shown[index] = true;
            }
        }
    }
    shown
}

/// The sessions the sidebar shows by default, across every workspace.
pub(crate) fn visible_sessions(
    sessions: &[crate::state::SessionRow],
    now_ms: u64,
    archived: &[String],
) -> Vec<crate::state::SessionRow> {
    let shown = default_window(sessions, now_ms, archived);
    sessions
        .iter()
        .zip(shown)
        .filter(|&(_, shown)| shown)
        .map(|(session, _)| session.clone())
        .collect()
}

pub(crate) fn workspace_label(
    workspace: Option<&std::path::Path>,
    home: Option<&std::path::Path>,
) -> String {
    let Some(workspace) = workspace else {
        return "Other workspaces".to_owned();
    };
    let (prefix, parents, folder) = footer_folder(workspace, home);
    folder_label(&prefix, &parents, &folder)
}

/// The stable id a workspace group uses in the collapsed list. Sessions
/// with no saved workspace share the empty key.
pub(crate) fn workspace_key(workspace: Option<&std::path::Path>) -> String {
    match workspace {
        Some(workspace) => workspace.to_string_lossy().into_owned(),
        None => String::new(),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorkspaceOption {
    pub workspace: std::path::PathBuf,
    pub label: String,
    pub sessions: usize,
}

/// Every project offered by the title-bar switcher. The current project
/// leads, then the workspaces with their newest sessions first. Sessions
/// without a saved workspace stay in the sidebar's ungrouped bucket.
pub(crate) fn workspace_options(
    sessions: &[crate::state::SessionRow],
    current: &std::path::Path,
    home: Option<&std::path::Path>,
) -> Vec<WorkspaceOption> {
    let mut options: Vec<WorkspaceOption> = workspace_groups(sessions)
        .into_iter()
        .filter_map(|group| {
            let workspace = group.workspace?;
            Some(WorkspaceOption {
                label: workspace_label(Some(&workspace), home),
                sessions: group.sessions.len(),
                workspace,
            })
        })
        .collect();
    if !options.iter().any(|option| option.workspace == current) {
        options.push(WorkspaceOption {
            workspace: current.to_path_buf(),
            label: workspace_label(Some(current), home),
            sessions: 0,
        });
    }
    if let Some(index) = options
        .iter()
        .position(|option| option.workspace == current)
    {
        let leading = options.remove(index);
        options.insert(0, leading);
    }
    options
}

/// Eight folder suggestion rows show at once; the list scrolls past that.
const REMOTE_FOLDER_VISIBLE_ROWS: usize = 8;
const REMOTE_FOLDER_ROW_H: f32 = 30.0;
const REMOTE_FOLDER_ROW_GAP: f32 = 2.0;
const REMOTE_FOLDER_LIST_H: f32 = REMOTE_FOLDER_VISIBLE_ROWS as f32 * REMOTE_FOLDER_ROW_H
    + (REMOTE_FOLDER_VISIBLE_ROWS - 1) as f32 * REMOTE_FOLDER_ROW_GAP;

/// The dialog for opening a project on the active SSH environment. Remote
/// folders cannot go through the local native picker, so the path is typed.
pub(crate) fn remote_project_dialog(s: &App, t: &Theme, k: &rune_kit::Kit, layer: &mut Vec<El>) {
    let Some(dialog) = &s.remote_project else {
        return;
    };
    let Some(environment) = s.active_environment() else {
        return;
    };
    let assist = crate::remote_project_assist(s);
    let active = dialog
        .active
        .filter(|&index| index < assist.suggestions.len());
    let placeholder = s
        .workspace_home
        .as_ref()
        .map(|home| home.join("projects/my-app").to_string_lossy().into_owned())
        .unwrap_or_else(|| "/home/you/projects/my-app".to_owned());
    let input = TextInput::new(&dialog.path)
        .label("Project path")
        .placeholder(placeholder)
        .width(None)
        .autofocus()
        .invalid(dialog.error.is_some())
        .auto_complete(rune::AutoComplete::List)
        .active_descendant(active.map(|index| format!("remote-project-suggestion-{index}")))
        .on_edit(|s: &mut App| {
            &mut s
                .remote_project
                .as_mut()
                .expect("the remote project dialog is open")
                .path
        })
        .on_change(|s: &mut App, tx: &mut Tx| {
            if let Some(dialog) = s.remote_project.as_mut() {
                dialog.active = None;
                dialog.error = None;
            }
            tx.scroll_to_instant("remote-project-suggestion-list", 0.0, 0.0);
        })
        .on_submit(|s: &mut App, _: &mut Tx| crate::open_remote_project(s))
        .build(k)
        .key("remote-project-path")
        .on_key_preview(crate::remote_project_key);
    let field = Field::new().label("Project path").control(input).build(k);
    let mut path_block = col()
        .key("remote-project-path-block")
        .w_full()
        .shrink()
        .min_h(0.0)
        .gap(space::S2)
        .child(field);
    if let Some(error) = &dialog.error {
        path_block = path_block.child(
            text(error.clone())
                .key("remote-project-error")
                .font(type_::SECTION)
                .color(t.error)
                .wrap()
                .w_full(),
        );
    }
    if let Some(suggestions) = folder_suggestions_box(&assist, active, t, k) {
        path_block = path_block.child(suggestions);
    }
    let mut form = col()
        .key("remote-project-form")
        .w_full()
        .shrink()
        .min_h(0.0)
        .padding(space::S3)
        .gap(space::S3)
        .child(path_block);
    form = form.child(
        text(format!(
            "Start typing to see folders on {}. ~/ uses its home folder.",
            environment.name
        ))
        .font(type_::LABEL)
        .color(t.text3)
        .wrap(),
    );
    let form = form.child(
        row()
            .w_full()
            .pt(space::S2)
            .gap(space::S2)
            .child(el().grow(1.0).min_w(0.0))
            .child(
                Button::new("Cancel")
                    .variant(ButtonVariant::Ghost)
                    .on_press(crate::close_remote_project)
                    .build(k),
            )
            .child(
                Button::new("Open")
                    .variant(ButtonVariant::Submit)
                    .on_press(crate::open_remote_project)
                    .build(k),
            ),
    );
    Dialog::new("remote-project-dialog", "Open a new project")
        .open(true)
        .width(540.0)
        .fit()
        .on_close(crate::close_remote_project)
        .child(form)
        .build(k, layer);
}

/// The folder suggestion list under the remote path field. The rows sit in a
/// bounded scroll view so every matching folder stays reachable.
pub(crate) fn folder_suggestions_box(
    assist: &crate::RemoteProjectAssist,
    active: Option<usize>,
    t: &Theme,
    k: &rune_kit::Kit,
) -> Option<El> {
    let mut hints = None;
    let mut list = col()
        .key("remote-project-suggestion-list")
        .role("listbox")
        .w_full()
        .max_h(REMOTE_FOLDER_LIST_H)
        .shrink()
        .min_h(0.0)
        .gap(REMOTE_FOLDER_ROW_GAP);
    if assist.loading {
        list = list.child(
            text("Looking for folders…")
                .key("remote-folder-loading")
                .w_full()
                .px(space::S2)
                .py(space::S1)
                .font(type_::SECTION)
                .color(t.text3),
        );
    } else if let Some(error) = &assist.error {
        list = list.child(
            text(format!("Folder suggestions unavailable: {error}"))
                .key("remote-folder-error")
                .w_full()
                .px(space::S2)
                .py(space::S1)
                .font(type_::SECTION)
                .color(t.error)
                .wrap(),
        );
    } else if assist.unmatched {
        list = list.child(
            text("No matching folders.")
                .key("remote-folder-unmatched")
                .w_full()
                .px(space::S2)
                .py(space::S1)
                .font(type_::SECTION)
                .color(t.text3),
        );
    } else if !assist.suggestions.is_empty() {
        for (index, suggestion) in assist.suggestions.iter().enumerate() {
            let selected = active == Some(index);
            let completion = suggestion.completion.clone();
            let row = row()
                .key(format!("remote-project-suggestion-{index}"))
                .role("option")
                .label(suggestion.completion.clone())
                .a11y_selected(selected)
                .w_full()
                .h(REMOTE_FOLDER_ROW_H)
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
                    t.row_hover
                })
                .on_hover(move |s: &mut App| {
                    if let Some(dialog) = s.remote_project.as_mut()
                        && dialog.active != Some(index)
                    {
                        dialog.active = Some(index);
                    }
                })
                .on_press(move |s: &mut App, tx: &mut Tx| {
                    crate::complete_remote_project(s, &completion);
                    tx.scroll_to_instant("remote-project-suggestion-list", 0.0, 0.0);
                    tx.focus("remote-project-path", false);
                })
                .child(icon(&icons::FOLDER, 14.0).color(t.text3))
                .child(
                    text(suggestion.name.clone())
                        .font(type_::BODY)
                        .color(if selected { t.accent_text } else { t.text })
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                );
            list = list.child(row);
        }
        hints = Some(
            row()
                .key("remote-folder-hints")
                .w_full()
                .min_h(22.0)
                .px(space::S2)
                .pt(space::S1)
                .gap(space::S3)
                .center_y()
                .border_sides([1.0, 0.0, 0.0, 0.0], t.border)
                .child(text("Up/Down choose").font(type_::SECTION).color(t.text3))
                .child(text("Tab complete").font(type_::SECTION).color(t.text3))
                .child(text("Enter open").font(type_::SECTION).color(t.text3)),
        );
    } else {
        return None;
    }
    // The scroll bar wraps the viewport as built, so attach it after the rows.
    let list = list
        .scroll(ScrollSpec::default())
        .scroll_bar_styled(rune_kit::ScrollBarStyle::from_kit(k).always_visible());
    let mut surface = col()
        .key("remote-project-suggestions")
        .w_full()
        .shrink()
        .min_h(0.0)
        .fill(t.elevated)
        .border(1.0, t.border)
        .radius(radius::SM)
        .padding(space::S1)
        .gap(REMOTE_FOLDER_ROW_GAP)
        .child(list);
    if let Some(hints) = hints {
        surface = surface.child(hints);
    }
    Some(surface)
}

pub(crate) fn workspace_popover(s: &App, t: &Theme, k: &rune_kit::Kit, layer: &mut Vec<El>) {
    if !s.workspace_picker.open {
        return;
    }
    let sessions = visible_sessions(&s.sidebar_sessions(), now_ms(), &s.prefs.archived_sessions);
    let rows: Vec<El> = workspace_options(&sessions, &s.cfg.workspace, s.workspace_home.as_deref())
        .into_iter()
        .enumerate()
        .map(|(index, option)| {
            let current = option.workspace == s.cfg.workspace;
            let workspace = option.workspace.clone();
            let count = match option.sessions {
                0 => "no sessions".to_owned(),
                1 => "1 session".to_owned(),
                n => format!("{n} sessions"),
            };
            row()
                .key(format!("workspace-option-{index}"))
                .role("button")
                .label(format!("Open project {}", option.label))
                .w_full()
                .px(space::S3)
                .py(7.0)
                .gap(space::S2)
                .center_y()
                .radius(radius::SM)
                .fill(if current {
                    t.accent.alpha(0.10)
                } else {
                    Color::TRANSPARENT
                })
                .hover(t.elevated)
                .on_press(move |s: &mut App| {
                    s.workspace_picker.open = false;
                    s.open_workspace(&workspace);
                })
                .child(
                    icon(
                        if current {
                            &icons::FOLDER_OPEN
                        } else {
                            &icons::FOLDER
                        },
                        14.0,
                    )
                    .color(if current { t.accent_text } else { t.text3 }),
                )
                .child(
                    text(option.label)
                        .font(type_::LABEL)
                        .color(if current { t.accent_text } else { t.text })
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(text(count).font(mono_ui()).color(t.text3))
        })
        .collect();
    let open_new = row()
        .key("workspace-open-new")
        .role("button")
        .label("Open a new project")
        .w_full()
        .px(space::S3)
        .py(7.0)
        .gap(space::S2)
        .center_y()
        .radius(radius::SM)
        .hover(t.elevated)
        .on_press(|s: &mut App, tx: &mut Tx| {
            s.workspace_picker.open = false;
            crate::open_new_project(s, tx);
        })
        .child(icon(&icons::FOLDER_PLUS, 14.0).color(t.text3))
        .child(
            text("Open a new project")
                .font(type_::LABEL)
                .color(t.text)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        );
    rune_kit::Popover::new("workspace-picker")
        .anchor_key("workspace-title")
        .open(true)
        .width(340.0)
        .title("Projects")
        .on_close(|s: &mut App| s.workspace_picker.open = false)
        .child(
            col()
                .key("workspace-picker-body")
                .w_full()
                .gap(2.0)
                .child(
                    col()
                        .key("workspace-options")
                        .w_full()
                        .max_h(320.0)
                        .scroll(ScrollSpec::default())
                        .gap(2.0)
                        .children(rows),
                )
                .child(
                    el().key("workspace-picker-separator")
                        .w_full()
                        .h(1.0)
                        .fill(t.border),
                )
                .child(open_new),
        )
        .build(k, layer);
}

pub(crate) fn workspace_header(
    t: &Theme,
    group_index: usize,
    key: &str,
    workspace: Option<&std::path::Path>,
    label: &str,
    active: bool,
    collapsed: bool,
) -> El {
    let toggle_key = key.to_owned();
    let mut header = row()
        .key(format!("workspace-header-{group_index}"))
        .w_full()
        .px(space::S2)
        .py(space::S1)
        .radius(radius::SM)
        .gap(space::S2)
        .center_y()
        .hover_group()
        .child(
            text(label.to_owned())
                .font(type_::SECTION)
                .color(if active { t.text2 } else { t.text3 })
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        );
    if let Some(workspace) = workspace {
        let workspace = workspace.to_path_buf();
        header = header.child(
            workspace_header_button(
                t,
                format!("workspace-new-{group_index}"),
                format!("New conversation in {label}"),
            )
            .group_opacity(0.0, 1.0)
            .on_press(move |s: &mut App| {
                crate::open_new_session(s, Some(workspace.clone()));
            })
            .child(icon(&icons::CIRCLE_PLUS, 15.0).color(t.text3)),
        );
    }
    header.child(
        workspace_header_button(
            t,
            format!("workspace-toggle-{group_index}"),
            format!(
                "{} workspace {}",
                if collapsed { "Expand" } else { "Collapse" },
                label
            ),
        )
        .group_opacity(if collapsed { 1.0 } else { 0.0 }, 1.0)
        .on_press(move |s: &mut App| s.toggle_workspace_collapsed(&toggle_key))
        .child(
            icon(
                if collapsed {
                    &icons::CHEVRON_RIGHT
                } else {
                    &icons::CHEVRON_DOWN
                },
                15.0,
            )
            .color(t.text3),
        ),
    )
}

/// One hover-revealed control at the end of a workspace header.
pub(crate) fn workspace_header_button(t: &Theme, key: String, label: String) -> El {
    el().key(key)
        .role("button")
        .label(label)
        .size(22.0, 22.0)
        .center()
        .radius(radius::SM)
        .fill(Color::TRANSPARENT)
        .hover(t.elevated)
        .press(t.border)
}

pub(crate) fn older_sessions_row(
    t: &Theme,
    group_index: usize,
    key: &str,
    hidden: usize,
    expanded: bool,
) -> El {
    let toggle_key = key.to_owned();
    let label = if expanded {
        "Hide older sessions".to_owned()
    } else {
        match hidden {
            1 => "Show 1 older session".to_owned(),
            n => format!("Show {n} older sessions"),
        }
    };
    row()
        .key(format!("older-sessions-{group_index}"))
        .role("button")
        .label(label.clone())
        .w_full()
        .pl(space::S2 + 14.0 + space::S2)
        .pr(space::S2)
        .center_y()
        .hover_group()
        .press_color(t.text)
        .on_press(move |s: &mut App| s.toggle_older_sessions(&toggle_key))
        .child(
            text(label)
                .font(type_::LABEL)
                .color(t.text3)
                .group_color(t.text2)
                .truncate()
                .grow(1.0)
                .min_w(0.0),
        )
}

pub(crate) fn session_row(
    s: &App,
    t: &Theme,
    k: &rune_kit::Kit,
    sessions: &[crate::state::SessionRow],
    index: usize,
    show_workspace: bool,
) -> El {
    let session = &sessions[index];
    let path = session.path.clone();
    let key = session.path.to_string_lossy().into_owned();
    let active = session.active;
    let running = s.session_busy(&key) || (active && s.turn_pending());
    let outcome = s.session_outcome(&key);
    let drafted = s.session_has_draft(&key);
    let default_title = one_line(&session.title);
    let title = one_line(s.session_title(&key, &default_title));
    let editing = s
        .renaming_session
        .as_ref()
        .is_some_and(|rename| rename.key == key);
    let metadata = ago_text(session.saved_ms);
    let bg = if active {
        t.elevated
    } else {
        Color::TRANSPARENT
    };
    let mut row = row()
        .key(format!("session-{index}"))
        .w_full()
        .pl(space::S2 + 14.0 + space::S2)
        .pr(space::S2)
        .py(6.0)
        .gap(space::S2)
        .center_y()
        .radius(radius::SM)
        .fill(bg)
        .hover(t.elevated);
    if !editing {
        let press_key = key.clone();
        let press_path = path.clone();
        let temp_draft = crate::state::is_temp_draft_key(&press_key);
        row = row.on_press(move |s: &mut App| {
            if temp_draft {
                crate::switch_to_draft(s, &press_key);
            } else if s.multi_session && s.is_session_open(&press_key) {
                crate::switch_to_open_session(s, &press_key);
            } else if !s.loading_session {
                crate::state::resume_session(s, press_key.clone(), press_path.clone());
            }
        });
        if !temp_draft {
            let menu_key = key.clone();
            let menu_title = title.clone();
            let menu_default_title = default_title.clone();
            row = row.on_secondary_press(
                move |s: &mut App, press: rune::PointerPress, _tx: &mut Tx| {
                    s.session_menu = Some(crate::state::SessionMenu {
                        key: menu_key.clone(),
                        title: menu_title.clone(),
                        default_title: menu_default_title.clone(),
                        point: press,
                    });
                },
            );
        }
    }
    let mut content = col().grow(1.0).min_w(0.0).gap(2.0);
    content = if editing {
        let edit = &s
            .renaming_session
            .as_ref()
            .expect("the rename field is open")
            .edit;
        content.child(
            TextInput::new(edit)
                .label("Session name")
                .plain()
                .width(None)
                .select_all_on_focus(true)
                .without_field_menu()
                .on_edit_opt(|s: &mut App| {
                    s.renaming_session.as_mut().map(|rename| &mut rename.edit)
                })
                .on_submit(|s: &mut App, _tx: &mut Tx| s.commit_session_rename())
                .on_blur(|s: &mut App, _tx: &mut Tx| s.commit_session_rename())
                .on_key(|s: &mut App, ev: &rune::KeyEvent, _tx: &mut Tx| {
                    if ev.key == rune::Key::Escape {
                        s.cancel_session_rename();
                        true
                    } else {
                        false
                    }
                })
                .build(k)
                .w_full()
                .min_w(0.0),
        )
    } else {
        content.child(
            text(title)
                .font(type_::LABEL)
                .truncate()
                .w_full()
                .min_w(0.0)
                .color(if active { t.accent_text } else { t.text }),
        )
    };
    let (status, status_color) = if running {
        ("Running".to_owned(), t.running)
    } else if let Some(outcome) = outcome {
        let (label, color) = match outcome {
            crate::state::TurnOutcome::Done => ("Done", t.ok),
            crate::state::TurnOutcome::Failed => ("Failed", t.error),
            crate::state::TurnOutcome::Interrupted => ("Interrupted", t.warn),
        };
        (label.to_owned(), color)
    } else if drafted {
        ("Drafted".to_owned(), t.info)
    } else {
        (metadata, t.text3)
    };
    content = if show_workspace {
        let project = workspace_label(session.workspace.as_deref(), s.workspace_home.as_deref());
        content.child(
            rune::row()
                .w_full()
                .min_w(0.0)
                .gap(space::S2)
                .center_y()
                .justify_between()
                .child(
                    text(project)
                        .font(type_::MONO_CAPTION.mono())
                        .color(t.text3)
                        .truncate()
                        .grow(1.0)
                        .min_w(0.0),
                )
                .child(
                    text(status)
                        .font(type_::MONO_CAPTION.mono())
                        .color(status_color),
                ),
        )
    } else {
        content.child(
            text(status)
                .font(type_::MONO_CAPTION.mono())
                .color(status_color)
                .truncate()
                .w_full(),
        )
    };
    row = row.child(content);
    row
}

/// The sidebar's session context menu. It mounts over the sidebar's own
/// trigger element and closes on an outside press, Escape, or a pick.
pub(crate) fn session_menu(
    s: &App,
    _t: &Theme,
    k: &rune_kit::Kit,
    trigger: El,
    layer: &mut Vec<El>,
) -> El {
    let Some(menu) = &s.session_menu else {
        return trigger;
    };
    let key = menu.key.clone();
    let title = menu.title.clone();
    let default_title = menu.default_title.clone();
    let filed = s.session_archived(&menu.key);
    let archive_key = menu.key.clone();
    context_menu("session-menu", trigger, Some(menu.point))
        .item(
            rune_kit::MenuItem::new("Rename").on_select(move |s: &mut App| {
                s.begin_session_rename(&key, &title, &default_title);
            }),
        )
        .item(
            rune_kit::MenuItem::new(if filed { "Unarchive" } else { "Archive" }).on_select(
                move |s: &mut App| {
                    if filed {
                        s.unarchive_session(&archive_key);
                    } else {
                        s.archive_session(&archive_key);
                    }
                },
            ),
        )
        .on_close(|s: &mut App| s.session_menu = None)
        .build(k, layer)
}
