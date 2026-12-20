//! 物理磁盘枚举（替代 WMI `Win32_DiskDrive` / `Win32_DiskPartition` / `MSFT_Partition`）。
//!
//! 数据来源：
//! - 设备接口：`GUID_DEVINTERFACE_DISK`（PnP 实例名从接口路径还原，大写）
//! - 型号：SetupAPI `SPDRP_FRIENDLYNAME`（实测 == WMI `Model`）
//! - 序列号 / 总线类型：`IOCTL_STORAGE_QUERY_PROPERTY` + `StorageDeviceProperty`
//! - 容量：`IOCTL_DISK_GET_DRIVE_GEOMETRY_EX` 的几何字段按 WMI 公式换算（见 [`wmi_disk_size`]）
//! - 分区表：`IOCTL_DISK_GET_DRIVE_LAYOUT_EX`（GPT 分区类型 GUID 直接来自布局条目）

use std::mem::size_of;

use usbcore::{is_usb_attached, DeviceIdentity, DeviceIdentityResolver};
use windows_sys::Win32::Storage::FileSystem::{BusTypeAta, BusTypeAtapi, BusTypeSata};
use windows_sys::Win32::System::Ioctl::*;

use crate::sys::{
    device_interface_list, disk_friendly_names, format_guid, parent_device_id,
    pnp_from_interface_path, DeviceHandle, EMPTY_GUID_TEXT,
};

/// 一块物理磁盘的原始记录（总线无关，保留接口类型等 WMI 字段以便对照）。
#[derive(Debug, Clone)]
pub struct DiskRecord {
    /// 物理盘号（`\\.\PHYSICALDRIVEn` 里的 n）。
    pub device_number: u32,
    /// WMI `Win32_DiskDrive.DeviceID` 格式：`\\.\PHYSICALDRIVE0`。
    pub device_id: String,
    /// PnP 实例名，大写。
    pub pnp_device_id: String,
    pub model: String,
    /// 存储描述符里的序列号（已去首尾空白；取不到为空）。
    pub serial: String,
    /// 与 WMI `InterfaceType` 对齐的近似值（见 [`interface_type_for`]）。
    pub interface_type: String,
    pub bus_type: i32,
    /// 与 WMI `Win32_DiskDrive.Size` 对齐的容量（按几何参数换算）。
    pub size_bytes: u64,
    pub is_usb: bool,
    pub identity: DeviceIdentity,
    pub partitions: Vec<PartitionRecord>,
}

/// 磁盘分区表中一个真实分区（已过滤布局里的空占位条目）。
#[derive(Debug, Clone)]
pub struct PartitionRecord {
    pub number: u32,
    pub starting_offset: u64,
    pub size_bytes: u64,
    /// GPT 分区类型 GUID（小写带连字符）；MBR 为全零 GUID，与 .NET `Guid.Empty` 一致。
    pub gpt_type: String,
}

/// 枚举所有当前存在的物理磁盘，按盘号排序。
pub fn enumerate_disks() -> Vec<DiskRecord> {
    let friendly_names = disk_friendly_names();
    let mut disks = Vec::new();

    for path in device_interface_list(&GUID_DEVINTERFACE_DISK) {
        let Some(pnp_device_id) = pnp_from_interface_path(&path) else {
            continue;
        };

        // access = 0：只发查询类 IOCTL，不需要管理员权限。
        let Some(handle) = DeviceHandle::open(&path, 0) else {
            continue;
        };

        let Some(device_number) = query_device_number(&handle) else {
            continue;
        };

        let descriptor = query_descriptor(&handle);

        let serial = descriptor
            .as_ref()
            .map(|d| d.serial.clone())
            .unwrap_or_default();

        let (model, bus_type) = match descriptor.as_ref() {
            Some(d) => {
                let model = friendly_names
                    .get(&pnp_device_id)
                    .cloned()
                    .filter(|name| !name.trim().is_empty())
                    .unwrap_or_else(|| d.fallback_model());
                (model, d.bus_type)
            }
            None => (
                friendly_names.get(&pnp_device_id).cloned().unwrap_or_default(),
                0,
            ),
        };

        let interface_type = interface_type_for(&pnp_device_id, bus_type).to_string();
        let is_usb = is_usb_attached(&pnp_device_id, &interface_type, parent_device_id);
        let identity = DeviceIdentityResolver::resolve(&pnp_device_id, &serial, parent_device_id);

        let size_bytes = wmi_disk_size(&handle);
        let partitions = query_partitions(&handle);

        disks.push(DiskRecord {
            device_number,
            device_id: format!(r"\\.\PHYSICALDRIVE{device_number}"),
            pnp_device_id,
            model,
            serial,
            interface_type,
            bus_type,
            size_bytes,
            is_usb,
            identity,
            partitions,
        });
    }

    disks.sort_by_key(|disk| disk.device_number);
    disks
}

/// 与 WMI `Win32_DiskDrive.InterfaceType` 观察值对齐的映射：
///
/// - 实例名以 `USBSTOR` / `USB\` 开头 → `USB`；
/// - 总线类型为 ATA/ATAPI/SATA → `IDE`（实测 `SCSI\DISK&VEN_WDC...` 的 SATA 盘 WMI 报 IDE）；
/// - 其余（SCSI/NVMe/UAS 桥等）→ `SCSI`（实测 NVMe 与 JMicron UAS 都报 SCSI）。
///
/// 该字段只用于 `IsUsbAttached` 的快速通道与日志显示；USB 判定最终以 PnP 树为准。
fn interface_type_for(pnp_device_id: &str, bus_type: i32) -> &'static str {
    let upper = pnp_device_id.to_ascii_uppercase();
    if upper.starts_with("USBSTOR") || upper.starts_with(r"USB\") {
        return "USB";
    }

    if bus_type == BusTypeAta || bus_type == BusTypeAtapi || bus_type == BusTypeSata {
        return "IDE";
    }

    "SCSI"
}

struct DescriptorInfo {
    vendor: String,
    product: String,
    serial: String,
    bus_type: i32,
}

impl DescriptorInfo {
    fn fallback_model(&self) -> String {
        if !self.product.trim().is_empty() {
            self.product.trim().to_string()
        } else {
            self.vendor.trim().to_string()
        }
    }
}

fn query_device_number(handle: &DeviceHandle) -> Option<u32> {
    let mut buffer = vec![0u8; size_of::<STORAGE_DEVICE_NUMBER>()];
    handle.ioctl(IOCTL_STORAGE_GET_DEVICE_NUMBER, None, &mut buffer).ok()?;
    let number: STORAGE_DEVICE_NUMBER =
        unsafe { std::ptr::read_unaligned(buffer.as_ptr() as *const _) };
    Some(number.DeviceNumber)
}

fn query_descriptor(handle: &DeviceHandle) -> Option<DescriptorInfo> {
    let query = STORAGE_PROPERTY_QUERY {
        PropertyId: StorageDeviceProperty,
        QueryType: PropertyStandardQuery,
        AdditionalParameters: [0],
    };
    let query_bytes = unsafe {
        std::slice::from_raw_parts(
            &query as *const STORAGE_PROPERTY_QUERY as *const u8,
            size_of::<STORAGE_PROPERTY_QUERY>(),
        )
    };

    let mut buffer = vec![0u8; 1024];
    handle
        .ioctl(IOCTL_STORAGE_QUERY_PROPERTY, Some(query_bytes), &mut buffer)
        .ok()?;

    if buffer.len() < size_of::<STORAGE_DEVICE_DESCRIPTOR>() {
        return None;
    }

    let descriptor: STORAGE_DEVICE_DESCRIPTOR =
        unsafe { std::ptr::read_unaligned(buffer.as_ptr() as *const _) };

    let text_at = |offset: u32| -> String {
        let start = offset as usize;
        if start == 0 || start >= buffer.len() {
            return String::new();
        }
        let tail = &buffer[start..];
        let end = tail.iter().position(|&b| b == 0).unwrap_or(tail.len());
        String::from_utf8_lossy(&tail[..end]).trim().to_string()
    };

    Some(DescriptorInfo {
        vendor: text_at(descriptor.VendorIdOffset),
        product: text_at(descriptor.ProductIdOffset),
        serial: text_at(descriptor.SerialNumberOffset),
        bus_type: descriptor.BusType,
    })
}

/// WMI `Win32_DiskDrive.Size` 的口径：`Cylinders × TracksPerCylinder × SectorsPerTrack × BytesPerSector`。
/// 与 `DISK_GEOMETRY_EX.DiskSize`（真实字节数）有少量差异，必须按这个公式算才能与 0.2.7 输出一致。
fn wmi_disk_size(handle: &DeviceHandle) -> u64 {
    let mut buffer = vec![0u8; size_of::<DISK_GEOMETRY_EX>() + 64];
    if handle
        .ioctl(IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, None, &mut buffer)
        .is_err()
    {
        return 0;
    }

    let geometry: DISK_GEOMETRY_EX =
        unsafe { std::ptr::read_unaligned(buffer.as_ptr() as *const _) };
    let g = geometry.Geometry;

    let cylinders = g.Cylinders.max(0) as u128;
    let bytes = cylinders
        * g.TracksPerCylinder as u128
        * g.SectorsPerTrack as u128
        * g.BytesPerSector as u128;

    u64::try_from(bytes).unwrap_or(u64::MAX)
}

fn query_partitions(handle: &DeviceHandle) -> Vec<PartitionRecord> {
    let mut buffer = vec![0u8; 65536];
    if handle
        .ioctl(IOCTL_DISK_GET_DRIVE_LAYOUT_EX, None, &mut buffer)
        .is_err()
    {
        return Vec::new();
    }

    let style = u32::from_ne_bytes(buffer[0..4].try_into().unwrap_or([0; 4]));
    let count = u32::from_ne_bytes(buffer[4..8].try_into().unwrap_or([0; 4]));

    let entries_offset = std::mem::offset_of!(DRIVE_LAYOUT_INFORMATION_EX, PartitionEntry);
    let stride = size_of::<PARTITION_INFORMATION_EX>();

    let mut partitions = Vec::new();
    for index in 0..count as usize {
        let offset = entries_offset + index * stride;
        if offset + stride > buffer.len() {
            break;
        }

        let entry: PARTITION_INFORMATION_EX =
            unsafe { std::ptr::read_unaligned(buffer.as_ptr().add(offset) as *const _) };

        // MBR 布局里多出来的条目是空占位（分区号 0、长度 0），WMI 不会列出它们。
        if entry.PartitionNumber == 0 || entry.PartitionLength <= 0 {
            continue;
        }

        let gpt_type = if entry.PartitionStyle == PARTITION_STYLE_GPT {
            let gpt = unsafe { entry.Anonymous.Gpt };
            format_guid(&gpt.PartitionType)
        } else {
            EMPTY_GUID_TEXT.to_string()
        };

        partitions.push(PartitionRecord {
            number: entry.PartitionNumber,
            starting_offset: entry.StartingOffset as u64,
            size_bytes: entry.PartitionLength as u64,
            gpt_type,
        });
    }

    let _ = style;
    partitions.sort_by_key(|partition| partition.number);
    partitions
}
