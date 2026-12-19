//! The settings sheet: a window in the window, the TUI's settings
//! screen carried to a floating panel with its own sidebar. Sections:
//! Providers, Models, Agent, Appearance, About.

use rune::tok::{radius, space, type_};
use rune::{col, el, icon, row, text, Color, El, TextStyle, Tx};
use rune_kit::{Button, ButtonVariant, Dialog, Kit, Switch, TextField};

use crate::icons;
use crate::palette::{self, Appearance, Theme};
use crate::state::{App, CatalogState, SettingsSection, KIND_TAKES_BASE_URL, PROVIDER_KINDS};

/// Builds the settings dialog into `layer`.
pub fn dialog(s: &App, t: &Theme, k: &Kit, layer: &mut Vec<El>) {
    let _ = s;
    if !s.settings_open {
        return;
    }
    let body = row()
        .key("settings-body")
        .w_full()
        .h_full()
        .gap(0.0)
        .child(rail(s, t))
        .child(pane(s, t, k));
    Dialog::new("settings", "Settings")
        .open(true)
        .movable(s.settings.pos, |s: &mut App, at| {
            s.settings.pos = at;
        })
        .resizable(s.settings.size, |s: &mut App, size| {
            let clamped = [
                size[0].max(640.0).min(1280.0),
                size[1].max(420.0).min(900.0),
            ];
            s.settings.size = clamped;
            clamped
        })
        .width(s.settings.size[0])
        .height(s.settings.size[1])
        .body_padded(false)
        .body_scrollable(false)
        .on_close(|s: &mut App| s.settings_open = false)
        .child(body)
        .build(k, layer);
}

/// The sheet's section rail, the TUI settings page's sidebar.
fn rail(s: &App, t: &Theme) -> El {
    let mut rail = col()
        .key("settings-rail")
        .w(190.0)
        .h_full()
        .py(space::S3)
        .px(space::S2)
        .gap(2.0)
        .fill(t.surface);
    for section in SettingsSection::ALL {
        rail = rail.child(rail_row(s, t, *section));
    }
    rail
}

fn rail_row(s: &App, t: &Theme, section: SettingsSection) -> El {
    let active = s.settings.section == section;
    let key = format!("rail-{section:?}");
    el().key(key)
        .role("button")
        .label(section.label())
        .w_full()
        .h(30.0)
        .px(space::S2)
        .center_y()
        .radius(radius::SM)
        .fill(if active {
            t.elevated
        } else {
            Color::TRANSPARENT
        })
        .hover(t.elevated)
        .on_press(move |s: &mut App| s.settings.section = section)
        .child(text(section.label()).font(type_::LABEL).color(if active {
            t.accent_text
        } else {
            t.text2
        }))
}

/// The active section's page.
fn pane(s: &App, t: &Theme, k: &Kit) -> El {
    let pane = match s.settings.section {
        SettingsSection::Providers => providers_pane(s, t, k),
        SettingsSection::Models => models_pane(s, t, k),
        SettingsSection::Agent => agent_pane(s, t, k),
        SettingsSection::Appearance => appearance_pane(s, t, k),
        SettingsSection::About => about_pane(s, t),
    };
    col()
        .key("pane-clip")
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .fill(t.ground)
        .child(
            col()
                .key("pane-scroll")
                .w_full()
                .scroll(rune::ScrollSpec::default())
                .grow(1.0)
                .min_h(0.0)
                .px(space::S3)
                .py(space::S3)
                .gap(space::S3)
                .child(pane),
        )
}

fn page_header(title: &str, hint: &str, t: &Theme) -> El {
    col()
        .key("page-header")
        .w_full()
        .gap(2.0)
        .child(text(title.to_owned()).font(type_::TITLE).color(t.text))
        .child(
            text(hint.to_owned())
                .font(type_::LABEL)
                .color(t.text3)
                .wrap(),
        )
}

// --- Providers -----------------------------------------------------------

fn providers_pane(s: &App, t: &Theme, k: &Kit) -> El {
    let mut pane = col()
        .key("providers-pane")
        .w_full()
        .gap(space::S3)
        .child(page_header(
            "Providers",
            "Where turns run. The active instance answers every request.",
            t,
        ));

    for (index, instance) in s.cfg.instance_rows().iter().enumerate() {
        pane = pane.child(instance_row(s, t, k, instance, index));
    }
    if s.cfg.instance_rows().is_empty() {
        pane = pane.child(
            text("No provider is connected yet. Add one below.")
                .font(type_::LABEL)
                .color(t.text3),
        );
    }

    pane = pane.child(
        row()
            .key("providers-actions")
            .w_full()
            .gap(space::S2)
            .child(
                Button::new("Add provider")
                    .variant(ButtonVariant::Outline)
                    .on_press(|s: &mut App| {
                        s.settings.add = Some(crate::state::AddProvider {
                            name: rune::TextEdit::default(),
                            kind: 0,
                            key: rune::TextEdit::default(),
                            base_url: rune::TextEdit::default(),
                            error: None,
                        });
                    })
                    .build(k),
            ),
    );

    if let Some(add) = &s.settings.add {
        pane = pane.child(add_provider_form(s, t, k, add));
    }
    pane
}

fn instance_row(
    _s: &App,
    t: &Theme,
    k: &Kit,
    instance: &crate::state::InstanceRow,
    index: usize,
) -> El {
    let name = instance.name.clone();
    let name_remove = instance.name.clone();
    let name_activate = instance.name.clone();
    let active = instance.active;
    row()
        .key(format!("instance-{index}"))
        .w_full()
        .padding(space::S3)
        .gap(space::S3)
        .center_y()
        .radius(radius::MD)
        .fill(t.surface)
        .border(1.0, if active { t.border_strong } else { t.border })
        .child(
            col()
                .gap(2.0)
                .child(
                    row()
                        .gap(space::S2)
                        .center_y()
                        .child(
                            text(instance.name.clone())
                                .truncate()
                                .font(type_::LABEL)
                                .color(if active { t.accent_text } else { t.text }),
                        )
                        .children(instance.active.then(|| {
                            el().key("active-pill")
                                .h(18.0)
                                .px(space::S2)
                                .center_y()
                                .radius(9.0)
                                .fill(t.accent.alpha(0.16))
                                .child(
                                    text("active")
                                        .font(crate::view::mono_ui())
                                        .color(t.accent_text),
                                )
                        })),
                )
                .child(
                    text(if instance.has_key {
                        format!("{} · key stored", instance.kind)
                    } else {
                        format!("{} · no key", instance.kind)
                    })
                    .font(crate::view::mono_ui())
                    .color(if instance.has_key { t.text3 } else { t.error }),
                ),
        )
        .child(rune::el().grow(1.0).min_w(0.0))
        .children((!active).then(|| {
            Button::new("Set active")
                .variant(ButtonVariant::Outline)
                .on_press(move |s: &mut App| {
                    if s.cfg.activate_instance(&name_activate).is_ok() {
                        s.cmds.send(crate::state::Cmd::RebuildBackend).ok();
                    }
                })
                .build(k)
        }))
        .child(
            Button::new("Remove")
                .variant(ButtonVariant::Ghost)
                .on_press(move |s: &mut App| {
                    let _ = &name;
                    if s.cfg.remove_instance(&name_remove).is_ok() {
                        s.cmds.send(crate::state::Cmd::RebuildBackend).ok();
                    }
                })
                .build(k),
        )
}

fn add_provider_form(_s: &App, t: &Theme, k: &Kit, add: &crate::state::AddProvider) -> El {
    let kind_names: Vec<String> = PROVIDER_KINDS
        .iter()
        .map(|(kind, label)| format!("{label} ({kind})"))
        .collect();
    let mut chips = col().key("kind-chips").w_full().gap(4.0);
    let mut row_buf: Vec<El> = Vec::new();
    for (index, (_, label)) in PROVIDER_KINDS.iter().enumerate() {
        let selected = add.kind == index;
        row_buf.push(
            el().key(format!("kind-{index}"))
                .role("button")
                .label(*label)
                .h(26.0)
                .px(space::S2)
                .center_y()
                .radius(radius::SM)
                .fill(if selected {
                    t.accent.alpha(0.18)
                } else {
                    t.surface
                })
                .border(1.0, if selected { t.accent } else { t.border })
                .on_press(move |s: &mut App| {
                    if let Some(add) = s.settings.add.as_mut() {
                        add.kind = index;
                    }
                })
                .child(
                    text((*label).to_owned())
                        .font(type_::LABEL)
                        .color(if selected { t.accent_text } else { t.text2 }),
                ),
        );
        if row_buf.len() == 4 {
            chips = chips.child(row().gap(4.0).children(std::mem::take(&mut row_buf)));
        }
    }
    if !row_buf.is_empty() {
        chips = chips.child(row().gap(4.0).children(row_buf));
    }

    let takes_base_url = PROVIDER_KINDS
        .get(add.kind)
        .map(|(kind, _)| KIND_TAKES_BASE_URL.contains(kind))
        .unwrap_or(false);

    let mut form = col()
        .key("add-form")
        .w_full()
        .padding(space::S3)
        .gap(space::S3)
        .radius(radius::MD)
        .fill(t.surface)
        .border(1.0, t.border)
        .child(text("Add a provider").font(type_::TITLE).color(t.text))
        .child(chips)
        .child(
            row()
                .w_full()
                .gap(space::S3)
                .child(field("Name", &add.name, "personal", t).grow(1.0))
                .child(field("API key", &add.key, "sk-…", t).grow(2.0)),
        );
    if takes_base_url {
        form = form.child(field("Base URL (optional)", &add.base_url, "https://…", t).w_full());
    }
    if let Some(error) = &add.error {
        form = form.child(text(error.clone()).font(type_::LABEL).color(t.error).wrap());
    }
    form = form.child(
        row()
            .gap(space::S2)
            .child(
                Button::new("Cancel")
                    .variant(ButtonVariant::Ghost)
                    .on_press(|s: &mut App| s.settings.add = None)
                    .build(k),
            )
            .child(
                Button::new("Save and use")
                    .variant(ButtonVariant::Submit)
                    .on_press(|s: &mut App| save_provider(s))
                    .build(k),
            ),
    );
    let _ = kind_names;
    form
}

fn field(label: &'static str, edit: &rune::TextEdit, placeholder: &str, t: &Theme) -> El {
    let _ = t;
    TextField::new(label, edit)
        .placeholder(placeholder)
        .build(&palette::kit(*t))
}

fn save_provider(s: &mut App) {
    let (name, kind, key, base_url) = {
        let Some(add) = s.settings.add.as_ref() else {
            return;
        };
        let kind = PROVIDER_KINDS
            .get(add.kind)
            .map(|(kind, _)| kind.to_owned())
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
    let needs_key = kind != "llama-cpp";
    if needs_key && key.is_empty() {
        if let Some(add) = s.settings.add.as_mut() {
            add.error = Some("That provider needs an API key.".to_owned());
        }
        return;
    }
    if s.cfg.add_instance(&name, &kind, &key, &base_url).is_ok() {
        s.settings.add = None;
        s.cmds.send(crate::state::Cmd::RebuildBackend).ok();
    } else if let Some(add) = s.settings.add.as_mut() {
        add.error = Some("Saving failed; is the config writable?".to_owned());
    }
}

// --- Models --------------------------------------------------------------

fn models_pane(s: &App, t: &Theme, k: &Kit) -> El {
    let mut pane = col()
        .key("models-pane")
        .w_full()
        .gap(space::S2)
        .child(page_header("Models", "What the session's turns run on.", t))
        .child(
            row()
                .w_full()
                .gap(space::S2)
                .center_y()
                .child(
                    Button::new("Refresh catalog")
                        .variant(ButtonVariant::Outline)
                        .on_press(|s: &mut App| {
                            s.catalog = CatalogState::Fetching;
                            s.cmds.send(crate::state::Cmd::FetchCatalog).ok();
                        })
                        .build(k),
                )
                .child(match &s.catalog {
                    CatalogState::Idle => {
                        text("catalog not loaded").font(type_::LABEL).color(t.text3)
                    }
                    CatalogState::Fetching => text("fetching…").font(type_::LABEL).color(t.text3),
                    CatalogState::Ready(rows) => text(format!("{} models", rows.len()))
                        .font(type_::LABEL)
                        .color(t.text3),
                    CatalogState::Failed(err) => {
                        text(err.clone()).font(type_::LABEL).color(t.error).wrap()
                    }
                }),
        );
    if let CatalogState::Ready(rows) = &s.catalog {
        // The filter narrows on instance, id, and display name; the
        // field is read fresh each frame so typing keeps up.
        let needle = s.picker.filter.text.to_lowercase();
        pane = pane.child(
            rune::text_input(&s.picker.filter, type_::LABEL)
                .key("model-filter")
                .label("Filter")
                .w_full()
                .placeholder("Filter models…", t.text3)
                .color(t.text)
                .on_edit(|s: &mut App| &mut s.picker.filter),
        );
        let mut shown = 0;
        for (index, model) in rows.iter().enumerate() {
            let haystack = format!(
                "{} {} {}",
                model.instance,
                model.card.id,
                model.card.display_name
            )
            .to_lowercase();
            if !needle.is_empty() && !haystack.contains(&needle) {
                continue;
            }
            shown += 1;
            pane = pane.child(model_row(s, t, model, index));
        }
        if shown == 0 {
            pane = pane.child(
                text("no model matches the filter")
                    .font(type_::LABEL)
                    .color(t.text3),
            );
        }
    } else if s.backend.is_none() {
        pane = pane.child(
            text("Log in to a provider first; its catalog lists here.")
                .font(type_::LABEL)
                .color(t.text3),
        );
    }
    pane
}

fn model_row(_s: &App, t: &Theme, model: &crate::state::ModelRow, index: usize) -> El {
    let id = model.card.id.clone();
    let instance = model.instance.clone();
    let context = model
        .card
        .input_token_limit
        .map(|limit| crate::view::format_tokens(Some(limit)))
        .unwrap_or_else(|| "?".to_owned());
    let price = model
        .card
        .pricing
        .map(|p| {
            format!(
                "${:.2}/${:.2} per Mtok",
                p.input_per_mtok, p.output_per_mtok
            )
        })
        .unwrap_or_else(|| "price n/a".to_owned());
    let selected = model.selected;
    row()
        .key(format!("model-{index}"))
        .w_full()
        .padding(space::S3)
        .gap(space::S3)
        .center_y()
        .radius(radius::MD)
        .fill(if selected {
            t.accent.alpha(0.10)
        } else {
            t.surface
        })
        .border(1.0, if selected { t.accent } else { t.border })
        .hover(t.elevated)
        .on_press(move |s: &mut App| {
            let qualified = format!("{instance}/{id}");
            s.cmds.send(crate::state::Cmd::SetModel(qualified.clone())).ok();
            let kind = s
                .cfg
                .profile()
                .instances
                .get(&instance)
                .map(|instance| instance.provider.clone())
                .unwrap_or_default();
            let _ = s.cfg.set_active_model(&instance, &kind, &id);
        })
        .child(
            col()
                .gap(2.0)
                .child(
                    text(model.card.display_name.clone())
                        .font(type_::LABEL)
                        .color(if selected { t.accent_text } else { t.text }),
                )
                .child(
                    row()
                        .gap(space::S2)
                        .center_y()
                        .child(
                            text(model.instance.clone())
                                .font(type_::SECTION)
                                .color(t.text3),
                        )
                        .child(
                            text(model.card.id.clone())
                                .truncate()
                                .font(crate::view::mono_ui())
                                .color(t.text3),
                        ),
                ),
        )
        .child(rune::el().grow(1.0).min_w(0.0))
        .child(
            text(context)
                .font(crate::view::mono_ui())
                .color(t.text3),
        )
        .child(text(price).font(crate::view::mono_ui()).color(t.text3))
        .children(selected.then(|| icon(&icons::SPARKLES, 13.0).color(t.accent_text)))
}

// --- Agent ---------------------------------------------------------------

fn agent_pane(s: &App, t: &Theme, k: &Kit) -> El {
    let asks = s.gate.ask.load(std::sync::atomic::Ordering::Relaxed);
    let effort = s.thinking;
    col()
        .key("agent-pane")
        .w_full()
        .gap(space::S3)
        .child(page_header("Agent", "How the session runs its turns.", t))
        .child(
            row()
                .w_full()
                .padding(space::S3)
                .gap(space::S3)
                .center_y()
                .radius(radius::MD)
                .fill(t.surface)
                .border(1.0, t.border)
                .child(
                    col()
                        .gap(2.0)
                        .child(text("Approve commands").font(type_::LABEL).color(t.text))
                        .child(
                            text("Ask before every bash call the model makes.")
                                .font(type_::LABEL)
                                .color(t.text3),
                        ),
                )
                .child(rune::el().grow(1.0).min_w(0.0))
                .child(
                    Switch::new(asks)
                        .on_toggle(|s: &mut App| {
                            let next = !s.gate.ask.load(std::sync::atomic::Ordering::Relaxed);
                            s.gate.ask.store(next, std::sync::atomic::Ordering::Relaxed);
                        })
                        .build(k),
                ),
        )
        .child(
            row()
                .w_full()
                .padding(space::S3)
                .gap(space::S3)
                .center_y()
                .radius(radius::MD)
                .fill(t.surface)
                .border(1.0, t.border)
                .child(
                    col()
                        .gap(2.0)
                        .child(text("Thinking effort").font(type_::LABEL).color(t.text))
                        .child(
                            text("How hard the model reasons before answering.")
                                .font(type_::LABEL)
                                .color(t.text3),
                        ),
                )
                .child(rune::el().grow(1.0).min_w(0.0))
                .child(
                    row().gap(4.0).children(
                        [
                            ("Low", rhema_core::request::ThinkingEffort::Low),
                            ("Medium", rhema_core::request::ThinkingEffort::Medium),
                            ("High", rhema_core::request::ThinkingEffort::High),
                        ]
                        .into_iter()
                        .map(|(label, value)| {
                            let selected = effort == value;
                            el().key(format!("effort-{label}"))
                                .role("button")
                                .label(label)
                                .h(26.0)
                                .px(space::S2)
                                .center_y()
                                .radius(radius::SM)
                                .fill(if selected {
                                    t.accent.alpha(0.18)
                                } else {
                                    t.surface
                                })
                                .border(1.0, if selected { t.accent } else { t.border })
                                .on_press(move |s: &mut App| {
                                    s.thinking = value;
                                    s.cmds.send(crate::state::Cmd::SetThinking(value)).ok();
                                    let name = match value {
                                        rhema_core::request::ThinkingEffort::Low => "low",
                                        rhema_core::request::ThinkingEffort::Medium => "medium",
                                        _ => "high",
                                    };
                                    let _ = s.cfg.set_thinking(name);
                                })
                                .child(text(label).font(type_::LABEL).color(if selected {
                                    t.accent_text
                                } else {
                                    t.text2
                                }))
                        })
                        .collect::<Vec<El>>(),
                    ),
                ),
        )
}

// --- Appearance ----------------------------------------------------------

fn appearance_pane(s: &App, t: &Theme, k: &Kit) -> El {
    if s.settings.font_picker {
        return col()
            .key("appearance-pane")
            .w_full()
            .gap(space::S3)
            .child(page_header(
                "Message font",
                "Every family installed on this machine.",
                t,
            ))
            .child(font_picker(s, t, k));
    }
    col()
        .key("appearance-pane")
        .w_full()
        .gap(space::S3)
        .child(page_header(
            "Appearance",
            "The window's own look, saved beside the config.",
            t,
        ))
        .child(
            row()
                .w_full()
                .padding(space::S3)
                .gap(space::S3)
                .center_y()
                .radius(radius::MD)
                .fill(t.surface)
                .border(1.0, t.border)
                .child(text("Theme").font(type_::LABEL).color(t.text))
                .child(rune::el().grow(1.0).min_w(0.0))
                .child(choice_buttons(
                    s,
                    t,
                    "appearance",
                    &[("Dark", "dark"), ("Light", "light")],
                    |s: &mut App, _tx: &mut Tx, value| {
                        let choice = if value == "dark" {
                            Appearance::Dark
                        } else {
                            Appearance::Light
                        };
                        s.appearance = choice;
                        let mut prefs = s.prefs.clone();
                        prefs.appearance = Some(choice);
                        s.prefs = prefs.clone();
                        crate::config::save_prefs(&s.cfg.home, &prefs);
                    },
                    |s: &App, value| {
                        s.appearance
                            == if value == "dark" {
                                Appearance::Dark
                            } else {
                                Appearance::Light
                            }
                    },
                )),
        )
        .child(message_font_row(s, t, k))
        .child(message_size_row(s, t, k))
        .child(
            text("The quick brown fox jumps over the lazy dog. 0123456789")
                .font(content_style_named(
                    s.prefs.content_font.as_deref(),
                    s.prefs.content_size.unwrap_or(crate::view::CONTENT_SIZE_DEFAULT),
                ))
                .color(t.text2)
                .wrap_anywhere(),
        )
}

/// The message text style, straight from the saved prefs (no kit needed).
fn content_style_named(family: Option<&str>, px: f32) -> TextStyle {
    let px = px.clamp(9.0, 40.0);
    TextStyle {
        size: px,
        line_height: px * 1.6,
        family: match family {
            Some(name) => crate::view::named_family(name),
            None => crate::view::named_family("Plus Jakarta Sans"),
        },
        ..type_::BODY
    }
}

/// Saves the message font prefs: the picked family, or none for default.
fn save_content_font(s: &mut App, name: Option<String>) {
    let mut prefs = s.prefs.clone();
    prefs.content_font = name;
    prefs.content_size = Some(s.prefs.content_size.unwrap_or(crate::view::CONTENT_SIZE_DEFAULT));
    s.prefs = prefs.clone();
    crate::config::save_prefs(&s.cfg.home, &prefs);
}

/// The message font row: the current face, and the picker's entry point.
fn message_font_row(s: &App, t: &Theme, k: &Kit) -> El {
    let current = s
        .prefs
        .content_font
        .clone()
        .unwrap_or_else(|| "Plus Jakarta Sans".into());
    row()
        .w_full()
        .padding(space::S3)
        .gap(space::S3)
        .center_y()
        .radius(radius::MD)
        .fill(t.surface)
        .border(1.0, t.border)
        .child(
            col()
                .gap(2.0)
                .child(text("Message font").font(type_::LABEL).color(t.text))
                .child(
                    text("For your and the model's text. The UI keeps its own face.")
                        .font(type_::LABEL)
                        .color(t.text3),
                ),
        )
        .child(rune::el().grow(1.0).min_w(0.0))
        .child(
            text(current)
                .font(content_style_named(
                    s.prefs.content_font.as_deref(),
                    s.prefs.content_size.unwrap_or(crate::view::CONTENT_SIZE_DEFAULT),
                ))
                .color(t.text2),
        )
        .child(
            Button::new("Choose...")
                .on_press(|s: &mut App| {
                    s.settings.font_filter = rune::TextEdit::default();
                    s.settings.font_picker = true;
                })
                .build(k),
        )
}

/// The message size row: a stepper over any size from 10 to 28 px.
fn message_size_row(s: &App, t: &Theme, k: &Kit) -> El {
    let px = s.prefs.content_size.unwrap_or(crate::view::CONTENT_SIZE_DEFAULT);
    row()
        .w_full()
        .padding(space::S3)
        .gap(space::S3)
        .center_y()
        .radius(radius::MD)
        .fill(t.surface)
        .border(1.0, t.border)
        .child(
            col()
                .gap(2.0)
                .child(text("Message size").font(type_::LABEL).color(t.text))
                .child(
                    text("Whole pixels, 10 to 28. The preview below shows it.")
                        .font(type_::LABEL)
                        .color(t.text3),
                ),
        )
        .child(rune::el().grow(1.0).min_w(0.0))
        .child(
            Button::new("-")
                .on_press(|s: &mut App| {
                    let px = s.prefs.content_size.unwrap_or(crate::view::CONTENT_SIZE_DEFAULT);
                    s.prefs.content_size = Some((px - 1.0).max(10.0));
                    let prefs = s.prefs.clone();
                    crate::config::save_prefs(&s.cfg.home, &prefs);
                })
                .build(k),
        )
        .child(text(format!("{px} px")).font(type_::LABEL).color(t.text))
        .child(
            Button::new("+")
                .on_press(|s: &mut App| {
                    let px = s.prefs.content_size.unwrap_or(crate::view::CONTENT_SIZE_DEFAULT);
                    s.prefs.content_size = Some((px + 1.0).min(28.0));
                    let prefs = s.prefs.clone();
                    crate::config::save_prefs(&s.cfg.home, &prefs);
                })
                .build(k),
        )
}

/// The font picker: a filter over every installed family, each row drawn
/// in its own face. Picking saves immediately and closes.
fn font_picker(s: &App, t: &Theme, k: &Kit) -> El {
    let filter = s.settings.font_filter.text.trim().to_lowercase();
    let mut families: Vec<&str> = rune_text::installed_families()
        .iter()
        .map(|f| f.name())
        .filter(|name| filter.is_empty() || name.to_lowercase().contains(&filter))
        .collect();
    families.sort_by_key(|name| name.to_lowercase());

    let mut list = col().w_full().gap(2.0);
    if families.is_empty() {
        list = list.child(
            text("No installed font matches.")
                .font(type_::LABEL)
                .color(t.text3),
        );
    }
    // "Default" first: back to the conversation face (Plus Jakarta Sans).
    list = list.child(
        row()
            .key("font-default")
            .w_full()
            .px(space::S2)
            .py(4.0)
            .gap(space::S2)
            .center_y()
            .radius(radius::SM)
            .fill(if s.prefs.content_font.is_none() {
                t.accent.alpha(0.18)
            } else {
                t.ground
            })
            .on_press(|s: &mut App| {
                save_content_font(s, None);
                s.settings.font_picker = false;
            })
            .child(
                text("Default (Plus Jakarta Sans)")
                    .font(content_style_named(
                        None,
                        s.prefs.content_size.unwrap_or(crate::view::CONTENT_SIZE_DEFAULT),
                    ))
                    .color(t.text)
                    .min_w(0.0),
            ),
    );
    for name in families.iter().copied() {
        let picked = s.prefs.content_font.as_deref() == Some(name);
        list = list.child(
            row()
                .key(format!("font-{name}"))
                .w_full()
                .px(space::S2)
                .py(4.0)
                .gap(space::S2)
                .center_y()
                .radius(radius::SM)
                .fill(if picked {
                    t.accent.alpha(0.18)
                } else {
                    t.ground
                })
                .on_press(move |s: &mut App| {
                    save_content_font(s, Some(name.to_owned()));
                    s.settings.font_picker = false;
                })
                .child(
                    text(name.to_owned())
                        .font(content_style_named(
                            Some(name),
                            s.prefs.content_size.unwrap_or(crate::view::CONTENT_SIZE_DEFAULT),
                        ))
                        .color(t.text)
                        .min_w(0.0)
                        .grow(1.0)
                        .max_w(300.0),
                )
                .child(
                    text(name.to_owned())
                        .font(type_::LABEL)
                        .color(t.text3)
                        .min_w(0.0),
                ),
        );
    }

    col()
        .key("font-picker")
        .w_full()
        .gap(space::S3)
        .child(
            row()
                .w_full()
                .gap(space::S2)
                .center_y()
                .child(
                    Button::new("Back")
                        .on_press(|s: &mut App| s.settings.font_picker = false)
                        .build(k),
                )
                .child(text("Pick a font").font(type_::LABEL).color(t.text)),
        )
        .child(
            TextField::new("Filter", &s.settings.font_filter)
                .placeholder("Type part of a font name")
                .build(k),
        )
        .child(
            col()
                .w_full()
                .max_h(360.0)
                .scroll(rune::ScrollSpec::default())
                .child(list),
        )
}

fn choice_buttons(
    s: &App,
    t: &Theme,
    group: &str,
    choices: &'static [(&'static str, &'static str)],
    on_pick: fn(&mut App, &mut Tx, &str),
    is_selected: fn(&App, &str) -> bool,
) -> El {
    row().gap(4.0).children(
        choices
            .iter()
            .map(|(label, value)| {
                let selected = is_selected(s, value);
                let (label, value) = (*label, *value);
                el().key(format!("{group}-{value}"))
                    .role("button")
                    .label(label)
                    .h(26.0)
                    .px(space::S2)
                    .center_y()
                    .radius(radius::SM)
                    .fill(if selected {
                        t.accent.alpha(0.18)
                    } else {
                        t.surface
                    })
                    .border(1.0, if selected { t.accent } else { t.border })
                    .on_press(move |s: &mut App, tx: &mut Tx| on_pick(s, tx, value))
                    .child(text(label).font(type_::LABEL).color(if selected {
                        t.accent_text
                    } else {
                        t.text2
                    }))
            })
            .collect::<Vec<El>>(),
    )
}

// --- About ---------------------------------------------------------------

fn about_pane(s: &App, t: &Theme) -> El {
    let _ = s;
    col()
        .key("about-pane")
        .w_full()
        .gap(space::S3)
        .child(page_header("About", "What this window is.", t))
        .child(
            row()
                .w_full()
                .padding(space::S3)
                .gap(space::S3)
                .center_y()
                .radius(radius::MD)
                .fill(t.surface)
                .border(1.0, t.border)
                .child(
                    row()
                        .size(40.0, 40.0)
                        .center()
                        .radius(10.0)
                        .fill(t.accent)
                        .child(text("\u{3df}").font(type_::BODY).color(t.on_accent)),
                )
                .child(
                    col()
                        .gap(2.0)
                        .child(text("Rhema Desktop").font(type_::TITLE).color(t.text))
                        .child(
                            text("v0.1.0 \u{b7} rhema 0.6.3 \u{b7} the Rune UI framework")
                                .font(crate::view::mono_ui())
                                .color(t.text3),
                        ),
                )
                .child(rune::el().grow(1.0).min_w(0.0))
                .child(icon(&icons::MESSAGE_SQUARE, 18.0).color(t.text3)),
        )
        .child(
            col()
                .w_full()
                .padding(space::S3)
                .gap(4.0)
                .radius(radius::MD)
                .fill(t.surface)
                .border(1.0, t.border)
                .child(
                    text("The same sessions, config, and secret store as rhema-code: a conversation saved here resumes in the terminal and the other way around.")
                        .font(type_::LABEL)
                        .color(t.text2),
                ),
        )
}

// The model popover lives beside the dialog: one keyhole into the
// catalog from the composer's chip.
pub fn model_popover(s: &App, t: &Theme, k: &Kit, layer: &mut Vec<El>) {
    if !s.picker.open {
        return;
    }
    let rows: Vec<El> = match &s.catalog {
        CatalogState::Ready(rows) => {
            // The filter narrows on instance, id, and display name.
            let needle = s.picker.filter.text.to_lowercase();
            rows.iter()
                .filter(|model| {
                    needle.is_empty()
                        || format!(
                            "{} {} {}",
                            model.instance, model.card.id, model.card.display_name
                        )
                        .to_lowercase()
                        .contains(&needle)
                })
                .take(60)
                .enumerate()
                .map(|(index, model)| crate::settings::model_row(s, t, model, index))
                .collect()
        }
        CatalogState::Fetching => vec![text("fetching…")
            .font(type_::LABEL)
            .color(t.text3)
            .padding(space::S3)],
        CatalogState::Idle => vec![text("open to load the catalog")
            .font(type_::LABEL)
            .color(t.text3)
            .padding(space::S3)],
        CatalogState::Failed(err) => vec![text(err.clone())
            .font(type_::LABEL)
            .color(t.error)
            .padding(space::S3)],
    };
    let filter = rune::text_input(&s.picker.filter, type_::LABEL)
        .key("model-filter")
        .label("Filter")
        .w_full()
        .placeholder("Filter models…", t.text3)
        .color(t.text)
        .on_edit(|s: &mut App| &mut s.picker.filter);
    rune_kit::Popover::new("model-picker")
        .anchor_key("model-chip")
        .open(true)
        .width(420.0)
        .child(
            col()
                .w_full()
                .child(filter.padding(space::S3))
                .max_h(420.0)
                .scroll(rune::ScrollSpec::default())
                .gap(2.0)
                .children(rows),
        )
        .build(k, layer);
}
