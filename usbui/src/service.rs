//! 服务注册 / 删除 / 启停（移植 0.2.7 `Services/ServiceManager.cs`）。
//!
//! - 注册与删除走 SCM P/Invoke（`OpenSCManagerW` / `CreateServiceW` / `DeleteService`）；
//! - 启停与状态查询走 `StartServiceW` / `ControlService` / `QueryServiceStatusEx`；
//! - 服务账号从注册表 `ObjectName` 读取。

use std::ffi::c_void;
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{GetLastError, ERROR_SUCCESS};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_LOCAL_MACHINE, KEY_READ, REG_SZ,
};
use windows_sys::Win32::System::Services::{
    ChangeServiceConfig2W, CloseServiceHandle, ControlService, CreateServiceW, DeleteService,
    OpenSCManagerW, OpenServiceW, QueryServiceStatusEx, StartServiceW, SC_ACTION,
    SC_ACTION_RESTART, SC_HANDLE, SC_MANAGER_ALL_ACCESS, SC_MANAGER_CONNECT, SC_STATUS_PROCESS_INFO,
    SERVICE_ALL_ACCESS, SERVICE_AUTO_START, SERVICE_CONFIG_DELAYED_AUTO_START_INFO,
    SERVICE_CONFIG_DESCRIPTION, SERVICE_CONFIG_FAILURE_ACTIONS, SERVICE_CONTROL_STOP,
    SERVICE_DELAYED_AUTO_START_INFO, SERVICE_DESCRIPTIONW, SERVICE_ERROR_NORMAL,
    SERVICE_FAILURE_ACTIONSW, SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_START,
    SERVICE_STATUS, SERVICE_STATUS_PROCESS, SERVICE_STOP, SERVICE_STOPPED,
    SERVICE_WIN32_OWN_PROCESS,
};

use usbwin::sys::to_wide;

pub const SERVICE_NAME: &str = "UsbDriveService";
pub const DISPLAY_NAME: &str = "USB 盘符自动管理服务";
pub const DESCRIPTION: &str = "监听 U 盘/移动硬盘插拔，按规则分配固定盘符；冲突时拒绝并记录日志。";

/// `SERVICE_DELETE`（winnt.h，未在 windows-sys 中导出）。
const SERVICE_DELETE: u32 = 0x0001_0000;

/// 服务程序安装目录：`%ProgramFiles%\UsbDriveManager\service`。
pub fn install_directory() -> PathBuf {
    let program_files = std::env::var("ProgramW6432")
        .or_else(|_| std::env::var("ProgramFiles"))
        .unwrap_or_else(|_| r"C:\Program Files".to_string());
    PathBuf::from(program_files)
        .join("UsbDriveManager")
        .join("service")
}

/// 已安装服务的 exe 路径（`UsbDriveService.exe`，与 0.2.7 安装目录约定一致）。
pub fn installed_exe_path() -> PathBuf {
    install_directory().join("UsbDriveService.exe")
}

fn last_error() -> u32 {
    unsafe { GetLastError() }
}

/// 服务当前状态文本（对应 `ServiceControllerStatus.ToString()`）。
pub fn status_text(state: u32) -> &'static str {
    match state {
        1 => "Stopped",
        2 => "StartPending",
        3 => "StopPending",
        4 => "Running",
        5 => "ContinuePending",
        6 => "PausePending",
        7 => "Paused",
        _ => "Unknown",
    }
}

fn query_state(service: SC_HANDLE) -> Option<u32> {
    let mut info: SERVICE_STATUS_PROCESS = unsafe { std::mem::zeroed() };
    let mut needed = 0u32;
    let ok = unsafe {
        QueryServiceStatusEx(
            service,
            SC_STATUS_PROCESS_INFO,
            &mut info as *mut _ as *mut u8,
            std::mem::size_of::<SERVICE_STATUS_PROCESS>() as u32,
            &mut needed,
        )
    };
    if ok == 0 {
        None
    } else {
        Some(info.dwCurrentState)
    }
}

/// 服务未安装返回 None（对应 `ServiceController` 抛 `InvalidOperationException`）。
pub fn get_status() -> Option<u32> {
    unsafe {
        let scm = OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT);
        if scm.is_null() {
            return None;
        }

        let name = to_wide(SERVICE_NAME);
        let service = OpenServiceW(scm, name.as_ptr(), SERVICE_QUERY_STATUS);
        let result = if service.is_null() {
            None
        } else {
            let state = query_state(service);
            CloseServiceHandle(service);
            state
        };

        CloseServiceHandle(scm);
        result
    }
}

pub fn status_string() -> String {
    get_status()
        .map(|state| status_text(state).to_string())
        .unwrap_or_else(|| "NotInstalled".to_string())
}

pub fn is_installed() -> bool {
    get_status().is_some()
}

/// 对应 `ServiceManager.Start()`：已在运行直接返回；否则启动并最多等 30 秒进入 Running。
pub fn start() -> Result<(), String> {
    unsafe {
        let scm = OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT);
        if scm.is_null() {
            return Err(format!("打开服务管理器失败：{}", last_error()));
        }

        let name = to_wide(SERVICE_NAME);
        let service = OpenServiceW(scm, name.as_ptr(), SERVICE_START | SERVICE_QUERY_STATUS);
        if service.is_null() {
            let error = last_error();
            CloseServiceHandle(scm);
            return Err(format!("打开服务失败（错误 {error}）"));
        }

        let outcome = (|| {
            if query_state(service) == Some(SERVICE_RUNNING) {
                return Ok(());
            }

            if StartServiceW(service, 0, std::ptr::null()) == 0 {
                let error = last_error();
                // 1056 = ERROR_SERVICE_ALREADY_RUNNING，与 C# 的容错一致。
                if error != 1056 {
                    return Err(format!("启动服务失败（错误 {error}）"));
                }
            }

            let deadline = Instant::now() + Duration::from_secs(30);
            while Instant::now() < deadline {
                if query_state(service) == Some(SERVICE_RUNNING) {
                    return Ok(());
                }
                thread::sleep(Duration::from_millis(150));
            }

            Err("等待服务进入运行状态超时（30 秒）。".to_string())
        })();

        CloseServiceHandle(service);
        CloseServiceHandle(scm);
        outcome
    }
}

/// 对应 `ServiceManager.Stop()`：未安装直接返回；已停止直接返回；否则停止并最多等 30 秒。
pub fn stop() -> Result<(), String> {
    if !is_installed() {
        return Ok(());
    }

    unsafe {
        let scm = OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT);
        if scm.is_null() {
            return Err(format!("打开服务管理器失败：{}", last_error()));
        }

        let name = to_wide(SERVICE_NAME);
        let service = OpenServiceW(scm, name.as_ptr(), SERVICE_STOP | SERVICE_QUERY_STATUS);
        if service.is_null() {
            let error = last_error();
            CloseServiceHandle(scm);
            return Err(format!("打开服务失败（错误 {error}）"));
        }

        let outcome = (|| {
            if query_state(service) == Some(SERVICE_STOPPED) {
                return Ok(());
            }

            let mut status: SERVICE_STATUS = std::mem::zeroed();
            if ControlService(service, SERVICE_CONTROL_STOP, &mut status) == 0 {
                let error = last_error();
                // 1062 = ERROR_SERVICE_NOT_ACTIVE，已停止时视为成功。
                if error != 1062 {
                    return Err(format!("停止服务失败（错误 {error}）"));
                }
            }

            let deadline = Instant::now() + Duration::from_secs(30);
            while Instant::now() < deadline {
                if query_state(service) == Some(SERVICE_STOPPED) {
                    return Ok(());
                }
                thread::sleep(Duration::from_millis(150));
            }

            Err("等待服务停止超时（30 秒）。".to_string())
        })();

        CloseServiceHandle(service);
        CloseServiceHandle(scm);
        outcome
    }
}

/// 对应 `ServiceManager.Install`：删除已有服务 → 创建 → 写描述 / 延迟自启 / 失败重启动作。
pub fn install(executable_path: &str, service_account: &str, password: &str) -> Result<(), String> {
    unsafe {
        let scm = OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_ALL_ACCESS);
        if scm.is_null() {
            let error = last_error();
            return Err(format!("打开服务管理器失败（需要管理员权限）：{error}"));
        }

        let outcome = (|| {
            delete_existing_service(scm)?;

            let name = to_wide(SERVICE_NAME);
            let display = to_wide(DISPLAY_NAME);
            let binary = to_wide(&format!("\"{executable_path}\""));
            let account = to_wide(service_account);
            let password_wide = to_wide(password);

            let service = CreateServiceW(
                scm,
                name.as_ptr(),
                display.as_ptr(),
                SERVICE_ALL_ACCESS,
                SERVICE_WIN32_OWN_PROCESS,
                SERVICE_AUTO_START,
                SERVICE_ERROR_NORMAL,
                binary.as_ptr(),
                std::ptr::null(),
                std::ptr::null_mut(),
                std::ptr::null(),
                account.as_ptr(),
                password_wide.as_ptr(),
            );

            if service.is_null() {
                let error = last_error();
                return Err(format!("创建服务失败（错误 {error}）"));
            }

            let configured = apply_advanced_configuration(service);
            CloseServiceHandle(service);
            configured
        })();

        CloseServiceHandle(scm);
        outcome
    }
}

/// 对应 `ServiceManager.Uninstall`：先停服务，再删除。
pub fn uninstall() -> Result<(), String> {
    stop()?;

    unsafe {
        let scm = OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_ALL_ACCESS);
        if scm.is_null() {
            let error = last_error();
            return Err(format!("打开服务管理器失败（需要管理员权限）：{error}"));
        }

        let name = to_wide(SERVICE_NAME);
        let service = OpenServiceW(scm, name.as_ptr(), SERVICE_DELETE);
        if service.is_null() {
            CloseServiceHandle(scm);
            return Ok(());
        }

        let ok = DeleteService(service);
        let error = last_error();
        CloseServiceHandle(service);
        CloseServiceHandle(scm);

        if ok == 0 {
            return Err(format!("删除服务失败（错误 {error}）"));
        }

        Ok(())
    }
}

unsafe fn delete_existing_service(scm: SC_HANDLE) -> Result<(), String> {
    let name = to_wide(SERVICE_NAME);
    let existing = OpenServiceW(scm, name.as_ptr(), SERVICE_DELETE);
    if existing.is_null() {
        return Ok(());
    }

    DeleteService(existing);
    CloseServiceHandle(existing);

    // 删除是延迟生效的，等同名服务彻底消失再创建，避免 1072。
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline {
        let probe = OpenServiceW(scm, name.as_ptr(), SERVICE_DELETE);
        if probe.is_null() {
            return Ok(());
        }

        CloseServiceHandle(probe);
        thread::sleep(Duration::from_millis(300));
    }

    Err("旧服务仍在“标记删除”状态，请重启系统后再试。".to_string())
}

unsafe fn apply_advanced_configuration(service: SC_HANDLE) -> Result<(), String> {
    let mut description_wide = to_wide(DESCRIPTION);
    let description = SERVICE_DESCRIPTIONW {
        lpDescription: description_wide.as_mut_ptr(),
    };
    ChangeServiceConfig2W(
        service,
        SERVICE_CONFIG_DESCRIPTION,
        &description as *const _ as *const c_void,
    );

    let delayed = SERVICE_DELAYED_AUTO_START_INFO {
        fDelayedAutostart: 1,
    };
    ChangeServiceConfig2W(
        service,
        SERVICE_CONFIG_DELAYED_AUTO_START_INFO,
        &delayed as *const _ as *const c_void,
    );

    let mut actions = [
        SC_ACTION {
            Type: SC_ACTION_RESTART,
            Delay: 60_000,
        },
        SC_ACTION {
            Type: SC_ACTION_RESTART,
            Delay: 60_000,
        },
        SC_ACTION {
            Type: SC_ACTION_RESTART,
            Delay: 120_000,
        },
    ];

    let failure_actions = SERVICE_FAILURE_ACTIONSW {
        dwResetPeriod: 86_400,
        lpRebootMsg: std::ptr::null_mut(),
        lpCommand: std::ptr::null_mut(),
        cActions: actions.len() as u32,
        lpsaActions: actions.as_mut_ptr(),
    };
    ChangeServiceConfig2W(
        service,
        SERVICE_CONFIG_FAILURE_ACTIONS,
        &failure_actions as *const _ as *const c_void,
    );

    Ok(())
}

/// 读取注册表 `HKLM\SYSTEM\CurrentControlSet\Services\UsbDriveService` 的 `ObjectName`。
pub fn read_service_account() -> String {
    unsafe {
        let subkey = to_wide(&format!(r"SYSTEM\CurrentControlSet\Services\{SERVICE_NAME}"));
        let mut key: HKEY = std::ptr::null_mut();
        if RegOpenKeyExW(HKEY_LOCAL_MACHINE, subkey.as_ptr(), 0, KEY_READ, &mut key) != ERROR_SUCCESS
        {
            return String::new();
        }

        let value_name = to_wide("ObjectName");
        let mut value_type = 0u32;
        let mut size = 0u32;
        let mut result = String::new();

        if RegQueryValueExW(
            key,
            value_name.as_ptr(),
            std::ptr::null(),
            &mut value_type,
            std::ptr::null_mut(),
            &mut size,
        ) == ERROR_SUCCESS
            && size > 0
        {
            let mut buffer = vec![0u8; size as usize];
            if RegQueryValueExW(
                key,
                value_name.as_ptr(),
                std::ptr::null(),
                &mut value_type,
                buffer.as_mut_ptr(),
                &mut size,
            ) == ERROR_SUCCESS
                && (value_type == REG_SZ || value_type == 2)
            {
                let units: Vec<u16> = buffer
                    .chunks_exact(2)
                    .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
                    .collect();
                result = usbwin::sys::from_wide(&units);
            }
        }

        RegCloseKey(key);
        result
    }
}
