//! Environments pane, row actions, editor dialog and validation.

use super::*;

// --- Environments --------------------------------------------------------

pub(super) fn environments_pane(s: &App, t: &Theme, k: &Kit) -> El {
    let mut actions = Vec::new();
    if s.environment_connecting {
        actions.push(text("Connecting…").font(type_::LABEL).color(t.text3));
    }
    actions.push(
        Button::new("Add environment")
            .variant(ButtonVariant::Outline)
            .icon(&icons::PLUS)
            .on_press(|s: &mut App| {
                s.settings.environment_add = Some(crate::state::AddEnvironment::default());
            })
            .build(k),
    );
    let mut fixed = fixed_top().child(page_bar(
        "Attach over SSH. Closing the window detaches; remote turns and jobs keep running.",
        actions,
        t,
    ));
    if let Some(error) = &s.settings.environment_error {
        fixed = fixed.child(text(error.clone()).font(type_::LABEL).color(t.error).wrap());
    }
    let mut rows = vec![environment_row(
        s,
        t,
        k,
        "environment-local".to_owned(),
        "This machine".to_owned(),
        "Local rhema process".to_owned(),
        s.prefs.active_environment.is_none(),
        None,
    )];
    for (index, environment) in s.prefs.environments.iter().enumerate() {
        let name = environment.name.clone();
        rows.push(environment_row(
            s,
            t,
            k,
            format!("environment-{index}"),
            name.clone(),
            environment.host.clone(),
            s.prefs.active_environment.as_deref() == Some(name.as_str()),
            Some(environment.clone()),
        ));
    }
    let body = scroll_body().child(section(t, "Environments", vec![grouped(t, rows)]));
    col()
        .key("environments-pane")
        .w_full()
        .h_full()
        .min_h(0.0)
        .child(fixed)
        .child(body)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn environment_row(
    s: &App,
    t: &Theme,
    k: &Kit,
    key: String,
    name: String,
    secondary: String,
    selected: bool,
    environment: Option<crate::remote::RemoteEnvironment>,
) -> El {
    let connected = selected && !s.environment_connecting && s.backend.is_some();
    let connecting = selected && !connected && s.environment_connecting;
    let target = environment
        .as_ref()
        .map(|environment| environment.name.clone());
    let glyph = environment.as_ref().map(|environment| {
        icon(
            icons::environment_icon(&environment.icon).unwrap_or(&icons::GLOBE),
            16.0,
        )
        .color(t.text3)
    });
    let remove_name = name.clone();
    let edit_name = name.clone();
    let mut trailing = Vec::new();
    if connected {
        trailing.push(text("Connected").font(type_::LABEL).color(t.ok));
    } else if connecting {
        trailing.push(text("Connecting…").font(type_::LABEL).color(t.text3));
    } else if selected {
        trailing.push(text("Not connected").font(type_::LABEL).color(t.error));
    }
    if !connected {
        trailing.push(
            Button::new("Attach")
                .variant(ButtonVariant::Outline)
                .disabled(s.environment_connecting)
                .on_press(move |s: &mut App| select_environment(s, target.clone()))
                .build(k),
        );
    }
    if let Some(edit) = environment {
        trailing.push(
            IconButton::new(&icons::FILE_PEN)
                .variant(IconButtonVariant::Ghost)
                .label(format!("Edit {edit_name}"))
                .help("Edit environment")
                .on_press(move |s: &mut App| {
                    s.settings.environment_error = None;
                    s.settings.environment_add =
                        Some(crate::state::AddEnvironment::from_environment(&edit));
                })
                .build(k),
        );
        trailing.push(
            IconButton::new(&icons::TRASH_2)
                .variant(IconButtonVariant::GhostDanger)
                .label(format!("Remove {remove_name}"))
                .help("Remove environment")
                .on_press(move |s: &mut App| remove_environment(s, &remove_name))
                .build(k),
        );
    }
    let identity = col()
        .grow(1.0)
        .min_w(0.0)
        .gap(2.0)
        .child(text(name).truncate().font(ROW_TITLE).color(t.text))
        .child(
            text(secondary)
                .truncate()
                .font(crate::view::mono_ui())
                .color(t.text3),
        );
    let identity = if let Some(glyph) = glyph {
        row()
            .grow(1.0)
            .min_w(0.0)
            .gap(space::S2)
            .center_y()
            .child(glyph)
            .child(identity)
    } else {
        identity
    };
    row()
        .key(key)
        .w_full()
        .px(16.0)
        .py(space::S3)
        .gap(space::S3)
        .center_y()
        .hover(t.row_hover)
        .child(identity)
        .child(action_slot(trailing))
}

pub(crate) fn select_environment(s: &mut App, target: Option<String>) {
    if s.environment_connecting && s.environment_connecting_target == target {
        // The same switch is already in flight; a second click must not
        // restart the attach under it.
        return;
    }
    // A different target while connecting supersedes: the worker starts
    // this attach at once and the attach in flight retires in the
    // background, so a dead dial never holds the next click hostage.
    s.reconnect_attempt = 0;
    s.reconnect_due = None;
    s.environment_connecting = true;
    s.environment_connecting_target = target.clone();
    s.settings.environment_error = None;
    if s.cmds
        .send(crate::state::Cmd::SelectEnvironment(target))
        .is_err()
    {
        s.environment_connecting = false;
        s.environment_connecting_target = None;
        s.settings.environment_error = Some("The agent connection is closed.".to_owned());
    }
}

pub(super) fn remove_environment(s: &mut App, name: &str) {
    let mut updated = s.prefs.environments.clone();
    updated.retain(|environment| environment.name.as_str() != name);
    let previous = s.prefs.clone();
    s.prefs.environments = updated.clone();
    rhema_acp_client::config::retain_model_scopes(&mut s.prefs);
    s.settings.environment_error = None;
    if s.cmds
        .send(crate::state::Cmd::EnvironmentsChanged(updated))
        .is_err()
    {
        // The broker never saw the removal; a later prefs save would
        // otherwise delete it from disk anyway.
        s.prefs = previous;
        s.settings.environment_error = Some("The agent connection is closed.".to_owned());
    }
}

pub(super) fn environment_dialog(s: &App, t: &Theme, k: &Kit, layer: &mut Vec<El>) {
    let Some(add) = &s.settings.environment_add else {
        return;
    };
    let editing = add.original_name.is_some();
    let mut form = col()
        .key("environment-form")
        .w_full()
        .padding(space::S3)
        .gap(space::S3)
        .child(environment_field("Name", &add.name, "dev-box", t, |add| {
            &mut add.name
        }))
        .child(environment_icon_field(&add.icon, t))
        .child(environment_field(
            "SSH destination",
            &add.host,
            "user@example.com",
            t,
            |add| &mut add.host,
        ))
        .child(environment_field(
            "Port (optional)",
            &add.port,
            "22",
            t,
            |add| &mut add.port,
        ))
        .child(environment_field(
            "Identity file (optional)",
            &add.identity_file,
            "~/.ssh/id_ed25519",
            t,
            |add| &mut add.identity_file,
        ))
        .child(
            text("SSH uses your existing config, agent, and keys. No password is stored.")
                .font(type_::LABEL)
                .color(t.text3)
                .wrap(),
        );
    if let Some(error) = &add.error {
        form = form.child(text(error.clone()).font(type_::LABEL).color(t.error).wrap());
    }
    form = form.child(
        row()
            .w_full()
            .pt(space::S2)
            .gap(space::S2)
            .child(rune::el().grow(1.0).min_w(0.0))
            .child(
                Button::new("Cancel")
                    .variant(ButtonVariant::Ghost)
                    .on_press(|s: &mut App| s.settings.environment_add = None)
                    .build(k),
            )
            .child(
                Button::new("Save")
                    .variant(ButtonVariant::Submit)
                    .on_press(|s: &mut App| save_environment(s))
                    .build(k),
            ),
    );
    Dialog::new(
        "add-environment-dialog",
        if editing {
            "Edit environment"
        } else {
            "Add environment"
        },
    )
    .open(true)
    .width(560.0)
    .fit()
    .body_scrollable(true)
    .on_close(|s: &mut App| s.settings.environment_add = None)
    .child(form)
    .build(k, layer);
}

pub(super) fn environment_icon_field(selected: &str, t: &Theme) -> El {
    col()
        .key("environment-icon-field")
        .w_full()
        .gap(space::S2)
        .child(text("Title bar icon").font(type_::LABEL).color(t.text2))
        .child(
            row()
                .gap(space::S2)
                .children(crate::remote::ENVIRONMENT_ICONS.iter().map(|name| {
                    let icon_name = (*name).to_owned();
                    let label_name = icon_name.clone();
                    let is_selected = selected == icon_name;
                    el().key(format!("environment-icon-{icon_name}"))
                        .role("button")
                        .label(format!("Use {label_name} icon"))
                        .size(32.0, 32.0)
                        .center()
                        .radius(radius::SM)
                        .fill(if is_selected {
                            t.accent
                        } else {
                            Color::TRANSPARENT
                        })
                        .hover(if is_selected { t.accent } else { t.elevated })
                        .on_press(move |s: &mut App| {
                            if let Some(add) = s.settings.environment_add.as_mut() {
                                add.icon = icon_name.clone();
                            }
                        })
                        .child(
                            icon(
                                icons::environment_icon(name).expect("the icon list has a glyph"),
                                17.0,
                            )
                            .color(if is_selected {
                                t.on_accent
                            } else {
                                t.text2
                            }),
                        )
                })),
        )
}

pub(super) fn environment_field(
    label: &'static str,
    edit: &rune::TextEdit,
    placeholder: &str,
    t: &Theme,
    on_edit: fn(&mut crate::state::AddEnvironment) -> &mut rune::TextEdit,
) -> El {
    TextField::new(label, edit)
        .placeholder(placeholder)
        .on_edit(move |s: &mut App| {
            on_edit(
                s.settings
                    .environment_add
                    .as_mut()
                    .expect("the environment form is open"),
            )
        })
        .build(&palette::kit(*t))
        .w_full()
}

pub(super) fn save_environment(s: &mut App) {
    let result = (|| {
        let add = s
            .settings
            .environment_add
            .as_ref()
            .expect("the save button only exists in the form");
        let original_name = add.original_name.clone();
        let name = add.name.text.trim().to_owned();
        let host = add.host.text.trim().to_owned();
        let port = add.port.text.trim().to_owned();
        let identity_file = add.identity_file.text.trim().to_owned();
        if name.is_empty() {
            return Err("Enter an environment name.".to_owned());
        }
        if host.is_empty() {
            return Err("Enter an SSH destination.".to_owned());
        }
        let port = if port.is_empty() {
            None
        } else {
            Some(
                port.parse::<u16>()
                    .map_err(|_| "Enter a valid port number.".to_owned())?,
            )
        };
        let environment = crate::remote::RemoteEnvironment {
            name,
            icon: add.icon.clone(),
            host,
            port,
            identity_file: (!identity_file.is_empty())
                .then(|| std::path::PathBuf::from(identity_file)),
            ..crate::remote::RemoteEnvironment::empty()
        };
        environment.validate().map_err(|error| error.to_string())?;
        validate_environment_uniqueness(s, &environment, original_name.as_deref())?;
        Ok((original_name, environment))
    })();
    match result {
        Ok((original_name, environment)) => {
            let rename = original_name
                .as_ref()
                .map(|original_name| (original_name.clone(), environment.name.clone()));
            // Stage the added list but do not commit it to the prefs until
            // the backend accepted the command; a failed send must not leave
            // a phantom environment that persists and blocks a retry.
            let added = original_name.is_none().then(|| {
                let mut environments = s.prefs.environments.clone();
                environments.push(environment.clone());
                environments
            });
            let command = if let Some(original_name) = original_name {
                crate::state::Cmd::EditEnvironment {
                    original_name,
                    environment,
                }
            } else {
                crate::state::Cmd::EnvironmentsChanged(added.clone().unwrap_or_default())
            };
            if s.cmds.send(command).is_err() {
                if let Some(add) = s.settings.environment_add.as_mut() {
                    add.error = Some("The agent connection is closed.".to_owned());
                }
            } else {
                if let Some(environments) = added {
                    s.prefs.environments = environments;
                }
                if let Some((original_name, new_name)) = rename {
                    rhema_acp_client::config::rename_model_scope(
                        &mut s.prefs,
                        &original_name,
                        &new_name,
                    );
                }
                s.settings.environment_add = None;
            }
        }
        Err(error) => {
            if let Some(add) = s.settings.environment_add.as_mut() {
                add.error = Some(error);
            }
        }
    }
}

pub(super) fn validate_environment_uniqueness(
    s: &App,
    environment: &crate::remote::RemoteEnvironment,
    original_name: Option<&str>,
) -> Result<(), String> {
    if s.prefs.environments.iter().any(|existing| {
        Some(existing.name.as_str()) != original_name && existing.name == environment.name
    }) {
        return Err("An environment with that name already exists.".to_owned());
    }
    if s.prefs.environments.iter().any(|existing| {
        Some(existing.name.as_str()) != original_name
            && existing.host == environment.host
            && existing.port == environment.port
    }) {
        return Err("An environment for that SSH host and port already exists.".to_owned());
    }
    Ok(())
}
