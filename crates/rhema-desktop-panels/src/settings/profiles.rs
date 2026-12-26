//! Profiles pane, profile switching, editor dialog and save handler.

use super::*;

// --- Profiles ------------------------------------------------------------

pub(super) fn profiles_pane(s: &App, t: &Theme, k: &Kit) -> El {
    let local = s.active_environment().is_none();
    let supported = local || s.profiles.is_some();
    let scope = environment_scope(s);
    let hint = format!("Each profile keeps its own provider, key, and model · {scope}");
    let mut actions = Vec::new();
    if supported {
        actions.push(
            Button::new("Add profile")
                .variant(ButtonVariant::Outline)
                .icon(&icons::PLUS)
                .on_press(|s: &mut App| {
                    s.settings.profile_error = None;
                    s.settings.profile_add = Some(crate::state::AddProfile::open());
                })
                .build(k),
        );
    }
    let mut fixed = fixed_top().child(page_bar(&hint, actions, t));
    if let Some(error) = &s.settings.profile_error {
        fixed = fixed.child(text(error.clone()).font(type_::LABEL).color(t.error).wrap());
    }
    let mut body = scroll_body();
    if !supported {
        let message = if s.backend.is_none() {
            "Connect to this environment to load its profiles."
        } else {
            "This broker predates environment-scoped profile settings. Update the remote rhema-desktop broker to manage profiles here."
        };
        body = body.child(section(t, "Profiles", vec![empty_note(message, t)]));
    } else {
        let rows = s.profiles.clone().unwrap_or_default();
        let active = s.active_profile_name().to_owned();
        if rows.is_empty() {
            body = body.child(section(
                t,
                "Profiles",
                vec![empty_note(
                    "No profiles in this config. Use Add profile to create one.",
                    t,
                )],
            ));
        } else {
            let list = rows
                .iter()
                .enumerate()
                .map(|(index, profile)| profile_row(s, t, k, profile, index, &active))
                .collect::<Vec<El>>();
            body = body.child(section(t, "Profiles", vec![grouped(t, list)]));
        }
    }
    col()
        .key("profiles-pane")
        .w_full()
        .h_full()
        .min_h(0.0)
        .child(fixed)
        .child(body)
}

pub(super) fn profile_provider_label(kind: &str) -> String {
    // SubQ has one catalog row per access route, so the generic
    // provider name stays plain outside the add dialog.
    if kind == "subq" {
        return "SubQ".to_owned();
    }
    crate::state::lookup_provider_entry(kind)
        .map(|entry| entry.label.to_owned())
        .unwrap_or_else(|| kind.to_owned())
}

pub(super) fn profile_detail(profile: &crate::state::ProfileRow) -> String {
    let Some(kind) = profile.provider.as_deref() else {
        return "No provider".to_owned();
    };
    let mut parts = vec![profile_provider_label(kind)];
    if let Some(model) = &profile.model {
        parts.push(model.clone());
    }
    if !profile.usable {
        parts.push("no key".to_owned());
    }
    parts.join(" · ")
}

pub(super) fn profile_row(
    s: &App,
    t: &Theme,
    k: &Kit,
    profile: &crate::state::ProfileRow,
    index: usize,
    active_name: &str,
) -> El {
    let active = profile.name == active_name;
    let switching = profile.name.clone();
    let copy = crate::view::capitalize_first(&profile.name);
    let action = if active {
        text("Active").font(type_::LABEL).color(t.accent_text)
    } else {
        Button::new("Switch")
            .variant(ButtonVariant::Outline)
            .disabled(s.turn_pending())
            .on_press(move |s: &mut App| switch_profile(s, &switching))
            .build(k)
    };
    row()
        .key(format!("profile-{index}"))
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
                .child(text(copy).truncate().font(ROW_TITLE).color(t.text))
                .child(
                    text(profile_detail(profile))
                        .truncate()
                        .font(ROW_DETAIL)
                        .color(t.text2),
                ),
        )
        .child(action_slot(vec![action]))
}

pub(super) fn switch_profile(s: &mut App, name: &str) {
    if s.active_profile_name() == name {
        return;
    }
    if s.turn_pending() {
        s.settings.profile_error =
            Some("Wait for the current turn before switching profiles.".to_owned());
        return;
    }
    let scope = rhema_acp_client::config::model_scope(s.prefs.active_environment.as_deref());
    s.prefs.environment_models.remove(&scope);
    s.settings.profile_error = None;
    if s.cmds
        .send(crate::state::Cmd::SelectProfile(name.to_owned()))
        .is_err()
    {
        s.settings.profile_error = Some("The agent connection is closed.".to_owned());
    }
}

pub(super) fn profile_dialog(s: &App, t: &Theme, k: &Kit, layer: &mut Vec<El>) {
    let Some(add) = &s.settings.profile_add else {
        return;
    };
    let mut form = col()
        .key("profile-form")
        .w_full()
        .padding(space::S3)
        .gap(space::S3)
        .child(
            TextField::new("Name", &add.name)
                .placeholder("work")
                .on_edit(|s: &mut App| {
                    &mut s
                        .settings
                        .profile_add
                        .as_mut()
                        .expect("the profile form is open")
                        .name
                })
                .build(&palette::kit(*t))
                .w_full(),
        )
        .child(
            text("Providers and models are stored per profile.")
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
                    .on_press(|s: &mut App| s.settings.profile_add = None)
                    .build(k),
            )
            .child(
                Button::new("Create")
                    .variant(ButtonVariant::Submit)
                    .on_press(|s: &mut App| save_profile(s))
                    .build(k),
            ),
    );
    Dialog::new("add-profile-dialog", "Add profile")
        .open(true)
        .width(440.0)
        .fit()
        .on_close(|s: &mut App| s.settings.profile_add = None)
        .child(form)
        .build(k, layer);
}

pub(super) fn save_profile(s: &mut App) {
    let Some(add) = s.settings.profile_add.as_ref() else {
        return;
    };
    let name = add.name.text.trim().to_lowercase();
    if name.is_empty() {
        if let Some(add) = s.settings.profile_add.as_mut() {
            add.error = Some("Give the profile a name.".to_owned());
        }
        return;
    }
    let exists = s
        .profiles
        .as_ref()
        .is_some_and(|rows| rows.iter().any(|row| row.name == name));
    if exists {
        if let Some(add) = s.settings.profile_add.as_mut() {
            add.error = Some(format!("A profile named {name} already exists."));
        }
        return;
    }
    if s.active_environment().is_some() && s.profiles.is_none() {
        if let Some(add) = s.settings.profile_add.as_mut() {
            add.error = Some("Update the remote broker to manage its profiles here.".to_owned());
        }
        return;
    }
    if s.cmds.send(crate::state::Cmd::AddProfile(name)).is_ok() {
        s.settings.profile_add = None;
        s.settings.profile_error = None;
    } else if let Some(add) = s.settings.profile_add.as_mut() {
        add.error = Some("The agent connection is closed.".to_owned());
    }
}
