//! MCP server pane, editor dialog and save handler.

use super::*;

// --- MCP -----------------------------------------------------------------

pub(super) fn mcp_pane(s: &App, t: &Theme, k: &Kit) -> El {
    let supported = s.mcp.supported != Some(false);
    let mut actions = Vec::new();
    if supported {
        actions.push(
            Button::new("Add MCP server")
                .variant(ButtonVariant::Outline)
                .icon(&icons::PLUS)
                .on_press(|s: &mut App| {
                    s.settings.mcp_add = Some(crate::state::AddMcpServer::default());
                })
                .build(k),
        );
    }
    let mut fixed = fixed_top().child(page_bar("", actions, t));
    if !supported {
        let body = scroll_body().child(section(
            t,
            "MCP servers",
            vec![empty_note("This agent does not expose MCP settings.", t)],
        ));
        return col()
            .key("mcp-pane")
            .w_full()
            .h_full()
            .min_h(0.0)
            .child(fixed)
            .child(body);
    }
    if s.mcp.loading && s.mcp.snapshot.is_none() {
        fixed = fixed.child(
            text("Loading MCP servers…")
                .font(type_::LABEL)
                .color(t.text3),
        );
    }
    if let Some(error) = &s.mcp.error {
        fixed = fixed.child(text(error.clone()).font(type_::LABEL).color(t.error).wrap());
    }
    let mut body = scroll_body();
    if let Some(snapshot) = &s.mcp.snapshot {
        for notice in &snapshot.notices {
            body = body.child(text(notice.clone()).font(type_::LABEL).color(t.warn).wrap());
        }
        if snapshot.servers.is_empty() {
            body = body.child(section(
                t,
                "MCP servers",
                vec![empty_note(
                    "No MCP servers are configured. Use Add MCP server to connect one.",
                    t,
                )],
            ));
        } else {
            let mut list = Vec::new();
            for (name, entry) in &snapshot.servers {
                let globally_muted = snapshot.disabled.contains("*");
                let muted = snapshot.disabled.contains(name) || globally_muted;
                let target = entry
                    .command
                    .as_ref()
                    .map(|command| command.join(" "))
                    .or_else(|| entry.url.clone())
                    .unwrap_or_else(|| "invalid server entry".to_owned());
                let transport = if entry.command.is_some() {
                    "stdio"
                } else {
                    "HTTP"
                };
                let extras = match (entry.env.len(), entry.headers.len()) {
                    (0, 0) => String::new(),
                    (env, 0) => format!(
                        " · {env} environment {}",
                        if env == 1 { "value" } else { "values" }
                    ),
                    (0, headers) => format!(
                        " · {headers} {}",
                        if headers == 1 { "header" } else { "headers" }
                    ),
                    (env, headers) => {
                        format!(" · {env} environment values · {headers} headers")
                    }
                };
                let toggle_name = name.clone();
                let remove_name = name.clone();
                let confirming = s.mcp.remove.as_deref() == Some(name.as_str());
                let mut trailing = Vec::new();
                if !globally_muted {
                    trailing.push(
                        Switch::new(!muted)
                            .control_size(ControlSize::Small)
                            .flat()
                            .label(format!("Enable {name}"))
                            .hide_label()
                            .on_toggle(move |s: &mut App| {
                                send_mcp(
                                    s,
                                    crate::mcp::Command::SetDisabled {
                                        name: toggle_name.clone(),
                                        disabled: !muted,
                                    },
                                );
                            })
                            .build(k),
                    );
                } else {
                    trailing.push(text("Muted globally").font(type_::LABEL).color(t.text3));
                }
                if confirming {
                    trailing.push(
                        Button::new("Confirm remove")
                            .variant(ButtonVariant::Danger)
                            .on_press(move |s: &mut App| {
                                send_mcp(
                                    s,
                                    crate::mcp::Command::Remove {
                                        name: remove_name.clone(),
                                    },
                                );
                            })
                            .build(k),
                    );
                } else {
                    trailing.push(
                        IconButton::new(&icons::TRASH_2)
                            .variant(IconButtonVariant::GhostDanger)
                            .label(format!("Remove {name}"))
                            .help("Remove server")
                            .on_press(move |s: &mut App| {
                                s.mcp.remove = Some(remove_name.clone());
                            })
                            .build(k),
                    );
                }
                list.push(
                    col()
                        .key(format!("mcp-server-{name}"))
                        .w_full()
                        .px(16.0)
                        .py(space::S3)
                        .gap(space::S2)
                        .hover(t.row_hover)
                        .child(
                            row()
                                .w_full()
                                .center_y()
                                .gap(space::S2)
                                .child(text(name.clone()).font(ROW_TITLE).color(t.text).truncate())
                                .child(el().grow(1.0).min_w(0.0))
                                .child(action_slot(trailing)),
                        )
                        .child(
                            text(if entry.description.is_empty() {
                                "No description".to_owned()
                            } else {
                                entry.description.clone()
                            })
                            .font(ROW_DETAIL)
                            .color(t.text2)
                            .wrap(),
                        )
                        .child(
                            text(format!("{transport} · {target}{extras}"))
                                .font(crate::view::mono_ui())
                                .color(t.text3)
                                .wrap_anywhere(),
                        ),
                );
            }
            body = body.child(section(t, "MCP servers", vec![grouped(t, list)]));
        }
    }
    col()
        .key("mcp-pane")
        .w_full()
        .h_full()
        .min_h(0.0)
        .child(fixed)
        .child(body)
}

pub(super) fn mcp_dialog(s: &App, t: &Theme, k: &Kit, layer: &mut Vec<El>) {
    if s.mcp.supported == Some(false) {
        return;
    }
    let Some(add) = &s.settings.mcp_add else {
        return;
    };
    let stdio = add.transport == 0;
    let mut form = col()
        .key("mcp-server-form")
        .w_full()
        .padding(space::S3)
        .gap(space::S3)
        .child(mcp_field(
            "Name",
            &add.name,
            "jira",
            t,
            |add| &mut add.name,
            false,
        ))
        .child(mcp_field(
            "Description",
            &add.description,
            "What this server lets the agent do",
            t,
            |add| &mut add.description,
            false,
        ))
        .child(
            row()
                .w_full()
                .center_y()
                .gap(space::S3)
                .child(text("Transport").font(type_::LABEL).color(t.text))
                .child(rune::el().grow(1.0).min_w(0.0))
                .child(choice_buttons(
                    s,
                    t,
                    "mcp-transport",
                    &[("Stdio", "stdio"), ("HTTP", "http")],
                    |s: &mut App, _tx: &mut Tx, value| {
                        if let Some(add) = s.settings.mcp_add.as_mut() {
                            add.transport = usize::from(value == "http");
                            add.error = None;
                        }
                    },
                    |s: &App, value| {
                        s.settings
                            .mcp_add
                            .as_ref()
                            .is_some_and(|add| (value == "http") == (add.transport == 1))
                    },
                )),
        );
    if stdio {
        form = form
            .child(mcp_field(
                "Command",
                &add.command,
                "npx -y @modelcontextprotocol/server-example",
                t,
                |add| &mut add.command,
                false,
            ))
            .child(mcp_field(
                "Environment (optional)",
                &add.env,
                "API_KEY=value\nOTHER=value",
                t,
                |add| &mut add.env,
                true,
            ));
    } else {
        form = form
            .child(mcp_field(
                "URL",
                &add.url,
                "https://example.com/mcp",
                t,
                |add| &mut add.url,
                false,
            ))
            .child(mcp_field(
                "Headers (optional)",
                &add.headers,
                "Authorization=Bearer …",
                t,
                |add| &mut add.headers,
                true,
            ));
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
                    .on_press(|s: &mut App| s.settings.mcp_add = None)
                    .build(k),
            )
            .child(if s.mcp.loading {
                text("Saving…").font(type_::LABEL).color(t.text3)
            } else {
                Button::new("Add server")
                    .variant(ButtonVariant::Submit)
                    .on_press(|s: &mut App| save_mcp_server(s))
                    .build(k)
            }),
    );
    Dialog::new("add-mcp-server-dialog", "Add MCP server")
        .open(true)
        .width(560.0)
        .fit()
        .body_scrollable(true)
        .on_close(|s: &mut App| s.settings.mcp_add = None)
        .child(form)
        .build(k, layer);
}

pub(super) fn mcp_field(
    label: &'static str,
    edit: &rune::TextEdit,
    placeholder: &str,
    t: &Theme,
    on_edit: fn(&mut crate::state::AddMcpServer) -> &mut rune::TextEdit,
    multiline: bool,
) -> El {
    let field = TextField::new(label, edit)
        .placeholder(placeholder)
        .on_edit(move |s: &mut App| {
            on_edit(
                s.settings
                    .mcp_add
                    .as_mut()
                    .expect("the MCP server form is open"),
            )
        });
    let field = if multiline { field.multiline() } else { field };
    let field = field.build(&palette::kit(*t)).w_full();
    if multiline { field.h(88.0) } else { field }
}

pub(super) fn save_mcp_server(s: &mut App) {
    let result = (|| {
        let add = s
            .settings
            .mcp_add
            .as_ref()
            .expect("the save button only exists in the form");
        let name = add.name.text.trim().to_owned();
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
        {
            return Err(
                "Use lowercase letters, digits, hyphens, or underscores for the name.".to_owned(),
            );
        }
        if s.mcp
            .snapshot
            .as_ref()
            .is_some_and(|snapshot| snapshot.servers.contains_key(&name))
        {
            return Err("An MCP server with that name already exists.".to_owned());
        }
        let mut entry = crate::mcp::ServerEntry {
            description: add.description.text.trim().to_owned(),
            ..crate::mcp::ServerEntry::default()
        };
        if add.transport == 0 {
            entry.command = Some(crate::mcp::parse_command(&add.command.text)?);
            entry.env = crate::mcp::parse_map(&add.env.text)?;
        } else {
            let url = add.url.text.trim().to_owned();
            if !(url.starts_with("https://") || url.starts_with("http://")) {
                return Err("Enter an http:// or https:// URL.".to_owned());
            }
            entry.url = Some(url);
            entry.headers = crate::mcp::parse_map(&add.headers.text)?;
        }
        Ok((name, entry))
    })();
    match result {
        Ok((name, entry)) => {
            if let Some(add) = s.settings.mcp_add.as_mut() {
                add.error = None;
            }
            send_mcp(s, crate::mcp::Command::Put { name, entry });
        }
        Err(error) => {
            if let Some(add) = s.settings.mcp_add.as_mut() {
                add.error = Some(error);
            }
        }
    }
}
