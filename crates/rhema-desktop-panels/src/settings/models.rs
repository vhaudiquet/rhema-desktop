//! Models pane, favorites, model rows and the status bar model popover.

use super::*;

// --- Models --------------------------------------------------------------

pub(super) fn models_pane(s: &App, t: &Theme, k: &Kit) -> El {
    let hint = format!(
        "Click a model to set the default for new sessions on {}.",
        environment_scope(s)
    );
    let mut actions = Vec::new();
    match &s.catalog {
        CatalogState::Ready(rows) => actions.push(
            text(format!("{} models", rows.len()))
                .font(type_::LABEL)
                .color(t.text3),
        ),
        CatalogState::Fetching => actions.push(text("Fetching…").font(type_::LABEL).color(t.text3)),
        CatalogState::Idle | CatalogState::Failed(_) => {}
    }
    actions.push(
        Button::new("Refresh catalog")
            .variant(ButtonVariant::Outline)
            .on_press(|s: &mut App| {
                s.catalog = CatalogState::Fetching;
                s.cmds.send(crate::state::Cmd::FetchCatalog).ok();
            })
            .build(k),
    );
    let mut fixed = fixed_top().child(page_bar(&hint, actions, t));
    if let CatalogState::Failed(err) = &s.catalog {
        fixed = fixed.child(text(err.clone()).font(type_::LABEL).color(t.error).wrap());
    }
    let mut body = scroll_body();
    if let CatalogState::Ready(rows) = &s.catalog {
        fixed = fixed.child(model_filter_input(s, t, k));
        // The filter narrows on instance, id, and display name; the
        // field is read fresh each frame so typing keeps up.
        let needle = s.picker.filter.text.to_lowercase();
        let mut shown = 0;
        let mut list = Vec::new();
        for (index, model) in models_in_favorite_order(s, rows) {
            let haystack = format!(
                "{} {} {}",
                model.instance, model.card.id, model.card.display_name
            )
            .to_lowercase();
            if !needle.is_empty() && !haystack.contains(&needle) {
                continue;
            }
            shown += 1;
            let selected = s.default_model.as_deref() == Some(model.qualified().as_str());
            list.push(model_row(s, t, model, index, selected, ModelPick::Default));
        }
        if shown == 0 {
            body = body.child(section(
                t,
                "Models",
                vec![empty_note("No model matches the filter.", t)],
            ));
        } else {
            body = body.child(section(t, "Models", vec![grouped(t, list)]));
        }
    } else if s.backend.is_none() {
        body = body.child(section(
            t,
            "Models",
            vec![empty_note(
                "Log in to a provider first; its catalog lists here.",
                t,
            )],
        ));
    }
    col()
        .key("models-pane")
        .w_full()
        .h_full()
        .min_h(0.0)
        .child(fixed)
        .child(body)
}

/// The picker's search field: a Lucide magnifier, the filter text, and a
/// clear button once something is typed.
pub(super) fn model_filter_input(s: &App, t: &Theme, k: &Kit) -> El {
    let filter = !s.picker.filter.text.is_empty();
    let mut input = TextInput::new(&s.picker.filter)
        .label("Search models")
        .placeholder("Search models…")
        .leading_icon(&icons::SEARCH)
        .leading_icon_size(15.0)
        .height(32.0)
        .width(None)
        .on_edit(|s: &mut App| &mut s.picker.filter);
    if filter {
        input = input.trailing(
            el().key("model-filter-clear")
                .role("button")
                .label("Clear search")
                .help("Clear search")
                .size(24.0, 24.0)
                .center()
                .radius(radius::SM)
                .hover(t.sunken)
                .on_press(|s: &mut App| s.picker.filter.replace_text(""))
                .child(icon(&icons::X, 14.0).color(t.text3)),
        );
    }
    input.build(k).key("model-filter")
}

/// Whether this model is starred in the picker.
pub(super) fn is_favorite(s: &App, model: &crate::state::ModelRow) -> bool {
    let qualified = model.qualified();
    s.prefs.favorite_models.iter().any(|fav| fav == &qualified)
}

/// Adds or removes a model from the saved favorites and writes the prefs file.
pub(super) fn toggle_favorite(s: &mut App, qualified: &str) {
    if let Some(index) = s
        .prefs
        .favorite_models
        .iter()
        .position(|fav| fav == qualified)
    {
        s.prefs.favorite_models.remove(index);
    } else {
        s.prefs.favorite_models.push(qualified.to_owned());
    }
    crate::save_ui_prefs(s);
}

/// The catalog rows with favorites first, each paired with its catalog index.
pub(super) fn models_in_favorite_order<'a>(
    s: &App,
    rows: &'a [crate::state::ModelRow],
) -> Vec<(usize, &'a crate::state::ModelRow)> {
    let mut ordered: Vec<(usize, &'a crate::state::ModelRow)> = rows.iter().enumerate().collect();
    ordered.sort_by_key(|(_, model)| !is_favorite(s, model));
    ordered
}

/// The provider catalog entry behind a model row's instance namespace.
pub(super) fn model_provider(
    s: &App,
    model: &crate::state::ModelRow,
) -> Option<&'static ProviderEntry> {
    crate::view::provider_entry_for_instance(s, &model.instance)
        .or_else(|| crate::state::instance_provider_entry(&model.instance))
}

/// The provider name shown under a model. Canonical namespaces read as the
/// provider label alone; a custom instance name stays beside it so two
/// accounts of one provider remain distinguishable.
pub(super) fn model_provider_label(
    entry: Option<&'static ProviderEntry>,
    instance: &str,
) -> String {
    let Some(entry) = entry else {
        return instance.to_owned();
    };
    let normalized = crate::state::normalize_instance_name(instance);
    let canonical = normalized == entry.kind
        || normalized
            .strip_prefix(entry.kind)
            .is_some_and(|rest| rest.starts_with('-'));
    let label = if entry.kind == "subq" {
        "SubQ"
    } else {
        entry.label
    };
    if canonical {
        label.to_owned()
    } else {
        format!("{label} · {instance}")
    }
}

/// Sets the default model for new sessions in the active environment.
/// The current conversation keeps its own model.
pub(super) fn select_default_model(s: &mut App, qualified: &str) {
    let scope = rhema_acp_client::config::model_scope(s.prefs.active_environment.as_deref());
    s.prefs
        .environment_models
        .insert(scope, qualified.to_owned());
    crate::save_ui_prefs(s);
    if s.cmds
        .send(crate::state::Cmd::SetDefaultModel(qualified.to_owned()))
        .is_err()
    {
        s.notices.push(crate::state::Notice {
            text: "The agent connection is closed.".to_owned(),
            kind: crate::state::NoticeKind::Error,
        });
        return;
    }
    // The agent's answer (Booted locally, a fresh snapshot over a remote
    // environment) trails the click by a round trip, so reflect the choice
    // now. A rejected save answers with a Notice, and the next snapshot or
    // Booted carries the backend's own spelling either way.
    s.default_model = Some(qualified.to_owned());
}

/// Switches the session's model and closes the picker.
pub(super) fn select_model(s: &mut App, qualified: &str) {
    if s.turn_pending() {
        s.notices.push(crate::state::Notice {
            text: "Wait for the current turn before changing the model.".to_owned(),
            kind: crate::state::NoticeKind::Error,
        });
        return;
    }
    if s.cmds
        .send(crate::state::Cmd::SetModel(qualified.to_owned()))
        .is_err()
    {
        s.notices.push(crate::state::Notice {
            text: "The agent connection is closed.".to_owned(),
            kind: crate::state::NoticeKind::Error,
        });
        return;
    }
    s.picker.open = false;
}

#[derive(Clone, Copy)]
pub(super) enum ModelPick {
    Default,
    Session,
}

pub(super) fn model_row(
    s: &App,
    t: &Theme,
    model: &crate::state::ModelRow,
    index: usize,
    selected: bool,
    pick: ModelPick,
) -> El {
    let qualified = model.qualified();
    let title = model.card.display_name.clone();
    let favorite = is_favorite(s, model);
    let entry = model_provider(s, model);
    let provider_icon = entry.map(|entry| entry.icon).unwrap_or(&icons::BOT);
    let provider_label = model_provider_label(entry, &model.instance);
    let context = crate::view::format_tokens(model.card.input_token_limit);
    let price = model
        .card
        .pricing
        .map(|p| format!("${:.2}/${:.2}", p.input_per_mtok, p.output_per_mtok));

    let favorite_qualified = qualified.clone();
    let favorite_title = title.clone();
    let favorite_button = el()
        .key(format!("model-{index}-favorite"))
        .role("button")
        .label(if favorite {
            format!("Remove {favorite_title} from favorites")
        } else {
            format!("Add {favorite_title} to favorites")
        })
        .help(if favorite {
            "Remove from favorites"
        } else {
            "Add to favorites"
        })
        .checked(favorite)
        .size(32.0, 32.0)
        .center()
        .shrink()
        .radius(radius::SM)
        .hover(t.elevated)
        .on_press(move |s: &mut App| toggle_favorite(s, &favorite_qualified))
        .child(
            icon(
                if favorite {
                    &icons::STAR_FILLED
                } else {
                    &icons::STAR
                },
                16.0,
            )
            .color(if favorite { t.accent_text } else { t.text3 }),
        );

    let select_qualified = qualified.clone();
    let select_label = match pick {
        ModelPick::Default => format!("Set {title} as the default model"),
        ModelPick::Session => format!("Use {title}"),
    };
    let mut meta = row()
        .w_full()
        .gap(space::S2)
        .center_y()
        .child(icon(provider_icon, 14.0).color(t.text3))
        .child(
            el().grow(1.0).min_w(0.0).child(
                text(provider_label)
                    .truncate()
                    .font(ROW_DETAIL)
                    .color(t.text2),
            ),
        )
        .child(text(context).font(crate::view::mono_ui()).color(t.text3));
    if let Some(price) = price {
        meta = meta.child(text(price).font(crate::view::mono_ui()).color(t.text3));
    }
    let select = row()
        .key(format!("model-select-{index}"))
        .role("button")
        .label(select_label)
        .checked(selected)
        .grow(1.0)
        .min_w(0.0)
        .gap(space::S2)
        .center_y()
        .on_press(move |s: &mut App| match pick {
            ModelPick::Default => select_default_model(s, &select_qualified),
            ModelPick::Session => select_model(s, &select_qualified),
        })
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(
                    row()
                        .w_full()
                        .h(18.0)
                        .gap(space::S2)
                        .center_y()
                        .child(el().grow(1.0).min_w(0.0).child(
                            text(title).truncate().font(ROW_TITLE).color(if selected {
                                t.accent_text
                            } else {
                                t.text
                            }),
                        ))
                        .child(if selected {
                            icon(&icons::CHECK, 16.0).color(t.accent_text)
                        } else {
                            el()
                        }),
                )
                .child(meta),
        );

    row()
        .key(format!("model-{index}"))
        .w_full()
        .px(16.0)
        .py(space::S2)
        .gap(space::S2)
        .center_y()
        .fill(if selected {
            t.selection
        } else {
            Color::TRANSPARENT
        })
        .hover(if selected {
            t.selection_hover
        } else {
            t.row_hover
        })
        .child(favorite_button)
        .child(select)
}

/// The provider rail beside the model list: a favorites switch, then one
/// mark per provider instance the catalog has.
pub(super) fn model_provider_rail(
    s: &App,
    t: &Theme,
    k: &Kit,
    rows: &[crate::state::ModelRow],
) -> El {
    let favorites_only = s.picker.favorites_only;
    let mut providers: Vec<(String, &'static rune::Icon, String)> = Vec::new();
    for model in rows {
        if providers
            .iter()
            .any(|(instance, _, _)| instance == &model.instance)
        {
            continue;
        }
        let entry = model_provider(s, model);
        providers.push((
            model.instance.clone(),
            entry.map(|entry| entry.icon).unwrap_or(&icons::BOT),
            model_provider_label(entry, &model.instance),
        ));
    }

    let mut star = el()
        .key("model-favorites-filter")
        .role("button")
        .label(if favorites_only {
            "Show every model"
        } else {
            "Show favorites only"
        })
        .help(if favorites_only {
            "Show every model"
        } else {
            "Show favorites only"
        })
        .checked(favorites_only)
        .size(36.0, 36.0)
        .center()
        .shrink()
        .radius(radius::MD)
        .hover(t.sunken)
        .on_press(|s: &mut App| s.picker.toggle_favorites())
        .child(
            icon(
                if favorites_only {
                    &icons::STAR_FILLED
                } else {
                    &icons::STAR
                },
                19.0,
            )
            .color(if favorites_only {
                t.accent_text
            } else {
                t.text2
            }),
        );
    if favorites_only {
        star = star.fill(t.selection);
    }

    let mut rail = col()
        .key("model-provider-rail")
        .w(44.0)
        .items_center()
        .gap(space::S1)
        .child(star)
        .child(Divider::horizontal().build(k));
    for (index, (instance, glyph, label)) in providers.into_iter().enumerate() {
        let active = s.picker.provider.as_deref() == Some(instance.as_str());
        let help = if active {
            "Show models from every provider".to_owned()
        } else {
            format!("Show {label} models")
        };
        let mut button = el()
            .key(format!("model-provider-{index}"))
            .role("button")
            .label(help.clone())
            .help(help)
            .checked(active)
            .size(36.0, 36.0)
            .center()
            .shrink()
            .radius(radius::MD)
            .hover(t.sunken)
            .on_press(move |s: &mut App| s.picker.toggle_provider(&instance))
            .child(icon(glyph, 20.0).color(if active { t.text } else { t.text2 }));
        if active {
            button = button.fill(t.sunken);
        }
        rail = rail.child(button);
    }
    rail
}

// The model popover lives beside the dialog: one keyhole into the
// catalog from the status bar's model item.
pub fn model_popover(s: &App, t: &Theme, k: &Kit, layer: &mut Vec<El>) {
    if !s.picker.open {
        return;
    }
    let needle = s.picker.filter.text.to_lowercase();
    let favorites_only = s.picker.favorites_only;
    let (rail, rows, empty): (Option<El>, Vec<El>, &'static str) = match &s.catalog {
        CatalogState::Ready(rows) => {
            // Favorites are one list across every provider; a stale provider
            // narrowing must never hide a starred model.
            let provider = (!favorites_only)
                .then(|| {
                    s.picker
                        .provider
                        .as_deref()
                        .filter(|wanted| rows.iter().any(|model| model.instance == *wanted))
                })
                .flatten();
            let mut visible: Vec<(usize, &crate::state::ModelRow)> =
                models_in_favorite_order(s, rows)
                    .into_iter()
                    .filter(|(_, model)| {
                        needle.is_empty()
                            || format!(
                                "{} {} {}",
                                model.instance, model.card.id, model.card.display_name
                            )
                            .to_lowercase()
                            .contains(&needle)
                    })
                    .filter(|(_, model)| provider.is_none_or(|wanted| model.instance == wanted))
                    .filter(|(_, model)| !favorites_only || is_favorite(s, model))
                    .take(60)
                    .collect();
            let empty = if visible.is_empty() && favorites_only {
                if s.prefs.favorite_models.is_empty() {
                    "no favorites yet. Star a model to pin it here."
                } else {
                    "no favorites match the filter."
                }
            } else if visible.is_empty() {
                "no models match the filter"
            } else {
                ""
            };
            let built = visible
                .drain(..)
                .map(|(index, model)| {
                    model_row(s, t, model, index, model.selected, ModelPick::Session)
                })
                .collect();
            (Some(model_provider_rail(s, t, k, rows)), built, empty)
        }
        CatalogState::Fetching => (
            None,
            vec![
                text("fetching…")
                    .font(type_::LABEL)
                    .color(t.text3)
                    .padding(space::S3),
            ],
            "",
        ),
        CatalogState::Idle => (
            None,
            vec![
                text("open to load the catalog")
                    .font(type_::LABEL)
                    .color(t.text3)
                    .padding(space::S3),
            ],
            "",
        ),
        CatalogState::Failed(err) => (
            None,
            vec![
                text(err.clone())
                    .font(type_::LABEL)
                    .color(t.error)
                    .padding(space::S3),
            ],
            "",
        ),
    };
    let mut rows = rows;
    if !empty.is_empty() {
        rows.push(
            text(empty)
                .font(type_::LABEL)
                .color(t.text3)
                .padding(space::S3),
        );
    }
    let mut body = row().key("model-picker-body").w_full().gap(space::S2);
    if let Some(rail) = rail {
        body = body.child(rail).child(Divider::vertical().build(k));
    }
    let list = col()
        .grow(1.0)
        .min_w(0.0)
        .gap(space::S2)
        .child(model_filter_input(s, t, k))
        .child(
            col()
                .w_full()
                .max_h(360.0)
                .scroll(rune::ScrollSpec::default())
                .gap(2.0)
                .children(rows),
        );
    rune_kit::Popover::new("model-picker")
        .anchor_key("status-model")
        .placement(rune_kit::Placement::TopStart)
        .open(true)
        .width(500.0)
        .surface_fill(t.surface)
        .child(body.child(list))
        .build(k, layer);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(home: &std::path::Path) -> (App, std::sync::mpsc::Receiver<crate::state::Cmd>) {
        let (cmds, cmds_rx) = std::sync::mpsc::channel();
        let (_events_tx, events) = std::sync::mpsc::channel();
        let cfg = rhema_acp_client::config::Cfg {
            home: rhema_acp_client::config::Home::under_home(home),
            doc: Default::default(),
            profile_name: String::new(),
            workspace: home.to_path_buf(),
        };
        let s = crate::initial_state(
            cfg,
            Default::default(),
            cmds,
            events,
            crate::state::Waker::default(),
            None,
        );
        (s, cmds_rx)
    }

    #[test]
    fn a_default_model_click_reflects_before_the_agent_answers() {
        let dir = std::env::temp_dir().join(format!("rhema-models-click-{}", std::process::id()));
        let (mut s, cmds_rx) = app(&dir);
        s.prefs.active_environment = Some("k6".to_owned());

        select_default_model(&mut s, "subq/kimi-k3");

        assert_eq!(s.default_model.as_deref(), Some("subq/kimi-k3"));
        assert_eq!(
            s.prefs
                .environment_models
                .get("environment:k6")
                .map(String::as_str),
            Some("subq/kimi-k3")
        );
        // save_ui_prefs rides ahead of the click's own command.
        assert!(matches!(
            cmds_rx.recv(),
            Ok(crate::state::Cmd::PrefsChanged(_))
        ));
        assert!(matches!(
            cmds_rx.recv(),
            Ok(crate::state::Cmd::SetDefaultModel(model)) if model == "subq/kimi-k3"
        ));
    }

    #[test]
    fn a_click_with_a_closed_agent_keeps_the_choice_unclaimed() {
        let dir = std::env::temp_dir().join(format!("rhema-models-closed-{}", std::process::id()));
        let (mut s, _cmds_rx) = app(&dir);
        // Drop the sender: the agent channel is closed.
        s.cmds = std::sync::mpsc::channel().0;

        select_default_model(&mut s, "subq/kimi-k3");

        assert_eq!(s.default_model, None);
        assert!(!s.notices.is_empty());
    }
}
