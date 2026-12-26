//! The settings sheet: a window in the window, the TUI's settings
//! screen carried to a floating panel with its own sidebar. Groups and
//! order follow rhema-code, with Environment on top for this app's
//! SSH targets: Environment (Environments), Session (Providers, Models,
//! Profiles), Capabilities (Sandbox, Skills, Subagents, MCP, Web search,
//! Decision models), Interface (Appearance), and System (About).

use rhema_provider::{InteractiveLogin, LoginSink, LoginUpdate};
use rune::tok::{radius, space, type_};
use rune::{Color, Drag, El, Phase, TextStyle, Tx, col, el, icon, row, text};
use rune_kit::{
    Button, ButtonMetrics, ButtonVariant, ControlSize, Dialog, DialogMetrics, Divider,
    FieldMetrics, IconButton, IconButtonMetrics, IconButtonVariant, Kit, NumberField,
    SegmentedControl, SegmentedMetrics, Switch, TextField, TextInput,
};

use crate::icons;
use crate::palette::{self, Appearance, Palette, Theme};
use crate::state::{
    App, CatalogState, KIND_TAKES_BASE_URL, PROVIDER_CATALOG, ProviderEntry, ProviderLogin,
    SettingsGroup, SettingsSection, local_server_placeholder, provider_is_local_server,
    provider_uses_login,
};

/// Closes the settings sheet and clears every transient dialog and
/// in-flight provider sign-in, so reopening starts clean and no hidden
/// login can add a provider behind the user's back.
pub(crate) fn close_settings(s: &mut App) {
    cancel_provider_login(s);
    s.settings_open = false;
    s.settings.reset_confirm = false;
    s.settings.add = None;
    s.settings.mcp_add = None;
    s.settings.sandbox_add = None;
    s.settings.sandbox_remove = None;
    s.settings.websearch_add = None;
    s.settings.websearch_remove = None;
    s.settings.decision_add = None;
    s.settings.decision_remove = None;
    s.settings.subagent_model_picker = false;
    s.settings.environment_add = None;
    s.settings.environment_error = None;
    s.settings.profile_add = None;
    s.settings.profile_error = None;
    s.settings.font_picker = false;
    s.settings.colors_picker = false;
}

/// Builds the settings dialog into `layer`.
pub fn dialog(s: &App, t: &Theme, k: &Kit, layer: &mut Vec<El>) {
    if !s.settings_open {
        return;
    }
    let k = &settings_kit(k, t);
    let body = row()
        .key("settings-body")
        .w_full()
        .h_full()
        .gap(0.0)
        .child(rail(s, t, k))
        .child(
            col()
                .key("settings-main")
                .grow(1.0)
                .min_w(0.0)
                .h_full()
                .min_h(0.0)
                .fill(t.ground)
                .child(settings_header(s, t, k))
                .child(pane(s, t, k)),
        );
    Dialog::new("settings", settings_title(s))
        .open(true)
        .movable(s.settings.pos, |s: &mut App, at| {
            s.settings.pos = at;
        })
        .resizable(s.settings.size, |s: &mut App, size| {
            let clamped = [size[0].clamp(720.0, 1280.0), size[1].clamp(480.0, 900.0)];
            s.settings.size = clamped;
            clamped
        })
        .width(s.settings.size[0])
        .height(s.settings.size[1])
        .header(false)
        .body_padded(false)
        .body_scrollable(false)
        .on_close(close_settings)
        .child(body)
        .build(k, layer);
    // The add dialogs stack over the sheet when open.
    add_dialog(s, t, k, layer);
    environment_dialog(s, t, k, layer);
    profile_dialog(s, t, k, layer);
    mcp_dialog(s, t, k, layer);
    sandbox_dialog(s, t, k, layer);
    websearch_dialog(s, t, k, layer);
    decision_dialog(s, t, k, layer);
}

/// The title in the window chrome: the active section, or the page
/// inside Appearance while the colors or font picker is open.
fn settings_title(s: &App) -> &'static str {
    if s.settings.section == SettingsSection::Appearance {
        if s.settings.colors_picker {
            return "Colors";
        }
        if s.settings.font_picker {
            return "Message font";
        }
    }
    s.settings.section.label()
}

/// A settings-local kit with 32 point push and icon buttons. The rest
/// of the window keeps its 24 point controls.
fn settings_kit(k: &Kit, t: &Theme) -> Kit {
    let mut k = k.clone();
    let mut dialog = k.metrics.dialog.unwrap_or_else(|| DialogMetrics::kit(&k));
    dialog.radius = radius::LG;
    dialog.fill = Some(t.ground);
    dialog.border_width = 1.0;
    dialog.border_color = Some(t.border_strong);
    k.metrics.dialog = Some(dialog);
    let mut buttons = k.metrics.button.unwrap_or_else(|| ButtonMetrics::kit(&k));
    buttons.regular.height = 32.0;
    buttons.large.height = 32.0;
    k.metrics.button = Some(buttons);
    let mut icon_buttons = k
        .metrics
        .icon_button
        .unwrap_or_else(|| IconButtonMetrics::kit(&k));
    icon_buttons.regular.size = 32.0;
    icon_buttons.large.size = 32.0;
    k.metrics.icon_button = Some(icon_buttons);
    let mut segmented = k
        .metrics
        .segmented
        .unwrap_or_else(|| SegmentedMetrics::kit(&k));
    segmented.height = 32.0;
    k.metrics.segmented = Some(segmented);
    let mut fields = k.metrics.field.unwrap_or_else(|| FieldMetrics::kit(&k));
    fields.height = 32.0;
    k.metrics.field = Some(fields);
    k
}

const ROW_TITLE: TextStyle = TextStyle::new(14.0, 600.0).lh(20.0);
const ROW_DETAIL: TextStyle = TextStyle::new(12.5, 400.0).lh(18.0);
const CARD_TITLE: TextStyle = TextStyle::new(16.0, 600.0).lh(22.0);
const SECTION_TITLE: TextStyle = TextStyle::new(15.0, 600.0).lh(20.0);
const BREADCRUMB: TextStyle = TextStyle::new(13.0, 400.0).lh(18.0);
const BREADCRUMB_ACTIVE: TextStyle = TextStyle::new(13.0, 500.0).lh(18.0);
const NAV_LABEL: TextStyle = TextStyle::new(13.0, 500.0).lh(18.0);
const NAV_GROUP: TextStyle = TextStyle::new(11.5, 500.0).lh(16.0);
const RAIL_W: f32 = 224.0;

/// The sheet's section rail: search on top, then the grouped settings
/// pages with the active row filled like a selected sidebar item.
fn rail(s: &App, t: &Theme, k: &Kit) -> El {
    let query = s.settings.search.text.trim().to_lowercase();
    let mut groups: Vec<(SettingsGroup, Vec<SettingsSection>)> = Vec::new();
    let mut shown = 0usize;
    for section in SettingsSection::ALL {
        if !query.is_empty() && !section_matches(*section, &query) {
            continue;
        }
        shown += 1;
        match groups.last_mut() {
            Some((last, sections)) if *last == section.group() => sections.push(*section),
            _ => groups.push((section.group(), vec![*section])),
        }
    }
    let mut list = col().w_full().gap(16.0).px(space::S2).pb(space::S3);
    for (heading, sections) in groups {
        let mut group = col()
            .key(format!("rail-group-{}", heading.label()))
            .w_full()
            .gap(2.0)
            .child(
                text(heading.label())
                    .font(NAV_GROUP)
                    .color(t.text3)
                    .px(space::S2)
                    .pb(4.0),
            );
        for section in sections {
            group = group.child(rail_row(s, t, section));
        }
        list = list.child(group);
    }
    if shown == 0 {
        list = list.child(
            text("No settings match.")
                .key("rail-empty")
                .font(ROW_DETAIL)
                .color(t.text3)
                .px(space::S2)
                .wrap(),
        );
    }
    col()
        .key("settings-rail")
        .w(RAIL_W)
        .h_full()
        .min_h(0.0)
        .fill(t.surface)
        .border_sides([0.0, 0.0, 0.0, 1.0], t.border)
        .child(rail_search(s, t, k))
        .child(
            col()
                .key("settings-rail-scroll")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(rune::ScrollSpec::default())
                .child(list),
        )
}

/// The rail's filter field. With nothing typed it shows the `/` key hint;
/// once filtered, a clear button takes its place.
fn rail_search(s: &App, t: &Theme, k: &Kit) -> El {
    let mut input = TextInput::new(&s.settings.search)
        .label("Search settings")
        .placeholder("Search")
        .leading_icon(&icons::SEARCH)
        .leading_icon_size(14.0)
        .height(32.0)
        .width(None)
        .on_edit(|s: &mut App| &mut s.settings.search);
    if s.settings.search.text.is_empty() {
        input = input.trailing(
            el().key("settings-search-key")
                .size(20.0, 20.0)
                .center()
                .radius(radius::SM)
                .fill(t.sunken)
                .border(1.0, t.border)
                .a11y_hidden()
                .child(text("/").font(crate::view::mono_ui()).color(t.text3)),
        );
    } else {
        input = input.trailing(
            el().key("settings-search-clear")
                .role("button")
                .label("Clear settings search")
                .help("Clear settings search")
                .size(24.0, 24.0)
                .center()
                .radius(radius::SM)
                .hover(t.row_hover)
                .on_press(|s: &mut App| s.settings.search.replace_text(""))
                .child(icon(&icons::X, 14.0).color(t.text3)),
        );
    }
    col()
        .w_full()
        .px(space::S2)
        .pt(space::S3)
        .pb(space::S3)
        .child(input.build(k).key("settings-search"))
}

fn section_icon(section: SettingsSection) -> &'static rune::Icon {
    match section {
        SettingsSection::Environments => &icons::SERVER,
        SettingsSection::Profiles => &icons::USER,
        SettingsSection::Providers => &icons::CLOUD,
        SettingsSection::Models => &icons::CPU,
        SettingsSection::Sandbox => &icons::PC_CASE,
        SettingsSection::Skills => &icons::FILE_TEXT,
        SettingsSection::Subagents => &icons::BOT,
        SettingsSection::Mcp => &icons::SQUARE_TERMINAL,
        SettingsSection::WebSearch => &icons::SEARCH,
        SettingsSection::Decision => &icons::BRAIN,
        SettingsSection::Appearance => &icons::SUN,
        SettingsSection::About => &icons::INFO,
    }
}

fn section_keywords(section: SettingsSection) -> &'static str {
    match section {
        SettingsSection::Environments => "ssh remote host server machine connection",
        SettingsSection::Providers => "provider api key login account",
        SettingsSection::Models => "model catalog default",
        SettingsSection::Profiles => "profile account",
        SettingsSection::Sandbox => "sandbox backend bubblewrap bwrap docker lxd shell",
        SettingsSection::Skills => "skills folders directory",
        SettingsSection::Subagents => "subagents jobs parallel workers",
        SettingsSection::Mcp => "mcp server tools",
        SettingsSection::WebSearch => "web search providers chain",
        SettingsSection::Decision => "decision models judge",
        SettingsSection::Appearance => {
            "theme dark light colors palette dracula nord gruvbox solarized catppuccin aquamarine monochrome m3 custom font typography text size"
        }
        SettingsSection::About => "about version",
    }
}

fn section_matches(section: SettingsSection, query: &str) -> bool {
    let haystack = format!(
        "{} {} {}",
        section.label(),
        section.group().label(),
        section_keywords(section)
    )
    .to_lowercase();
    haystack.contains(query)
}

pub(crate) fn send_mcp(s: &mut App, command: crate::mcp::Command) {
    if s.mcp.supported == Some(false) {
        s.mcp.loading = false;
        s.mcp.error = None;
        return;
    }
    let action = command.action();
    s.mcp.loading = true;
    s.mcp.error = None;
    if s.cmds.send(crate::state::Cmd::Mcp(command)).is_err() {
        s.mcp.loading = false;
        let error = "The agent connection is closed.".to_owned();
        if action == crate::mcp::Action::Put
            && let Some(add) = s.settings.mcp_add.as_mut()
        {
            add.error = Some(error);
        } else {
            s.mcp.error = Some(error);
        }
    }
}

/// Opens the settings sheet on `section`, fetching the model catalog or
/// the MCP server list when the page needs it.
pub(crate) fn open_section(s: &mut App, section: SettingsSection) {
    s.settings_open = true;
    s.settings.section = section;
    s.settings.reset_confirm = false;
    if section == SettingsSection::Mcp {
        send_mcp(s, crate::mcp::Command::List);
    }
    if section == SettingsSection::Subagents {
        if let Some(snapshot) = capabilities_snapshot(s) {
            s.settings.subagent_jobs_field =
                rune_kit::NumberFieldState::new(Some(snapshot.subagents.max_running as f64));
        }
        fetch_catalog(s);
    }
    if section == SettingsSection::Models {
        fetch_catalog(s);
    }
}

/// Fetches the model catalog when none is cached.
fn fetch_catalog(s: &mut App) {
    if matches!(s.catalog, CatalogState::Idle | CatalogState::Failed(_)) {
        s.catalog = CatalogState::Fetching;
        if s.cmds.send(crate::state::Cmd::FetchCatalog).is_err() {
            s.catalog = CatalogState::Failed("The agent connection is closed.".to_owned());
        }
    }
}

fn rail_row(s: &App, t: &Theme, section: SettingsSection) -> El {
    let active = s.settings.section == section;
    let key = format!("rail-{section:?}");
    row()
        .key(key)
        .role("button")
        .label(section.label())
        .w_full()
        .h(34.0)
        .px(space::S2)
        .gap(space::S2)
        .center_y()
        .radius(radius::MD)
        .fill(if active {
            t.selection
        } else {
            Color::TRANSPARENT
        })
        .hover(if active {
            t.selection_hover
        } else {
            t.row_hover
        })
        .on_press(move |s: &mut App| open_section(s, section))
        .child(icon(section_icon(section), 16.0).color(if active { t.text } else { t.text3 }))
        .child(
            text(section.label())
                .font(NAV_LABEL)
                .color(if active { t.text } else { t.text2 })
                .truncate(),
        )
}

/// The main column's top bar: the settings breadcrumb on the left, the
/// desktop-defaults action and close button on the right. The breadcrumb
/// half is the drag handle for the movable sheet.
fn settings_header(s: &App, t: &Theme, k: &Kit) -> El {
    let current = settings_title(s);
    let drag = row()
        .key("settings-header-drag")
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .gap(space::S2)
        .center_y()
        .on_drag(drag_settings)
        .child(text("Settings").font(BREADCRUMB).color(t.text3))
        .child(
            text("/")
                .font(BREADCRUMB)
                .color(t.border_strong)
                .a11y_hidden(),
        )
        .child(
            text(current)
                .font(BREADCRUMB_ACTIVE)
                .color(t.text)
                .truncate(),
        );
    let mut actions = row().gap(space::S2).center_y();
    if s.settings.reset_confirm {
        actions = actions
            .child(
                text("Reset desktop preferences?")
                    .key("reset-question")
                    .font(type_::LABEL)
                    .color(t.text2),
            )
            .child(
                Button::new("Restore")
                    .variant(ButtonVariant::Danger)
                    .on_press(restore_desktop_defaults)
                    .build(k)
                    .key("reset-confirm"),
            )
            .child(
                Button::new("Cancel")
                    .variant(ButtonVariant::Ghost)
                    .on_press(|s: &mut App| s.settings.reset_confirm = false)
                    .build(k)
                    .key("reset-cancel"),
            );
    } else {
        actions = actions.child(
            Button::new("Restore defaults")
                .variant(ButtonVariant::Ghost)
                .icon(&icons::REFRESH_CW)
                .help("Reset theme, typography, favorites, saved model picks, and session organization. Environments and providers stay.")
                .on_press(|s: &mut App| s.settings.reset_confirm = true)
                .build(k)
                .key("restore-defaults"),
        );
    }
    actions = actions.child(
        IconButton::new(&icons::X)
            .variant(IconButtonVariant::Ghost)
            .label("Close settings")
            .help("Close settings")
            .on_press(close_settings)
            .build(k)
            .key("close-settings"),
    );
    row()
        .key("settings-header")
        .w_full()
        .h(56.0)
        .px(space::S6)
        .gap(space::S2)
        .center_y()
        .fill(t.ground)
        .border_sides([0.0, 0.0, 1.0, 0.0], t.border)
        .child(drag)
        .child(actions)
}

fn drag_settings(s: &mut App, d: &mut Drag, tx: &mut Tx) {
    match d.phase {
        Phase::Down => d.set_data_xy(s.settings.pos),
        Phase::Move => {
            let [ox, oy] = d.data_xy();
            let mut next = [ox + d.dx, oy + d.dy];
            if let (Some(layer), Some(panel)) = (
                rune::memo::layout("settings-layer"),
                rune::memo::layout("settings-dialog"),
            ) {
                let margin = 16.0;
                let lo_x = layer[0] + margin - panel[0];
                let hi_x = layer[0] + layer[2] - margin - (panel[0] + panel[2]);
                let lo_y = layer[1] + margin - panel[1];
                let hi_y = layer[1] + layer[3] - margin - (panel[1] + panel[3]);
                if lo_x <= hi_x {
                    next[0] = next[0].clamp(lo_x, hi_x);
                }
                if lo_y <= hi_y {
                    next[1] = next[1].clamp(lo_y, hi_y);
                }
            }
            tx.instant();
            s.settings.pos = next;
        }
        Phase::Up if d.cancelled() => {
            tx.instant();
            s.settings.pos = d.data_xy();
        }
        _ => {}
    }
}

/// Restores the desktop's local preferences and keeps the environments,
/// provider connections, and secrets untouched.
fn restore_desktop_defaults(s: &mut App) {
    let mut prefs = s.prefs.clone();
    prefs.appearance = None;
    prefs.colors = None;
    prefs.sidebar_open = None;
    prefs.collapsed_workspaces.clear();
    prefs.show_older_workspaces.clear();
    prefs.content_font = None;
    prefs.content_size = None;
    prefs.environment_models.clear();
    prefs.favorite_models.clear();
    prefs.session_titles.clear();
    prefs.archived_sessions.clear();
    s.prefs = prefs;
    s.settings.reset_confirm = false;
    s.settings.font_picker = false;
    s.settings.colors_picker = false;
    s.settings.size_field =
        rune_kit::NumberFieldState::new(Some(f64::from(crate::view::CONTENT_SIZE_DEFAULT)));
    crate::save_ui_prefs(s);
    s.appearance = s.prefs.appearance.unwrap_or(Appearance::Dark);
    s.colors = palette::initial_palette(s.prefs.colors.as_deref(), &s.cfg.doc.rest);
    s.sidebar_open = s.prefs.sidebar_open.unwrap_or(true);
}

/// The active section's page. Every page keeps its hint and actions in
/// a fixed top band and scrolls only its body.
fn pane(s: &App, t: &Theme, k: &Kit) -> El {
    let pane = match s.settings.section {
        SettingsSection::Providers => providers_pane(s, t, k),
        SettingsSection::Profiles => profiles_pane(s, t, k),
        SettingsSection::Models => models_pane(s, t, k),
        SettingsSection::Environments => environments_pane(s, t, k),
        SettingsSection::Sandbox => sandbox_pane(s, t, k),
        SettingsSection::Skills => skills_pane(s, t, k),
        SettingsSection::Subagents => subagents_pane(s, t, k),
        SettingsSection::Mcp => mcp_pane(s, t, k),
        SettingsSection::WebSearch => websearch_pane(s, t, k),
        SettingsSection::Decision => decision_pane(s, t, k),
        SettingsSection::Appearance => appearance_pane(s, t, k),
        SettingsSection::About => about_pane(s, t),
    };
    col()
        .key("pane-clip")
        .grow(1.0)
        .min_w(0.0)
        .h_full()
        .child(pane)
}

/// A page's fixed top band: the hint on the left, actions on the right.
fn page_bar(hint: &str, actions: Vec<El>, t: &Theme) -> El {
    let mut bar = row()
        .key("page-bar")
        .w_full()
        .max_w(860.0)
        .self_center()
        .items_start()
        .gap(space::S3);
    if hint.is_empty() {
        bar = bar.child(el().grow(1.0).min_w(0.0).min_h(32.0));
    } else {
        bar = bar.child(
            row().grow(1.0).min_w(0.0).min_h(32.0).center_y().child(
                text(hint)
                    .font(type_::BODY)
                    .color(t.text3)
                    .wrap()
                    .grow(1.0)
                    .min_w(0.0),
            ),
        );
    }
    if !actions.is_empty() {
        bar = bar.child(
            row()
                .min_h(32.0)
                .gap(space::S2)
                .center_y()
                .children(actions),
        );
    }
    bar
}

fn fixed_top() -> El {
    col()
        .w_full()
        .px(space::S6)
        .pt(space::S3)
        .pb(space::S2)
        .gap(space::S2)
}

fn scroll_body() -> El {
    col()
        .key("settings-scroll")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .px(space::S6)
        .pb(space::S6)
        .gap(space::S6)
        .scroll(rune::ScrollSpec::default())
}

fn empty_note(message: &str, t: &Theme) -> El {
    text(message).font(type_::BODY).color(t.text3).wrap()
}

/// A page section: a heading above its card, matching the grouped
/// settings layout.
fn section(t: &Theme, title: &str, children: Vec<El>) -> El {
    col()
        .w_full()
        .max_w(860.0)
        .self_center()
        .gap(space::S2)
        .child(text(title.to_owned()).font(SECTION_TITLE).color(t.text))
        .children(children)
}

/// One bordered surface holding a list of rows, with hairlines between
/// them so the rows scan as one group instead of a stack of cards.
fn grouped(t: &Theme, rows: Vec<El>) -> El {
    let mut inner = col().w_full();
    for (index, row) in rows.into_iter().enumerate() {
        if index > 0 {
            inner = inner.child(el().w_full().h(1.0).fill(t.border));
        }
        inner = inner.child(row);
    }
    col()
        .w_full()
        .radius(radius::LG)
        .fill(t.surface)
        .border(1.0, t.border)
        .clip_rounded(radius::LG)
        .child(inner)
}

/// The trailing actions of a row, held in one right-aligned slot.
fn action_slot(children: Vec<El>) -> El {
    row()
        .min_w(120.0)
        .gap(space::S2)
        .center_y()
        .child(el().grow(1.0).min_w(0.0))
        .children(children)
}

// --- Profiles ------------------------------------------------------------

fn profiles_pane(s: &App, t: &Theme, k: &Kit) -> El {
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

fn profile_provider_label(kind: &str) -> String {
    // SubQ has one catalog row per access route, so the generic
    // provider name stays plain outside the add dialog.
    if kind == "subq" {
        return "SubQ".to_owned();
    }
    crate::state::lookup_provider_entry(kind)
        .map(|entry| entry.label.to_owned())
        .unwrap_or_else(|| kind.to_owned())
}

fn profile_detail(profile: &crate::state::ProfileRow) -> String {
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

fn profile_row(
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

fn switch_profile(s: &mut App, name: &str) {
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

fn profile_dialog(s: &App, t: &Theme, k: &Kit, layer: &mut Vec<El>) {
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

fn save_profile(s: &mut App) {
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

// --- Providers -----------------------------------------------------------

fn environment_scope(s: &App) -> &str {
    s.active_environment()
        .map(|environment| environment.name.as_str())
        .unwrap_or("This machine")
}

fn providers_pane(s: &App, t: &Theme, k: &Kit) -> El {
    let local = s.active_environment().is_none();
    let supported = local || s.provider_rows.is_some();
    let mut actions = Vec::new();
    if supported {
        actions.push(
            Button::new("Add provider")
                .variant(ButtonVariant::Outline)
                .icon(&icons::PLUS)
                .on_press(|s: &mut App| s.settings.add = Some(crate::state::AddProvider::open()))
                .build(k),
        );
    }
    let fixed = fixed_top().child(page_bar("", actions, t));
    let mut body = scroll_body();
    if !supported {
        let message = if s.backend.is_none() {
            "Connect to this environment to load its provider settings."
        } else {
            "This broker predates environment-scoped provider settings. Update the remote rhema-desktop broker to manage providers here."
        };
        body = body.child(section(t, "Providers", vec![empty_note(message, t)]));
    } else {
        let rows = if local {
            s.cfg.instance_rows()
        } else {
            s.provider_rows.clone().unwrap_or_default()
        };
        if rows.is_empty() {
            body = body.child(section(
                t,
                "Providers",
                vec![empty_note(
                    "No provider is connected yet. Use Add provider to connect one.",
                    t,
                )],
            ));
        } else {
            let list = rows
                .iter()
                .enumerate()
                .map(|(index, instance)| instance_row(s, t, k, instance, index))
                .collect::<Vec<El>>();
            body = body.child(section(t, "Providers", vec![grouped(t, list)]));
        }
    }
    col()
        .key("providers-pane")
        .w_full()
        .h_full()
        .min_h(0.0)
        .child(fixed)
        .child(body)
}

fn instance_row(
    s: &App,
    t: &Theme,
    k: &Kit,
    instance: &crate::state::InstanceRow,
    index: usize,
) -> El {
    let name_remove = instance.name.clone();
    let mut row = row()
        .key(format!("instance-{index}"))
        .w_full()
        .px(16.0)
        .py(space::S3)
        .gap(space::S3)
        .center_y()
        .hover(t.row_hover)
        .child(icon(crate::state::provider_icon(&instance.kind), 18.0).color(t.text3))
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(
                    text(instance.name.clone())
                        .truncate()
                        .font(ROW_TITLE)
                        .color(t.text),
                )
                .child(
                    text(if instance.has_key {
                        instance.kind.clone()
                    } else {
                        format!("{} · no key", instance.kind)
                    })
                    .font(crate::view::mono_ui())
                    .color(if instance.has_key { t.text3 } else { t.error }),
                ),
        );
    let mut trailing = Vec::new();
    if let Some(allowance) = s.provider_allowances.get(&instance.name) {
        let mut badge = allowance.amount.clone();
        if !allowance.kind.is_empty() {
            badge.push(' ');
            badge.push_str(&allowance.kind);
        }
        trailing.push(
            text(badge)
                .key(format!("instance-usage-{index}"))
                .font(crate::view::mono_ui())
                .color(t.text3),
        );
    }
    trailing.push(
        IconButton::new(&icons::TRASH_2)
            .variant(IconButtonVariant::GhostDanger)
            .label(format!("Remove {}", instance.name))
            .help("Remove provider")
            .on_press(move |s: &mut App| {
                if s.cmds
                    .send(crate::state::Cmd::RemoveProvider(name_remove.clone()))
                    .is_err()
                {
                    s.notices.push(crate::state::Notice {
                        text: "The agent connection is closed.".to_owned(),
                        kind: crate::state::NoticeKind::Error,
                    });
                }
            })
            .build(k),
    );
    row = row.child(action_slot(trailing));
    row
}

/// The add dialog, a window over the settings sheet: its catalog step
/// lists every provider kind with its icon, filtered by name and
/// access kind; the form step asks what the picked kind needs.
pub fn add_dialog(s: &App, t: &Theme, k: &Kit, layer: &mut Vec<El>) {
    let Some(add) = &s.settings.add else {
        return;
    };
    let body = if add.picking {
        provider_catalog(s, t, k, add)
    } else {
        provider_form(s, t, k, add)
    };
    Dialog::new("add-provider-dialog", "Add a provider")
        .open(true)
        .width(520.0)
        .height(520.0)
        .body_padded(false)
        .on_close(|s: &mut App| {
            cancel_provider_login(s);
            s.settings.add = None;
        })
        .child(body)
        .build(k, layer);
}

/// The catalog step: a filter field, access chips, one row per kind.
fn provider_catalog(s: &App, t: &Theme, k: &Kit, add: &crate::state::AddProvider) -> El {
    let needle = s.settings.add_filter.text.to_lowercase();
    let mut list = col().key("provider-list").w_full().gap(2.0);
    let mut shown = 0;
    for (index, entry) in crate::state::PROVIDER_CATALOG.iter().enumerate() {
        let matches_access = add.access == 0 || (entry.access as usize) == add.access - 1;
        let haystack = format!("{} {}", entry.label, entry.kind).to_lowercase();
        if !matches_access || (!needle.is_empty() && !haystack.contains(&needle)) {
            continue;
        }
        shown += 1;
        let access = entry.access.label();
        list = list.child(
            row()
                .key(format!("provider-{index}"))
                .w_full()
                .padding(space::S2)
                .gap(space::S2)
                .center_y()
                .radius(radius::SM)
                .hover(t.elevated)
                .on_press(move |s: &mut App| {
                    cancel_provider_login(s);
                    if let Some(add) = s.settings.add.as_mut() {
                        add.picking = false;
                        add.kind = index;
                    }
                })
                .child(icon(entry.icon, 15.0).color(t.text2))
                .child(
                    col()
                        .gap(1.0)
                        .child(
                            text(entry.label.to_owned())
                                .font(type_::LABEL)
                                .color(t.text),
                        )
                        .child(
                            text(entry.kind.to_owned())
                                .font(crate::view::mono_ui())
                                .color(t.text3),
                        ),
                )
                .child(rune::el().grow(1.0).min_w(0.0))
                .child(text(access).font(type_::SECTION).color(t.text3)),
        );
    }
    let mut pane = col()
        .key("provider-catalog")
        .w_full()
        .h_full()
        .px(space::S3)
        .py(space::S3)
        .gap(space::S2)
        .child(
            TextInput::new(&s.settings.add_filter)
                .label("Filter")
                .placeholder("Filter providers…")
                .width(None)
                .on_edit(|s: &mut App| &mut s.settings.add_filter)
                .build(k)
                .key("provider-filter"),
        );
    pane = pane.child(
        row().key("access-chips").w_full().gap(4.0).children(
            crate::state::ACCESS_CHIPS
                .iter()
                .enumerate()
                .map(|(chip_index, (label, value))| {
                    let selected = add.access == *value;
                    el().key(format!("access-{chip_index}"))
                        .role("button")
                        .label(*label)
                        .h(32.0)
                        .px(space::S2)
                        .center_y()
                        .radius(radius::SM)
                        .fill(if selected { t.selection } else { t.elevated })
                        .border(1.0, if selected { t.accent } else { t.border })
                        .on_press(move |s: &mut App| {
                            if let Some(add) = s.settings.add.as_mut() {
                                add.access = *value;
                            }
                        })
                        .child(
                            text((*label).to_owned())
                                .font(type_::LABEL)
                                .color(if selected { t.accent_text } else { t.text2 }),
                        )
                })
                .collect::<Vec<El>>(),
        ),
    );
    pane = pane.child(
        col()
            .key("provider-scroll")
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .scroll(rune::ScrollSpec::default())
            .child(list),
    );
    if shown == 0 {
        pane = pane.child(
            text("no provider matches")
                .font(type_::LABEL)
                .color(t.text3),
        );
    }
    pane
}

/// The form step: name, key, and a base URL for the kinds that take
/// one. The kind is fixed by the pick. ChatGPT and Copilot replace the
/// key field with the browser sign-in flow.
fn provider_form(s: &App, t: &Theme, k: &Kit, add: &crate::state::AddProvider) -> El {
    let entry = PROVIDER_CATALOG
        .get(add.kind)
        .expect("the form only opens on a catalog pick");
    if let Some(login) = s.login.as_ref().filter(|login| login.kind == entry.kind) {
        return provider_login_form(t, k, entry, login);
    }
    let login_provider = provider_uses_login(entry.kind);
    let takes_base_url = KIND_TAKES_BASE_URL.contains(&entry.kind);
    let mut form = col()
        .key("provider-form")
        .w_full()
        .h_full()
        .px(space::S3)
        .py(space::S3)
        .gap(space::S3)
        .child(
            row()
                .w_full()
                .gap(space::S2)
                .center_y()
                .child(icon(entry.icon, 18.0).color(t.text2))
                .child(
                    text(format!("Add {}", entry.label))
                        .font(type_::TITLE)
                        .color(t.text),
                ),
        );
    form = form.child(
        field("Name", &add.name, "personal", t, |s| {
            &mut s
                .settings
                .add
                .as_mut()
                .expect("the provider form is open")
                .name
        })
        .w_full(),
    );
    if login_provider {
        form = form.child(
            text(format!(
                "{} signs in through your browser, so no API key is needed.",
                entry.label
            ))
            .font(type_::LABEL)
            .color(t.text3)
            .wrap(),
        );
    } else {
        let (label, placeholder) = if provider_is_local_server(entry.kind) {
            ("API key (optional)", "Optional bearer key")
        } else {
            ("API key", "sk-…")
        };
        form = form.child(
            field(label, &add.key, placeholder, t, |s| {
                &mut s
                    .settings
                    .add
                    .as_mut()
                    .expect("the provider form is open")
                    .key
            })
            .w_full(),
        );
    }
    let url_field = if takes_base_url {
        Some(("Base URL (optional)", "https://…"))
    } else {
        local_server_placeholder(entry.kind)
            .map(|placeholder| ("Server URL (optional)", placeholder))
    };
    if let Some((label, placeholder)) = url_field {
        form = form.child(
            field(label, &add.base_url, placeholder, t, |s| {
                &mut s
                    .settings
                    .add
                    .as_mut()
                    .expect("the provider form is open")
                    .base_url
            })
            .w_full(),
        );
    }
    if let Some(error) = &add.error {
        form = form.child(text(error.clone()).font(type_::LABEL).color(t.error).wrap());
    }
    let submit = if login_provider {
        Button::new("Sign in")
            .variant(ButtonVariant::Submit)
            .on_press(|s: &mut App| start_provider_login(s))
            .build(k)
    } else {
        Button::new("Save")
            .variant(ButtonVariant::Submit)
            .on_press(|s: &mut App| save_provider(s))
            .build(k)
    };
    form = form.child(
        row()
            .w_full()
            .pt(space::S2)
            .gap(space::S2)
            .child(
                Button::new("Back")
                    .variant(ButtonVariant::Ghost)
                    .on_press(|s: &mut App| {
                        if let Some(add) = s.settings.add.as_mut() {
                            add.picking = true;
                            add.error = None;
                        }
                    })
                    .build(k),
            )
            .child(rune::el().grow(1.0).min_w(0.0))
            .child(submit),
    );
    form
}

/// The browser sign-in stage: the flow's instruction, device code when
/// it has one, the Open browser and Copy link actions, and progress.
fn provider_login_form(t: &Theme, k: &Kit, entry: &ProviderEntry, login: &ProviderLogin) -> El {
    let mut form = col()
        .key("provider-login")
        .w_full()
        .h_full()
        .px(space::S3)
        .py(space::S3)
        .gap(space::S3)
        .child(
            row()
                .key("provider-login-heading")
                .w_full()
                .gap(space::S2)
                .center_y()
                .child(icon(entry.icon, 18.0).color(t.text2))
                .child(
                    text(format!("Sign in to {}", entry.label))
                        .font(type_::TITLE)
                        .color(t.text),
                ),
        )
        .child(
            text(format!("Instance: {}", login.name))
                .key("provider-login-instance")
                .font(type_::LABEL)
                .color(t.text3),
        );
    if let Some(instruction) = &login.instruction {
        form = form.child(
            text(instruction.text.clone())
                .key("provider-login-instruction")
                .font(type_::LABEL)
                .color(t.text2)
                .wrap(),
        );
        if let Some(code) = &instruction.code {
            form = form.child(
                col()
                    .key("provider-login-code")
                    .w_full()
                    .padding(space::S3)
                    .gap(2.0)
                    .radius(radius::MD)
                    .fill(t.elevated)
                    .border(1.0, t.border)
                    .child(text("Code".to_owned()).font(type_::LABEL).color(t.text3))
                    .child(
                        text(code.clone())
                            .font(crate::view::mono_ui())
                            .color(t.accent_text),
                    ),
            );
        }
        if let Some(url) = &instruction.url {
            form = form.child(
                row()
                    .key("provider-login-link")
                    .w_full()
                    .gap(space::S2)
                    .center_y()
                    .child(
                        text(display_host(url).to_owned())
                            .font(type_::LABEL)
                            .color(t.text2)
                            .grow(1.0)
                            .min_w(0.0)
                            .truncate(),
                    )
                    .child(
                        Button::new("Open browser")
                            .variant(ButtonVariant::Outline)
                            .on_press(|s: &mut App, tx: &mut Tx| open_login_url(s, tx))
                            .build(k),
                    )
                    .child(
                        Button::new("Copy link")
                            .variant(ButtonVariant::Ghost)
                            .on_press(|s: &mut App, tx: &mut Tx| {
                                if let Some(url) = login_url(s) {
                                    tx.copy(url);
                                    if let Some(login) = s.login.as_mut() {
                                        login.notice = Some("Link copied.".to_owned());
                                    }
                                }
                            })
                            .build(k),
                    ),
            );
        }
    } else if login.error.is_none() {
        form = form.child(
            text("Starting sign in…".to_owned())
                .key("provider-login-starting")
                .font(type_::LABEL)
                .color(t.text3),
        );
    }
    if let Some(waiting) = &login.waiting {
        form = form.child(
            text(waiting.clone())
                .key("provider-login-waiting")
                .font(type_::LABEL)
                .color(t.text3)
                .wrap(),
        );
    }
    if let Some(error) = &login.error {
        form = form.child(
            text(error.clone())
                .key("provider-login-error")
                .font(type_::LABEL)
                .color(t.error)
                .wrap(),
        );
    }
    if let Some(notice) = &login.notice {
        form = form.child(
            text(notice.clone())
                .key("provider-login-notice")
                .font(type_::LABEL)
                .color(t.text3)
                .wrap(),
        );
    }
    form = form.child(rune::el().key("provider-login-spacer").grow(1.0));
    let mut actions = row()
        .key("provider-login-actions")
        .w_full()
        .gap(space::S2)
        .child(
            Button::new("Back")
                .variant(ButtonVariant::Ghost)
                .on_press(|s: &mut App| cancel_provider_login(s))
                .build(k),
        )
        .child(rune::el().grow(1.0).min_w(0.0));
    if login.error.is_some() {
        actions = actions.child(
            Button::new("Try again")
                .variant(ButtonVariant::Submit)
                .on_press(|s: &mut App| start_provider_login(s))
                .build(k),
        );
    }
    form.child(actions)
}

fn display_host(url: &str) -> &str {
    let rest = url.split_once("://").map(|(_, rest)| rest).unwrap_or(url);
    rest.split(['/', '?', '#']).next().unwrap_or(rest)
}

fn login_url(s: &App) -> Option<String> {
    s.login.as_ref()?.instruction.as_ref()?.url.clone()
}

fn open_login_url(s: &mut App, tx: &mut Tx) {
    let Some(url) = login_url(s) else {
        return;
    };
    if let Err(err) = tx.open_url(&url)
        && let Some(login) = s.login.as_mut()
    {
        login.notice = Some(format!("Could not open the browser: {err}"));
    }
}

/// Starts the picked provider's browser sign-in on a worker thread.
/// Its updates land in `App::login`, drained once per frame.
fn start_provider_login(s: &mut App) {
    let (kind, name) = {
        let Some(add) = s.settings.add.as_ref() else {
            return;
        };
        let kind = PROVIDER_CATALOG
            .get(add.kind)
            .map(|entry| entry.kind.to_owned())
            .unwrap_or_default();
        let name = add.name.text.trim().to_owned();
        (kind, name)
    };
    if !provider_uses_login(&kind) {
        return;
    }
    if name.is_empty() {
        if let Some(add) = s.settings.add.as_mut() {
            add.error = Some("Give the instance a name.".to_owned());
        }
        return;
    }
    if s.turn_pending() {
        if let Some(add) = s.settings.add.as_mut() {
            add.error = Some("Wait for the current turn before changing providers.".to_owned());
        }
        return;
    }
    if s.active_environment().is_some() && s.provider_rows.is_none() {
        if let Some(add) = s.settings.add.as_mut() {
            add.error = Some("Update the remote broker to manage its providers here.".to_owned());
        }
        return;
    }
    cancel_provider_login(s);
    let (tx, updates) = std::sync::mpsc::channel();
    let (cancel_tx, cancel_rx) = tokio::sync::oneshot::channel();
    let waker = s.waker.clone();
    let host_id = s.prefs.chatgpt_host_id.clone();
    let flow_kind = kind.clone();
    let spawned = std::thread::Builder::new()
        .name("rhema-provider-login".to_owned())
        .spawn(move || run_provider_login(flow_kind, host_id, tx, cancel_rx, waker));
    match spawned {
        Ok(_) => {
            s.login = Some(ProviderLogin {
                kind,
                name,
                instruction: None,
                waiting: None,
                error: None,
                notice: None,
                updates,
                cancel: Some(cancel_tx),
                opened: false,
            });
            if let Some(add) = s.settings.add.as_mut() {
                add.error = None;
            }
        }
        Err(err) => {
            if let Some(add) = s.settings.add.as_mut() {
                add.error = Some(format!("Cannot start sign in: {err}"));
            }
        }
    }
}

fn run_provider_login(
    kind: String,
    host_id: Option<String>,
    tx: std::sync::mpsc::Sender<LoginUpdate>,
    cancel: tokio::sync::oneshot::Receiver<()>,
    waker: rhema_acp_client::state::Waker,
) {
    struct ChannelSink {
        tx: std::sync::mpsc::Sender<LoginUpdate>,
        waker: rhema_acp_client::state::Waker,
        terminal: bool,
    }
    impl LoginSink for ChannelSink {
        fn update(&mut self, update: LoginUpdate) {
            if matches!(update, LoginUpdate::Completed(_) | LoginUpdate::Failed(_)) {
                self.terminal = true;
            }
            let _ = self.tx.send(update);
            rhema_acp_client::state::wake(&self.waker);
        }
    }
    let flow: Box<dyn InteractiveLogin> = match kind.as_str() {
        "chatgpt" => {
            let mut login = rhema_provider_chatgpt::ChatGptLogin::new().with_open_browser(false);
            if let Some(host_id) = host_id {
                login = login.with_ext_agent_host_id(host_id);
            }
            Box::new(login)
        }
        "copilot" => Box::new(rhema_provider_copilot::CopilotLogin::new()),
        other => {
            let _ = tx.send(LoginUpdate::Failed(format!(
                "{other} has no browser sign-in"
            )));
            rhema_acp_client::state::wake(&waker);
            return;
        }
    };
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(err) => {
            let _ = tx.send(LoginUpdate::Failed(format!(
                "cannot start the sign-in runtime: {err}"
            )));
            rhema_acp_client::state::wake(&waker);
            return;
        }
    };
    let mut sink = ChannelSink {
        tx,
        waker,
        terminal: false,
    };
    let mut cancel = cancel;
    let cancelled = runtime.block_on(async {
        tokio::select! {
            _ = &mut cancel => true,
            _ = flow.run(&mut sink) => false,
        }
    });
    if !cancelled && !sink.terminal {
        sink.update(LoginUpdate::Failed(
            "the sign-in ended without returning a credential".to_owned(),
        ));
    }
}

/// Drains background sign-in updates into the window. Runs once per
/// frame; opening the browser is queued on the supplied `Tx`.
pub fn poll_login(s: &mut App, tx: &mut Tx) -> bool {
    let updates: Vec<LoginUpdate> = {
        let Some(login) = s.login.as_ref() else {
            return false;
        };
        let mut updates = Vec::new();
        while let Ok(update) = login.updates.try_recv() {
            updates.push(update);
        }
        updates
    };
    if updates.is_empty() {
        return false;
    }
    for update in updates {
        apply_login_update(s, update, tx);
    }
    true
}

fn apply_login_update(s: &mut App, update: LoginUpdate, tx: &mut Tx) {
    match update {
        LoginUpdate::Instruct(instruction) => {
            let url = instruction.url.clone();
            let should_open = if let Some(login) = s.login.as_mut() {
                login.instruction = Some(instruction);
                login.waiting = None;
                login.notice = None;
                if !login.opened && url.is_some() {
                    login.opened = true;
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if should_open
                && let Some(url) = url
                && let Err(err) = tx.open_url(&url)
                && let Some(login) = s.login.as_mut()
            {
                login.notice = Some(format!("Could not open the browser: {err}"));
            }
        }
        LoginUpdate::Waiting(text) => {
            if let Some(login) = s.login.as_mut() {
                login.waiting = Some(text);
                login.notice = None;
            }
        }
        LoginUpdate::Failed(message) => {
            if let Some(login) = s.login.as_mut() {
                login.error = Some(message);
                login.waiting = None;
                login.cancel = None;
            }
        }
        LoginUpdate::Completed(credential) => finish_provider_login(s, credential),
    }
}

fn finish_provider_login(s: &mut App, credential: String) {
    let Some(mut login) = s.login.take() else {
        return;
    };
    login.cancel.take();
    if login.kind == "chatgpt"
        && s.prefs.chatgpt_host_id.is_none()
        && let Some(host_id) =
            rhema_provider_chatgpt::ChatGptCredential::parse(&credential).ext_agent_host_id
    {
        s.prefs.chatgpt_host_id = Some(host_id);
        crate::save_ui_prefs(s);
    }
    if s.active_environment().is_some() && s.provider_rows.is_none() {
        if let Some(add) = s.settings.add.as_mut() {
            add.error = Some("Update the remote broker to manage its providers here.".to_owned());
        }
        return;
    }
    let command = crate::state::Cmd::AddProvider {
        name: login.name,
        kind: login.kind,
        key: credential,
        base_url: String::new(),
    };
    if s.cmds.send(command).is_ok() {
        s.settings.add = None;
    } else if let Some(add) = s.settings.add.as_mut() {
        add.error = Some("The agent connection is closed.".to_owned());
    }
}

fn cancel_provider_login(s: &mut App) {
    if let Some(mut login) = s.login.take() {
        login.cancel();
    }
}

fn field(
    label: &'static str,
    edit: &rune::TextEdit,
    placeholder: &str,
    t: &Theme,
    on_edit: fn(&mut App) -> &mut rune::TextEdit,
) -> El {
    TextField::new(label, edit)
        .placeholder(placeholder)
        .on_edit(on_edit)
        .build(&palette::kit(*t))
}

fn save_provider(s: &mut App) {
    let (name, kind, key, base_url) = {
        let Some(add) = s.settings.add.as_ref() else {
            return;
        };
        let kind = PROVIDER_CATALOG
            .get(add.kind)
            .map(|entry| entry.kind.to_owned())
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
    if provider_uses_login(&kind) {
        start_provider_login(s);
        return;
    }
    let needs_key = !provider_is_local_server(&kind);
    if needs_key && key.is_empty() {
        if let Some(add) = s.settings.add.as_mut() {
            add.error = Some("That provider needs an API key.".to_owned());
        }
        return;
    }
    if s.active_environment().is_some() && s.provider_rows.is_none() {
        if let Some(add) = s.settings.add.as_mut() {
            add.error = Some("Update the remote broker to manage its providers here.".to_owned());
        }
        return;
    }
    let command = crate::state::Cmd::AddProvider {
        name,
        kind,
        key,
        base_url,
    };
    if s.cmds.send(command).is_ok() {
        s.settings.add = None;
    } else if let Some(add) = s.settings.add.as_mut() {
        add.error = Some("The agent connection is closed.".to_owned());
    }
}

// --- Environments --------------------------------------------------------

fn environments_pane(s: &App, t: &Theme, k: &Kit) -> El {
    let mut actions = Vec::new();
    if s.environment_connecting {
        actions.push(text("Connecting…").font(type_::LABEL).color(t.text3));
    }
    actions.push(
        Button::new("Add environment")
            .variant(ButtonVariant::Outline)
            .icon(&icons::PLUS)
            .on_press(|s: &mut App| {
                s.settings.environment_add = Some(crate::state::AddEnvironment::default());
            })
            .build(k),
    );
    let mut fixed = fixed_top().child(page_bar(
        "Attach over SSH. Closing the window detaches; remote turns and jobs keep running.",
        actions,
        t,
    ));
    if let Some(error) = &s.settings.environment_error {
        fixed = fixed.child(text(error.clone()).font(type_::LABEL).color(t.error).wrap());
    }
    let mut rows = vec![environment_row(
        s,
        t,
        k,
        "environment-local".to_owned(),
        "This machine".to_owned(),
        "Local rhema process".to_owned(),
        s.prefs.active_environment.is_none(),
        None,
    )];
    for (index, environment) in s.prefs.environments.iter().enumerate() {
        let name = environment.name.clone();
        rows.push(environment_row(
            s,
            t,
            k,
            format!("environment-{index}"),
            name.clone(),
            environment.host.clone(),
            s.prefs.active_environment.as_deref() == Some(name.as_str()),
            Some(environment.clone()),
        ));
    }
    let body = scroll_body().child(section(t, "Environments", vec![grouped(t, rows)]));
    col()
        .key("environments-pane")
        .w_full()
        .h_full()
        .min_h(0.0)
        .child(fixed)
        .child(body)
}

#[allow(clippy::too_many_arguments)]
fn environment_row(
    s: &App,
    t: &Theme,
    k: &Kit,
    key: String,
    name: String,
    secondary: String,
    selected: bool,
    environment: Option<crate::remote::RemoteEnvironment>,
) -> El {
    let connected = selected && !s.environment_connecting && s.backend.is_some();
    let connecting = selected && !connected && s.environment_connecting;
    let target = environment
        .as_ref()
        .map(|environment| environment.name.clone());
    let glyph = environment.as_ref().map(|environment| {
        icon(
            icons::environment_icon(&environment.icon).unwrap_or(&icons::GLOBE),
            16.0,
        )
        .color(t.text3)
    });
    let remove_name = name.clone();
    let edit_name = name.clone();
    let mut trailing = Vec::new();
    if connected {
        trailing.push(text("Connected").font(type_::LABEL).color(t.ok));
    } else if connecting {
        trailing.push(text("Connecting…").font(type_::LABEL).color(t.text3));
    } else if selected {
        trailing.push(text("Not connected").font(type_::LABEL).color(t.error));
    }
    if !connected {
        trailing.push(
            Button::new("Attach")
                .variant(ButtonVariant::Outline)
                .disabled(s.environment_connecting)
                .on_press(move |s: &mut App| select_environment(s, target.clone()))
                .build(k),
        );
    }
    if let Some(edit) = environment {
        trailing.push(
            IconButton::new(&icons::FILE_PEN)
                .variant(IconButtonVariant::Ghost)
                .label(format!("Edit {edit_name}"))
                .help("Edit environment")
                .on_press(move |s: &mut App| {
                    s.settings.environment_error = None;
                    s.settings.environment_add =
                        Some(crate::state::AddEnvironment::from_environment(&edit));
                })
                .build(k),
        );
        trailing.push(
            IconButton::new(&icons::TRASH_2)
                .variant(IconButtonVariant::GhostDanger)
                .label(format!("Remove {remove_name}"))
                .help("Remove environment")
                .on_press(move |s: &mut App| remove_environment(s, &remove_name))
                .build(k),
        );
    }
    let identity = col()
        .grow(1.0)
        .min_w(0.0)
        .gap(2.0)
        .child(text(name).truncate().font(ROW_TITLE).color(t.text))
        .child(
            text(secondary)
                .truncate()
                .font(crate::view::mono_ui())
                .color(t.text3),
        );
    let identity = if let Some(glyph) = glyph {
        row()
            .grow(1.0)
            .min_w(0.0)
            .gap(space::S2)
            .center_y()
            .child(glyph)
            .child(identity)
    } else {
        identity
    };
    row()
        .key(key)
        .w_full()
        .px(16.0)
        .py(space::S3)
        .gap(space::S3)
        .center_y()
        .hover(t.row_hover)
        .child(identity)
        .child(action_slot(trailing))
}

pub(crate) fn select_environment(s: &mut App, target: Option<String>) {
    if s.environment_connecting {
        return;
    }
    s.reconnect_attempt = 0;
    s.reconnect_due = None;
    s.environment_connecting = true;
    s.settings.environment_error = None;
    if s.cmds
        .send(crate::state::Cmd::SelectEnvironment(target))
        .is_err()
    {
        s.environment_connecting = false;
        s.settings.environment_error = Some("The agent connection is closed.".to_owned());
    }
}

fn remove_environment(s: &mut App, name: &str) {
    let mut updated = s.prefs.environments.clone();
    updated.retain(|environment| environment.name.as_str() != name);
    let previous = s.prefs.clone();
    s.prefs.environments = updated.clone();
    rhema_acp_client::config::retain_model_scopes(&mut s.prefs);
    s.settings.environment_error = None;
    if s.cmds
        .send(crate::state::Cmd::EnvironmentsChanged(updated))
        .is_err()
    {
        // The broker never saw the removal; a later prefs save would
        // otherwise delete it from disk anyway.
        s.prefs = previous;
        s.settings.environment_error = Some("The agent connection is closed.".to_owned());
    }
}

fn environment_dialog(s: &App, t: &Theme, k: &Kit, layer: &mut Vec<El>) {
    let Some(add) = &s.settings.environment_add else {
        return;
    };
    let editing = add.original_name.is_some();
    let mut form = col()
        .key("environment-form")
        .w_full()
        .padding(space::S3)
        .gap(space::S3)
        .child(environment_field("Name", &add.name, "dev-box", t, |add| {
            &mut add.name
        }))
        .child(environment_icon_field(&add.icon, t))
        .child(environment_field(
            "SSH destination",
            &add.host,
            "user@example.com",
            t,
            |add| &mut add.host,
        ))
        .child(environment_field(
            "Port (optional)",
            &add.port,
            "22",
            t,
            |add| &mut add.port,
        ))
        .child(environment_field(
            "Identity file (optional)",
            &add.identity_file,
            "~/.ssh/id_ed25519",
            t,
            |add| &mut add.identity_file,
        ))
        .child(
            text("SSH uses your existing config, agent, and keys. No password is stored.")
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
                    .on_press(|s: &mut App| s.settings.environment_add = None)
                    .build(k),
            )
            .child(
                Button::new("Save")
                    .variant(ButtonVariant::Submit)
                    .on_press(|s: &mut App| save_environment(s))
                    .build(k),
            ),
    );
    Dialog::new(
        "add-environment-dialog",
        if editing {
            "Edit environment"
        } else {
            "Add environment"
        },
    )
    .open(true)
    .width(560.0)
    .fit()
    .body_scrollable(true)
    .on_close(|s: &mut App| s.settings.environment_add = None)
    .child(form)
    .build(k, layer);
}

fn environment_icon_field(selected: &str, t: &Theme) -> El {
    col()
        .key("environment-icon-field")
        .w_full()
        .gap(space::S2)
        .child(text("Title bar icon").font(type_::LABEL).color(t.text2))
        .child(
            row()
                .gap(space::S2)
                .children(crate::remote::ENVIRONMENT_ICONS.iter().map(|name| {
                    let icon_name = (*name).to_owned();
                    let label_name = icon_name.clone();
                    let is_selected = selected == icon_name;
                    el().key(format!("environment-icon-{icon_name}"))
                        .role("button")
                        .label(format!("Use {label_name} icon"))
                        .size(32.0, 32.0)
                        .center()
                        .radius(radius::SM)
                        .fill(if is_selected {
                            t.accent
                        } else {
                            Color::TRANSPARENT
                        })
                        .hover(if is_selected { t.accent } else { t.elevated })
                        .on_press(move |s: &mut App| {
                            if let Some(add) = s.settings.environment_add.as_mut() {
                                add.icon = icon_name.clone();
                            }
                        })
                        .child(
                            icon(
                                icons::environment_icon(name).expect("the icon list has a glyph"),
                                17.0,
                            )
                            .color(if is_selected {
                                t.on_accent
                            } else {
                                t.text2
                            }),
                        )
                })),
        )
}

fn environment_field(
    label: &'static str,
    edit: &rune::TextEdit,
    placeholder: &str,
    t: &Theme,
    on_edit: fn(&mut crate::state::AddEnvironment) -> &mut rune::TextEdit,
) -> El {
    TextField::new(label, edit)
        .placeholder(placeholder)
        .on_edit(move |s: &mut App| {
            on_edit(
                s.settings
                    .environment_add
                    .as_mut()
                    .expect("the environment form is open"),
            )
        })
        .build(&palette::kit(*t))
        .w_full()
}

fn save_environment(s: &mut App) {
    let result = (|| {
        let add = s
            .settings
            .environment_add
            .as_ref()
            .expect("the save button only exists in the form");
        let original_name = add.original_name.clone();
        let name = add.name.text.trim().to_owned();
        let host = add.host.text.trim().to_owned();
        let port = add.port.text.trim().to_owned();
        let identity_file = add.identity_file.text.trim().to_owned();
        if name.is_empty() {
            return Err("Enter an environment name.".to_owned());
        }
        if host.is_empty() {
            return Err("Enter an SSH destination.".to_owned());
        }
        let port = if port.is_empty() {
            None
        } else {
            Some(
                port.parse::<u16>()
                    .map_err(|_| "Enter a valid port number.".to_owned())?,
            )
        };
        let environment = crate::remote::RemoteEnvironment {
            name,
            icon: add.icon.clone(),
            host,
            port,
            identity_file: (!identity_file.is_empty())
                .then(|| std::path::PathBuf::from(identity_file)),
            ..crate::remote::RemoteEnvironment::empty()
        };
        environment.validate().map_err(|error| error.to_string())?;
        validate_environment_uniqueness(s, &environment, original_name.as_deref())?;
        Ok((original_name, environment))
    })();
    match result {
        Ok((original_name, environment)) => {
            let rename = original_name
                .as_ref()
                .map(|original_name| (original_name.clone(), environment.name.clone()));
            // Stage the added list but do not commit it to the prefs until
            // the backend accepted the command; a failed send must not leave
            // a phantom environment that persists and blocks a retry.
            let added = original_name.is_none().then(|| {
                let mut environments = s.prefs.environments.clone();
                environments.push(environment.clone());
                environments
            });
            let command = if let Some(original_name) = original_name {
                crate::state::Cmd::EditEnvironment {
                    original_name,
                    environment,
                }
            } else {
                crate::state::Cmd::EnvironmentsChanged(added.clone().unwrap_or_default())
            };
            if s.cmds.send(command).is_err() {
                if let Some(add) = s.settings.environment_add.as_mut() {
                    add.error = Some("The agent connection is closed.".to_owned());
                }
            } else {
                if let Some(environments) = added {
                    s.prefs.environments = environments;
                }
                if let Some((original_name, new_name)) = rename {
                    rhema_acp_client::config::rename_model_scope(
                        &mut s.prefs,
                        &original_name,
                        &new_name,
                    );
                }
                s.settings.environment_add = None;
            }
        }
        Err(error) => {
            if let Some(add) = s.settings.environment_add.as_mut() {
                add.error = Some(error);
            }
        }
    }
}

fn validate_environment_uniqueness(
    s: &App,
    environment: &crate::remote::RemoteEnvironment,
    original_name: Option<&str>,
) -> Result<(), String> {
    if s.prefs.environments.iter().any(|existing| {
        Some(existing.name.as_str()) != original_name && existing.name == environment.name
    }) {
        return Err("An environment with that name already exists.".to_owned());
    }
    if s.prefs.environments.iter().any(|existing| {
        Some(existing.name.as_str()) != original_name
            && existing.host == environment.host
            && existing.port == environment.port
    }) {
        return Err("An environment for that SSH host and port already exists.".to_owned());
    }
    Ok(())
}

// --- Models --------------------------------------------------------------

fn models_pane(s: &App, t: &Theme, k: &Kit) -> El {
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
fn model_filter_input(s: &App, t: &Theme, k: &Kit) -> El {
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
fn is_favorite(s: &App, model: &crate::state::ModelRow) -> bool {
    let qualified = model.qualified();
    s.prefs.favorite_models.iter().any(|fav| fav == &qualified)
}

/// Adds or removes a model from the saved favorites and writes the prefs file.
fn toggle_favorite(s: &mut App, qualified: &str) {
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
fn models_in_favorite_order<'a>(
    s: &App,
    rows: &'a [crate::state::ModelRow],
) -> Vec<(usize, &'a crate::state::ModelRow)> {
    let mut ordered: Vec<(usize, &'a crate::state::ModelRow)> = rows.iter().enumerate().collect();
    ordered.sort_by_key(|(_, model)| !is_favorite(s, model));
    ordered
}

/// The provider catalog entry behind a model row's instance namespace.
fn model_provider(s: &App, model: &crate::state::ModelRow) -> Option<&'static ProviderEntry> {
    crate::view::provider_entry_for_instance(s, &model.instance)
        .or_else(|| crate::state::instance_provider_entry(&model.instance))
}

/// The provider name shown under a model. Canonical namespaces read as the
/// provider label alone; a custom instance name stays beside it so two
/// accounts of one provider remain distinguishable.
fn model_provider_label(entry: Option<&'static ProviderEntry>, instance: &str) -> String {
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
fn select_default_model(s: &mut App, qualified: &str) {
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
    }
}

/// Switches the session's model and closes the picker.
fn select_model(s: &mut App, qualified: &str) {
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
enum ModelPick {
    Default,
    Session,
}

fn model_row(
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

// --- MCP -----------------------------------------------------------------

fn mcp_pane(s: &App, t: &Theme, k: &Kit) -> El {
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

fn mcp_dialog(s: &App, t: &Theme, k: &Kit, layer: &mut Vec<El>) {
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

fn mcp_field(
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

fn save_mcp_server(s: &mut App) {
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

// --- Capabilities --------------------------------------------------------

/// The active environment's cached capabilities snapshot: refreshed
/// from the local config on boot and after each saved change, or carried
/// by a remote broker's state snapshot.
fn capabilities_snapshot(s: &App) -> Option<crate::capabilities::Snapshot> {
    s.capabilities.clone()
}

/// Sends one capability change to the worker. False when the channel
/// is closed.
fn send_capability(s: &mut App, command: crate::capabilities::Command) -> bool {
    s.cmds
        .send(crate::state::Cmd::Capabilities(command))
        .is_ok()
}

fn capabilities_unavailable(s: &App, t: &Theme) -> El {
    let message = if s.backend.is_none() {
        "Connect to this environment to load its capability settings."
    } else {
        "This broker predates capability settings. Update the remote rhema-desktop broker to manage them here."
    };
    empty_note(message, t)
}

fn capability_pane(key: &'static str, fixed: El, body: El) -> El {
    col()
        .key(key)
        .w_full()
        .h_full()
        .min_h(0.0)
        .child(fixed)
        .child(body)
}

const SANDBOX_CHOICES: &[(&str, &str)] = &[
    ("Bubblewrap", "bwrap"),
    ("Docker", "docker"),
    ("LXD", "lxd"),
    ("SSH", "ssh"),
    ("Ecrou", "ecrou"),
];

const WEBSEARCH_CHOICES: &[(&str, &str)] = &[
    ("Brave", "brave"),
    ("Exa", "exa"),
    ("Tavily", "tavily"),
    ("OpenCode", "opencode"),
    ("SearXNG", "searxng"),
];

const DECISION_CHOICES: &[(&str, &str)] = &[
    ("Jev", "jev"),
    ("Clef", "clef"),
    ("OpenRouter", "openrouter"),
    ("OpenCode", "opencode"),
];

fn choice_index(choices: &[(&'static str, &'static str)], value: &str) -> usize {
    choices
        .iter()
        .position(|(_, known)| *known == value)
        .unwrap_or(0)
}

fn bwrap_posture_detail(host: Option<&str>, network: Option<bool>) -> String {
    let host = match host.unwrap_or("ro") {
        "none" => "system files only",
        "rw" => "read-write host",
        _ => "read-only host",
    };
    let network = if network.unwrap_or(true) {
        "network"
    } else {
        "no network"
    };
    format!("{host} · {network}")
}

// --- Sandbox -------------------------------------------------------------

fn sandbox_pane(s: &App, t: &Theme, k: &Kit) -> El {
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
fn sandbox_row(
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

fn cap_field(
    label: &'static str,
    edit: &rune::TextEdit,
    placeholder: &str,
    t: &Theme,
    on_edit: fn(&mut App) -> &mut rune::TextEdit,
) -> El {
    field(label, edit, placeholder, t, on_edit).w_full()
}

fn sandbox_dialog(s: &App, t: &Theme, k: &Kit, layer: &mut Vec<El>) {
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

fn save_sandbox(s: &mut App) {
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

// --- Skills --------------------------------------------------------------

fn skills_pane(s: &App, t: &Theme, k: &Kit) -> El {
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

// --- Subagents -----------------------------------------------------------

fn subagents_pane(s: &App, t: &Theme, k: &Kit) -> El {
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

fn subagent_model_picker(s: &App, t: &Theme, k: &Kit) -> El {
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

// --- Web search ----------------------------------------------------------

fn websearch_pane(s: &App, t: &Theme, k: &Kit) -> El {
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

fn websearch_dialog(s: &App, t: &Theme, k: &Kit, layer: &mut Vec<El>) {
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

fn save_websearch(s: &mut App) {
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

// --- Decision models -----------------------------------------------------

fn decision_pane(s: &App, t: &Theme, k: &Kit) -> El {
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

fn decision_dialog(s: &App, t: &Theme, k: &Kit, layer: &mut Vec<El>) {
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

fn save_decision(s: &mut App) {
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

// --- Appearance ----------------------------------------------------------

fn appearance_pane(s: &App, t: &Theme, k: &Kit) -> El {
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
fn palette_rows(s: &App, t: &Theme) -> Vec<El> {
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

fn palette_row(s: &App, t: &Theme, palette: Palette, inputs: palette::PaletteInputs<'_>) -> El {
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
fn palette_swatch(preview: Theme, t: &Theme) -> El {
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
fn typography_card(s: &App, t: &Theme, k: &Kit) -> El {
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
fn save_content_size(s: &mut App, value: Option<f64>) {
    let Some(px) = value else { return };
    let mut prefs = s.prefs.clone();
    prefs.content_size = Some(px as f32);
    s.prefs = prefs.clone();
    crate::save_ui_prefs(s);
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

// --- About ---------------------------------------------------------------

/// The agent binary the ACP worker spawns; overridable for tests and
/// alternative installs.
fn rhema_command() -> String {
    std::env::var("RHEMA_DESKTOP_ACP_COMMAND").unwrap_or_else(|_| "rhema".to_owned())
}

/// The version `rhema --version` prints, or `None` while the background
/// probe has not answered yet. The probe runs once in its own thread and
/// wakes the window when it finishes.
fn rhema_version(waker: &crate::state::Waker) -> Option<Option<String>> {
    static VERSION: std::sync::OnceLock<std::sync::Mutex<Option<Option<String>>>> =
        std::sync::OnceLock::new();
    static STARTED: std::sync::Once = std::sync::Once::new();
    let slot = VERSION.get_or_init(|| std::sync::Mutex::new(None));
    STARTED.call_once(|| {
        let waker = waker.clone();
        std::thread::spawn(move || {
            let version = probe_rhema_version();
            *slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(version);
            crate::state::wake(&waker);
        });
    });
    slot.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// Runs `rhema --version` and extracts the bare version number.
fn probe_rhema_version() -> Option<String> {
    let output = std::process::Command::new(rhema_command())
        .arg("--version")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_rhema_version(&stdout).or_else(|| {
        let stderr = String::from_utf8_lossy(&output.stderr);
        parse_rhema_version(&stderr)
    })
}

/// Turns a `rhema --version` line such as `rhema v0.6.5+1f959524` into
/// the bare version number.
fn parse_rhema_version(output: &str) -> Option<String> {
    let line = output
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())?;
    let rest = match line.strip_prefix("rhema") {
        Some(after) if after.is_empty() || after.starts_with(char::is_whitespace) => after.trim(),
        _ => line,
    };
    let version = rest.strip_prefix('v').unwrap_or(rest).trim();
    (!version.is_empty()).then(|| version.to_owned())
}

fn about_pane(s: &App, t: &Theme) -> El {
    let brand = col()
        .key("about-brand")
        .w_full()
        .padding(16.0)
        .gap(space::S3)
        .radius(radius::LG)
        .fill(t.surface)
        .border(1.0, t.border)
        .child(
            row()
                .w_full()
                .gap(space::S3)
                .center_y()
                .child(el().size(44.0, 44.0).shrink().pixels(&crate::view::logo()))
                .child(
                    col()
                        .gap(2.0)
                        .child(text("Rhema Desktop").font(CARD_TITLE).color(t.text))
                        .child(
                            text(format!(
                                "v{} \u{b7} {} \u{b7} the Rune UI framework",
                                env!("CARGO_PKG_VERSION"),
                                match rhema_version(&s.waker) {
                                    Some(Some(version)) => format!("rhema {version}"),
                                    Some(None) => "rhema unavailable".to_owned(),
                                    None => "checking the rhema version".to_owned(),
                                }
                            ))
                            .font(crate::view::mono_ui())
                            .color(t.text3),
                        ),
                ),
        );
    let description = col()
        .key("about-description")
        .w_full()
        .padding(16.0)
        .gap(4.0)
        .radius(radius::LG)
        .fill(t.surface)
        .border(1.0, t.border)
        .child(
            text("The same sessions, config, and secret store as rhema-code: a conversation saved here resumes in the terminal and the other way around.")
                .font(type_::BODY)
                .color(t.text2)
                .wrap(),
        );
    col().key("about-pane").w_full().h_full().min_h(0.0).child(
        scroll_body()
            .pt(space::S6)
            .child(section(t, "About", vec![brand, description])),
    )
}

/// The provider rail beside the model list: a favorites switch, then one
/// mark per provider instance the catalog has.
fn model_provider_rail(s: &App, t: &Theme, k: &Kit, rows: &[crate::state::ModelRow]) -> El {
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
mod capabilities_tests {
    use super::*;

    #[test]
    fn parses_rhema_version_output() {
        assert_eq!(
            parse_rhema_version("rhema v0.6.5+1f959524.dirty\n").as_deref(),
            Some("0.6.5+1f959524.dirty")
        );
        assert_eq!(
            parse_rhema_version("rhema 0.6.5\n").as_deref(),
            Some("0.6.5")
        );
        assert_eq!(parse_rhema_version("0.6.5\n").as_deref(), Some("0.6.5"));
        assert_eq!(parse_rhema_version("\n\n"), None);
    }

    #[test]
    fn settings_search_matches_names_groups_and_keywords() {
        assert!(section_matches(SettingsSection::Skills, "skills"));
        assert!(section_matches(SettingsSection::Skills, "capabilities"));
        assert!(section_matches(SettingsSection::Appearance, "font"));
        assert!(section_matches(SettingsSection::Appearance, "colors"));
        assert!(section_matches(SettingsSection::Appearance, "dracula"));
        assert!(section_matches(SettingsSection::WebSearch, "provider"));
        assert!(!section_matches(SettingsSection::Skills, "web search"));
    }

    #[test]
    fn capability_choices_match_the_backend_catalog() {
        fn values(choices: &[(&str, &str)]) -> Vec<String> {
            choices
                .iter()
                .map(|(_, value)| (*value).to_owned())
                .collect()
        }
        fn backend_values(choices: &[(&str, &'static str)]) -> Vec<String> {
            choices
                .iter()
                .map(|(value, _)| (*value).to_owned())
                .collect()
        }
        assert_eq!(
            values(SANDBOX_CHOICES),
            backend_values(crate::capabilities::SANDBOX_INSTANCE_KINDS)
        );
        assert_eq!(
            values(WEBSEARCH_CHOICES),
            backend_values(crate::capabilities::WEBSEARCH_KINDS)
        );
        assert_eq!(
            values(DECISION_CHOICES),
            backend_values(crate::capabilities::DECISION_KINDS)
        );
    }
}
