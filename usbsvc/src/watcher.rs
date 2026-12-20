//! 卷设备通知订阅：替代 0.2.7 的 WMI `Win32_VolumeChangeEvent`。
//!
//! 实现：独立线程创建 message-only 窗口，用 `RegisterDeviceNotificationW`
//! 订阅 `GUID_DEVINTERFACE_VOLUME` 接口的到达/移除通知，窗口过程把事件
//! 转发到通道；停止时向窗口投递 `WM_CLOSE` 退出消息循环。

use std::cell::RefCell;
use std::ffi::c_void;
use std::mem::size_of;
use std::sync::mpsc::{self, Receiver, Sender};
use std::thread::{self, JoinHandle};

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::Ioctl::GUID_DEVINTERFACE_VOLUME;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
    PostMessageW, PostQuitMessage, RegisterClassExW, RegisterDeviceNotificationW,
    TranslateMessage, UnregisterDeviceNotification, DBT_DEVICEARRIVAL, DBT_DEVICEREMOVECOMPLETE,
    DBT_DEVTYP_DEVICEINTERFACE, DEV_BROADCAST_DEVICEINTERFACE_W, DEV_BROADCAST_HDR, HDEVNOTIFY,
    HWND_MESSAGE, MSG, WM_CLOSE, WM_DEVICECHANGE, WNDCLASSEXW,
};

use crate::log::wide;

/// 卷事件：到达或移除，附带用于日志显示的卷名（能解析成盘符时显示 `X:`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VolumeEvent {
    Arrival(String),
    Removal(String),
}

thread_local! {
    static EVENT_TX: RefCell<Option<Sender<VolumeEvent>>> = const { RefCell::new(None) };
}

pub struct WatcherHandle {
    hwnd: HWND,
    join: Option<JoinHandle<()>>,
}

// HWND 只在停止时从其他线程 PostMessageW，跨线程传句柄本身是安全的。
unsafe impl Send for WatcherHandle {}

impl WatcherHandle {
    pub fn stop(mut self) {
        self.signal_and_join();
    }

    fn signal_and_join(&mut self) {
        if let Some(join) = self.join.take() {
            unsafe {
                PostMessageW(self.hwnd, WM_CLOSE, 0, 0);
            }
            let _ = join.join();
        }
    }
}

impl Drop for WatcherHandle {
    fn drop(&mut self) {
        self.signal_and_join();
    }
}

/// 启动卷通知监听；返回 (句柄, 事件接收端)。失败时返回给调用方记日志。
pub fn start_watcher() -> Result<(WatcherHandle, Receiver<VolumeEvent>), String> {
    let (event_tx, event_rx) = mpsc::channel::<VolumeEvent>();
    let (init_tx, init_rx) = mpsc::channel::<Result<isize, String>>();

    let join = thread::Builder::new()
        .name("UsbDriveService.Watcher".to_string())
        .spawn(move || {
            EVENT_TX.with(|cell| *cell.borrow_mut() = Some(event_tx));

            let hwnd = match create_notification_window() {
                Ok(hwnd) => hwnd,
                Err(error) => {
                    let _ = init_tx.send(Err(error));
                    return;
                }
            };

            let _ = init_tx.send(Ok(hwnd as isize));

            // 消息循环：退出由 WM_CLOSE → PostQuitMessage 触发。
            unsafe {
                let mut msg: MSG = std::mem::zeroed();
                loop {
                    let result = GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0);
                    if result <= 0 {
                        break;
                    }
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        })
        .map_err(|error| error.to_string())?;

    match init_rx.recv() {
        Ok(Ok(hwnd)) => Ok((
            WatcherHandle {
                hwnd: hwnd as HWND,
                join: Some(join),
            },
            event_rx,
        )),
        Ok(Err(error)) => {
            let _ = join.join();
            Err(error)
        }
        Err(error) => {
            let _ = join.join();
            Err(error.to_string())
        }
    }
}

struct NotificationRegistration(Option<HDEVNOTIFY>, HWND);

impl Drop for NotificationRegistration {
    fn drop(&mut self) {
        unsafe {
            if let Some(handle) = self.0.take() {
                UnregisterDeviceNotification(handle);
            }
            if !self.1.is_null() {
                DestroyWindow(self.1);
            }
        }
    }
}

thread_local! {
    static REGISTRATION: RefCell<Option<NotificationRegistration>> = const { RefCell::new(None) };
}

fn create_notification_window() -> Result<HWND, String> {
    let class_name = wide("UsbDriveServiceVolumeWatcher");
    let window_name = wide("UsbDriveServiceVolumeWatcher");

    unsafe {
        let instance = GetModuleHandleW(std::ptr::null());
        if instance.is_null() {
            return Err("GetModuleHandleW 失败".to_string());
        }

        let class = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: 0,
            lpfnWndProc: Some(window_proc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: instance,
            hIcon: std::ptr::null_mut(),
            hCursor: std::ptr::null_mut(),
            hbrBackground: std::ptr::null_mut(),
            lpszMenuName: std::ptr::null(),
            lpszClassName: class_name.as_ptr(),
            hIconSm: std::ptr::null_mut(),
        };

        if RegisterClassExW(&class) == 0 {
            // 类可能已被注册（同一进程内重复启动），继续创建窗口。
            let error = windows_sys::Win32::Foundation::GetLastError();
            if error != 1410 {
                // ERROR_CLASS_ALREADY_EXISTS
                return Err(format!("RegisterClassExW 失败（错误 {error}）"));
            }
        }

        let hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            window_name.as_ptr(),
            0,
            0,
            0,
            0,
            0,
            HWND_MESSAGE,
            std::ptr::null_mut(),
            instance,
            std::ptr::null(),
        );
        if hwnd.is_null() {
            return Err(format!(
                "CreateWindowExW 失败（错误 {}）",
                windows_sys::Win32::Foundation::GetLastError()
            ));
        }

        let mut filter = DEV_BROADCAST_DEVICEINTERFACE_W::default();
        filter.dbcc_size = size_of::<DEV_BROADCAST_DEVICEINTERFACE_W>() as u32;
        filter.dbcc_devicetype = DBT_DEVTYP_DEVICEINTERFACE;
        filter.dbcc_classguid = GUID_DEVINTERFACE_VOLUME;

        // DEVICE_NOTIFY_WINDOW_HANDLE = 0
        let notify = RegisterDeviceNotificationW(
            hwnd,
            &filter as *const DEV_BROADCAST_DEVICEINTERFACE_W as *const c_void,
            0,
        );
        if notify.is_null() {
            let error = windows_sys::Win32::Foundation::GetLastError();
            DestroyWindow(hwnd);
            return Err(format!("RegisterDeviceNotificationW 失败（错误 {error}）"));
        }

        REGISTRATION.with(|cell| {
            *cell.borrow_mut() = Some(NotificationRegistration(Some(notify), hwnd));
        });

        Ok(hwnd)
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_DEVICECHANGE => {
            let kind = match wparam as u32 {
                DBT_DEVICEARRIVAL => 1,
                DBT_DEVICEREMOVECOMPLETE => 2,
                _ => return 1,
            };

            if lparam != 0 {
                let header = lparam as *const DEV_BROADCAST_HDR;
                if (*header).dbch_devicetype == DBT_DEVTYP_DEVICEINTERFACE {
                    let device = lparam as *const DEV_BROADCAST_DEVICEINTERFACE_W;
                    let name_ptr = std::ptr::addr_of!((*device).dbcc_name) as *const u16;

                    let mut length = 0usize;
                    while length < 1024 && *name_ptr.add(length) != 0 {
                        length += 1;
                    }
                    let slice = std::slice::from_raw_parts(name_ptr, length);
                    let raw_name = String::from_utf16_lossy(slice);
                    let name = display_volume_name(&raw_name);

                    let event = if kind == 1 {
                        VolumeEvent::Arrival(name)
                    } else {
                        VolumeEvent::Removal(name)
                    };

                    EVENT_TX.with(|cell| {
                        if let Some(tx) = cell.borrow().as_ref() {
                            let _ = tx.send(event);
                        }
                    });
                }
            }

            1
        }
        WM_CLOSE => {
            DestroyWindow(hwnd);
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, message, wparam, lparam),
    }
}

/// 把卷设备路径解析成盘符显示（`X:`）；解析不到时原样返回。
fn display_volume_name(raw: &str) -> String {
    if raw.is_empty() {
        return String::new();
    }

    if let Some(letter) = usbwin::volume::enumerate_volumes()
        .into_iter()
        .find(|volume| volume.name.eq_ignore_ascii_case(raw))
        .and_then(|volume| volume.letter)
    {
        return format!("{letter}:");
    }

    raw.to_string()
}
