//! 服务入口：对应 0.2.7 的 Program.cs。
//! - `usbservice.exe`：作为 Windows 服务（服务名 UsbDriveService）由 SCM 启动；
//! - `usbservice.exe --console`：控制台调试模式，插拔 U 盘直接看输出，Ctrl+C 退出。

use std::ffi::OsString;
use std::io;
use std::sync::mpsc::{self, Sender};
use std::sync::{Mutex, OnceLock};

use usbsvc::log::{HostLog, ServiceLog};
use usbsvc::runtime::Runtime;
use windows_service::service::{
    ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState, ServiceStatus, ServiceType,
};
use windows_service::service_control_handler::{self, ServiceControlHandlerResult};
use windows_service::{define_windows_service, service_dispatcher};

const SERVICE_NAME: &str = "UsbDriveService";
const SERVICE_TYPE: ServiceType = ServiceType::OWN_PROCESS;

define_windows_service!(ffi_service_main, service_main);

static CONSOLE_STOP: OnceLock<Mutex<Option<Sender<()>>>> = OnceLock::new();

fn main() {
    let args: Vec<String> = std::env::args().collect();

    if args
        .iter()
        .any(|arg| arg.eq_ignore_ascii_case("--console"))
    {
        if let Err(error) = run_console() {
            eprintln!("{error}");
            std::process::exit(1);
        }
        return;
    }

    if let Err(error) = service_dispatcher::start(SERVICE_NAME, ffi_service_main) {
        // 交互式运行（非 SCM 启动且没加 --console）时给出提示，与 C# 行为一致地直接失败。
        let log = ServiceLog::new(false);
        log.error(&format!("启动服务调度失败：{error}"));
        eprintln!("启动服务失败：{error}。调试请使用 --console 参数。");
        std::process::exit(1);
    }
}

unsafe extern "system" fn console_ctrl_handler(_ctrl_type: u32) -> i32 {
    if let Some(lock) = CONSOLE_STOP.get() {
        if let Ok(guard) = lock.lock() {
            if let Some(tx) = guard.as_ref() {
                let _ = tx.send(());
            }
        }
    }
    1
}

fn run_console() -> Result<(), String> {
    let mut runtime = Runtime::start(true)?;

    let (stop_tx, stop_rx) = mpsc::channel::<()>();
    let _ = CONSOLE_STOP.set(Mutex::new(Some(stop_tx)));

    unsafe {
        windows_sys::Win32::System::Console::SetConsoleCtrlHandler(
            Some(console_ctrl_handler),
            1,
        );
    }

    println!("控制台模式运行中：插拔 U 盘观察输出，Ctrl+C 退出。");

    let _ = stop_rx.recv();
    runtime.stop();
    Ok(())
}

fn service_main(_arguments: Vec<OsString>) {
    if let Err(error) = run_service() {
        let log = ServiceLog::new(false);
        log.error(&format!("服务运行失败：{error}"));
    }
}

fn run_service() -> windows_service::Result<()> {
    let (stop_tx, stop_rx) = mpsc::channel::<()>();

    let event_handler = move |control_event| -> ServiceControlHandlerResult {
        match control_event {
            ServiceControl::Stop | ServiceControl::Shutdown => {
                let _ = stop_tx.send(());
                ServiceControlHandlerResult::NoError
            }
            ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
            _ => ServiceControlHandlerResult::NotImplemented,
        }
    };

    let status_handle = service_control_handler::register(SERVICE_NAME, event_handler)?;

    status_handle.set_service_status(ServiceStatus {
        service_type: SERVICE_TYPE,
        current_state: ServiceState::Running,
        controls_accepted: ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN,
        exit_code: ServiceExitCode::Win32(0),
        checkpoint: 0,
        wait_hint: std::time::Duration::default(),
        process_id: None,
    })?;

    let mut runtime = Runtime::start(false).map_err(|error| {
        windows_service::Error::Winapi(io::Error::new(io::ErrorKind::Other, error))
    })?;

    let _ = stop_rx.recv();

    status_handle.set_service_status(ServiceStatus {
        service_type: SERVICE_TYPE,
        current_state: ServiceState::StopPending,
        controls_accepted: ServiceControlAccept::empty(),
        exit_code: ServiceExitCode::Win32(0),
        checkpoint: 0,
        wait_hint: std::time::Duration::from_secs(10),
        process_id: None,
    })?;

    runtime.stop();

    status_handle.set_service_status(ServiceStatus {
        service_type: SERVICE_TYPE,
        current_state: ServiceState::Stopped,
        controls_accepted: ServiceControlAccept::empty(),
        exit_code: ServiceExitCode::Win32(0),
        checkpoint: 0,
        wait_hint: std::time::Duration::default(),
        process_id: None,
    })?;

    Ok(())
}
