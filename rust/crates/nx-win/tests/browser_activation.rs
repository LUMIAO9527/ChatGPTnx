use nx_win::{in_process::input, Desktop, WindowCatalog};
use std::io::{self, BufRead};

#[test]
#[ignore = "only with ui_remote_activation.py and its disposable windows"]
fn browser_activation() {
    let pid: u32 = std::env::var("NX_TEST_WINDOW_PID")
        .unwrap()
        .parse()
        .unwrap();
    let windows = Desktop.enumerate().unwrap();
    for line in io::stdin().lock().lines() {
        let command = line.unwrap();
        let (mode, name) = command.split_once(' ').unwrap();
        assert!(matches!(name, "fixture" | "orca"));
        let window = windows
            .iter()
            .find(|w| w.id.pid == pid && w.title == format!("NX activation test {name}"))
            .unwrap();
        let result = input::acquire(window.id, mode != "explicit");
        println!("activation {}", result.is_ok());
    }
}
