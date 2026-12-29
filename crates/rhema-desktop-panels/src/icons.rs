//! The icon set: Lucide glyphs for controls and environments, and the
//! provider marks from OpenCode's provider sprite for the add-provider
//! catalog. Every file is an SVG tinted by the element's color through
//! `currentColor`.

use rune::Icon;

macro_rules! lucide {
    ($name:ident, $lucide:literal) => {
        pub static $name: Icon = Icon {
            name: stringify!($name),
            view: 24.0,
            body: include_str!(concat!("../../../assets/lucide/", $lucide, ".svg")),
        };
    };
}

lucide!(MESSAGE_SQUARE, "message-square");
lucide!(PLUS, "plus");
lucide!(CIRCLE_PLUS, "circle-plus");
lucide!(SETTINGS, "settings");
lucide!(PANEL_LEFT, "panel-left");
lucide!(ARROW_UP, "arrow-up");
lucide!(PAPERCLIP, "paperclip");
lucide!(X, "x");
lucide!(SQUARE_TERMINAL, "square-terminal");
lucide!(FILE_TEXT, "file-text");
lucide!(FILE_PLUS, "file-plus");
lucide!(FILE_PEN, "file-pen");
lucide!(TRASH_2, "trash-2");
lucide!(FOLDER_PLUS, "folder-plus");
lucide!(FOLDER, "folder");
lucide!(FOLDER_OPEN, "folder-open");
lucide!(FOLDER_SEARCH, "folder-search");
lucide!(TEXT_SEARCH, "text-search");
lucide!(SEARCH, "search");
lucide!(ZOOM_IN, "zoom-in");
lucide!(EYE, "eye");
lucide!(GLOBE, "globe");
lucide!(SERVER, "server");
lucide!(CLOUD, "cloud");
lucide!(LAPTOP, "laptop");
lucide!(HARD_DRIVE, "hard-drive");
lucide!(PC_CASE, "pc-case");
lucide!(MONITOR, "monitor");
lucide!(UPLOAD, "upload");
lucide!(DOWNLOAD, "download");
lucide!(VARIABLE, "variable");
lucide!(STAR, "star");
lucide!(STAR_FILLED, "star-filled");
lucide!(CHECK, "check");
lucide!(CODE, "code");
lucide!(GIT_BRANCH, "git-branch");
lucide!(GAUGE, "gauge");
lucide!(LIGHTBULB, "lightbulb");
lucide!(SUN, "sun");
lucide!(MOON, "moon");
lucide!(PALETTE, "palette");
lucide!(WALLET, "wallet");

lucide!(PLAY, "play");
lucide!(CHEVRON_LEFT, "chevron-left");
lucide!(CHEVRON_RIGHT, "chevron-right");
lucide!(CHEVRON_DOWN, "chevron-down");

lucide!(BOT, "bot");
lucide!(BETA, "beta");
lucide!(USER, "user");
lucide!(INFO, "info");
lucide!(PLANE, "plane");
lucide!(CPU, "cpu");
lucide!(BRAIN, "brain");

lucide!(CIRCLE_X, "circle-x");
lucide!(COPY, "copy");
lucide!(REFRESH_CW, "refresh-cw");

macro_rules! provider {
    ($name:ident, $file:literal) => {
        pub static $name: Icon = Icon::svg(
            stringify!($name),
            include_str!(concat!("../../../assets/providers/", $file, ".svg")),
        );
    };
}

provider!(OPENAI, "openai");
provider!(ANTHROPIC, "anthropic");
provider!(ZAI, "zai");
provider!(MISTRAL, "mistral");
provider!(OPENCODE_GO, "opencode-go");
provider!(GITHUB_COPILOT, "github-copilot");
provider!(OPENROUTER, "openrouter");
provider!(GOOGLE, "google");
provider!(DEEPSEEK, "deepseek");
provider!(SUBQ, "subq");
provider!(LLAMA, "llama");
provider!(STRATA, "strata");
provider!(QENGINE, "qengine");
provider!(FIREWORKS, "fireworks");
provider!(VERCEL, "vercel");

/// Looks up one of the icons offered by the environment editor.
pub fn environment_icon(name: &str) -> Option<&'static Icon> {
    match name {
        "globe" => Some(&GLOBE),
        "server" => Some(&SERVER),
        "cloud" => Some(&CLOUD),
        "laptop" => Some(&LAPTOP),
        "hard-drive" => Some(&HARD_DRIVE),
        "pc-case" => Some(&PC_CASE),
        "monitor" => Some(&MONITOR),
        // Icons offered before the hardware-style list remain readable in
        // saved environments.
        "square-terminal" => Some(&SQUARE_TERMINAL),
        "code" => Some(&CODE),
        "git-branch" => Some(&GIT_BRANCH),
        "folder-open" => Some(&FOLDER_OPEN),
        "cpu" => Some(&CPU),
        "bot" => Some(&BOT),
        "plane" => Some(&PLANE),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_configurable_environment_icon_has_a_lucide_glyph() {
        for name in rhema_acp_client::remote::ENVIRONMENT_ICONS {
            assert!(environment_icon(name).is_some(), "missing icon {name}");
        }
        assert!(environment_icon("not-an-icon").is_none());
    }

    #[test]
    fn every_provider_mark_has_a_view_box() {
        for icon in [
            &OPENAI,
            &ANTHROPIC,
            &ZAI,
            &MISTRAL,
            &OPENCODE_GO,
            &GITHUB_COPILOT,
            &OPENROUTER,
            &GOOGLE,
            &DEEPSEEK,
            &SUBQ,
            &LLAMA,
            &STRATA,
            &QENGINE,
            &FIREWORKS,
            &VERCEL,
        ] {
            assert!(
                icon.view_box().is_some(),
                "provider mark {} has no view box",
                icon.name
            );
        }
    }
}
