//! Minimal C-2b-1a stage entry point for the native `ChatGPTnx` binary.
//!
//! The real WebView2/tray/single-instance shell arrives in later batches. This
//! stage only parses non-interactive modes and never touches live accounts,
//! processes, or scripts.
#![cfg_attr(windows, windows_subsystem = "windows")]

use nx_desktop::assets::{self, PRODUCT_VERSION};
use nx_desktop::bridge::{self, Bridge, BridgeCheck};
use nx_desktop::service::Service;
use nx_vault::json::Json;

fn print_json(value: &Json) -> std::io::Result<()> {
    let text = value.to_compact().map_err(std::io::Error::other)?;
    println!("{text}");
    Ok(())
}

fn once() -> std::io::Result<()> {
    let service = Service::new();
    let data = service.get_data(false);
    let account_count = data
        .get("accounts")
        .and_then(Json::as_array)
        .map_or(0, |accounts| accounts.len());
    let current_account_detected = data
        .get("current")
        .is_some_and(|current| !current.is_null());
    print_json(&Json::object([
        ("version", Json::from(PRODUCT_VERSION)),
        ("account_count", Json::Int(account_count as i64)),
        (
            "current_account_detected",
            Json::Bool(current_account_detected),
        ),
    ]))
}

fn bridge_check() -> i32 {
    let mut bridge = Bridge::new(Service::new());
    match bridge::self_check(&mut bridge) {
        Ok(BridgeCheck {
            methods,
            implemented,
            unavailable,
        }) => {
            let _ = print_json(&Json::object([
                ("ok", Json::Bool(true)),
                ("version", Json::from(PRODUCT_VERSION)),
                ("methods", Json::Int(methods as i64)),
                ("implemented", Json::Int(implemented as i64)),
                ("unavailable", Json::Int(unavailable as i64)),
            ]));
            0
        }
        Err(error) => {
            let _ = print_json(&Json::object([
                ("ok", Json::Bool(false)),
                ("error", Json::from(error)),
            ]));
            1
        }
    }
}

fn stage_status() -> std::io::Result<()> {
    let manifest = assets::mobile_manifest();
    let mobile_count = manifest
        .get("files")
        .and_then(Json::as_array)
        .map_or(0, |files| files.len());
    print_json(&Json::object([
        ("stage", Json::from("C-2b-1a")),
        ("status", Json::from("skeleton")),
        ("version", Json::from(PRODUCT_VERSION)),
        ("bridge_methods", Json::Int(bridge::METHODS.len() as i64)),
        (
            "desktop_html_bytes",
            Json::Int(assets::desktop_html().len() as i64),
        ),
        ("mobile_assets", Json::Int(mobile_count as i64)),
        ("live_io", Json::Bool(false)),
    ]))
}

fn run(args: &[String]) -> i32 {
    match args {
        [] => match stage_status() {
            Ok(()) => 0,
            Err(_) => 1,
        },
        [flag] if flag == "--once" => match once() {
            Ok(()) => 0,
            Err(_) => 1,
        },
        [flag] if flag == "--bridge-check" => bridge_check(),
        [flag] if flag == "--version" => {
            println!("{PRODUCT_VERSION}");
            0
        }
        [flag] if flag == "--help" || flag == "-h" => {
            println!(
                "ChatGPTnx {PRODUCT_VERSION} (C-2b-1a skeleton)\n\
                 usage: ChatGPTnx [--once | --bridge-check | --version | --help]"
            );
            0
        }
        _ => {
            eprintln!("usage: ChatGPTnx [--once | --bridge-check | --version | --help]");
            2
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    std::process::exit(run(&args));
}
