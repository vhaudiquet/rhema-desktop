//! Standalone headless broker for remote Rhema Desktop environments.

#![forbid(unsafe_code)]

fn main() {
    if let Err(err) = rhema_desktop_backend::broker::main_args() {
        eprintln!("rhema-broker: {err:#}");
        std::process::exit(1);
    }
}
