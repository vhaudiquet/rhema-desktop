//! Skills pane: discovered skill folders and installed skills.

use super::*;

// --- Skills --------------------------------------------------------------

pub(super) fn skills_pane(s: &App, t: &Theme, k: &Kit) -> El {
    let snapshot = capabilities_snapshot(s);
    let hint = "Skills load from these folders and match on their description.";
    let fixed = fixed_top().child(page_bar(hint, Vec::new(), t));
    let mut body = scroll_body();
    let Some(snapshot) = snapshot else {
        body = body.child(capabilities_unavailable(s, t));
        return capability_pane("skills-pane", fixed, body);
    };
    let page = &snapshot.skills;
    let path_row = |label: &'static str, path: &str| {
        row()
            .w_full()
            .px(16.0)
            .py(space::S3)
            .gap(space::S3)
            .center_y()
            .child(
                text(label)
                    .font(type_::LABEL)
                    .color(t.text3)
                    .w(84.0)
                    .shrink(),
            )
            .child(
                text(path.to_owned())
                    .font(crate::view::mono_ui())
                    .color(t.text2)
                    .wrap_anywhere()
                    .grow(1.0)
                    .min_w(0.0),
            )
    };
    body = body.child(section(
        t,
        "Skill folders",
        vec![grouped(
            t,
            vec![
                path_row("Global", page.global_dir.as_deref().unwrap_or("None")),
                path_row("Workspace", &page.workspace_dir),
            ],
        )],
    ));
    if page.skills.is_empty() {
        body = body.child(section(
            t,
            "Installed skills",
            vec![empty_note("No skills discovered.", t)],
        ));
        return capability_pane("skills-pane", fixed, body);
    }
    let rows = page
        .skills
        .iter()
        .enumerate()
        .map(|(index, skill)| {
            let name = skill.name.clone();
            let trailing = vec![
                Switch::new(skill.enabled)
                    .control_size(ControlSize::Small)
                    .flat()
                    .label(format!("Enable {}", skill.name))
                    .hide_label()
                    .on_toggle(move |s: &mut App| {
                        send_capability(
                            s,
                            crate::capabilities::Command::ToggleSkill { name: name.clone() },
                        );
                    })
                    .build(k),
            ];
            let mut text_col = col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(
                    row()
                        .gap(space::S2)
                        .center_y()
                        .child(
                            text(skill.name.clone())
                                .truncate()
                                .font(ROW_TITLE)
                                .color(if skill.enabled { t.text } else { t.text3 }),
                        )
                        .child(
                            text(format!("· {}", skill.source))
                                .font(ROW_DETAIL)
                                .color(t.text3),
                        ),
                )
                .child(
                    text(skill.description.clone())
                        .font(ROW_DETAIL)
                        .color(t.text2)
                        .wrap(),
                );
            if let Some(license) = &skill.license {
                text_col =
                    text_col.child(text(license.clone()).font(ROW_DETAIL).color(t.text3).wrap());
            }
            row()
                .key(format!("skill-{index}"))
                .w_full()
                .px(16.0)
                .py(space::S3)
                .gap(space::S3)
                .center_y()
                .hover(t.row_hover)
                .child(text_col)
                .child(action_slot(trailing))
        })
        .collect::<Vec<El>>();
    body = body.child(section(t, "Installed skills", vec![grouped(t, rows)]));
    capability_pane("skills-pane", fixed, body)
}
