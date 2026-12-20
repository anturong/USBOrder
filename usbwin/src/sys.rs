//! 底层 Win32 封装：宽字符串、设备句柄、IOCTL、CfgMgr32 父设备查询、SetupAPI 友好名、
//! GUID 格式化。全部为安全包装，不安全调用集中在本文件。

use std::collections::HashMap;
use std::ffi::c_void;

use windows_sys::core::GUID;
use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Get_Device_IDW, CM_Get_Device_Interface_ListW, CM_Get_Device_Interface_List_SizeW,
    CM_Get_Parent, CM_Locate_DevNodeW, SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInfo,
    SetupDiGetClassDevsW, SetupDiGetDeviceInstanceIdW, SetupDiGetDeviceRegistryPropertyW,
    CM_GET_DEVICE_INTERFACE_LIST_PRESENT, CM_LOCATE_DEVNODE_NORMAL, CR_SUCCESS, DIGCF_PRESENT,
    GUID_DEVCLASS_DISKDRIVE, SPDRP_FRIENDLYNAME, SP_DEVINFO_DATA,
};
use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows_sys::Win32::System::IO::DeviceIoControl;

/// 与 C# `CfgMgr32.MaxDeviceIdLength` 一致。
const MAX_DEVICE_ID_LENGTH: usize = 512;

pub fn to_wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn from_wide(buf: &[u16]) -> String {
    let end = buf.iter().position(|&ch| ch == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

pub fn last_error() -> u32 {
    unsafe { GetLastError() }
}

/// Windows 设备句柄（RAII）。无效时不会构造。
pub struct DeviceHandle(HANDLE);

impl DeviceHandle {
    /// 以指定访问权限打开设备/卷路径；`access` 传 0 表示只查询属性，
    /// 标准用户也能拿到句柄（存储查询类 IOCTL 不需要管理员）。
    pub fn open(path: &str, access: u32) -> Option<Self> {
        let wide = to_wide(path);
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                access,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null(),
                OPEN_EXISTING,
                0,
                std::ptr::null_mut(),
            )
        };

        if handle == INVALID_HANDLE_VALUE || handle.is_null() {
            None
        } else {
            Some(Self(handle))
        }
    }

    /// 发出 DeviceIoControl；成功返回写入输出缓冲的字节数，失败返回 `GetLastError()`。
    pub fn ioctl(&self, code: u32, in_buf: Option<&[u8]>, out_buf: &mut [u8]) -> Result<usize, u32> {
        let (in_ptr, in_len) = match in_buf {
            Some(buf) => (buf.as_ptr() as *const c_void, buf.len() as u32),
            None => (std::ptr::null(), 0),
        };

        let mut returned: u32 = 0;
        let ok = unsafe {
            DeviceIoControl(
                self.0,
                code,
                in_ptr,
                in_len,
                out_buf.as_mut_ptr() as *mut c_void,
                out_buf.len() as u32,
                &mut returned,
                std::ptr::null_mut(),
            )
        };

        if ok != 0 {
            Ok(returned as usize)
        } else {
            Err(last_error())
        }
    }
}

impl Drop for DeviceHandle {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

/// 沿 PnP 设备树向上取父节点实例名；失败返回 None。移植自 CfgMgr32.cs。
pub fn parent_device_id(device_instance_id: &str) -> Option<String> {
    if device_instance_id.trim().is_empty() {
        return None;
    }

    let wide = to_wide(device_instance_id);

    let mut node: u32 = 0;
    if unsafe { CM_Locate_DevNodeW(&mut node, wide.as_ptr(), CM_LOCATE_DEVNODE_NORMAL) }
        != CR_SUCCESS
    {
        return None;
    }

    let mut parent: u32 = 0;
    if unsafe { CM_Get_Parent(&mut parent, node, 0) } != CR_SUCCESS {
        return None;
    }

    let mut buffer = [0u16; MAX_DEVICE_ID_LENGTH];
    if unsafe {
        CM_Get_Device_IDW(
            parent,
            buffer.as_mut_ptr(),
            buffer.len() as u32,
            0,
        )
    } != CR_SUCCESS
    {
        return None;
    }

    let id = from_wide(&buffer);
    if id.trim().is_empty() {
        None
    } else {
        Some(id)
    }
}

/// 枚举某一设备接口类的所有当前存在实例的接口路径（多字符串 → Vec）。
pub fn device_interface_list(interface_class: &GUID) -> Vec<String> {
    let mut required: u32 = 0;
    let cr = unsafe {
        CM_Get_Device_Interface_List_SizeW(
            &mut required,
            interface_class,
            std::ptr::null(),
            CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
        )
    };
    if cr != CR_SUCCESS || required == 0 {
        return Vec::new();
    }

    let mut buffer = vec![0u16; required as usize];
    let cr = unsafe {
        CM_Get_Device_Interface_ListW(
            interface_class,
            std::ptr::null(),
            buffer.as_mut_ptr(),
            required,
            CM_GET_DEVICE_INTERFACE_LIST_PRESENT,
        )
    };
    if cr != CR_SUCCESS {
        return Vec::new();
    }

    buffer
        .split(|&ch| ch == 0)
        .filter(|segment| !segment.is_empty())
        .map(String::from_utf16_lossy)
        .collect()
}

/// 从磁盘接口路径还原 PnP 实例名（大写，与 WMI 的 PNPDeviceID 一致）。
///
/// 例：`\\?\SCSI#Disk&Ven_JMicron&Prod_Generic#6&a58fe88&0&000000#{53f56307-...}`
/// → `SCSI\DISK&VEN_JMICRON&PROD_GENERIC\6&A58FE88&0&000000`。
pub fn pnp_from_interface_path(path: &str) -> Option<String> {
    let rest = path.strip_prefix(r"\\?\")?;
    let end = rest.rfind('#')?;
    let instance = &rest[..end];
    if instance.is_empty() {
        return None;
    }
    Some(instance.replace('#', "\\").to_ascii_uppercase())
}

/// 读取所有磁盘类设备的友好名（`SPDRP_FRIENDLYNAME`），键为大写 PnP 实例名。
/// 实测与 WMI `Win32_DiskDrive.Model` 完全一致。
pub fn disk_friendly_names() -> HashMap<String, String> {
    let mut result = HashMap::new();

    unsafe {
        let hdev = SetupDiGetClassDevsW(
            &GUID_DEVCLASS_DISKDRIVE,
            std::ptr::null(),
            std::ptr::null_mut(),
            DIGCF_PRESENT,
        );
        if hdev == INVALID_HANDLE_VALUE as isize || hdev == 0 {
            return result;
        }

        let mut index = 0u32;
        loop {
            let mut data: SP_DEVINFO_DATA = std::mem::zeroed();
            data.cbSize = std::mem::size_of::<SP_DEVINFO_DATA>() as u32;
            if SetupDiEnumDeviceInfo(hdev, index, &mut data) == 0 {
                break;
            }
            index += 1;

            let mut id_buffer = [0u16; 512];
            let mut required = 0u32;
            if SetupDiGetDeviceInstanceIdW(
                hdev,
                &data,
                id_buffer.as_mut_ptr(),
                id_buffer.len() as u32,
                &mut required,
            ) == 0
            {
                continue;
            }
            let instance_id = from_wide(&id_buffer);

            let mut name_buffer = [0u16; 512];
            let mut property_type = 0u32;
            let ok = SetupDiGetDeviceRegistryPropertyW(
                hdev,
                &data,
                SPDRP_FRIENDLYNAME,
                &mut property_type,
                name_buffer.as_mut_ptr() as *mut u8,
                (name_buffer.len() * 2) as u32,
                &mut required,
            );
            if ok == 0 {
                continue;
            }

            let name = from_wide(&name_buffer).trim().to_string();
            if !name.is_empty() {
                result.insert(instance_id.to_ascii_uppercase(), name);
            }
        }

        SetupDiDestroyDeviceInfoList(hdev);
    }

    result
}

/// 按 .NET `Guid.ToString()` 的格式输出（小写、带连字符、无花括号）。
pub fn format_guid(guid: &GUID) -> String {
    format!(
        "{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        guid.data1,
        guid.data2,
        guid.data3,
        guid.data4[0],
        guid.data4[1],
        guid.data4[2],
        guid.data4[3],
        guid.data4[4],
        guid.data4[5],
        guid.data4[6],
        guid.data4[7]
    )
}

/// .NET `Guid.Empty.ToString()`。
pub const EMPTY_GUID_TEXT: &str = "00000000-0000-0000-0000-000000000000";
