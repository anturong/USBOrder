//! 向活动控制台会话弹系统消息框（WTSSendMessage）：
//! 专为 Session 0 服务设计，不需要托盘常驻程序；锁屏/无会话时只记日志。
//! 独立线程 + 30 秒超时，绝不阻塞事件处理。移植自 UserNotifier.cs。

use std::sync::Arc;

use windows_sys::Win32::Foundation::GetLastError;
use windows_sys::Win32::System::RemoteDesktop::{WTSGetActiveConsoleSessionId, WTSSendMessageW};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    MESSAGEBOX_RESULT, MB_ICONWARNING, MB_OK, MB_SETFOREGROUND, MB_TOPMOST,
};

use crate::log::{wide, SharedLog};

pub trait Notifier: Send + Sync {
    fn notify(&self, title: &str, message: &str);
}

pub struct WtsNotifier {
    log: SharedLog,
}

impl WtsNotifier {
    pub fn new(log: SharedLog) -> Self {
        Self { log }
    }
}

impl Notifier for WtsNotifier {
    fn notify(&self, title: &str, message: &str) {
        let session_id = unsafe { WTSGetActiveConsoleSessionId() };
        if session_id == u32::MAX {
            self.log
                .warn(&format!("没有活动控制台会话，跳过弹窗：{title} - {message}"));
            return;
        }

        let log: Arc<dyn crate::log::HostLog> = self.log.clone();
        let title = title.to_string();
        let message = message.to_string();

        // 独立线程：WTSSendMessage 会等到用户点掉或超时。
        let _ = std::thread::Builder::new()
            .name("UsbDriveService.Notify".to_string())
            .spawn(move || {
                let title_w = wide(&title);
                let message_w = wide(&message);
                let mut response: MESSAGEBOX_RESULT = 0;

                let ok = unsafe {
                    WTSSendMessageW(
                        std::ptr::null_mut(),
                        session_id,
                        title_w.as_ptr(),
                        ((title_w.len() - 1) * 2) as u32,
                        message_w.as_ptr(),
                        ((message_w.len() - 1) * 2) as u32,
                        MB_OK | MB_ICONWARNING | MB_TOPMOST | MB_SETFOREGROUND,
                        30,
                        &mut response,
                        1,
                    )
                };

                if ok == 0 {
                    let error = unsafe { GetLastError() };
                    log.warn(&format!("弹窗失败（会话 {session_id}）：{error}"));
                }
            });
    }
}
