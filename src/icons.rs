//! The icon set: Lucide glyphs, one source for every shape in the
//! window. Each file is the icon's own SVG, 24 view box, stroke drawn,
//! tinted by the element's color through `currentColor`.

use rune::Icon;

macro_rules! lucide {
    ($name:ident, $lucide:literal) => {
        pub static $name: Icon = Icon {
            name: stringify!($name),
            view: 24.0,
            body: include_str!(concat!("../lucide/", $lucide, ".svg")),
        };
    };
}

lucide!(MESSAGE_SQUARE, "message-square");
lucide!(PLUS, "plus");
lucide!(SETTINGS, "settings");
lucide!(PANEL_LEFT, "panel-left");
lucide!(ARROW_UP, "arrow-up");
lucide!(PAPERCLIP, "paperclip");
lucide!(X, "x");
lucide!(SPARKLES, "sparkles");
lucide!(SQUARE_TERMINAL, "square-terminal");
lucide!(FILE_TEXT, "file-text");
lucide!(FILE_PLUS, "file-plus");
lucide!(FILE_PEN, "file-pen");
lucide!(TRASH_2, "trash-2");
lucide!(FOLDER_PLUS, "folder-plus");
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
lucide!(CODE, "code");
lucide!(GIT_BRANCH, "git-branch");

lucide!(PLAY, "play");

lucide!(GEM, "gem");
lucide!(BOT, "bot");
lucide!(ROUTE, "route");
lucide!(WAVES, "waves");
lucide!(ZAP, "zap");
lucide!(WIND, "wind");
lucide!(ACTIVITY, "activity");
lucide!(PLANE, "plane");
lucide!(CPU, "cpu");

lucide!(CIRCLE_X, "circle-x");
lucide!(COPY, "copy");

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
        for name in rhema_desktop_backend::remote::ENVIRONMENT_ICONS {
            assert!(environment_icon(name).is_some(), "missing icon {name}");
        }
        assert!(environment_icon("not-an-icon").is_none());
    }
}
