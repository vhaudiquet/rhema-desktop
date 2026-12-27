//! Remote project path parsing, folder suggestions and dialog state.

use super::*;

/// Joins one segment onto a remote POSIX path without the desktop's
/// platform separator, so a Windows desktop still sends `/home/dev/x`.
pub(crate) fn remote_join(home: &std::path::Path, rest: &str) -> std::path::PathBuf {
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
pub(crate) fn remote_project_path(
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
pub(crate) struct RemoteFolderQuery {
    /// Expanded directory sent to the remote folder listing.
    pub(crate) directory: String,
    /// Parent path as typed, with its trailing slash.
    pub(crate) raw_parent: String,
    /// Last path segment used to filter folder names.
    pub(crate) prefix: String,
}

/// Splits a typed path into the remote directory to list and the folder name
/// prefix to match. Empty input lists the remote home.
pub(crate) fn remote_folder_query(
    input: &str,
    home: Option<&std::path::Path>,
) -> Option<RemoteFolderQuery> {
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
pub(crate) fn remote_folders_cache_key(environment: &str, directory: &str) -> String {
    format!("{environment}\0{directory}")
}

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

pub(crate) fn filter_remote_suggestions(
    names: &[String],
    query: &RemoteFolderQuery,
) -> Vec<RemoteSuggestion> {
    let show_hidden = query.prefix.starts_with('.');
    names
        .iter()
        .filter(|name| show_hidden || !name.starts_with('.'))
        .filter(|name| name.starts_with(&query.prefix))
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
            tx.scroll_into_view(format!("remote-project-suggestion-{next}"));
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
            tx.scroll_into_view(format!("remote-project-suggestion-{next}"));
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
            tx.scroll_to_instant("remote-project-suggestion-list", 0.0, 0.0);
            tx.focus("remote-project-path", false);
            true
        }
        _ => false,
    }
}

/// Takes a landed folder listing, then schedules the listing for the current
/// remote path when it is not cached yet.
pub(crate) fn poll_remote_folders(s: &mut App) -> bool {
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
