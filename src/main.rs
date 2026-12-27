//! Rhema Desktop: the Rune window host for the Rhema panels. It
//! parses arguments, starts the agent worker, supplies window chrome,
//! fonts, and the `root()` composition, and joins the worker on exit.

#![forbid(unsafe_code)]
#![cfg_attr(windows, windows_subsystem = "windows")]

use rhema_acp_client::{agent, config, files};
use rhema_desktop_panels::{App, WindowEnv};
use rune::{AppSpec, Cx, El};

/// The `--version` line: the release legs compare it with the tag
/// before publishing a build.
fn version_line() -> String {
    format!("rhema-desktop {}", env!("CARGO_PKG_VERSION"))
}

/// The host's Rune view: it reads the platform's chrome insets, lets
/// the panels compose the body and overlays, and wraps them in the
/// one top-level `root()`.
fn view(s: &App, cx: &mut Cx<App>) -> El {
    let insets = cx.chrome_insets();
    let (width, height) = cx.window_size();
    let env = WindowEnv {
        width,
        height,
        inset_top: insets.top,
        inset_leading: insets.leading,
        inset_trailing: insets.trailing,
    };
    let (shell, overlays) = rhema_desktop_panels::view(s, &env);
    rune_kit::root(shell, overlays)
}

fn main() {
    // `--version` answers before Rune boots, so the release legs can
    // check a built binary against its tag without a display server.
    if let Some(flag) = std::env::args().nth(1)
        && matches!(flag.as_str(), "--version" | "-V")
    {
        println!("{}", version_line());
        return;
    }

    // Matches the desktop entry, icons, and portals on Linux.
    rune::set_app_id("rs.rhema.desktop");

    // A workspace arrives as a bare path argument; anything else in the
    // extras is a flag value the app does not know, and must not
    // become one.
    let workspace = rune::extra_args()
        .iter()
        .find(|arg| !arg.starts_with('-') && std::path::Path::new(arg.as_str()).is_dir())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| {
            std::env::current_dir().unwrap_or_else(|_| std::path::PathBuf::from("."))
        });
    let workspace = files::normalize_path(workspace.canonicalize().unwrap_or(workspace));

    // The light config keeps the keychain off the startup path: the
    // window opens on it, the worker boots fully and reports back.
    let cfg = match config::Cfg::boot_light(&workspace) {
        Ok(cfg) => cfg,
        Err(err) => {
            eprintln!("rhema-desktop: {err:#}");
            std::process::exit(1);
        }
    };
    let prefs = config::load_prefs(&cfg.home);

    // The three faces of the app, embedded and registered at boot. A
    // non-empty `fonts` list replaces the built-ins entirely, so the
    // three Inter cuts ride along to keep the chrome exactly as it
    // was; the sans slot is Inter, the mono slot is JetBrains Mono
    // (tool rows, code blocks, captions), and message text names Plus
    // Jakarta Sans through `content_style`.
    static EMBEDDED: &[&[u8]] = &[
        include_bytes!("../assets/fonts/Inter-Regular.ttf"),
        include_bytes!("../assets/fonts/Inter-Medium.ttf"),
        include_bytes!("../assets/fonts/Inter-SemiBold.ttf"),
        include_bytes!("../assets/fonts/PlusJakartaSans-VF.ttf"),
        include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf"),
        include_bytes!("../assets/fonts/JetBrainsMono-Medium.ttf"),
        include_bytes!("../assets/fonts/JetBrainsMono-Bold.ttf"),
    ];

    let waker = rhema_desktop_panels::Waker::default();
    // Scene captures are deterministic, self-contained UI fixtures.
    // Real headless ACP smoke runs do not pass --scene and keep the worker.
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    let scene = args
        .iter()
        .position(|arg| arg == "--scene")
        .and_then(|index| args.get(index + 1))
        .map(String::as_str);
    let scene_capture = rune::is_headless() && scene.is_some();
    let (cmds, events, worker) = if scene_capture {
        let (cmds, events) = agent::offline();
        (cmds, events, None)
    } else {
        let (cmds, events, worker) = agent::start(cfg.clone(), prefs.clone(), waker.clone(), None);
        (cmds, events, Some(worker))
    };

    // The headless test hook: a prompt submitted through the composer's
    // own path once the frame loop runs, so a real turn can be watched
    // end to end.
    let test_prompt = std::env::var("RHEMA_DESKTOP_PROMPT")
        .ok()
        .filter(|p| !p.is_empty());

    let state = rhema_desktop_panels::initial_state(
        cfg.clone(),
        prefs.clone(),
        cmds,
        events,
        waker,
        test_prompt,
    );

    let mut spec = AppSpec::without_init("Rhema Desktop", (1180.0, 760.0), view);
    spec.min_size = Some((760.0, 520.0));
    spec.fonts = EMBEDDED;
    spec.families = ("Inter", "JetBrains Mono");
    spec.setup = Some(rhema_desktop_panels::setup);
    spec.poll = Some(rhema_desktop_panels::poll);
    spec.on_key = Some(rhema_desktop_panels::on_key);
    spec.scenes = rhema_desktop_panels::scenes();

    let app = rune::App::new_with(spec, move || state)
        .on_network_change(rhema_desktop_panels::on_network_change);
    let app = app
        .titlebar(rune::Titlebar::new(rhema_desktop_panels::TITLEBAR_H))
        .chrome(rune::Chrome {
            full_size_content: true,
            traffic_lights: None,
            drag_regions: true,
        });
    // `cargo run` launches a bare executable, not an .app bundle, so macOS has no
    // Info.plist icon to draw. Give the Dock, taskbar and window an icon at runtime.
    rune::set_app_icon(include_bytes!("../assets/app-icon.png"))
        .expect("the bundled app icon decodes");
    app.run();
    if let Some(worker) = worker {
        worker.join();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_line_names_the_package_version() {
        assert_eq!(
            version_line(),
            format!("rhema-desktop {}", env!("CARGO_PKG_VERSION"))
        );
    }
}
