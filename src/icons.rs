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
lucide!(FOLDER, "folder");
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
lucide!(GLOBE, "globe");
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
