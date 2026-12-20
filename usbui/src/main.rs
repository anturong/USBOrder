//! USB 盘符管理器配置编辑器（Rust + WebView2 宿主），对应 0.2.7 `UsbConfigEditor`。
//!
//! 用法：
//! - 无参数：启动图形界面；
//! - `--profile <name>`：使用独立的 WebView2 用户数据目录（便于多开调试/截图）；
//! - `--self-test`：不开 UI，跑桥接层自检（输出与 0.2.7 `UsbConfigEditor.exe --self-test` 对照）；
//! - `--call <method> [params-json]`：直接调用一个桥方法并打印 JSON（差分/脚本用）。

#![windows_subsystem = "windows"]

mod account;
mod bridge;
mod host;
mod payload;
mod selftest;
mod service;

use serde_json::{json, Value};
use windows_sys::Win32::System::Console::AttachConsole;

const ATTACH_PARENT_PROCESS: u32 = 0xFFFF_FFFF;

fn attach_console() {
    unsafe {
        AttachConsole(ATTACH_PARENT_PROCESS);
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();

    if args.iter().any(|arg| arg.eq_ignore_ascii_case("--self-test")) {
        attach_console();
        let code = selftest::run();
        std::process::exit(code);
    }

    if let Some(index) = args.iter().position(|arg| arg == "--call") {
        attach_console();
        let method = args.get(index + 1).cloned().unwrap_or_default();
        let params: Option<Value> = args
            .get(index + 2)
            .and_then(|text| serde_json::from_str(text).ok());

        match bridge::dispatch(&method, params.as_ref()) {
            Ok(value) => {
                println!("{}", serde_json::to_string(&value).unwrap_or_default());
                std::process::exit(0);
            }
            Err(error) => {
                println!(
                    "{}",
                    serde_json::to_string(&json!({ "ok": false, "error": error }))
                        .unwrap_or_default()
                );
                std::process::exit(1);
            }
        }
    }

    let profile = args
        .iter()
        .position(|arg| arg.eq_ignore_ascii_case("--profile"))
        .and_then(|index| args.get(index + 1))
        .cloned()
        .unwrap_or_default();

    let smoke: Option<std::path::PathBuf> = args
        .iter()
        .position(|arg| arg == "--smoke")
        .and_then(|index| args.get(index + 1))
        .map(std::path::PathBuf::from);

    if let Err(error) = host::run(&profile, smoke.clone()) {
        if let Some(path) = smoke {
            let _ = std::fs::write(path, format!("ERROR\t{error}\n"));
        } else {
            host::show_error(&error);
        }
        std::process::exit(1);
    }
}
