//! 卷与盘符枚举（替代 WMI `Win32_Volume` / `Win32_LogicalDisk`）。
//!
//! - 卷 GUID 列表：`FindFirstVolumeW` / `FindNextVolumeW`
//! - 卷 → 物理盘映射：`IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS`（按盘号 + 起始偏移匹配分区）
//! - 挂载点 / 盘符：`GetVolumePathNamesForVolumeNameW`
//! - 逻辑盘属性：`GetLogicalDrives` / `GetDriveTypeW` / `GetVolumeInformationW` / `GetDiskFreeSpaceExW`

use std::mem::size_of;

use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows_sys::Win32::Storage::FileSystem::{
    FindFirstVolumeW, FindNextVolumeW, FindVolumeClose, GetDiskFreeSpaceExW, GetDriveTypeW,
    GetLogicalDrives, GetVolumeInformationW, GetVolumeNameForVolumeMountPointW,
    GetVolumePathNamesForVolumeNameW, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS,
};
use windows_sys::Win32::System::Ioctl::{DISK_EXTENT, VOLUME_DISK_EXTENTS};

use crate::sys::{from_wide, to_wide, DeviceHandle};

/// 卷在物理盘上的一段盘区。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskExtent {
    pub disk_number: u32,
    pub starting_offset: u64,
    pub length: u64,
}

/// 一个卷（`\\?\Volume{guid}\`）及其盘区、挂载点。
#[derive(Debug, Clone)]
pub struct VolumeRecord {
    /// 形如 `\\?\Volume{c7a699b9-...}\`（带尾斜杠，与 Win32_Volume.DeviceID 一致）。
    pub name: String,
    pub extents: Vec<DiskExtent>,
    pub mount_points: Vec<String>,
    /// 盘符挂载点（`X:\`）对应的字母。
    pub letter: Option<char>,
}

/// 枚举系统上所有卷。打不开或读不到盘区的卷（如光驱卷）盘区为空。
pub fn enumerate_volumes() -> Vec<VolumeRecord> {
    let mut volumes = Vec::new();

    let mut buffer = [0u16; 1024];
    let find = unsafe { FindFirstVolumeW(buffer.as_mut_ptr(), buffer.len() as u32) };
    if find == INVALID_HANDLE_VALUE {
        return volumes;
    }

    loop {
        let name = from_wide(&buffer);
        if !name.is_empty() {
            volumes.push(inspect_volume(&name));
        }

        if unsafe { FindNextVolumeW(find, buffer.as_mut_ptr(), buffer.len() as u32) } == 0 {
            break;
        }
    }

    unsafe {
        FindVolumeClose(find);
    }

    volumes
}

fn inspect_volume(name: &str) -> VolumeRecord {
    // CreateFile 对卷 GUID 路径要求去掉尾斜杠（带斜杠会 ERROR_PATH_NOT_FOUND）。
    let device_path = name.trim_end_matches('\\');
    let extents = match DeviceHandle::open(device_path, 0) {
        Some(handle) => query_disk_extents(&handle),
        None => Vec::new(),
    };

    let mount_points = volume_mount_points(name);
    let letter = mount_points.iter().find_map(|point| letter_from_mount_point(point));

    VolumeRecord {
        name: name.to_string(),
        extents,
        mount_points,
        letter,
    }
}

fn query_disk_extents(handle: &DeviceHandle) -> Vec<DiskExtent> {
    let mut buffer = vec![0u8; 4096];
    if handle
        .ioctl(IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, None, &mut buffer)
        .is_err()
    {
        return Vec::new();
    }

    let header: VOLUME_DISK_EXTENTS =
        unsafe { std::ptr::read_unaligned(buffer.as_ptr() as *const _) };
    let count = header.NumberOfDiskExtents as usize;
    let base = std::mem::offset_of!(VOLUME_DISK_EXTENTS, Extents);
    let stride = size_of::<DISK_EXTENT>();

    let mut extents = Vec::with_capacity(count);
    for index in 0..count {
        let offset = base + index * stride;
        if offset + stride > buffer.len() {
            break;
        }
        let extent: DISK_EXTENT =
            unsafe { std::ptr::read_unaligned(buffer.as_ptr().add(offset) as *const _) };
        extents.push(DiskExtent {
            disk_number: extent.DiskNumber,
            starting_offset: extent.StartingOffset as u64,
            length: extent.ExtentLength as u64,
        });
    }

    extents
}

/// 读取卷的所有挂载点（形如 `C:\` 或文件夹挂载路径）。
pub fn volume_mount_points(volume_name: &str) -> Vec<String> {
    let wide = to_wide(volume_name);
    let mut buffer = vec![0u16; 1024];

    loop {
        let mut required: u32 = 0;
        let ok = unsafe {
            GetVolumePathNamesForVolumeNameW(
                wide.as_ptr(),
                buffer.as_mut_ptr(),
                buffer.len() as u32,
                &mut required,
            )
        };

        if ok != 0 {
            break;
        }

        // ERROR_MORE_DATA：按需要的长度扩容重试一次。
        if required as usize > buffer.len() {
            buffer.resize(required as usize, 0);
            continue;
        }

        return Vec::new();
    }

    let mut result = Vec::new();
    let mut index = 0usize;
    while index < buffer.len() && buffer[index] != 0 {
        let start = index;
        while index < buffer.len() && buffer[index] != 0 {
            index += 1;
        }
        result.push(String::from_utf16_lossy(&buffer[start..index]));
        index += 1;
    }

    result
}

pub fn letter_from_mount_point(mount_point: &str) -> Option<char> {
    let bytes = mount_point.as_bytes();
    if bytes.len() == 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'\\' {
        Some(bytes[0].to_ascii_uppercase() as char)
    } else {
        None
    }
}

/// `GetLogicalDrives` 位掩码：bit0 = A: … bit25 = Z:。
pub fn logical_drive_mask() -> u32 {
    unsafe { GetLogicalDrives() }
}

pub fn logical_drive_exists(letter: char) -> bool {
    let upper = letter.to_ascii_uppercase();
    if !upper.is_ascii_uppercase() {
        return false;
    }
    let bit = 1u32 << (upper as u8 - b'A');
    logical_drive_mask() & bit != 0
}

/// 逻辑盘类型（与 `Win32_LogicalDisk.DriveType` 同值：2 可移动、3 本地、4 网络、5 光驱、6 内存盘）。
pub fn drive_type(letter: char) -> i32 {
    let root = to_wide(&format!("{}:\\", letter.to_ascii_uppercase()));
    unsafe { GetDriveTypeW(root.as_ptr()) as i32 }
}

#[derive(Debug, Clone, Default)]
pub struct VolumeMeta {
    pub label: String,
    pub file_system: String,
    /// 卷总容量（`GetDiskFreeSpaceExW` 的 total bytes；未就绪为 0）。
    pub size_bytes: u64,
    /// 卷总空闲字节（`GetDiskFreeSpaceExW` 的 total free bytes；未就绪为 0）。
    pub free_bytes: u64,
}

/// 读取盘符对应卷的卷标、文件系统、容量与空闲空间。
/// 卷标与文件系统按 WMI `Text()` 的口径去掉首尾空白；卷未就绪时返回全空/全零。
pub fn volume_meta(letter: char) -> VolumeMeta {
    let root = to_wide(&format!("{}:\\", letter.to_ascii_uppercase()));

    let mut label_buffer = [0u16; 261];
    let mut fs_buffer = [0u16; 261];
    let mut volume_serial = 0u32;
    let mut max_component = 0u32;
    let mut flags = 0u32;

    let ok = unsafe {
        GetVolumeInformationW(
            root.as_ptr(),
            label_buffer.as_mut_ptr(),
            label_buffer.len() as u32,
            &mut volume_serial,
            &mut max_component,
            &mut flags,
            fs_buffer.as_mut_ptr(),
            fs_buffer.len() as u32,
        )
    };

    let (label, file_system) = if ok != 0 {
        (from_wide(&label_buffer).trim().to_string(), from_wide(&fs_buffer).trim().to_string())
    } else {
        (String::new(), String::new())
    };

    let mut free_to_caller = 0u64;
    let mut total = 0u64;
    let mut total_free = 0u64;
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            root.as_ptr(),
            &mut free_to_caller,
            &mut total,
            &mut total_free,
        )
    };

    let (size_bytes, free_bytes) = if ok != 0 { (total, total_free) } else { (0, 0) };

    VolumeMeta {
        label,
        file_system,
        size_bytes,
        free_bytes,
    }
}

/// 取盘符对应的卷 GUID 路径（`\\?\Volume{...}\`）。
pub fn volume_name_for_mount_point(letter: char) -> Option<String> {
    let root = to_wide(&format!("{}:\\", letter.to_ascii_uppercase()));
    let mut buffer = [0u16; 1024];
    let ok = unsafe {
        GetVolumeNameForVolumeMountPointW(root.as_ptr(), buffer.as_mut_ptr(), buffer.len() as u32)
    };
    if ok == 0 {
        return None;
    }

    let name = from_wide(&buffer);
    if name.trim().is_empty() {
        None
    } else {
        Some(name)
    }
}
