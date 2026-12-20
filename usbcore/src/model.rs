//! 配置与设备模型。移植自 Models/*.cs。

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use uuid::Uuid;

use crate::identity::{DeviceIdentity, SerialRules};

fn new_rule_id() -> String {
    Uuid::new_v4().simple().to_string()
}

fn default_true() -> bool {
    true
}

fn default_version() -> i32 {
    1
}

fn default_target_letter() -> char {
    'F'
}

fn serialize_char<S>(value: &char, serializer: S) -> Result<S::Ok, S::Error>
where
    S: Serializer,
{
    serializer.serialize_str(&value.to_string())
}

fn deserialize_char<'de, D>(deserializer: D) -> Result<char, D::Error>
where
    D: Deserializer<'de>,
{
    struct CharVisitor;

    impl<'de> serde::de::Visitor<'de> for CharVisitor {
        type Value = char;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("single-character string")
        }

        fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
        where
            E: serde::de::Error,
        {
            let mut chars = value.chars();
            match (chars.next(), chars.next()) {
                (Some(ch), None) => Ok(ch),
                _ => Err(E::custom("targetLetter 必须是单个字符")),
            }
        }
    }

    deserializer.deserialize_str(CharVisitor)
}

/// 一条盘符分配规则：VID/PID 必填，序列号留空表示只按 VID/PID 匹配（精度较低，编辑器会提示）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DriveRule {
    #[serde(default = "new_rule_id")]
    pub id: String,

    /// 便于运维识别的名称，可为空。
    #[serde(default)]
    pub name: String,

    /// 4 位十六进制，大小写不敏感。
    #[serde(default)]
    pub vid: String,

    /// 4 位十六进制，大小写不敏感。
    #[serde(default)]
    pub pid: String,

    /// 设备序列号；空表示通配。
    #[serde(default)]
    pub serial: String,

    /// 目标盘符，D–Z。
    #[serde(
        default = "default_target_letter",
        serialize_with = "serialize_char",
        deserialize_with = "deserialize_char"
    )]
    pub target_letter: char,

    #[serde(default = "default_true")]
    pub enabled: bool,
}

impl Default for DriveRule {
    fn default() -> Self {
        Self {
            id: new_rule_id(),
            name: String::new(),
            vid: String::new(),
            pid: String::new(),
            serial: String::new(),
            target_letter: default_target_letter(),
            enabled: true,
        }
    }
}

impl DriveRule {
    pub fn uses_serial(&self) -> bool {
        !self.serial.trim().is_empty()
    }

    /// 按 VID/PID（+ 可选序列号）判断设备是否命中本规则。
    pub fn matches(&self, device: &DeviceIdentity) -> bool {
        if !self.vid.trim().eq_ignore_ascii_case(&device.vid) {
            return false;
        }

        if !self.pid.trim().eq_ignore_ascii_case(&device.pid) {
            return false;
        }

        if !self.uses_serial() {
            return true;
        }

        SerialRules::normalize(&self.serial).eq_ignore_ascii_case(&device.serial)
    }
}

/// 配置文件根对象（config.json）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct AppConfig {
    #[serde(default = "default_version")]
    pub version: i32,

    #[serde(default)]
    pub rules: Vec<DriveRule>,

    /// 分配/导入时跳过 EFI/ESP 系统分区（默认开启）。
    #[serde(default = "default_true")]
    pub hide_efi_partitions: bool,

    /// 分配/导入时跳过无法识别的分区（无文件系统或容量为 0，默认开启；光驱永远豁免）。
    #[serde(default = "default_true")]
    pub hide_unrecognized_partitions: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            version: 1,
            rules: Vec::new(),
            hide_efi_partitions: true,
            hide_unrecognized_partitions: true,
        }
    }
}

impl AppConfig {
    pub fn create_default() -> Self {
        Self::default()
    }

    pub fn enabled_rules(&self) -> impl Iterator<Item = &DriveRule> {
        self.rules.iter().filter(|rule| rule.enabled)
    }

    /// 先用完整指纹（VID/PID + 序列号）精确匹配；未命中时再做一次「稳定序列号」回退。
    /// 换 USB 口后 PnP 父设备树可能漂移，VID/PID 会解析到不同祖先，但设备固件上报的
    /// 序列号与端口无关。回退要求两侧序列号都稳定、且该序列号在启用规则里唯一，
    /// 避免桥接芯片的固定占位串把不同设备认成同一台。
    pub fn find_match(&self, device: &DeviceIdentity) -> Option<&DriveRule> {
        let exact = self.enabled_rules().find(|rule| rule.matches(device));
        if exact.is_some() {
            return exact;
        }

        if !device.has_usable_serial() || !SerialRules::is_stable(&device.serial) {
            return None;
        }

        let mut candidates = self
            .enabled_rules()
            .filter(|rule| {
                rule.uses_serial()
                    && SerialRules::is_stable(&rule.serial)
                    && SerialRules::normalize(&rule.serial).eq_ignore_ascii_case(&device.serial)
            })
            .take(2);

        let first = candidates.next()?;
        if candidates.next().is_some() {
            return None;
        }

        Some(first)
    }
}

/// 一块 USB 磁盘及其分区信息。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UsbDiskInfo {
    pub device_id: String,
    pub pnp_device_id: String,
    pub model: String,
    pub size_bytes: u64,
    pub identity: DeviceIdentity,
    pub partitions: Vec<UsbPartition>,
}

impl UsbDiskInfo {
    pub fn letters(&self) -> impl Iterator<Item = char> + '_ {
        self.partitions.iter().filter_map(|partition| partition.letter)
    }

    pub fn primary_partition(&self) -> Option<&UsbPartition> {
        self.partitions
            .iter()
            .find(|partition| partition.letter.is_some())
            .or_else(|| self.partitions.first())
    }

    pub fn is_assigned_to(&self, letter: char) -> bool {
        let upper = letter.to_ascii_uppercase();
        self.letters().any(|current| current.to_ascii_uppercase() == upper)
    }
}

/// EFI 系统分区 GPT 类型 GUID。
pub const EFI_SYSTEM_PARTITION_GUID: &str = "c12a7328-f81f-11d2-ba4b-00a0c93ec93b";

/// 磁盘上的一个分区。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UsbPartition {
    pub letter: Option<char>,
    pub volume_id: String,
    pub label: String,
    pub size_bytes: u64,
    pub file_system: String,
    /// GPT 分区类型 GUID（小写带连字符格式，与 .NET Guid.ToString() 一致）。
    pub gpt_type: String,
}

impl UsbPartition {
    pub fn is_efi(&self) -> bool {
        self.gpt_type.eq_ignore_ascii_case(EFI_SYSTEM_PARTITION_GUID)
    }

    pub fn is_unrecognized(&self) -> bool {
        self.file_system.trim().is_empty()
    }

    pub fn should_skip(&self) -> bool {
        self.is_efi() || self.is_unrecognized()
    }
}

/// 系统上一个已挂载的卷（内置硬盘 / U 盘 / 移动硬盘 / 网络盘 / 光驱等）。
/// 移植自 Wmi/AllVolumesEnumerator.cs 的 VolumeInfo，用于概览页。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VolumeInfo {
    /// 盘符，如 'C'。
    pub letter: char,
    /// Win32_LogicalDisk.DriveType：2 可移动、3 本地、4 网络、5 光驱。
    pub drive_type: i32,
    pub label: String,
    pub size_bytes: u64,
    pub free_bytes: u64,
    /// 占用卷所在磁盘是否为 USB 磁盘（U 盘 / 移动硬盘）。
    pub is_usb_disk: bool,
    pub disk_model: String,
    pub file_system: String,
}

/// 目标盘符当前占用者。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VolumeOccupant {
    pub letter: char,
    pub exists: bool,
    /// Win32_LogicalDisk.DriveType：2 可移动、3 本地、4 网络、5 光驱。
    pub drive_type: i32,
    pub volume_label: String,
    pub size_bytes: u64,
    /// 占用卷所在磁盘是否为 USB 磁盘。
    pub is_usb_disk: bool,
    pub disk_model: String,
    pub disk_pnp_device_id: String,
    pub identity: Option<DeviceIdentity>,
    pub description: String,
}

impl VolumeOccupant {
    pub fn free(letter: char) -> Self {
        Self {
            letter,
            exists: false,
            description: "空闲".to_string(),
            ..Default::default()
        }
    }

    pub fn drive_type_text(&self) -> &'static str {
        match self.drive_type {
            2 => "可移动磁盘",
            3 => "本地磁盘",
            4 => "网络驱动器",
            5 => "光驱",
            6 => "内存盘",
            _ => "未知卷",
        }
    }
}
