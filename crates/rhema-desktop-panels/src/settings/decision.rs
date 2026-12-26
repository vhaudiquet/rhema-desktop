//! Decision model pane, editor dialog and save handler.

use super::*;

// --- Decision models -----------------------------------------------------

pub(super) fn decision_pane(s: &App, t: &Theme, k: &Kit) -> El {
    let snapshot = capabilities_snapshot(s);
    let hint = "Decision models answer decide calls. The default serves every call.";
    let mut actions = Vec::new();
    if snapshot.is_some() {
        actions.push(
            Button::new("Add model")
                .variant(ButtonVariant::Outline)
                .icon(&icons::PLUS)
                .on_press(|s: &mut App| {
                    s.settings.decision_remove = None;
                    s.settings.decision_add = Some(crate::state::AddDecision::open());
                })
                .build(k),
        );
    }
    let fixed = fixed_top().child(page_bar(hint, actions, t));
    let mut body = scroll_body();
    let Some(snapshot) = snapshot else {
        body = body.child(capabilities_unavailable(s, t));
        return capability_pane("decision-pane", fixed, body);
    };
    let page = &snapshot.decision;
    let toggle = !page.enabled;
    let toggle_row = row()
        .key("decision-toggle")
        .w_full()
        .px(16.0)
        .py(space::S3)
        .gap(space::S3)
        .center_y()
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(text("Decision models").font(ROW_TITLE).color(t.text))
                .child(
                    text("Off keeps the instances stored without the decide macro.")
                        .font(ROW_DETAIL)
                        .color(t.text2),
                ),
        )
        .child(action_slot(vec![
            Switch::new(page.enabled)
                .control_size(ControlSize::Small)
                .flat()
                .label("Enable decision models")
                .hide_label()
                .on_toggle(move |s: &mut App| {
                    send_capability(
                        s,
                        crate::capabilities::Command::SetDecisionEnabled { enabled: toggle },
                    );
                })
                .build(k),
        ]));
    body = body.child(section(
        t,
        "Decision models",
        vec![grouped(t, vec![toggle_row])],
    ));
    if page.instances.is_empty() {
        body = body.child(section(
            t,
            "Decision providers",
            vec![empty_note(
                "No decision models in this profile. Use Add model to connect one.",
                t,
            )],
        ));
        return capability_pane("decision-pane", fixed, body);
    }
    let rows = page
        .instances
        .iter()
        .enumerate()
        .map(|(index, model)| {
            let mut detail = format!("{} · {}", model.kind, model.model);
            if let Some(url) = &model.base_url {
                detail.push_str(&format!(" · {url}"));
            }
            let mut trailing = Vec::new();
            if !model.keyed {
                trailing.push(text("No key").font(type_::LABEL).color(t.warn));
            }
            if model.default {
                trailing.push(text("Default").font(type_::LABEL).color(t.accent_text));
            } else {
                let name = model.name.clone();
                trailing.push(
                    Button::new("Set default")
                        .variant(ButtonVariant::Outline)
                        .on_press(move |s: &mut App| {
                            send_capability(
                                s,
                                crate::capabilities::Command::SetDefaultDecision {
                                    name: name.clone(),
                                },
                            );
                        })
                        .build(k),
                );
            }
            let confirming = s.settings.decision_remove.as_deref() == Some(model.name.as_str());
            if confirming {
                let name = model.name.clone();
                trailing.push(
                    Button::new("Confirm remove")
                        .variant(ButtonVariant::Danger)
                        .on_press(move |s: &mut App| {
                            send_capability(
                                s,
                                crate::capabilities::Command::RemoveDecision { name: name.clone() },
                            );
                            s.settings.decision_remove = None;
                        })
                        .build(k),
                );
            } else {
                let name = model.name.clone();
                trailing.push(
                    IconButton::new(&icons::TRASH_2)
                        .variant(IconButtonVariant::GhostDanger)
                        .label(format!("Remove {}", model.name))
                        .help("Remove decision model")
                        .on_press(move |s: &mut App| {
                            s.settings.decision_remove = Some(name.clone());
                        })
                        .build(k),
                );
            }
            row()
                .key(format!("decision-{index}"))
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
                            text(model.name.clone())
                                .truncate()
                                .font(ROW_TITLE)
                                .color(t.text),
                        )
                        .child(text(detail).truncate().font(ROW_DETAIL).color(t.text2)),
                )
                .child(action_slot(trailing))
        })
        .collect::<Vec<El>>();
    body = body.child(section(t, "Decision providers", vec![grouped(t, rows)]));
    capability_pane("decision-pane", fixed, body)
}

pub(super) fn decision_dialog(s: &App, t: &Theme, k: &Kit, layer: &mut Vec<El>) {
    let Some(add) = &s.settings.decision_add else {
        return;
    };
    let kind = DECISION_CHOICES
        .get(add.kind)
        .map(|(_, value)| *value)
        .unwrap_or("jev");
    let model_placeholder = match kind {
        "clef" => "clef or clef-flash",
        "openrouter" => "typesafe/jev-1.14",
        "opencode" => "jev-1.14",
        _ => "jev-latest",
    };
    let key_label = if kind == "clef" {
        "Cloudflare API token"
    } else {
        "API key"
    };
    let mut form = col()
        .key("decision-form")
        .w_full()
        .padding(space::S3)
        .gap(space::S3)
        .child(cap_field("Name", &add.name, "jev-fast", t, |s| {
            &mut s
                .settings
                .decision_add
                .as_mut()
                .expect("the decision model form is open")
                .name
        }))
        .child(
            row()
                .w_full()
                .center_y()
                .gap(space::S3)
                .child(text("Provider").font(type_::LABEL).color(t.text))
                .child(rune::el().grow(1.0).min_w(0.0))
                .child(choice_buttons(
                    s,
                    t,
                    "decision-kind",
                    DECISION_CHOICES,
                    |s: &mut App, _tx: &mut Tx, value| {
                        if let Some(add) = s.settings.decision_add.as_mut() {
                            add.kind = choice_index(DECISION_CHOICES, value);
                            add.error = None;
                        }
                    },
                    |s: &App, value| {
                        s.settings.decision_add.as_ref().is_some_and(|add| {
                            DECISION_CHOICES
                                .get(add.kind)
                                .is_some_and(|(_, known)| *known == value)
                        })
                    },
                )),
        )
        .child(cap_field(key_label, &add.key, "API key", t, |s| {
            &mut s
                .settings
                .decision_add
                .as_mut()
                .expect("the decision model form is open")
                .key
        }))
        .child(cap_field(
            "Model (optional)",
            &add.model,
            model_placeholder,
            t,
            |s| {
                &mut s
                    .settings
                    .decision_add
                    .as_mut()
                    .expect("the decision model form is open")
                    .model
            },
        ));
    if kind == "clef" {
        form = form.child(cap_field(
            "Cloudflare account ID",
            &add.account_id,
            "Account ID",
            t,
            |s| {
                &mut s
                    .settings
                    .decision_add
                    .as_mut()
                    .expect("the decision model form is open")
                    .account_id
            },
        ));
    }
    form = form.child(cap_field(
        "Base URL (optional)",
        &add.base_url,
        "Vendor default",
        t,
        |s| {
            &mut s
                .settings
                .decision_add
                .as_mut()
                .expect("the decision model form is open")
                .base_url
        },
    ));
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
                    .on_press(|s: &mut App| s.settings.decision_add = None)
                    .build(k),
            )
            .child(
                Button::new("Add model")
                    .variant(ButtonVariant::Submit)
                    .on_press(|s: &mut App| save_decision(s))
                    .build(k),
            ),
    );
    Dialog::new("add-decision-dialog", "Add decision model")
        .open(true)
        .width(560.0)
        .fit()
        .body_scrollable(true)
        .on_close(|s: &mut App| s.settings.decision_add = None)
        .child(form)
        .build(k, layer);
}

pub(super) fn save_decision(s: &mut App) {
    let result = (|| {
        let add = s
            .settings
            .decision_add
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
                .decision
                .instances
                .iter()
                .any(|row| row.name == name)
        }) {
            return Err("A decision model with that name already exists.".to_owned());
        }
        let kind = DECISION_CHOICES
            .get(add.kind)
            .map(|(_, value)| value.to_string())
            .unwrap_or_else(|| "jev".to_owned());
        let key = add.key.text.trim().to_owned();
        if key.is_empty() {
            return Err("Enter the API key.".to_owned());
        }
        let model = add.model.text.trim().to_owned();
        let account_id = add.account_id.text.trim().to_owned();
        if kind == "clef"
            && account_id.is_empty()
            && !std::env::var("CLOUDFLARE_ACCOUNT_ID")
                .ok()
                .is_some_and(|value| !value.trim().is_empty())
        {
            return Err("Clef needs a Cloudflare account ID.".to_owned());
        }
        let base_url = add.base_url.text.trim().to_owned();
        Ok(crate::capabilities::Command::AddDecision {
            name,
            kind,
            key,
            model: (!model.is_empty()).then_some(model),
            account_id: (!account_id.is_empty()).then_some(account_id),
            base_url: (!base_url.is_empty()).then_some(base_url),
        })
    })();
    match result {
        Ok(command) => {
            if send_capability(s, command) {
                s.settings.decision_add = None;
            } else if let Some(add) = s.settings.decision_add.as_mut() {
                add.error = Some("The agent connection is closed.".to_owned());
            }
        }
        Err(error) => {
            if let Some(add) = s.settings.decision_add.as_mut() {
                add.error = Some(error);
            }
        }
    }
}
