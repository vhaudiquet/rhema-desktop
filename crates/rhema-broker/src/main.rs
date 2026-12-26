//! Standalone headless broker for remote Rhema Desktop environments.

#![forbid(unsafe_code)]

fn main() {
    if let Err(err) = rhema_broker::main_args() {
        eprintln!("rhema-broker: {err:#}");
        let code = if err.downcast_ref::<rhema_broker::WireMismatch>().is_some() {
            rhema_broker::PROBE_WIRE_MISMATCH
        } else {
            1
        };
        std::process::exit(code);
    }
}
