//! Sandbox pane, editor dialog and save handler.

use super::*;

// --- Sandbox -------------------------------------------------------------

pub(super) fn sandbox_pane(s: &App, t: &Theme, k: &Kit) -> El {
    let snapshot = capabilities_snapshot(s);
    let hint = format!("Where bash runs · {}", environment_scope(s));
    let mut actions = Vec::new();
    if snapshot.is_some() {
        actions.push(
            Button::new("Add sandbox")
                .variant(ButtonVariant::Outline)
                .icon(&icons::PLUS)
                .on_press(|s: &mut App| {
                    s.settings.sandbox_remove = None;
                    s.settings.sandbox_add = Some(crate::state::AddSandboxInstance::open());
                })
                .build(k),
        );
    }
    let fixed = fixed_top().child(page_bar(&hint, actions, t));
    let mut body = scroll_body();
    let Some(snapshot) = snapshot else {
        body = body.child(capabilities_unavailable(s, t));
        return capability_pane("sandbox-pane", fixed, body);
    };
    let page = &snapshot.sandbox;
    let warning = text("Sandbox backends are experimental.")
        .font(type_::LABEL)
        .color(t.warn)
        .wrap();
    let mut rows = Vec::new();
    let local_active = page.active.is_none() && page.kind == "local";
    rows.push(sandbox_row(
        s,
        t,
        k,
        0,
        "local",
        "This host".to_owned(),
        local_active,
        "local",
        None,
    ));
    let bwrap_active = page.active.is_none() && page.kind == "bwrap";
    rows.push(sandbox_row(
        s,
        t,
        k,
        1,
        "bubblewrap",
        format!(
            "bwrap · {}",
            bwrap_posture_detail(page.bwrap_host.as_deref(), page.bwrap_network)
        ),
        bwrap_active,
        "bwrap",
        None,
    ));
    for (offset, instance) in page.instances.iter().enumerate() {
        let detail = if instance.kind == "bwrap" {
            format!(
                "bwrap · {}",
                bwrap_posture_detail(instance.bwrap_host.as_deref(), instance.bwrap_network)
            )
        } else {
            let mut detail = instance.kind.clone();
            if let Some(target) = &instance.target {
                detail.push_str(&format!(" · {target}"));
            } else if instance.kind == "docker" || instance.kind == "lxd" {
                detail.push_str(" · named after this workspace");
            }
            if instance.vm {
                detail.push_str(" · vm");
            }
            detail
        };
        rows.push(sandbox_row(
            s,
            t,
            k,
            2 + offset,
            &instance.name,
            detail,
            instance.active && page.kind == instance.kind,
            &instance.kind,
            Some(&instance.name),
        ));
    }
    body = body.child(section(
        t,
        "Sandbox backends",
        vec![warning, grouped(t, rows)],
    ));
    capability_pane("sandbox-pane", fixed, body)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn sandbox_row(
    s: &App,
    t: &Theme,
    k: &Kit,
    index: usize,
    name: &str,
    detail: String,
    active: bool,
    kind: &str,
    remove: Option<&str>,
) -> El {
    let mut trailing = Vec::new();
    if active {
        trailing.push(text("Active").font(type_::LABEL).color(t.accent_text));
    } else {
        let kind = kind.to_owned();
        let instance = remove.map(str::to_owned);
        trailing.push(
            Button::new("Use")
                .variant(ButtonVariant::Outline)
                .on_press(move |s: &mut App| {
                    let command = match &instance {
                        Some(name) => crate::capabilities::Command::ActivateSandboxInstance {
                            name: name.clone(),
                        },
                        None => {
                            crate::capabilities::Command::SelectSandboxKind { kind: kind.clone() }
                        }
                    };
                    send_capability(s, command);
                })
                .build(k),
        );
    }
    if let Some(name) = remove {
        let confirming = s.settings.sandbox_remove.as_deref() == Some(name);
        if confirming {
            let name_owned = name.to_owned();
            trailing.push(
                Button::new("Confirm remove")
                    .variant(ButtonVariant::Danger)
                    .on_press(move |s: &mut App| {
                        send_capability(
                            s,
                            crate::capabilities::Command::RemoveSandbox {
                                name: name_owned.clone(),
                            },
                        );
                        s.settings.sandbox_remove = None;
                    })
                    .build(k),
            );
        } else {
            let name_owned = name.to_owned();
            trailing.push(
                IconButton::new(&icons::TRASH_2)
                    .variant(IconButtonVariant::GhostDanger)
                    .label(format!("Remove {name}"))
                    .help("Remove sandbox instance")
                    .on_press(move |s: &mut App| {
                        s.settings.sandbox_remove = Some(name_owned.clone());
                    })
                    .build(k),
            );
        }
    }
    row()
        .key(format!("sandbox-{index}-{name}"))
        .w_full()
        .px(16.0)
        .py(space::S3)
        .gap(space::S3)
        .center_y()
        .hover(t.row_hover)
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(
                    text(name.to_owned())
                        .truncate()
                        .font(ROW_TITLE)
                        .color(t.text),
                )
                .child(text(detail).truncate().font(ROW_DETAIL).color(t.text2)),
        )
        .child(action_slot(trailing))
}

pub(super) fn cap_field(
    label: &'static str,
    edit: &rune::TextEdit,
    placeholder: &str,
    t: &Theme,
    on_edit: fn(&mut App) -> &mut rune::TextEdit,
) -> El {
    field(label, edit, placeholder, t, on_edit).w_full()
}

pub(super) fn sandbox_dialog(s: &App, t: &Theme, k: &Kit, layer: &mut Vec<El>) {
    let Some(add) = &s.settings.sandbox_add else {
        return;
    };
    let kind = SANDBOX_CHOICES
        .get(add.kind)
        .map(|(_, value)| *value)
        .unwrap_or("bwrap");
    let mut form = col()
        .key("sandbox-instance-form")
        .w_full()
        .padding(space::S3)
        .gap(space::S3)
        .child(cap_field("Name", &add.name, "dev", t, |s| {
            &mut s
                .settings
                .sandbox_add
                .as_mut()
                .expect("the sandbox form is open")
                .name
        }))
        .child(
            row()
                .w_full()
                .center_y()
                .gap(space::S3)
                .child(text("Kind").font(type_::LABEL).color(t.text))
                .child(rune::el().grow(1.0).min_w(0.0))
                .child(choice_buttons(
                    s,
                    t,
                    "sandbox-kind",
                    SANDBOX_CHOICES,
                    |s: &mut App, _tx: &mut Tx, value| {
                        if let Some(add) = s.settings.sandbox_add.as_mut() {
                            add.kind = choice_index(SANDBOX_CHOICES, value);
                            add.error = None;
                        }
                    },
                    |s: &App, value| {
                        s.settings.sandbox_add.as_ref().is_some_and(|add| {
                            SANDBOX_CHOICES
                                .get(add.kind)
                                .is_some_and(|(_, known)| *known == value)
                        })
                    },
                )),
        );
    match kind {
        "bwrap" => {
            form = form
                .child(
                    row()
                        .w_full()
                        .center_y()
                        .gap(space::S3)
                        .child(text("Host access").font(type_::LABEL).color(t.text))
                        .child(rune::el().grow(1.0).min_w(0.0))
                        .child(choice_buttons(
                            s,
                            t,
                            "bwrap-host",
                            &[("Read-only", "ro"), ("None", "none"), ("Read-write", "rw")],
                            |s: &mut App, _tx: &mut Tx, value| {
                                if let Some(add) = s.settings.sandbox_add.as_mut() {
                                    add.host = match value {
                                        "none" => 1,
                                        "rw" => 2,
                                        _ => 0,
                                    };
                                }
                            },
                            |s: &App, value| {
                                s.settings.sandbox_add.as_ref().is_some_and(|add| {
                                    matches!((add.host, value), (0, "ro") | (1, "none") | (2, "rw"))
                                })
                            },
                        )),
                )
                .child(
                    row()
                        .w_full()
                        .center_y()
                        .gap(space::S3)
                        .child(text("Network").font(type_::LABEL).color(t.text))
                        .child(rune::el().grow(1.0).min_w(0.0))
                        .child(choice_buttons(
                            s,
                            t,
                            "bwrap-network",
                            &[("On", "on"), ("Off", "off")],
                            |s: &mut App, _tx: &mut Tx, value| {
                                if let Some(add) = s.settings.sandbox_add.as_mut() {
                                    add.network = value == "on";
                                }
                            },
                            |s: &App, value| {
                                s.settings
                                    .sandbox_add
                                    .as_ref()
                                    .is_some_and(|add| add.network == (value == "on"))
                            },
                        )),
                );
        }
        "docker" | "lxd" | "ssh" => {
            let placeholder = match kind {
                "docker" => "Container name (optional)",
                "lxd" => "Instance name (optional)",
                _ => "user@host",
            };
            form = form.child(cap_field(
                match kind {
                    "docker" => "Container",
                    "lxd" => "LXD instance",
                    _ => "SSH destination",
                },
                &add.target,
                placeholder,
                t,
                |s| {
                    &mut s
                        .settings
                        .sandbox_add
                        .as_mut()
                        .expect("the sandbox form is open")
                        .target
                },
            ));
            if kind == "lxd" {
                form = form.child(
                    row()
                        .w_full()
                        .center_y()
                        .gap(space::S3)
                        .child(text("Type").font(type_::LABEL).color(t.text))
                        .child(rune::el().grow(1.0).min_w(0.0))
                        .child(choice_buttons(
                            s,
                            t,
                            "lxd-type",
                            &[("Container", "container"), ("VM", "vm")],
                            |s: &mut App, _tx: &mut Tx, value| {
                                if let Some(add) = s.settings.sandbox_add.as_mut() {
                                    add.vm = value == "vm";
                                }
                            },
                            |s: &App, value| {
                                s.settings
                                    .sandbox_add
                                    .as_ref()
                                    .is_some_and(|add| add.vm == (value == "vm"))
                            },
                        )),
                );
            }
        }
        "ecrou" => {
            form = form.child(
                text("Runs each command in a microVM with the default ecrou image.")
                    .font(type_::LABEL)
                    .color(t.text3)
                    .wrap(),
            );
        }
        _ => {}
    }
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
                    .on_press(|s: &mut App| s.settings.sandbox_add = None)
                    .build(k),
            )
            .child(
                Button::new("Add sandbox")
                    .variant(ButtonVariant::Submit)
                    .on_press(|s: &mut App| save_sandbox(s))
                    .build(k),
            ),
    );
    Dialog::new("add-sandbox-dialog", "Add sandbox")
        .open(true)
        .width(600.0)
        .fit()
        .body_scrollable(true)
        .on_close(|s: &mut App| s.settings.sandbox_add = None)
        .child(form)
        .build(k, layer);
}

pub(super) fn save_sandbox(s: &mut App) {
    let result = (|| {
        let add = s
            .settings
            .sandbox_add
            .as_ref()
            .expect("the save button only exists in the form");
        let name = add.name.text.trim().to_lowercase();
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
        {
            return Err(
                "Use lowercase letters, digits, hyphens, or underscores for the name.".to_owned(),
            );
        }
        if capabilities_snapshot(s).is_some_and(|snapshot| {
            snapshot
                .sandbox
                .instances
                .iter()
                .any(|row| row.name == name)
        }) {
            return Err("A sandbox instance with that name already exists.".to_owned());
        }
        let kind = SANDBOX_CHOICES
            .get(add.kind)
            .map(|(_, value)| value.to_string())
            .unwrap_or_else(|| "bwrap".to_owned());
        let target = add.target.text.trim().to_owned();
        let target = (!target.is_empty()).then_some(target);
        if kind == "ssh" && target.is_none() {
            return Err("Enter the SSH destination.".to_owned());
        }
        let host = match add.host {
            1 => Some("none".to_owned()),
            2 => Some("rw".to_owned()),
            _ => Some("ro".to_owned()),
        };
        let is_bwrap = kind == "bwrap";
        let is_lxd = kind == "lxd";
        let command = crate::capabilities::Command::AddSandbox {
            name,
            kind,
            target: (!is_bwrap).then_some(target).flatten(),
            vm: (is_lxd && add.vm).then_some(true),
            host: is_bwrap.then_some(host).flatten(),
            network: is_bwrap.then_some(add.network),
        };
        Ok(command)
    })();
    match result {
        Ok(command) => {
            if send_capability(s, command) {
                s.settings.sandbox_add = None;
            } else if let Some(add) = s.settings.sandbox_add.as_mut() {
                add.error = Some("The agent connection is closed.".to_owned());
            }
        }
        Err(error) => {
            if let Some(add) = s.settings.sandbox_add.as_mut() {
                add.error = Some(error);
            }
        }
    }
}
