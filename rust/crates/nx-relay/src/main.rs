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
    if let Err(error) = install_sighup() {
        eprintln!("nx-relay: {error}");
        return ExitCode::from(1);
    }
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
