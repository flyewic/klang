//! `klangd` — headless PipeWire audio routing and real-time DSP daemon.
#![expect(clippy::print_stdout, reason = "CLI daemon startup banner")]

fn main() {
    let (proto, config_dir, pw_prop, rate, effects) = klang_engine::engine_banner();
    println!(
        "klangd scaffold (protocol={proto}, config={config_dir}, pw={pw_prop}, rate={rate}, effects={effects})"
    );
}
