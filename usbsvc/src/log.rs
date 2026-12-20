//! 日志三写：文件（权威）、事件日志（运维可见）、控制台（--console 调试）。
//! 移植自 ServiceLog.cs / FileLogger.cs（UsbConfig.Core/Logging.cs）。

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::EventLog::{
    DeregisterEventSource, RegisterEventSourceW, ReportEventW, EVENTLOG_ERROR_TYPE,
    EVENTLOG_INFORMATION_TYPE, REPORT_EVENT_TYPE, EVENTLOG_WARNING_TYPE,
};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegSetValueExW, HKEY, HKEY_LOCAL_MACHINE, KEY_WRITE, REG_DWORD,
    REG_EXPAND_SZ, REG_OPTION_NON_VOLATILE,
};

/// 最小日志接口（对应 ILog / ServiceLog 的写入口）。
pub trait HostLog: Send + Sync {
    fn info(&self, message: &str);
    fn warn(&self, message: &str);
    fn error(&self, message: &str);
}

pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// 文件日志：按天分文件，进程内串行写入；失败不影响主流程。
/// 权威记录落在 ProgramData\UsbDriveManager\logs。
pub struct FileLogger {
    directory: PathBuf,
    prefix: String,
    gate: Mutex<()>,
}

impl FileLogger {
    pub fn new(directory: Option<PathBuf>, prefix: &str) -> Self {
        let preferred = directory.unwrap_or_else(usbcore::config::log_directory);
        Self {
            directory: prepare_directory(preferred),
            prefix: prefix.to_string(),
            gate: Mutex::new(()),
        }
    }

    pub fn log_directory(&self) -> &PathBuf {
        &self.directory
    }

    fn write(&self, level: &str, message: &str) {
        if self.directory.as_os_str().is_empty() {
            return;
        }

        let now = chrono::Local::now();
        let path = self
            .directory
            .join(format!("{}-{}.log", self.prefix, now.format("%Y%m%d")));
        let line = format!(
            "{} [{}] {}\r\n",
            now.format("%Y-%m-%dT%H:%M:%S%.3f%:z"),
            level,
            message
        );

        let _guard = self.gate.lock();
        if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(&path) {
            let _ = file.write_all(line.as_bytes());
        }
    }
}

/// 首选目录不可写时依次退化到临时目录、程序目录；全都不可用则静默丢弃日志。
fn prepare_directory(preferred: PathBuf) -> PathBuf {
    let mut candidates = vec![preferred];
    candidates.push(
        std::env::temp_dir()
            .join("UsbDriveManager")
            .join("logs"),
    );
    if let Some(base) = std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(|dir| dir.join("logs")))
    {
        candidates.push(base);
    }

    for candidate in candidates {
        if fs::create_dir_all(&candidate).is_ok() {
            return candidate;
        }
    }

    PathBuf::new()
}

impl HostLog for FileLogger {
    fn info(&self, message: &str) {
        self.write("INFO ", message);
    }

    fn warn(&self, message: &str) {
        self.write("WARN ", message);
    }

    fn error(&self, message: &str) {
        self.write("ERROR", message);
    }
}

struct EventLogHandle(HANDLE);

// HANDLE 是裸指针，但事件日志句柄可跨线程使用（与 C# EventLog 实例一致）。
unsafe impl Send for EventLogHandle {}
unsafe impl Sync for EventLogHandle {}

impl Drop for EventLogHandle {
    fn drop(&mut self) {
        unsafe {
            DeregisterEventSource(self.0);
        }
    }
}

const EVENT_SOURCE: &str = "UsbDriveService";

/// 三写日志：文件 + 事件日志 + 控制台。
pub struct ServiceLog {
    file: FileLogger,
    console: bool,
    event_log: Option<EventLogHandle>,
}

impl ServiceLog {
    pub fn new(console: bool) -> Self {
        let file = FileLogger::new(None, "service");

        let event_log = if console {
            None
        } else {
            // 对应 C#：源不存在时尝试创建（无管理员权限会失败，文件日志仍可用）。
            unsafe {
                ensure_event_source();
                let source = wide(EVENT_SOURCE);
                let handle = RegisterEventSourceW(std::ptr::null(), source.as_ptr());
                if handle.is_null() {
                    None
                } else {
                    Some(EventLogHandle(handle))
                }
            }
        };

        Self {
            file,
            console,
            event_log,
        }
    }

    fn write(&self, level: &str, message: &str, event_type: REPORT_EVENT_TYPE) {
        match level.trim() {
            "ERROR" => self.file.error(message),
            "WARN" => self.file.warn(message),
            _ => self.file.info(message),
        }

        if self.console {
            println!(
                "{} [{}] {}",
                chrono::Local::now().format("%H:%M:%S"),
                level,
                message
            );
        }

        self.write_event(message, event_type);
    }

    fn write_event(&self, message: &str, event_type: REPORT_EVENT_TYPE) {
        let Some(handle) = &self.event_log else {
            return;
        };

        let text = wide(message);
        let strings = [text.as_ptr()];
        unsafe {
            ReportEventW(
                handle.0,
                event_type,
                0,
                0,
                std::ptr::null_mut(),
                1,
                0,
                strings.as_ptr(),
                std::ptr::null(),
            );
        }
    }
}

impl HostLog for ServiceLog {
    fn info(&self, message: &str) {
        self.write("INFO ", message, EVENTLOG_INFORMATION_TYPE);
    }

    fn warn(&self, message: &str) {
        self.write("WARN ", message, EVENTLOG_WARNING_TYPE);
    }

    fn error(&self, message: &str) {
        self.write("ERROR", message, EVENTLOG_ERROR_TYPE);
    }
}

/// 对应 `EventLog.CreateEventSource(EventSource, "Application")`：
/// 写入事件日志 Application 下的源注册表项。仅管理员会成功，失败忽略。
unsafe fn ensure_event_source() {
    let subkey = wide(r"SYSTEM\CurrentControlSet\Services\EventLog\Application\UsbDriveService");
    let mut hkey: HKEY = std::ptr::null_mut();
    let mut disposition: u32 = 0;

    let code = RegCreateKeyExW(
        HKEY_LOCAL_MACHINE,
        subkey.as_ptr(),
        0,
        std::ptr::null(),
        REG_OPTION_NON_VOLATILE,
        KEY_WRITE,
        std::ptr::null(),
        &mut hkey,
        &mut disposition,
    );
    if code != 0 || hkey.is_null() {
        return;
    }

    let message_file_name = wide("EventMessageFile");
    let message_file = wide(r"%SystemRoot%\System32\EventLogMessages.dll");
    let _ = RegSetValueExW(
        hkey,
        message_file_name.as_ptr(),
        0,
        REG_EXPAND_SZ,
        message_file.as_ptr() as *const u8,
        (message_file.len() * 2) as u32,
    );

    let types_name = wide("TypesSupported");
    let types: u32 = 7; // 错误 | 警告 | 信息
    let _ = RegSetValueExW(
        hkey,
        types_name.as_ptr(),
        0,
        REG_DWORD,
        (&types as *const u32) as *const u8,
        std::mem::size_of::<u32>() as u32,
    );

    RegCloseKey(hkey);
}

/// 供测试/工具复用的共享日志引用。
pub type SharedLog = Arc<dyn HostLog>;
