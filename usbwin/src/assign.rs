//! 改盘符写路径（替代 WMI `Win32_Volume.Put()`）：移植自 0.2.7 的 `VolumeAssigner.cs`。
//!
//! - 校验与提示文案逐字对齐 C#；
//! - 跨进程互斥锁沿用 C# 的命名与回退顺序（`Global\UsbDriveManager.LetterAssign`
//!   → `UsbDriveManager.LetterAssign`），等待超时 15 秒，迁移期 Rust 与 C# 进程互相串行；
//! - 实际改派用 `DeleteVolumeMountPointW` + `SetVolumeMountPointW`：
//!   先删掉该卷现有的盘符挂载点，再挂到目标盘符；设置失败时把删掉的盘符恢复回去。

use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, HANDLE,
    WAIT_ABANDONED, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Storage::FileSystem::{DeleteVolumeMountPointW, SetVolumeMountPointW};
use windows_sys::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};

use usbcore::engine::{LetterAssignResult, LetterAssigner};
use usbcore::DriveLetters;

use crate::sys::{last_error, to_wide};
use crate::volume::{
    enumerate_volumes, letter_from_mount_point, volume_mount_points, volume_name_for_mount_point,
    VolumeRecord,
};

/// 与 C# `VolumeAssigner.cs` 完全一致的互斥锁名。
pub const GLOBAL_GATE_NAME: &str = r"Global\UsbDriveManager.LetterAssign";
pub const LOCAL_GATE_NAME: &str = r"UsbDriveManager.LetterAssign";
pub const GATE_TIMEOUT_MS: u32 = 15_000;

const INVALID_LETTER_SUFFIX: &str = "不合法：只允许 D–Z（A/B 为软驱保留，C 为系统盘）。";

/// 用 Win32 挂载点 API 改盘符；校验顺序、文案与 0.2.7 `WmiVolumeAssigner` 一致。
pub struct WindowsLetterAssigner {
    gate: Option<HANDLE>,
    gate_name: &'static str,
}

impl Default for WindowsLetterAssigner {
    fn default() -> Self {
        Self::new()
    }
}

impl WindowsLetterAssigner {
    pub fn new() -> Self {
        if let Some(gate) = create_mutex(GLOBAL_GATE_NAME) {
            Self {
                gate: Some(gate),
                gate_name: GLOBAL_GATE_NAME,
            }
        } else if let Some(gate) = create_mutex(LOCAL_GATE_NAME) {
            Self {
                gate: Some(gate),
                gate_name: LOCAL_GATE_NAME,
            }
        } else {
            Self {
                gate: None,
                gate_name: "",
            }
        }
    }

    /// 实际拿到的互斥锁名（Global 或 Local 回退），供诊断与测试。
    pub fn gate_name(&self) -> &'static str {
        self.gate_name
    }

    fn enter_gate(&self) -> Result<GateGuard<'_>, String> {
        let Some(handle) = self.gate else {
            return Err("等待盘符分配锁失败（无法创建命名互斥锁）。".to_string());
        };

        let wait = unsafe { WaitForSingleObject(handle, GATE_TIMEOUT_MS) };
        match wait {
            WAIT_OBJECT_0 | WAIT_ABANDONED => Ok(GateGuard {
                handle,
                _marker: std::marker::PhantomData,
            }),
            WAIT_TIMEOUT => Err("等待盘符分配锁超时（另一个操作正在进行）。".to_string()),
            _ => Err(format!(
                "等待盘符分配锁失败：{}",
                error_text(last_error())
            )),
        }
    }
}

struct GateGuard<'a> {
    handle: HANDLE,
    // 借用标记：互斥锁属于创建它的 `WindowsLetterAssigner`，guard 不允许比它活得久。
    _marker: std::marker::PhantomData<&'a WindowsLetterAssigner>,
}

impl Drop for GateGuard<'_> {
    fn drop(&mut self) {
        unsafe {
            ReleaseMutex(self.handle);
        }
    }
}

fn create_mutex(name: &str) -> Option<HANDLE> {
    let wide = to_wide(name);
    let handle = unsafe { CreateMutexW(std::ptr::null(), 0, wide.as_ptr()) };
    if handle.is_null() {
        None
    } else {
        Some(handle)
    }
}

impl Drop for WindowsLetterAssigner {
    fn drop(&mut self) {
        if let Some(handle) = self.gate.take() {
            unsafe {
                CloseHandle(handle);
            }
        }
    }
}

impl LetterAssigner for WindowsLetterAssigner {
    fn assign(&mut self, target_letter: char, current_letter: Option<char>) -> LetterAssignResult {
        let target = target_letter.to_ascii_uppercase();

        if !DriveLetters::is_assignable(target) {
            return LetterAssignResult::fail(format!("目标盘符 {target}: {INVALID_LETTER_SUFFIX}"));
        }

        let Some(current_letter) = current_letter else {
            return LetterAssignResult::fail("该卷当前没有盘符，无法按盘符定位；请改用卷标识分配。");
        };

        let current = current_letter.to_ascii_uppercase();
        if current == target {
            return LetterAssignResult::fail(format!("卷已经在 {target}: 上，无需改派。"));
        }

        let Some(volume_id) = volume_name_for_mount_point(current) else {
            return LetterAssignResult::fail(format!("找不到盘符 {current}: 对应的卷。"));
        };

        self.assign_volume(&volume_id, target)
    }

    fn assign_volume(&mut self, volume_id: &str, target_letter: char) -> LetterAssignResult {
        let target = target_letter.to_ascii_uppercase();

        if !DriveLetters::is_assignable(target) {
            return LetterAssignResult::fail(format!("目标盘符 {target}: {INVALID_LETTER_SUFFIX}"));
        }

        if volume_id.trim().is_empty() {
            return LetterAssignResult::fail("卷标识为空，无法分配盘符。");
        }

        let _gate = match self.enter_gate() {
            Ok(gate) => gate,
            Err(error) => return LetterAssignResult::fail(error),
        };

        let volumes = enumerate_volumes();
        let Some(volume) = find_volume(&volumes, volume_id) else {
            return LetterAssignResult::fail(format!("找不到卷：{volume_id}"));
        };

        let volume_name = volume.name.clone();
        let old_letters = drive_letter_mounts(volume);

        // 已经挂在目标盘符：与 WMI 一样视为成功，不做任何删除/重建。
        if old_letters.contains(&target) {
            return LetterAssignResult::ok(format!("盘符已设为 {target}:"));
        }

        if let Some(other) = volume_name_for_mount_point(target) {
            if !other.eq_ignore_ascii_case(&volume_name) {
                // 与 WMI 的报错文案对齐（实测：分配盘符失败（D:）：不可用）。
                return LetterAssignResult::fail(format!(
                    "分配盘符失败（{target}:）：不可用"
                ));
            }
        }

        let mut removed = Vec::new();
        for old in &old_letters {
            if let Err(code) = delete_drive_letter_mount(*old) {
                restore_letters(&volume_name, &removed);
                return LetterAssignResult::fail(assign_error_text(target, code, Some(*old)));
            }
            removed.push(*old);
        }

        match set_drive_letter_mount(&volume_name, target) {
            Ok(()) => LetterAssignResult::ok(format!("盘符已设为 {target}:")),
            Err(code) => {
                restore_letters(&volume_name, &removed);
                LetterAssignResult::fail(assign_error_text(target, code, None))
            }
        }
    }

    fn remove_volume(&mut self, volume_id: &str) -> LetterAssignResult {
        if volume_id.trim().is_empty() {
            return LetterAssignResult::fail("卷标识为空，无法移除盘符。");
        }

        let _gate = match self.enter_gate() {
            Ok(gate) => gate,
            Err(error) => return LetterAssignResult::fail(error),
        };

        let volumes = enumerate_volumes();
        let Some(volume) = find_volume(&volumes, volume_id) else {
            return LetterAssignResult::fail(format!("找不到卷：{volume_id}"));
        };

        let old_letters = drive_letter_mounts(volume);
        if old_letters.is_empty() {
            return LetterAssignResult::ok("该卷本来就没有盘符。");
        }

        let mut removed = Vec::new();
        for old in &old_letters {
            if let Err(code) = delete_drive_letter_mount(*old) {
                restore_letters(&volume.name, &removed);
                return LetterAssignResult::fail(remove_error_text(code));
            }
            removed.push(*old);
        }

        LetterAssignResult::ok("盘符已移除。")
    }
}

fn find_volume<'a>(volumes: &'a [VolumeRecord], volume_id: &str) -> Option<&'a VolumeRecord> {
    volumes
        .iter()
        .find(|volume| volume.name.eq_ignore_ascii_case(volume_id))
}

fn drive_letter_mounts(volume: &VolumeRecord) -> Vec<char> {
    volume
        .mount_points
        .iter()
        .filter_map(|point| letter_from_mount_point(point))
        .collect()
}

fn restore_letters(volume_name: &str, letters: &[char]) {
    for letter in letters {
        let _ = set_drive_letter_mount(volume_name, *letter);
    }
}

fn delete_drive_letter_mount(letter: char) -> Result<(), u32> {
    let point = to_wide(&format!("{}:\\", letter.to_ascii_uppercase()));
    let ok = unsafe { DeleteVolumeMountPointW(point.as_ptr()) };
    if ok != 0 {
        Ok(())
    } else {
        let code = last_error();
        // 已经不存在（例如与其他进程并发移除）按成功处理。
        if code == ERROR_FILE_NOT_FOUND || code == ERROR_PATH_NOT_FOUND {
            Ok(())
        } else {
            Err(code)
        }
    }
}

fn set_drive_letter_mount(volume_name: &str, letter: char) -> Result<(), u32> {
    let mut name = volume_name.to_string();
    if !name.ends_with('\\') {
        name.push('\\');
    }
    let point = to_wide(&format!("{}:\\", letter.to_ascii_uppercase()));
    let name = to_wide(&name);
    let ok = unsafe { SetVolumeMountPointW(point.as_ptr(), name.as_ptr()) };
    if ok != 0 {
        Ok(())
    } else {
        Err(last_error())
    }
}

/// 分配失败时的文案：与 0.2.7 的 `ManagementException` / `UnauthorizedAccessException`
/// 两个分支对齐（实测非管理员时 WMI 抛 “分配盘符需要管理员权限：拒绝访问。”）。
fn assign_error_text(target: char, code: u32, failed_old_letter: Option<char>) -> String {
    if code == ERROR_ACCESS_DENIED {
        return "分配盘符需要管理员权限：拒绝访问。".to_string();
    }
    match failed_old_letter {
        Some(old) => format!(
            "分配盘符失败（{target}:）：无法移除原盘符 {old}:：{}",
            error_text(code)
        ),
        None => format!("分配盘符失败（{target}:）：{}", error_text(code)),
    }
}

fn remove_error_text(code: u32) -> String {
    if code == ERROR_ACCESS_DENIED {
        return "移除盘符需要管理员权限：拒绝访问。".to_string();
    }
    format!("移除盘符失败：{}", error_text(code))
}

fn error_text(code: u32) -> String {
    let io = std::io::Error::from_raw_os_error(code as i32);
    format!("{io}（Win32 错误码 {code}）")
}

/// 用当前挂载点重新读一遍某卷的盘符（供测试与验证脚本用）。
pub fn current_letter(volume_id: &str) -> Option<char> {
    volume_mount_points(volume_id)
        .iter()
        .find_map(|point| letter_from_mount_point(point))
}
