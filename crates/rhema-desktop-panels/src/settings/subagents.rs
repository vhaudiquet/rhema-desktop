//! Subagents pane and its model picker.

use super::*;

// --- Subagents -----------------------------------------------------------

pub(super) fn subagents_pane(s: &App, t: &Theme, k: &Kit) -> El {
    if s.settings.subagent_model_picker {
        return subagent_model_picker(s, t, k);
    }
    let snapshot = capabilities_snapshot(s);
    let hint = "Parallel jobs and the model subagents run on.";
    let fixed = fixed_top().child(page_bar(hint, Vec::new(), t));
    let mut body = scroll_body();
    let Some(snapshot) = snapshot else {
        body = body.child(capabilities_unavailable(s, t));
        return capability_pane("subagents-pane", fixed, body);
    };
    let page = &snapshot.subagents;
    let cap_row = row()
        .key("subagents-cap")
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
                .child(
                    text("Maximum parallel subagents")
                        .font(ROW_TITLE)
                        .color(t.text),
                )
                .child(
                    text(format!(
                        "Between {} and {}. Default {}.",
                        page.min, page.max, page.default_max
                    ))
                    .font(ROW_DETAIL)
                    .color(t.text2),
                ),
        )
        .child(
            row()
                .gap(space::S2)
                .center_y()
                .child(
                    NumberField::new(&s.settings.subagent_jobs_field)
                        .label("Maximum parallel subagents")
                        .integer()
                        .min(page.min as f64)
                        .max(page.max as f64)
                        .step(1.0)
                        .width(Some(124.0))
                        .stepper(true)
                        .on_edit(|s: &mut App| &mut s.settings.subagent_jobs_field)
                        .on_change(|s: &mut App, value| {
                            if let Some(value) = value {
                                send_capability(
                                    s,
                                    crate::capabilities::Command::SetSubagentJobs {
                                        jobs: value.round().max(1.0) as usize,
                                    },
                                );
                            }
                        })
                        .build(k),
                )
                .child(if page.configured.is_none() {
                    text("Default").font(type_::LABEL).color(t.text3)
                } else {
                    el()
                }),
        );
    let model_value = page
        .model
        .clone()
        .unwrap_or_else(|| "Same as the session model".to_owned());
    let model_row = row()
        .key("subagents-model")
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
                .child(text("Default subagent model").font(ROW_TITLE).color(t.text))
                .child(
                    text(model_value)
                        .truncate()
                        .font(crate::view::mono_ui())
                        .color(t.text2),
                ),
        )
        .child(action_slot(vec![
            Button::new("Change")
                .variant(ButtonVariant::Outline)
                .on_press(|s: &mut App| {
                    s.settings.subagent_model_filter = rune::TextEdit::default();
                    s.settings.subagent_model_picker = true;
                    fetch_catalog(s);
                })
                .build(k),
        ]));
    body = body.child(section(
        t,
        "Subagents",
        vec![grouped(t, vec![cap_row, model_row])],
    ));
    capability_pane("subagents-pane", fixed, body)
}

pub(super) fn subagent_model_picker(s: &App, t: &Theme, k: &Kit) -> El {
    let fixed = fixed_top().child(page_bar(
        "The default model for new subagents.",
        vec![
            Button::new("Back")
                .variant(ButtonVariant::Outline)
                .icon(&icons::CHEVRON_LEFT)
                .on_press(|s: &mut App| s.settings.subagent_model_picker = false)
                .build(k),
        ],
        t,
    ));
    let filter = s.settings.subagent_model_filter.text.trim().to_lowercase();
    let mut body = scroll_body();
    let input = TextField::new("Filter models", &s.settings.subagent_model_filter)
        .placeholder("Filter models")
        .on_edit(|s: &mut App| &mut s.settings.subagent_model_filter)
        .build(k)
        .w_full();
    body = body.child(input);
    let current = capabilities_snapshot(s).and_then(|snap| snap.subagents.model);
    let session_row = row()
        .key("subagent-model-session")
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
                    text("Same as the session model")
                        .font(ROW_TITLE)
                        .color(t.text),
                )
                .child(
                    text("Subagents inherit the session's model.")
                        .font(ROW_DETAIL)
                        .color(t.text2),
                ),
        )
        .child(action_slot(vec![if current.is_none() {
            text("Active").font(type_::LABEL).color(t.accent_text)
        } else {
            Button::new("Use")
                .variant(ButtonVariant::Outline)
                .on_press(|s: &mut App| {
                    send_capability(
                        s,
                        crate::capabilities::Command::SetSubagentModel { model: None },
                    );
                    s.settings.subagent_model_picker = false;
                })
                .build(k)
        }]));
    body = body.child(section(
        t,
        "Default subagent model",
        vec![grouped(t, vec![session_row])],
    ));
    match &s.catalog {
        CatalogState::Idle | CatalogState::Fetching => {
            body = body.child(text("Loading models…").font(type_::LABEL).color(t.text3));
        }
        CatalogState::Failed(error) => {
            body = body.child(text(error.clone()).font(type_::LABEL).color(t.error).wrap());
        }
        CatalogState::Ready(rows) => {
            let visible: Vec<(usize, &crate::state::ModelRow)> = rows
                .iter()
                .enumerate()
                .filter(|(_, model)| {
                    filter.is_empty()
                        || model.card.display_name.to_lowercase().contains(&filter)
                        || model.card.id.to_lowercase().contains(&filter)
                        || model.instance.to_lowercase().contains(&filter)
                })
                .collect();
            if visible.is_empty() {
                body = body.child(section(
                    t,
                    "Models",
                    vec![empty_note("No model matches.", t)],
                ));
            } else {
                let list = visible
                    .into_iter()
                    .map(|(index, model)| {
                        let qualified = model.qualified();
                        let active = current.as_deref() == Some(qualified.as_str());
                        row()
                            .key(format!("subagent-model-{index}"))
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
                                        text(model.card.display_name.clone())
                                            .truncate()
                                            .font(ROW_TITLE)
                                            .color(t.text),
                                    )
                                    .child(
                                        text(qualified.clone())
                                            .truncate()
                                            .font(crate::view::mono_ui())
                                            .color(t.text2),
                                    ),
                            )
                            .child(action_slot(vec![if active {
                                text("Active").font(type_::LABEL).color(t.accent_text)
                            } else {
                                Button::new("Use")
                                    .variant(ButtonVariant::Outline)
                                    .on_press(move |s: &mut App| {
                                        send_capability(
                                            s,
                                            crate::capabilities::Command::SetSubagentModel {
                                                model: Some(qualified.clone()),
                                            },
                                        );
                                        s.settings.subagent_model_picker = false;
                                    })
                                    .build(k)
                            }]))
                    })
                    .collect::<Vec<El>>();
                body = body.child(section(t, "Models", vec![grouped(t, list)]));
            }
        }
    }
    capability_pane("subagent-model-pane", fixed, body)
}
