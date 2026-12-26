//! Provider instances pane, add-provider catalog and form, browser sign-in UI, and save handler.

use super::*;

// --- Providers -----------------------------------------------------------

pub(super) fn environment_scope(s: &App) -> &str {
    s.active_environment()
        .map(|environment| environment.name.as_str())
        .unwrap_or("This machine")
}

pub(super) fn providers_pane(s: &App, t: &Theme, k: &Kit) -> El {
    let local = s.active_environment().is_none();
    let supported = local || s.provider_rows.is_some();
    let mut actions = Vec::new();
    if supported {
        actions.push(
            Button::new("Add provider")
                .variant(ButtonVariant::Outline)
                .icon(&icons::PLUS)
                .on_press(|s: &mut App| s.settings.add = Some(crate::state::AddProvider::open()))
                .build(k),
        );
    }
    let fixed = fixed_top().child(page_bar("", actions, t));
    let mut body = scroll_body();
    if !supported {
        let message = if s.backend.is_none() {
            "Connect to this environment to load its provider settings."
        } else {
            "This broker predates environment-scoped provider settings. Update the remote rhema-desktop broker to manage providers here."
        };
        body = body.child(section(t, "Providers", vec![empty_note(message, t)]));
    } else {
        let rows = if local {
            s.cfg.instance_rows()
        } else {
            s.provider_rows.clone().unwrap_or_default()
        };
        if rows.is_empty() {
            body = body.child(section(
                t,
                "Providers",
                vec![empty_note(
                    "No provider is connected yet. Use Add provider to connect one.",
                    t,
                )],
            ));
        } else {
            let list = rows
                .iter()
                .enumerate()
                .map(|(index, instance)| instance_row(s, t, k, instance, index))
                .collect::<Vec<El>>();
            body = body.child(section(t, "Providers", vec![grouped(t, list)]));
        }
    }
    col()
        .key("providers-pane")
        .w_full()
        .h_full()
        .min_h(0.0)
        .child(fixed)
        .child(body)
}

pub(super) fn instance_row(
    s: &App,
    t: &Theme,
    k: &Kit,
    instance: &crate::state::InstanceRow,
    index: usize,
) -> El {
    let name_remove = instance.name.clone();
    let mut row = row()
        .key(format!("instance-{index}"))
        .w_full()
        .px(16.0)
        .py(space::S3)
        .gap(space::S3)
        .center_y()
        .hover(t.row_hover)
        .child(icon(crate::state::provider_icon(&instance.kind), 18.0).color(t.text3))
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(
                    text(instance.name.clone())
                        .truncate()
                        .font(ROW_TITLE)
                        .color(t.text),
                )
                .child(
                    text(if instance.has_key {
                        instance.kind.clone()
                    } else {
                        format!("{} · no key", instance.kind)
                    })
                    .font(crate::view::mono_ui())
                    .color(if instance.has_key { t.text3 } else { t.error }),
                ),
        );
    let mut trailing = Vec::new();
    if let Some(allowance) = s.provider_allowances.get(&instance.name) {
        let mut badge = allowance.amount.clone();
        if !allowance.kind.is_empty() {
            badge.push(' ');
            badge.push_str(&allowance.kind);
        }
        trailing.push(
            text(badge)
                .key(format!("instance-usage-{index}"))
                .font(crate::view::mono_ui())
                .color(t.text3),
        );
    }
    trailing.push(
        IconButton::new(&icons::TRASH_2)
            .variant(IconButtonVariant::GhostDanger)
            .label(format!("Remove {}", instance.name))
            .help("Remove provider")
            .on_press(move |s: &mut App| {
                if s.cmds
                    .send(crate::state::Cmd::RemoveProvider(name_remove.clone()))
                    .is_err()
                {
                    s.notices.push(crate::state::Notice {
                        text: "The agent connection is closed.".to_owned(),
                        kind: crate::state::NoticeKind::Error,
                    });
                }
            })
            .build(k),
    );
    row = row.child(action_slot(trailing));
    row
}

/// The add dialog, a window over the settings sheet: its catalog step
/// lists every provider kind with its icon, filtered by name and
/// access kind; the form step asks what the picked kind needs.
pub fn add_dialog(s: &App, t: &Theme, k: &Kit, layer: &mut Vec<El>) {
    let Some(add) = &s.settings.add else {
        return;
    };
    let body = if add.picking {
        provider_catalog(s, t, k, add)
    } else {
        provider_form(s, t, k, add)
    };
    Dialog::new("add-provider-dialog", "Add a provider")
        .open(true)
        .width(520.0)
        .height(520.0)
        .body_padded(false)
        .on_close(|s: &mut App| {
            cancel_provider_login(s);
            s.settings.add = None;
        })
        .child(body)
        .build(k, layer);
}

/// The catalog step: a filter field, access chips, one row per kind.
pub(super) fn provider_catalog(s: &App, t: &Theme, k: &Kit, add: &crate::state::AddProvider) -> El {
    let needle = s.settings.add_filter.text.to_lowercase();
    let mut list = col().key("provider-list").w_full().gap(2.0);
    let mut shown = 0;
    for (index, entry) in crate::state::PROVIDER_CATALOG.iter().enumerate() {
        let matches_access = add.access == 0 || (entry.access as usize) == add.access - 1;
        let haystack = format!("{} {}", entry.label, entry.kind).to_lowercase();
        if !matches_access || (!needle.is_empty() && !haystack.contains(&needle)) {
            continue;
        }
        shown += 1;
        let access = entry.access.label();
        list = list.child(
            row()
                .key(format!("provider-{index}"))
                .w_full()
                .padding(space::S2)
                .gap(space::S2)
                .center_y()
                .radius(radius::SM)
                .hover(t.elevated)
                .on_press(move |s: &mut App| {
                    cancel_provider_login(s);
                    if let Some(add) = s.settings.add.as_mut() {
                        add.picking = false;
                        add.kind = index;
                    }
                })
                .child(icon(entry.icon, 15.0).color(t.text2))
                .child(
                    col()
                        .gap(1.0)
                        .child(
                            text(entry.label.to_owned())
                                .font(type_::LABEL)
                                .color(t.text),
                        )
                        .child(
                            text(entry.kind.to_owned())
                                .font(crate::view::mono_ui())
                                .color(t.text3),
                        ),
                )
                .child(rune::el().grow(1.0).min_w(0.0))
                .child(text(access).font(type_::SECTION).color(t.text3)),
        );
    }
    let mut pane = col()
        .key("provider-catalog")
        .w_full()
        .h_full()
        .px(space::S3)
        .py(space::S3)
        .gap(space::S2)
        .child(
            TextInput::new(&s.settings.add_filter)
                .label("Filter")
                .placeholder("Filter providers…")
                .width(None)
                .on_edit(|s: &mut App| &mut s.settings.add_filter)
                .build(k)
                .key("provider-filter"),
        );
    pane = pane.child(
        row().key("access-chips").w_full().gap(4.0).children(
            crate::state::ACCESS_CHIPS
                .iter()
                .enumerate()
                .map(|(chip_index, (label, value))| {
                    let selected = add.access == *value;
                    el().key(format!("access-{chip_index}"))
                        .role("button")
                        .label(*label)
                        .h(32.0)
                        .px(space::S2)
                        .center_y()
                        .radius(radius::SM)
                        .fill(if selected { t.selection } else { t.elevated })
                        .border(1.0, if selected { t.accent } else { t.border })
                        .on_press(move |s: &mut App| {
                            if let Some(add) = s.settings.add.as_mut() {
                                add.access = *value;
                            }
                        })
                        .child(
                            text((*label).to_owned())
                                .font(type_::LABEL)
                                .color(if selected { t.accent_text } else { t.text2 }),
                        )
                })
                .collect::<Vec<El>>(),
        ),
    );
    pane = pane.child(
        col()
            .key("provider-scroll")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .scroll(rune::ScrollSpec::default())
            .child(list),
    );
    if shown == 0 {
        pane = pane.child(
            text("no provider matches")
                .font(type_::LABEL)
                .color(t.text3),
        );
    }
    pane
}

/// The form step: name, key, and a base URL for the kinds that take
/// one. The kind is fixed by the pick. ChatGPT and Copilot replace the
/// key field with the browser sign-in flow.
pub(super) fn provider_form(s: &App, t: &Theme, k: &Kit, add: &crate::state::AddProvider) -> El {
    let entry = PROVIDER_CATALOG
        .get(add.kind)
        .expect("the form only opens on a catalog pick");
    if let Some(login) = s.login.as_ref().filter(|login| login.kind == entry.kind) {
        return provider_login_form(t, k, entry, login);
    }
    let login_provider = provider_uses_login(entry.kind);
    let takes_base_url = KIND_TAKES_BASE_URL.contains(&entry.kind);
    let mut form = col()
        .key("provider-form")
        .w_full()
        .h_full()
        .px(space::S3)
        .py(space::S3)
        .gap(space::S3)
        .child(
            row()
                .w_full()
                .gap(space::S2)
                .center_y()
                .child(icon(entry.icon, 18.0).color(t.text2))
                .child(
                    text(format!("Add {}", entry.label))
                        .font(type_::TITLE)
                        .color(t.text),
                ),
        );
    form = form.child(
        field("Name", &add.name, "personal", t, |s| {
            &mut s
                .settings
                .add
                .as_mut()
                .expect("the provider form is open")
                .name
        })
        .w_full(),
    );
    if login_provider {
        form = form.child(
            text(format!(
                "{} signs in through your browser, so no API key is needed.",
                entry.label
            ))
            .font(type_::LABEL)
            .color(t.text3)
            .wrap(),
        );
    } else {
        let (label, placeholder) = if provider_is_local_server(entry.kind) {
            ("API key (optional)", "Optional bearer key")
        } else {
            ("API key", "sk-…")
        };
        form = form.child(
            field(label, &add.key, placeholder, t, |s| {
                &mut s
                    .settings
                    .add
                    .as_mut()
                    .expect("the provider form is open")
                    .key
            })
            .w_full(),
        );
    }
    let url_field = if takes_base_url {
        Some(("Base URL (optional)", "https://…"))
    } else {
        local_server_placeholder(entry.kind)
            .map(|placeholder| ("Server URL (optional)", placeholder))
    };
    if let Some((label, placeholder)) = url_field {
        form = form.child(
            field(label, &add.base_url, placeholder, t, |s| {
                &mut s
                    .settings
                    .add
                    .as_mut()
                    .expect("the provider form is open")
                    .base_url
            })
            .w_full(),
        );
    }
    if let Some(error) = &add.error {
        form = form.child(text(error.clone()).font(type_::LABEL).color(t.error).wrap());
    }
    let submit = if login_provider {
        Button::new("Sign in")
            .variant(ButtonVariant::Submit)
            .on_press(|s: &mut App| start_provider_login(s))
            .build(k)
    } else {
        Button::new("Save")
            .variant(ButtonVariant::Submit)
            .on_press(|s: &mut App| save_provider(s))
            .build(k)
    };
    form = form.child(
        row()
            .w_full()
            .pt(space::S2)
            .gap(space::S2)
            .child(
                Button::new("Back")
                    .variant(ButtonVariant::Ghost)
                    .on_press(|s: &mut App| {
                        if let Some(add) = s.settings.add.as_mut() {
                            add.picking = true;
                            add.error = None;
                        }
                    })
                    .build(k),
            )
            .child(rune::el().grow(1.0).min_w(0.0))
            .child(submit),
    );
    form
}

/// The browser sign-in stage: the flow's instruction, device code when
/// it has one, the Open browser and Copy link actions, and progress.
pub(super) fn provider_login_form(
    t: &Theme,
    k: &Kit,
    entry: &ProviderEntry,
    login: &ProviderLogin,
) -> El {
    let mut form = col()
        .key("provider-login")
        .w_full()
        .h_full()
        .px(space::S3)
        .py(space::S3)
        .gap(space::S3)
        .child(
            row()
                .key("provider-login-heading")
                .w_full()
                .gap(space::S2)
                .center_y()
                .child(icon(entry.icon, 18.0).color(t.text2))
                .child(
                    text(format!("Sign in to {}", entry.label))
                        .font(type_::TITLE)
                        .color(t.text),
                ),
        )
        .child(
            text(format!("Instance: {}", login.name))
                .key("provider-login-instance")
                .font(type_::LABEL)
                .color(t.text3),
        );
    if let Some(instruction) = &login.instruction {
        form = form.child(
            text(instruction.text.clone())
                .key("provider-login-instruction")
                .font(type_::LABEL)
                .color(t.text2)
                .wrap(),
        );
        if let Some(code) = &instruction.code {
            form = form.child(
                col()
                    .key("provider-login-code")
                    .w_full()
                    .padding(space::S3)
                    .gap(2.0)
                    .radius(radius::MD)
                    .fill(t.elevated)
                    .border(1.0, t.border)
                    .child(text("Code".to_owned()).font(type_::LABEL).color(t.text3))
                    .child(
                        text(code.clone())
                            .font(crate::view::mono_ui())
                            .color(t.accent_text),
                    ),
            );
        }
        if let Some(url) = &instruction.url {
            form = form.child(
                row()
                    .key("provider-login-link")
                    .w_full()
                    .gap(space::S2)
                    .center_y()
                    .child(
                        text(display_host(url).to_owned())
                            .font(type_::LABEL)
                            .color(t.text2)
                            .grow(1.0)
                            .min_w(0.0)
                            .truncate(),
                    )
                    .child(
                        Button::new("Open browser")
                            .variant(ButtonVariant::Outline)
                            .on_press(|s: &mut App, tx: &mut Tx| open_login_url(s, tx))
                            .build(k),
                    )
                    .child(
                        Button::new("Copy link")
                            .variant(ButtonVariant::Ghost)
                            .on_press(|s: &mut App, tx: &mut Tx| {
                                if let Some(url) = login_url(s) {
                                    tx.copy(url);
                                    if let Some(login) = s.login.as_mut() {
                                        login.notice = Some("Link copied.".to_owned());
                                    }
                                }
                            })
                            .build(k),
                    ),
            );
        }
    } else if login.error.is_none() {
        form = form.child(
            text("Starting sign in…".to_owned())
                .key("provider-login-starting")
                .font(type_::LABEL)
                .color(t.text3),
        );
    }
    if let Some(waiting) = &login.waiting {
        form = form.child(
            text(waiting.clone())
                .key("provider-login-waiting")
                .font(type_::LABEL)
                .color(t.text3)
                .wrap(),
        );
    }
    if let Some(error) = &login.error {
        form = form.child(
            text(error.clone())
                .key("provider-login-error")
                .font(type_::LABEL)
                .color(t.error)
                .wrap(),
        );
    }
    if let Some(notice) = &login.notice {
        form = form.child(
            text(notice.clone())
                .key("provider-login-notice")
                .font(type_::LABEL)
                .color(t.text3)
                .wrap(),
        );
    }
    form = form.child(rune::el().key("provider-login-spacer").grow(1.0));
    let mut actions = row()
        .key("provider-login-actions")
        .w_full()
        .gap(space::S2)
        .child(
            Button::new("Back")
                .variant(ButtonVariant::Ghost)
                .on_press(|s: &mut App| cancel_provider_login(s))
                .build(k),
        )
        .child(rune::el().grow(1.0).min_w(0.0));
    if login.error.is_some() {
        actions = actions.child(
            Button::new("Try again")
                .variant(ButtonVariant::Submit)
                .on_press(|s: &mut App| start_provider_login(s))
                .build(k),
        );
    }
    form.child(actions)
}

pub(super) fn display_host(url: &str) -> &str {
    let rest = url.split_once("://").map(|(_, rest)| rest).unwrap_or(url);
    rest.split(['/', '?', '#']).next().unwrap_or(rest)
}

pub(super) fn login_url(s: &App) -> Option<String> {
    s.login.as_ref()?.instruction.as_ref()?.url.clone()
}

pub(super) fn open_login_url(s: &mut App, tx: &mut Tx) {
    let Some(url) = login_url(s) else {
        return;
    };
    if let Err(err) = tx.open_url(&url)
        && let Some(login) = s.login.as_mut()
    {
        login.notice = Some(format!("Could not open the browser: {err}"));
    }
}

/// Starts the picked provider's browser sign-in on a worker thread.
/// Its updates land in `App::login`, drained once per frame.
pub(super) fn start_provider_login(s: &mut App) {
    let (kind, name) = {
        let Some(add) = s.settings.add.as_ref() else {
            return;
        };
        let kind = PROVIDER_CATALOG
            .get(add.kind)
            .map(|entry| entry.kind.to_owned())
            .unwrap_or_default();
        let name = add.name.text.trim().to_owned();
        (kind, name)
    };
    if !provider_uses_login(&kind) {
        return;
    }
    if name.is_empty() {
        if let Some(add) = s.settings.add.as_mut() {
            add.error = Some("Give the instance a name.".to_owned());
        }
        return;
    }
    if s.turn_pending() {
        if let Some(add) = s.settings.add.as_mut() {
            add.error = Some("Wait for the current turn before changing providers.".to_owned());
        }
        return;
    }
    if s.active_environment().is_some() && s.provider_rows.is_none() {
        if let Some(add) = s.settings.add.as_mut() {
            add.error = Some("Update the remote broker to manage its providers here.".to_owned());
        }
        return;
    }
    cancel_provider_login(s);
    let host_id = s.prefs.chatgpt_host_id.clone();
    match rhema_acp_client::login::start_provider_login(&kind, host_id, s.waker.clone()) {
        Ok(session) => {
            s.login = Some(ProviderLogin {
                kind,
                name,
                instruction: None,
                waiting: None,
                error: None,
                notice: None,
                session,
                opened: false,
            });
            if let Some(add) = s.settings.add.as_mut() {
                add.error = None;
            }
        }
        Err(err) => {
            if let Some(add) = s.settings.add.as_mut() {
                add.error = Some(err);
            }
        }
    }
}

/// Drains background sign-in updates into the window. Runs once per
/// frame; opening the browser is queued on the supplied `Tx`.
pub fn poll_login(s: &mut App, tx: &mut Tx) -> bool {
    let updates: Vec<LoginUpdate> = {
        let Some(login) = s.login.as_ref() else {
            return false;
        };
        let mut updates = Vec::new();
        while let Ok(update) = login.session.try_recv() {
            updates.push(update);
        }
        updates
    };
    if updates.is_empty() {
        return false;
    }
    for update in updates {
        apply_login_update(s, update, tx);
    }
    true
}

pub(super) fn apply_login_update(s: &mut App, update: LoginUpdate, tx: &mut Tx) {
    match update {
        LoginUpdate::Instruct(instruction) => {
            let url = instruction.url.clone();
            let should_open = if let Some(login) = s.login.as_mut() {
                login.instruction = Some(instruction);
                login.waiting = None;
                login.notice = None;
                if !login.opened && url.is_some() {
                    login.opened = true;
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if should_open
                && let Some(url) = url
                && let Err(err) = tx.open_url(&url)
                && let Some(login) = s.login.as_mut()
            {
                login.notice = Some(format!("Could not open the browser: {err}"));
            }
        }
        LoginUpdate::Waiting(text) => {
            if let Some(login) = s.login.as_mut() {
                login.waiting = Some(text);
                login.notice = None;
            }
        }
        LoginUpdate::Failed(message) => {
            if let Some(login) = s.login.as_mut() {
                login.error = Some(message);
                login.waiting = None;
                login.session.cancel();
            }
        }
        LoginUpdate::Completed(credential) => finish_provider_login(s, credential),
    }
}

pub(super) fn finish_provider_login(s: &mut App, credential: String) {
    let Some(mut login) = s.login.take() else {
        return;
    };
    login.session.cancel();
    if login.kind == "chatgpt"
        && s.prefs.chatgpt_host_id.is_none()
        && let Some(host_id) = rhema_acp_client::login::chatgpt_host_id(&credential)
    {
        s.prefs.chatgpt_host_id = Some(host_id);
        crate::save_ui_prefs(s);
    }
    if s.active_environment().is_some() && s.provider_rows.is_none() {
        if let Some(add) = s.settings.add.as_mut() {
            add.error = Some("Update the remote broker to manage its providers here.".to_owned());
        }
        return;
    }
    let command = crate::state::Cmd::AddProvider {
        name: login.name,
        kind: login.kind,
        key: credential,
        base_url: String::new(),
    };
    if s.cmds.send(command).is_ok() {
        s.settings.add = None;
    } else if let Some(add) = s.settings.add.as_mut() {
        add.error = Some("The agent connection is closed.".to_owned());
    }
}

pub(super) fn cancel_provider_login(s: &mut App) {
    if let Some(mut login) = s.login.take() {
        login.cancel();
    }
}

pub(super) fn field(
    label: &'static str,
    edit: &rune::TextEdit,
    placeholder: &str,
    t: &Theme,
    on_edit: fn(&mut App) -> &mut rune::TextEdit,
) -> El {
    TextField::new(label, edit)
        .placeholder(placeholder)
        .on_edit(on_edit)
        .build(&palette::kit(*t))
}

pub(super) fn save_provider(s: &mut App) {
    let (name, kind, key, base_url) = {
        let Some(add) = s.settings.add.as_ref() else {
            return;
        };
        let kind = PROVIDER_CATALOG
            .get(add.kind)
            .map(|entry| entry.kind.to_owned())
            .unwrap_or_default();
        let name = add.name.text.trim().to_owned();
        let key = add.key.text.trim().to_owned();
        let base_url = add.base_url.text.trim().to_owned();
        (name, kind, key, base_url)
    };
    if name.is_empty() {
        if let Some(add) = s.settings.add.as_mut() {
            add.error = Some("Give the instance a name.".to_owned());
        }
        return;
    }
    if provider_uses_login(&kind) {
        start_provider_login(s);
        return;
    }
    let needs_key = !provider_is_local_server(&kind);
    if needs_key && key.is_empty() {
        if let Some(add) = s.settings.add.as_mut() {
            add.error = Some("That provider needs an API key.".to_owned());
        }
        return;
    }
    if s.active_environment().is_some() && s.provider_rows.is_none() {
        if let Some(add) = s.settings.add.as_mut() {
            add.error = Some("Update the remote broker to manage its providers here.".to_owned());
        }
        return;
    }
    let command = crate::state::Cmd::AddProvider {
        name,
        kind,
        key,
        base_url,
    };
    if s.cmds.send(command).is_ok() {
        s.settings.add = None;
    } else if let Some(add) = s.settings.add.as_mut() {
        add.error = Some("The agent connection is closed.".to_owned());
    }
}
