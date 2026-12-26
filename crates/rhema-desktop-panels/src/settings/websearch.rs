//! Web search providers pane, editor dialog and save handler.

use super::*;

// --- Web search ----------------------------------------------------------

pub(super) fn websearch_pane(s: &App, t: &Theme, k: &Kit) -> El {
    let snapshot = capabilities_snapshot(s);
    let hint = "Search providers are tried in order; the first that succeeds answers.";
    let mut actions = Vec::new();
    if snapshot.is_some() {
        actions.push(
            Button::new("Add provider")
                .variant(ButtonVariant::Outline)
                .icon(&icons::PLUS)
                .on_press(|s: &mut App| {
                    s.settings.websearch_remove = None;
                    s.settings.websearch_add = Some(crate::state::AddWebSearch::open());
                })
                .build(k),
        );
    }
    let fixed = fixed_top().child(page_bar(hint, actions, t));
    let mut body = scroll_body();
    let Some(snapshot) = snapshot else {
        body = body.child(capabilities_unavailable(s, t));
        return capability_pane("websearch-pane", fixed, body);
    };
    let page = &snapshot.websearch;
    let toggle = !page.enabled;
    let toggle_row = row()
        .key("websearch-toggle")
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
                .child(text("Web search").font(ROW_TITLE).color(t.text))
                .child(
                    text("Off keeps the providers stored without the search macro.")
                        .font(ROW_DETAIL)
                        .color(t.text2),
                ),
        )
        .child(action_slot(vec![
            Switch::new(page.enabled)
                .control_size(ControlSize::Small)
                .flat()
                .label("Enable web search")
                .hide_label()
                .on_toggle(move |s: &mut App| {
                    send_capability(
                        s,
                        crate::capabilities::Command::SetWebsearchEnabled { enabled: toggle },
                    );
                })
                .build(k),
        ]));
    body = body.child(section(t, "Web search", vec![grouped(t, vec![toggle_row])]));
    if page.instances.is_empty() {
        body = body.child(section(
            t,
            "Provider chain",
            vec![empty_note(
                "No providers in this profile. Use Add provider to connect one.",
                t,
            )],
        ));
        return capability_pane("websearch-pane", fixed, body);
    }
    let rows = page
        .instances
        .iter()
        .enumerate()
        .map(|(index, provider)| {
            let mut trailing = Vec::new();
            if provider.ordered {
                trailing.push(
                    Button::new("Up")
                        .variant(ButtonVariant::Ghost)
                        .disabled(index == 0)
                        .on_press({
                            let name = provider.name.clone();
                            move |s: &mut App| {
                                send_capability(
                                    s,
                                    crate::capabilities::Command::MoveWebsearch {
                                        name: name.clone(),
                                        up: true,
                                    },
                                );
                            }
                        })
                        .build(k),
                );
                trailing.push(
                    Button::new("Down")
                        .variant(ButtonVariant::Ghost)
                        .disabled(
                            index + 1 >= page.instances.iter().filter(|row| row.ordered).count(),
                        )
                        .on_press({
                            let name = provider.name.clone();
                            move |s: &mut App| {
                                send_capability(
                                    s,
                                    crate::capabilities::Command::MoveWebsearch {
                                        name: name.clone(),
                                        up: false,
                                    },
                                );
                            }
                        })
                        .build(k),
                );
            } else {
                trailing.push(
                    Button::new("Add to chain")
                        .variant(ButtonVariant::Outline)
                        .on_press({
                            let name = provider.name.clone();
                            move |s: &mut App| {
                                send_capability(
                                    s,
                                    crate::capabilities::Command::MoveWebsearch {
                                        name: name.clone(),
                                        up: true,
                                    },
                                );
                            }
                        })
                        .build(k),
                );
            }
            let confirming = s.settings.websearch_remove.as_deref() == Some(provider.name.as_str());
            if confirming {
                let name = provider.name.clone();
                trailing.push(
                    Button::new("Confirm remove")
                        .variant(ButtonVariant::Danger)
                        .on_press(move |s: &mut App| {
                            send_capability(
                                s,
                                crate::capabilities::Command::RemoveWebsearch {
                                    name: name.clone(),
                                },
                            );
                            s.settings.websearch_remove = None;
                        })
                        .build(k),
                );
            } else {
                let name = provider.name.clone();
                trailing.push(
                    IconButton::new(&icons::TRASH_2)
                        .variant(IconButtonVariant::GhostDanger)
                        .label(format!("Remove {}", provider.name))
                        .help("Remove provider")
                        .on_press(move |s: &mut App| {
                            s.settings.websearch_remove = Some(name.clone());
                        })
                        .build(k),
                );
            }
            let position = match provider.position {
                Some(position) => format!("{position}."),
                None => "·".to_owned(),
            };
            row()
                .key(format!("websearch-{index}"))
                .w_full()
                .px(16.0)
                .py(space::S3)
                .gap(space::S3)
                .center_y()
                .hover(t.row_hover)
                .child(
                    text(position)
                        .font(crate::view::mono_ui())
                        .color(if provider.ordered { t.text2 } else { t.text3 }),
                )
                .child(
                    col()
                        .grow(1.0)
                        .min_w(0.0)
                        .gap(2.0)
                        .child(
                            text(provider.name.clone())
                                .truncate()
                                .font(ROW_TITLE)
                                .color(if provider.ordered { t.text } else { t.text3 }),
                        )
                        .child(
                            text(if provider.ordered {
                                provider.kind.clone()
                            } else {
                                format!("{} · not in chain", provider.kind)
                            })
                            .truncate()
                            .font(ROW_DETAIL)
                            .color(t.text2),
                        ),
                )
                .child(action_slot(trailing))
        })
        .collect::<Vec<El>>();
    body = body.child(section(t, "Provider chain", vec![grouped(t, rows)]));
    capability_pane("websearch-pane", fixed, body)
}

pub(super) fn websearch_dialog(s: &App, t: &Theme, k: &Kit, layer: &mut Vec<El>) {
    let Some(add) = &s.settings.websearch_add else {
        return;
    };
    let kind = WEBSEARCH_CHOICES
        .get(add.kind)
        .map(|(_, value)| *value)
        .unwrap_or("brave");
    let keyless = kind == "searxng";
    let mut form = col()
        .key("websearch-form")
        .w_full()
        .padding(space::S3)
        .gap(space::S3)
        .child(cap_field("Name", &add.name, "brave-work", t, |s| {
            &mut s
                .settings
                .websearch_add
                .as_mut()
                .expect("the web search form is open")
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
                    "websearch-kind",
                    WEBSEARCH_CHOICES,
                    |s: &mut App, _tx: &mut Tx, value| {
                        if let Some(add) = s.settings.websearch_add.as_mut() {
                            add.kind = choice_index(WEBSEARCH_CHOICES, value);
                            add.error = None;
                        }
                    },
                    |s: &App, value| {
                        s.settings.websearch_add.as_ref().is_some_and(|add| {
                            WEBSEARCH_CHOICES
                                .get(add.kind)
                                .is_some_and(|(_, known)| *known == value)
                        })
                    },
                )),
        );
    if keyless {
        form = form
            .child(cap_field(
                "Base URL",
                &add.base_url,
                "http://localhost:8080",
                t,
                |s| {
                    &mut s
                        .settings
                        .websearch_add
                        .as_mut()
                        .expect("the web search form is open")
                        .base_url
                },
            ))
            .child(cap_field(
                "API key (optional)",
                &add.key,
                "Only for a gated instance",
                t,
                |s| {
                    &mut s
                        .settings
                        .websearch_add
                        .as_mut()
                        .expect("the web search form is open")
                        .key
                },
            ));
    } else {
        form = form
            .child(cap_field("API key", &add.key, "API key", t, |s| {
                &mut s
                    .settings
                    .websearch_add
                    .as_mut()
                    .expect("the web search form is open")
                    .key
            }))
            .child(
                text("The key goes to the encrypted store when one is available.")
                    .font(type_::LABEL)
                    .color(t.text3)
                    .wrap(),
            );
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
                    .on_press(|s: &mut App| s.settings.websearch_add = None)
                    .build(k),
            )
            .child(
                Button::new("Add provider")
                    .variant(ButtonVariant::Submit)
                    .on_press(|s: &mut App| save_websearch(s))
                    .build(k),
            ),
    );
    Dialog::new("add-websearch-dialog", "Add web search provider")
        .open(true)
        .width(560.0)
        .fit()
        .body_scrollable(true)
        .on_close(|s: &mut App| s.settings.websearch_add = None)
        .child(form)
        .build(k, layer);
}

pub(super) fn save_websearch(s: &mut App) {
    let result = (|| {
        let add = s
            .settings
            .websearch_add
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
                .websearch
                .instances
                .iter()
                .any(|row| row.name == name)
        }) {
            return Err("A provider with that name already exists.".to_owned());
        }
        let kind = WEBSEARCH_CHOICES
            .get(add.kind)
            .map(|(_, value)| value.to_string())
            .unwrap_or_else(|| "brave".to_owned());
        let key = add.key.text.trim().to_owned();
        let base_url = add.base_url.text.trim().to_owned();
        let base_url = (!base_url.is_empty()).then_some(base_url);
        if kind == "searxng" {
            let Some(url) = base_url.as_deref() else {
                return Err("Enter the SearXNG base URL.".to_owned());
            };
            if !(url.starts_with("http://") || url.starts_with("https://")) {
                return Err("Enter an http:// or https:// base URL.".to_owned());
            }
        } else if key.is_empty() {
            return Err("Enter the API key.".to_owned());
        }
        Ok(crate::capabilities::Command::AddWebsearch {
            name,
            kind,
            key,
            base_url,
        })
    })();
    match result {
        Ok(command) => {
            if send_capability(s, command) {
                s.settings.websearch_add = None;
            } else if let Some(add) = s.settings.websearch_add.as_mut() {
                add.error = Some("The agent connection is closed.".to_owned());
            }
        }
        Err(error) => {
            if let Some(add) = s.settings.websearch_add.as_mut() {
                add.error = Some(error);
            }
        }
    }
}
