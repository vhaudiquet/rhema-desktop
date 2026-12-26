//! Appearance pane: color themes, palette picker and message typography.

use super::*;

// --- Appearance ----------------------------------------------------------

pub(super) fn appearance_pane(s: &App, t: &Theme, k: &Kit) -> El {
    if s.settings.colors_picker {
        let fixed = fixed_top().child(page_bar(
            "The color themes from Rhema Code.",
            vec![
                Button::new("Back")
                    .variant(ButtonVariant::Outline)
                    .icon(&icons::CHEVRON_LEFT)
                    .on_press(|s: &mut App| s.settings.colors_picker = false)
                    .build(k),
            ],
            t,
        ));
        let body = scroll_body().pt(space::S6).child(section(
            t,
            "Colors",
            vec![grouped(t, palette_rows(s, t))],
        ));
        return col()
            .key("appearance-pane")
            .w_full()
            .h_full()
            .min_h(0.0)
            .child(fixed)
            .child(body);
    }
    if s.settings.font_picker {
        let fixed = fixed_top().child(page_bar(
            "Every family installed on this machine.",
            vec![
                Button::new("Back")
                    .variant(ButtonVariant::Outline)
                    .icon(&icons::CHEVRON_LEFT)
                    .on_press(|s: &mut App| s.settings.font_picker = false)
                    .build(k),
            ],
            t,
        ));
        let body = scroll_body().pt(space::S6).child(section(
            t,
            "Installed fonts",
            vec![font_picker(s, t, k)],
        ));
        return col()
            .key("appearance-pane")
            .w_full()
            .h_full()
            .min_h(0.0)
            .child(fixed)
            .child(body);
    }
    let theme_control = SegmentedControl::new(
        &["Dark", "Light"],
        Some(if s.appearance == Appearance::Dark {
            0
        } else {
            1
        }),
    )
    .icons(&[Some(&icons::MOON), Some(&icons::SUN)])
    .label("Theme")
    .fit()
    .on_pick(|s: &mut App, index, _tx| {
        let choice = if index == 0 {
            Appearance::Dark
        } else {
            Appearance::Light
        };
        s.appearance = choice;
        let mut prefs = s.prefs.clone();
        prefs.appearance = Some(choice);
        s.prefs = prefs.clone();
        crate::save_ui_prefs(s);
    })
    .build(k);
    let theme_row = row()
        .w_full()
        .px(16.0)
        .py(space::S3)
        .gap(space::S3)
        .center_y()
        .child(text("Theme").font(type_::BODY).color(t.text))
        .child(el().grow(1.0).min_w(0.0))
        .child(theme_control);
    let colors_control = row()
        .gap(space::S3)
        .center_y()
        .child(text(s.colors.label()).font(type_::BODY).color(t.text2))
        .child(
            Button::new("Change")
                .variant(ButtonVariant::Outline)
                .on_press(|s: &mut App| s.settings.colors_picker = true)
                .build(k),
        );
    let colors_row = row()
        .w_full()
        .px(16.0)
        .py(space::S3)
        .gap(space::S3)
        .center_y()
        .child(text("Colors").font(type_::BODY).color(t.text))
        .child(el().grow(1.0).min_w(0.0))
        .child(colors_control);
    let body = scroll_body()
        .pt(space::S6)
        .child(section(
            t,
            "Appearance",
            vec![grouped(t, vec![theme_row, colors_row])],
        ))
        .child(section(t, "Message text", vec![typography_card(s, t, k)]));
    col()
        .key("appearance-pane")
        .w_full()
        .h_full()
        .min_h(0.0)
        .child(body)
}

/// One row per color theme, with a preview drawn in that palette's own
/// tokens for the current appearance.
pub(super) fn palette_rows(s: &App, t: &Theme) -> Vec<El> {
    let (m3_source, custom) = palette::config_inputs(&s.cfg.doc.rest);
    let inputs = palette::PaletteInputs {
        m3_source,
        custom: custom.as_ref(),
    };
    Palette::ALL
        .iter()
        .map(|palette| palette_row(s, t, *palette, inputs))
        .collect()
}

pub(super) fn palette_row(
    s: &App,
    t: &Theme,
    palette: Palette,
    inputs: palette::PaletteInputs<'_>,
) -> El {
    let selected = s.colors == palette;
    let preview = palette.theme(s.appearance, inputs);
    let label = palette.label();
    let mut row = row()
        .key(format!("color-theme-{}", palette.stored_name()))
        .role("button")
        .label(format!("Use {label} colors"))
        .help(format!("Use {label} colors"))
        .checked(selected)
        .w_full()
        .px(space::S3)
        .py(space::S2)
        .gap(space::S3)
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
        .on_press(move |s: &mut App| crate::set_colors(s, palette))
        .child(palette_swatch(preview, t))
        .child(
            text(label.to_owned())
                .font(type_::BODY)
                .color(t.text)
                .grow(1.0)
                .min_w(0.0)
                .truncate(),
        );
    if selected {
        row = row.child(icon(&icons::CHECK, 14.0).color(t.accent_text));
    }
    row
}

/// A compact four-block sample: ground, surface, accent, and body ink.
pub(super) fn palette_swatch(preview: Theme, t: &Theme) -> El {
    row()
        .w(88.0)
        .h(24.0)
        .shrink()
        .radius(radius::SM)
        .border(1.0, t.border)
        .clip_rounded(radius::SM)
        .child(el().grow(1.0).h_full().fill(preview.ground))
        .child(el().grow(1.0).h_full().fill(preview.surface))
        .child(el().grow(1.0).h_full().fill(preview.accent))
        .child(el().grow(1.0).h_full().fill(preview.text))
}

/// The message text style, straight from the saved prefs (no kit needed).
pub(super) fn content_style_named(family: Option<&str>, px: f32) -> TextStyle {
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
pub(super) fn save_content_font(s: &mut App, name: Option<String>) {
    let mut prefs = s.prefs.clone();
    prefs.content_font = name;
    prefs.content_size = Some(
        s.prefs
            .content_size
            .unwrap_or(crate::view::CONTENT_SIZE_DEFAULT),
    );
    s.prefs = prefs.clone();
    crate::save_ui_prefs(s);
}

/// The typography card: the face row, a size spinner, and a preview
/// well, the whole appearance of message text in one panel.
pub(super) fn typography_card(s: &App, t: &Theme, k: &Kit) -> El {
    let px = s
        .prefs
        .content_size
        .unwrap_or(crate::view::CONTENT_SIZE_DEFAULT);
    let family = s
        .prefs
        .content_font
        .clone()
        .unwrap_or_else(|| "Plus Jakarta Sans".into());
    col()
        .key("typography-card")
        .w_full()
        .padding(16.0)
        .gap(space::S3)
        .radius(radius::LG)
        .fill(t.surface)
        .border(1.0, t.border)
        // The face row: the label, the current family drawn in its own
        // face, and the picker's entry point.
        .child(
            row()
                .w_full()
                .gap(space::S3)
                .center_y()
                .child(text("Message font").font(type_::BODY).color(t.text))
                .child(rune::el().grow(1.0).min_w(0.0))
                .child(
                    text(family)
                        .font(content_style_named(s.prefs.content_font.as_deref(), px))
                        .color(t.text2)
                        .min_w(0.0)
                        .truncate(),
                )
                .child(
                    Button::new("Change")
                        .on_press(|s: &mut App| {
                            s.settings.font_filter = rune::TextEdit::default();
                            s.settings.font_picker = true;
                        })
                        .build(k),
                ),
        )
        .child(Divider::horizontal().build(k))
        // The size spinner: whole pixels, 10 to 28, unit outside the box.
        .child(
            col()
                .gap(space::S1)
                .child(text("Font size").font(type_::BODY).color(t.text))
                .child(
                    row()
                        .gap(space::S2)
                        .center_y()
                        .child(
                            NumberField::new(&s.settings.size_field)
                                .label("Font size")
                                .integer()
                                .min(10.0)
                                .max(28.0)
                                .step(1.0)
                                .prefix("AA")
                                .width(Some(124.0))
                                .stepper(true)
                                .on_edit(|s: &mut App| &mut s.settings.size_field)
                                .on_change(save_content_size)
                                .build(k),
                        )
                        .child(text("px").font(type_::LABEL).color(t.text3)),
                ),
        )
        // The preview well: the picked face and size as messages read.
        .child(
            col()
                .key("typography-preview")
                .w_full()
                .padding(space::S3)
                .radius(radius::SM)
                .fill(t.sunken)
                .child(
                    text("The quick brown fox jumps over the lazy dog. 0123456789")
                        .font(content_style_named(s.prefs.content_font.as_deref(), px))
                        .color(t.text2)
                        .wrap_anywhere(),
                ),
        )
}

/// Applies a spinner edit to the saved prefs; an empty field keeps the
/// last committed size.
pub(super) fn save_content_size(s: &mut App, value: Option<f64>) {
    let Some(px) = value else { return };
    let mut prefs = s.prefs.clone();
    prefs.content_size = Some(px as f32);
    s.prefs = prefs.clone();
    crate::save_ui_prefs(s);
}

/// The font picker: a filter over every installed family, each row drawn
/// in its own face. Picking saves immediately and closes.
pub(super) fn font_picker(s: &App, t: &Theme, k: &Kit) -> El {
    let filter = s.settings.font_filter.text.trim().to_lowercase();
    let mut families: Vec<&str> = rune_text::installed_families()
        .iter()
        .map(|f| f.name())
        .filter(|name| filter.is_empty() || name.to_lowercase().contains(&filter))
        .collect();
    families.sort_by_key(|name| name.to_lowercase());
    let px = s
        .prefs
        .content_size
        .unwrap_or(crate::view::CONTENT_SIZE_DEFAULT);

    let default_picked = s.prefs.content_font.is_none();
    let mut rows = vec![
        // "Default" first: back to the conversation face (Plus Jakarta Sans).
        row()
            .key("font-default")
            .w_full()
            .px(space::S3)
            .py(space::S2)
            .gap(space::S2)
            .center_y()
            .fill(if default_picked {
                t.selection
            } else {
                Color::TRANSPARENT
            })
            .hover(if default_picked {
                t.selection_hover
            } else {
                t.row_hover
            })
            .on_press(|s: &mut App| {
                save_content_font(s, None);
                s.settings.font_picker = false;
            })
            .child(
                text("Default (Plus Jakarta Sans)")
                    .font(content_style_named(None, px))
                    .color(t.text)
                    .min_w(0.0)
                    .truncate(),
            ),
    ];
    for name in families.iter().copied() {
        let picked = s.prefs.content_font.as_deref() == Some(name);
        rows.push(
            row()
                .key(format!("font-{name}"))
                .w_full()
                .px(space::S3)
                .py(space::S2)
                .gap(space::S2)
                .center_y()
                .fill(if picked {
                    t.selection
                } else {
                    Color::TRANSPARENT
                })
                .hover(if picked {
                    t.selection_hover
                } else {
                    t.row_hover
                })
                .on_press(move |s: &mut App| {
                    save_content_font(s, Some(name.to_owned()));
                    s.settings.font_picker = false;
                })
                .child(
                    text(name.to_owned())
                        .font(content_style_named(Some(name), px))
                        .color(t.text)
                        .min_w(0.0)
                        .grow(1.0)
                        .max_w(300.0),
                ),
        );
    }

    let mut pane = col().key("font-picker").w_full().gap(space::S3).child(
        TextField::new("Filter", &s.settings.font_filter)
            .placeholder("Type part of a font name")
            .on_edit(|s: &mut App| &mut s.settings.font_filter)
            .build(k),
    );
    if families.is_empty() {
        pane = pane.child(empty_note("No installed font matches.", t));
    }
    pane.child(grouped(t, rows))
}

pub(super) fn choice_buttons(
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
                    .h(32.0)
                    .px(space::S2)
                    .center_y()
                    .radius(radius::SM)
                    .fill(if selected { t.selection } else { t.elevated })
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
