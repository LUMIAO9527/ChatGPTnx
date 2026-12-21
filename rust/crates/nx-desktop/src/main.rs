//! Native `ChatGPTnx` binary entry point for milestone C-2b-2a.
//!
//! The real WebView2/tray window loop is gated on the pinned WebView2 SDK,
//! which is not present on this machine. This stage wires CLI/env lifecycle,
//! location-marker handling, the single-instance mutex, `--once`, and reports
//! an explicit `webview2_unavailable` error for interactive modes instead of
//! pretending a host exists.
#![cfg_attr(windows, windows_subsystem = "windows")]

use nx_desktop::assets::{self, PRODUCT_VERSION};
use nx_desktop::bridge::{self, Bridge, BridgeCheck};
use nx_desktop::lifecycle::{self, Environment, OnceStatus, SingleInstancePort};
use nx_desktop::ports::Ports;
use nx_desktop::service::Service;
use nx_desktop::shell::Win32TraySignal;
use nx_desktop::webview_host::{DynamicWebView2Host, WebViewConfig, WebViewError, WebViewHost};
use nx_vault::json::Json;
use std::path::{Path, PathBuf};
use std::process::Command;

fn print_json(value: &Json) -> std::io::Result<()> {
    let text = value.to_compact().map_err(std::io::Error::other)?;
    println!("{text}");
    Ok(())
}

fn codex_home() -> PathBuf {
    std::env::var_os("CODEX_HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::var_os("USERPROFILE")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("."))
                .join(".codex")
        })
}

fn once_status(root: &Path) -> OnceStatus {
    let data = match Service::open(root, codex_home(), Ports::headless()) {
        Ok(service) => service.get_data(false),
        Err(_) => Service::new().get_data(false),
    };
    let account_count = data
        .get("accounts")
        .and_then(Json::as_array)
        .map_or(0, |accounts| accounts.len());
    let current_account_detected = data
        .get("current")
        .is_some_and(|current| !current.is_null());
    OnceStatus {
        account_count,
        current_account_detected,
    }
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
        ("stage", Json::from("C-2b-2a")),
        ("status", Json::from("host-unavailable")),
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
    if args.is_empty() {
        return match stage_status() {
            Ok(()) => 0,
            Err(_) => 1,
        };
    }
    let options = match lifecycle::parse_cli(args) {
        Ok(options) => options,
        Err(error) => {
            eprintln!("{error}");
            return 2;
        }
    };
    if options.help {
        println!(
            "ChatGPTnx {PRODUCT_VERSION}\n\
             usage: ChatGPTnx [--once | --uninstall | --home DIR | --bridge-check | --version | --help]"
        );
        return 0;
    }
    if options.version {
        println!("{PRODUCT_VERSION}");
        return 0;
    }
    if options.bridge_check {
        return bridge_check();
    }

    let env = Environment::from_process();
    let root = lifecycle::resolve_root(&options, &env);
    let current_exe = std::env::current_exe().ok();
    lifecycle::set_app_user_model_id();
    nx_desktop::shell::set_process_dpi_awareness();

    if options.once {
        let mut port = lifecycle::Win32SingleInstance::new();
        let mut clock = lifecycle::SystemRetryClock::default();
        let identity = lifecycle::SystemFileIdentity;
        let outcome = lifecycle::run_once(
            &options,
            &env,
            current_exe.as_deref(),
            &identity,
            &mut port,
            &mut clock,
            || once_status(&root),
        );
        if let Some(target) = outcome.redirect {
            return match Command::new(&target)
                .args(args)
                .env("CHATGPTNX_SHOW", "1")
                .status()
            {
                Ok(status) => status.code().unwrap_or(1),
                Err(error) => {
                    eprintln!("ChatGPTnx 无法启动定位目标：{error}");
                    1
                }
            };
        }
        if !outcome.stdout.is_empty() {
            print!("{}", outcome.stdout);
        }
        if !outcome.stderr.is_empty() {
            eprint!("{}", outcome.stderr);
        }
        return outcome.exit_code;
    }

    let identity = lifecycle::SystemFileIdentity;
    let location =
        lifecycle::resolve_startup_location(&options, &root, current_exe.as_deref(), &identity);
    let mode = options.mode(env.chatgptnx_show);
    let mut port = lifecycle::Win32SingleInstance::new();
    let mut clock = lifecycle::SystemRetryClock::default();
    match lifecycle::acquire_single_instance(&mut port, &mut clock, &options) {
        Ok(lifecycle::AcquireOutcome::Busy { .. }) => {
            let mut tray = Win32TraySignal;
            match lifecycle::handle_duplicate_launch(&root, &options, &mut tray) {
                Ok(outcome) => {
                    if options.uninstall && !outcome.uninstall_written {
                        eprintln!("ChatGPTnx 无法写入卸载请求。");
                        return 1;
                    }
                    0
                }
                Err(error) => {
                    eprintln!("{error}");
                    1
                }
            }
        }
        Ok(lifecycle::AcquireOutcome::Acquired { handle, .. }) => {
            if location.setup_required() && !options.location_setup {
                eprintln!("请先完成首次设置：重新打开 ChatGPTnx 并选择程序文件夹。");
                port.release(handle);
                return 1;
            }
            let mut host = DynamicWebView2Host::new();
            let config = WebViewConfig::default();
            let error = host.create(&config).err().unwrap_or_else(|| {
                WebViewError::new("host_unavailable", "window loop not started")
            });
            let _ = print_json(&Json::object([
                ("ok", Json::Bool(false)),
                ("error", Json::from(error.code)),
                ("detail", Json::from(error.detail)),
                ("mode", Json::from(mode.name())),
                ("root", Json::from(root.to_string_lossy().to_string())),
                ("setup_required", Json::Bool(location.setup_required())),
                (
                    "starts_remote_control",
                    Json::Bool(mode.starts_remote_control()),
                ),
            ]));
            port.release(handle);
            1
        }
        Err(code) => {
            eprintln!("ChatGPTnx 无法创建单实例锁（错误 {code}）。");
            1
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    std::process::exit(run(&args));
}
