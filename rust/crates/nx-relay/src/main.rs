use nx_relay::{install_sighup, Config, Relay};
use std::process::ExitCode;

fn main() -> ExitCode {
    let config = match Config::from_env() {
        Ok(config) => config,
        Err(error) => {
            eprintln!("nx-relay: {error}");
            return ExitCode::from(1);
        }
    };
    install_sighup();
    let mut running = match Relay::bind(config) {
        Ok(running) => running,
        Err(error) => {
            eprintln!("nx-relay: {error}");
            return ExitCode::from(1);
        }
    };
    running.wait();
    ExitCode::SUCCESS
}
