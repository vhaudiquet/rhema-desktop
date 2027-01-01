//! The settings sheet: a window in the window, the TUI's settings
//! screen carried to a floating panel with its own sidebar. Groups and
//! order follow rhema-code, with Environment on top for this app's
//! SSH targets: Environment (Environments), Session (Providers, Models,
//! Profiles), Capabilities (Sandbox, Skills, Subagents, MCP, Web search,
//! Decision models), Interface (Appearance), and System (About).

use rhema_acp_client::login::LoginUpdate;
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

mod about;
mod appearance;
mod capabilities;
mod decision;
mod environments;
mod mcp;
mod models;
mod profiles;
mod providers;
mod sandbox;
mod skills;
mod subagents;
mod websearch;

use about::*;
use appearance::*;
use capabilities::*;
use decision::*;
use environments::*;
use mcp::*;
use models::*;
use profiles::*;
use providers::*;
use sandbox::*;
use skills::*;
use subagents::*;
use websearch::*;

pub(crate) use environments::select_environment;
pub use models::model_popover;
pub use providers::poll_login;

#[cfg(test)]
mod environments_tests {
    use super::*;

    fn app() -> (
        crate::state::App,
        std::sync::mpsc::Receiver<crate::state::Cmd>,
    ) {
        let (cmds, cmds_rx) = std::sync::mpsc::channel();
        let (_events_tx, events) = std::sync::mpsc::channel();
        let cfg = rhema_acp_client::config::Cfg {
            home: rhema_acp_client::config::Home::under_home(&std::env::temp_dir()),
            doc: Default::default(),
            profile_name: String::new(),
            workspace: std::env::temp_dir(),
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
    fn a_click_on_another_environment_supersedes_a_connecting_one() {
        let (mut s, cmds_rx) = app();
        s.environment_connecting = true;
        s.environment_connecting_target = Some("box".to_owned());

        // Switching to this machine must go through, not wait for box.
        environments::select_environment(&mut s, None);

        assert!(matches!(
            cmds_rx.try_recv().ok(),
            Some(crate::state::Cmd::SelectEnvironment(None))
        ));
        assert!(s.environment_connecting);
        assert_eq!(s.environment_connecting_target, None);
    }

    #[test]
    fn a_second_click_on_the_connecting_environment_is_a_duplicate() {
        let (mut s, cmds_rx) = app();
        s.environment_connecting = true;
        s.environment_connecting_target = Some("box".to_owned());

        environments::select_environment(&mut s, Some("box".to_owned()));

        assert!(cmds_rx.try_recv().is_err());
        assert!(s.environment_connecting);
        assert_eq!(s.environment_connecting_target.as_deref(), Some("box"));
    }

    #[test]
    fn a_click_records_the_target_it_connects_to() {
        let (mut s, _cmds_rx) = app();

        environments::select_environment(&mut s, Some("box".to_owned()));

        assert!(s.environment_connecting);
        assert_eq!(s.environment_connecting_target.as_deref(), Some("box"));
    }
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
