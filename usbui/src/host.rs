//! 编辑器窗口宿主：tao 窗口 + wry WebView2（替代 0.2.7 的 WinForms + WebView2 控件）。
//!
//! - 前端资源用 `rust-embed` 编进 exe，经自定义协议 `app://localhost/...` 提供，不占端口、不落临时文件；
//! - 页面通过注入的 `window.usbdriveHost` 桥发请求（wry 的 `window.ipc.postMessage`），
//!   宿主在后台线程执行 `bridge::dispatch`，再 `evaluate_script` 把结果送回页面；
//! - WebView2 用户数据目录与 0.2.7 一致：`%LOCALAPPDATA%\UsbDriveManager\EditorWebView`。

use std::borrow::Cow;
use std::path::PathBuf;

use rust_embed::RustEmbed;
use serde_json::{json, Value};
use tao::dpi::LogicalSize;
use tao::event::{Event, WindowEvent};
use tao::event_loop::{ControlFlow, EventLoopBuilder};
use tao::window::WindowBuilder;
use wry::http::{header::CONTENT_TYPE, Request, Response};
use wry::{WebContext, WebViewBuilder};

use crate::bridge;

#[derive(RustEmbed)]
#[folder = "web/dist/"]
struct Assets;

enum UserEvent {
    /// 在 UI 线程执行的脚本（把响应投递回页面）。
    Script(String),
    /// 冒烟模式：记录一次桥调用结果。
    Smoke { method: String, ok: bool },
    /// 冒烟模式：等待超时。
    SmokeTimeout,
}

const HOST_SHIM: &str = r#"
(function () {
  if (window.usbdriveHost) { return; }
  var listeners = [];
  window.usbdriveHost = {
    postMessage: function (message) {
      var text = typeof message === 'string' ? message : JSON.stringify(message);
      if (window.ipc && window.ipc.postMessage) {
        window.ipc.postMessage(text);
      } else {
        window.chrome.webview.postMessage(text);
      }
    },
    addEventListener: function (type, listener) {
      if (type === 'message' && typeof listener === 'function') {
        listeners.push(listener);
      }
    },
    __dispatch: function (data) {
      for (var i = 0; i < listeners.length; i++) {
        try { listeners[i]({ data: data }); } catch (e) { /* 单个监听器异常不影响其他 */ }
      }
    }
  };
})();
"#;

fn content_type(path: &str) -> &'static str {
    let lower = path.to_ascii_lowercase();
    if lower.ends_with(".html") || lower.ends_with(".htm") {
        "text/html; charset=utf-8"
    } else if lower.ends_with(".js") || lower.ends_with(".mjs") {
        "text/javascript; charset=utf-8"
    } else if lower.ends_with(".css") {
        "text/css; charset=utf-8"
    } else if lower.ends_with(".svg") {
        "image/svg+xml"
    } else if lower.ends_with(".png") {
        "image/png"
    } else if lower.ends_with(".ico") {
        "image/x-icon"
    } else if lower.ends_with(".json") {
        "application/json"
    } else if lower.ends_with(".woff2") {
        "font/woff2"
    } else if lower.ends_with(".woff") {
        "font/woff"
    } else {
        "application/octet-stream"
    }
}

fn serve_asset(request: Request<Vec<u8>>) -> Response<Cow<'static, [u8]>> {
    let uri_path = request.uri().path();
    let path = uri_path.trim_start_matches('/');
    let path = if path.is_empty() { "index.html" } else { path };

    match Assets::get(path) {
        Some(file) => Response::builder()
            .status(200)
            .header(CONTENT_TYPE, content_type(path))
            .header("Cache-Control", "no-cache")
            .body(Cow::Owned(file.data.into_owned()))
            .unwrap_or_else(|_| error_response(500, "response build failed")),
        None => error_response(404, "not found"),
    }
}

fn error_response(status: u16, message: &str) -> Response<Cow<'static, [u8]>> {
    Response::builder()
        .status(status)
        .header(CONTENT_TYPE, "text/plain; charset=utf-8")
        .body(Cow::Owned(message.as_bytes().to_vec()))
        .expect("static response")
}

/// 处理一条 IPC 消息，返回（要发给页面的 JSON 文本，方法名，是否成功）。
fn handle_ipc_message(body: &str) -> (String, String, bool) {
    let parsed: Result<Value, _> = serde_json::from_str(body);
    let request = match parsed {
        Ok(value) => value,
        Err(error) => {
            return (
                serde_json::to_string(&json!({
                    "id": Value::Null,
                    "ok": false,
                    "error": format!("请求不是合法 JSON：{error}"),
                }))
                .unwrap_or_default(),
                String::new(),
                false,
            );
        }
    };

    let id = request.get("id").cloned().unwrap_or(Value::Null);
    let method = request
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let params = request.get("params").cloned();

    match bridge::dispatch(&method, params.as_ref()) {
        Ok(result) => (
            serde_json::to_string(&json!({
                "id": id,
                "ok": true,
                "result": result,
            }))
            .unwrap_or_default(),
            method,
            true,
        ),
        Err(error) => (
            serde_json::to_string(&json!({
                "id": id,
                "ok": false,
                "error": error,
            }))
            .unwrap_or_default(),
            method,
            false,
        ),
    }
}

fn webview_data_directory(profile: &str) -> PathBuf {
    let local_app_data = std::env::var("LOCALAPPDATA").unwrap_or_else(|_| {
        let home = std::env::var("USERPROFILE").unwrap_or_default();
        format!("{home}\\AppData\\Local")
    });
    let folder = if profile.trim().is_empty() {
        "EditorWebView".to_string()
    } else {
        format!("EditorWebView-{}", profile.trim())
    };
    PathBuf::from(local_app_data)
        .join("UsbDriveManager")
        .join(folder)
}

pub(crate) fn show_error(message: &str) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK};
    let text = usbwin::sys::to_wide(message);
    let title = usbwin::sys::to_wide("启动失败");
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            title.as_ptr(),
            MB_OK | MB_ICONERROR,
        );
    }
}

/// 设了环境变量 `USBUI_DEBUG_LOG` 时，把宿主关键节点追加写到该文件（排障用）。
fn dbg_log(message: &str) {
    let Ok(path) = std::env::var("USBUI_DEBUG_LOG") else {
        return;
    };
    use std::io::Write;
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(file, "[{:?}] {message}", std::time::SystemTime::now());
    }
}

/// 启动编辑器窗口；只在出现初始化错误时返回 `Err`。
///
/// `smoke` 为 `Some(path)` 时进入冒烟模式：等页面首次加载发出的 4 个查询都收到响应后，
/// 把结果写入 `path` 并自动退出（0 = 全部成功，1 = 有失败或超时），用于自动化验证宿主链路。
pub fn run(profile: &str, smoke: Option<std::path::PathBuf>) -> Result<(), String> {
    let data_dir = webview_data_directory(profile);
    if let Err(error) = std::fs::create_dir_all(&data_dir) {
        return Err(format!("创建 WebView2 数据目录失败：{error}"));
    }

    let mut builder = EventLoopBuilder::<UserEvent>::with_user_event();
    let event_loop = builder.build();
    let proxy = event_loop.create_proxy();

    let window = WindowBuilder::new()
        .with_title("USB 盘符管理器")
        .with_inner_size(LogicalSize::new(1240.0, 800.0))
        .with_min_inner_size(LogicalSize::new(1100.0, 700.0))
        .with_background_color((0xFA, 0xFA, 0xFA, 0xFF))
        .build(&event_loop)
        .map_err(|error| format!("创建窗口失败：{error}"))?;

    dbg_log("host::run start");
    let mut web_context = WebContext::new(Some(data_dir));
    dbg_log("web context created");

    if smoke.is_some() {
        let timeout_proxy = proxy.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(15));
            let _ = timeout_proxy.send_event(UserEvent::SmokeTimeout);
        });
    }
    dbg_log("entering event loop soon");

    let ipc_proxy = proxy.clone();
    let smoke_enabled = smoke.is_some();
    let webview = WebViewBuilder::new_with_web_context(&mut web_context)
        .with_devtools(true)
        .with_initialization_script(HOST_SHIM)
        .with_custom_protocol("app".to_string(), |_id, request| serve_asset(request))
        .with_ipc_handler(move |request: Request<String>| {
            let body = request.body().clone();
            dbg_log(&format!("ipc recv: {}", &body.chars().take(160).collect::<String>()));
            let proxy = ipc_proxy.clone();
            std::thread::spawn(move || {
                let (response, method, ok) = handle_ipc_message(&body);
                dbg_log(&format!("ipc reply: method={method} ok={ok}"));
                let script = format!(
                    "window.usbdriveHost && window.usbdriveHost.__dispatch({response});"
                );
                let _ = proxy.send_event(UserEvent::Script(script));
                if smoke_enabled {
                    let _ = proxy.send_event(UserEvent::Smoke { method, ok });
                }
            });
        })
        .with_url("app://localhost/index.html")
        .build(&window)
        .map_err(|error| {
            format!(
                "初始化 WebView2 失败：{error}\n\n确认系统已安装 WebView2 运行时（Win10/11 的 Edge 一般自带）。"
            )
        })?;
    dbg_log("webview built");

    let mut smoke_lines: Vec<String> = Vec::new();
    let mut smoke_seen: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let required = ["getStatus", "listDevices", "loadConfig", "listVolumes"];

    event_loop.run(move |event, _, control_flow| {
        *control_flow = ControlFlow::Wait;

        match event {
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                *control_flow = ControlFlow::Exit;
            }
            Event::UserEvent(UserEvent::Script(script)) => {
                dbg_log("eval script");
                let _ = webview.evaluate_script(&script);
            }
            Event::UserEvent(UserEvent::Smoke { method, ok }) => {
                dbg_log(&format!("smoke event: {method} {ok}"));
                if let Some(path) = &smoke {
                    smoke_lines.push(format!("{method}\tok={ok}"));
                    if !method.is_empty() {
                        smoke_seen.insert(method);
                    }
                    if required.iter().all(|name| smoke_seen.contains(*name)) {
                        let all_ok = smoke_lines.iter().all(|line| line.ends_with("ok=true"));
                        let mut text = smoke_lines.join("\n");
                        text.push('\n');
                        let _ = std::fs::write(path, text);
                        *control_flow = ControlFlow::ExitWithCode(if all_ok { 0 } else { 1 });
                    }
                }
            }
            Event::UserEvent(UserEvent::SmokeTimeout) => {
                if let Some(path) = &smoke {
                    let mut text = smoke_lines.join("\n");
                    text.push_str("\nTIMEOUT\n");
                    let _ = std::fs::write(path, text);
                    *control_flow = ControlFlow::ExitWithCode(1);
                }
            }
            _ => {}
        }
    });
}
