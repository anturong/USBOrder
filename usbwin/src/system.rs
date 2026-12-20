//! 高层系统快照：把 [`disk`](crate::disk) 与 [`volume`](crate::volume) 的低层枚举组合成
//! usbcore 需要的 `UsbDiskInfo` / `VolumeInfo` / `VolumeOccupant`，
//! 一一对应 0.2.7 的 `WmiUsbDiskEnumerator` / `WmiAllVolumesEnumerator` / `WmiVolumeInspector`。

use usbcore::model::{UsbDiskInfo, UsbPartition, VolumeInfo, VolumeOccupant};
use usbcore::VolumeInspector;

use crate::disk::{enumerate_disks, DiskRecord};
use crate::volume::{
    drive_type, enumerate_volumes, logical_drive_exists, logical_drive_mask, volume_meta,
    volume_name_for_mount_point, VolumeRecord,
};

/// 同一时刻的磁盘 + 卷快照；一次操作内复用，避免重复调用 Win32 API 时状态漂移。
pub struct SystemSnapshot {
    pub disks: Vec<DiskRecord>,
    pub volumes: Vec<VolumeRecord>,
}

impl SystemSnapshot {
    pub fn capture() -> Self {
        Self {
            disks: enumerate_disks(),
            volumes: enumerate_volumes(),
        }
    }

    pub fn disk_by_number(&self, device_number: u32) -> Option<&DiskRecord> {
        self.disks
            .iter()
            .find(|disk| disk.device_number == device_number)
    }

    /// 盘符 → 所在物理磁盘：盘符挂载点 → 卷 GUID → 盘区 → 物理盘号。
    pub fn device_for_letter(&self, letter: char) -> Option<&DiskRecord> {
        let volume_name = volume_name_for_mount_point(letter)?;
        let volume = self
            .volumes
            .iter()
            .find(|volume| volume.name.eq_ignore_ascii_case(&volume_name))?;
        let extent = volume.extents.first()?;
        self.disk_by_number(extent.disk_number)
    }

    fn volume_for_partition(&self, disk_number: u32, starting_offset: u64) -> Option<&VolumeRecord> {
        self.volumes.iter().find(|volume| {
            volume
                .extents
                .iter()
                .any(|extent| extent.disk_number == disk_number && extent.starting_offset == starting_offset)
        })
    }

    /// 对应 `WmiUsbDiskEnumerator.Enumerate()`：只返回 USB 挂接的磁盘及其全部分区。
    pub fn usb_disks(&self) -> Vec<UsbDiskInfo> {
        self.disks
            .iter()
            .filter(|disk| disk.is_usb)
            .map(|disk| self.build_usb_disk(disk))
            .collect()
    }

    fn build_usb_disk(&self, disk: &DiskRecord) -> UsbDiskInfo {
        let mut partitions = Vec::new();

        for partition in &disk.partitions {
            let volume = self.volume_for_partition(disk.device_number, partition.starting_offset);
            let letter = volume.and_then(|volume| volume.letter);

            // 与 0.2.7 一致：卷标/文件系统取自 Win32_LogicalDisk（有盘符才有值）。
            let (label, file_system) = match letter {
                Some(letter) => {
                    let meta = volume_meta(letter);
                    (meta.label, meta.file_system)
                }
                None => (String::new(), String::new()),
            };

            partitions.push(UsbPartition {
                letter,
                volume_id: volume.map(|volume| volume.name.clone()).unwrap_or_default(),
                label,
                size_bytes: partition.size_bytes,
                file_system,
                gpt_type: partition.gpt_type.clone(),
            });
        }

        UsbDiskInfo {
            device_id: disk.device_id.clone(),
            pnp_device_id: disk.pnp_device_id.clone(),
            model: disk.model.clone(),
            size_bytes: disk.size_bytes,
            identity: disk.identity.clone(),
            partitions,
        }
    }

    /// 对应 `WmiAllVolumesEnumerator.Enumerate()`：所有盘符（含光驱/网络盘），按字母排序。
    pub fn all_volumes(&self) -> Vec<VolumeInfo> {
        let mask = logical_drive_mask();
        let mut result = Vec::new();

        for index in 0..26u8 {
            if mask & (1u32 << index) == 0 {
                continue;
            }

            let letter = (b'A' + index) as char;
            let drive_type = drive_type(letter);
            let meta = volume_meta(letter);

            let mut is_usb_disk = false;
            let mut disk_model = String::new();

            // 只有本地磁盘(3)和可移动磁盘(2)才反查底层磁盘型号与 USB 归属。
            if drive_type == 2 || drive_type == 3 {
                if let Some(disk) = self.device_for_letter(letter) {
                    is_usb_disk = disk.is_usb;
                    disk_model = disk.model.clone();
                }
            }

            result.push(VolumeInfo {
                letter,
                drive_type,
                label: meta.label,
                size_bytes: meta.size_bytes,
                free_bytes: meta.free_bytes,
                is_usb_disk,
                disk_model,
                file_system: meta.file_system,
            });
        }

        result
    }

    /// 对应 `WmiVolumeInspector.Inspect(letter)`。
    pub fn inspect(&self, letter: char) -> VolumeOccupant {
        let upper = letter.to_ascii_uppercase();

        if !logical_drive_exists(upper) {
            return VolumeOccupant::free(upper);
        }

        let drive_type = drive_type(upper);
        let meta = volume_meta(upper);

        let mut disk_model = String::new();
        let mut disk_pnp_device_id = String::new();
        let mut is_usb_disk = false;
        let mut identity = None;

        if drive_type == 2 || drive_type == 3 {
            if let Some(disk) = self.device_for_letter(upper) {
                disk_model = disk.model.clone();
                disk_pnp_device_id = disk.pnp_device_id.clone();
                is_usb_disk = disk.is_usb;
                if is_usb_disk {
                    identity = Some(disk.identity.clone());
                }
            }
        }

        let description = build_description(upper, drive_type, &meta.label, &disk_model, is_usb_disk);

        VolumeOccupant {
            letter: upper,
            exists: true,
            drive_type,
            volume_label: meta.label,
            size_bytes: meta.size_bytes,
            is_usb_disk,
            disk_model,
            disk_pnp_device_id,
            identity,
            description,
        }
    }

    /// 对应 `WmiUsbDiskEnumerator.DescribeAllDisks()`：每块物理盘一行诊断文本。
    pub fn describe_all_disks(&self) -> Vec<String> {
        self.disks
            .iter()
            .map(|disk| {
                format!(
                    "{} | {} | {} | USB={} | 指纹={} | SN={} | PNP={}",
                    disk.device_id,
                    disk.model,
                    disk.interface_type,
                    csharp_bool(disk.is_usb),
                    disk.identity,
                    disk.serial,
                    disk.pnp_device_id
                )
            })
            .collect()
    }
}

/// `WmiVolumeInspector.BuildDescription` 的移植。
fn build_description(letter: char, drive_type: i32, label: &str, model: &str, is_usb: bool) -> String {
    let type_text = match drive_type {
        2 => {
            if is_usb {
                "U 盘"
            } else {
                "可移动磁盘"
            }
        }
        3 => "本地磁盘",
        4 => "网络驱动器",
        5 => "光驱",
        6 => "内存盘",
        _ => "未知卷",
    };

    let mut parts = vec![format!("{letter}: {type_text}")];

    if !model.trim().is_empty() {
        parts.push(model.to_string());
    }

    if !label.trim().is_empty() {
        parts.push(format!("卷标“{label}”"));
    }

    parts.join(" · ")
}

fn csharp_bool(value: bool) -> &'static str {
    if value {
        "True"
    } else {
        "False"
    }
}

/// 可直接注入 `AssignmentEngine` 的实时占用反查器（一次抓取快照）。
pub struct SystemInspector {
    snapshot: SystemSnapshot,
}

impl SystemInspector {
    pub fn capture() -> Self {
        Self {
            snapshot: SystemSnapshot::capture(),
        }
    }

    pub fn snapshot(&self) -> &SystemSnapshot {
        &self.snapshot
    }
}

impl VolumeInspector for SystemInspector {
    fn inspect(&self, letter: char) -> VolumeOccupant {
        self.snapshot.inspect(letter)
    }
}
