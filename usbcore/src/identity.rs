//! 设备指纹：VID/PID + 序列号，以及从 PnP 实例名解析它们的规则。
//! 移植自 DeviceIdentity.cs。

use std::fmt;

/// 设备指纹：VID/PID + 序列号。序列号可能为空或不可靠（杂牌盘常见全零），
/// 因此单独用 [`DeviceIdentity::has_usable_serial`] 暴露给编辑器做精度提示。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeviceIdentity {
    pub vid: String,
    pub pid: String,
    pub serial: String,
    /// 来自 USBSTOR 实例名 VEN_ 段的厂商串，仅用于显示。
    pub vendor: String,
    /// 来自 USBSTOR 实例名 PROD_ 段的产品串，仅用于显示。
    pub product: String,
}

impl DeviceIdentity {
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn has_vid_pid(&self) -> bool {
        self.vid.chars().count() == 4 && self.pid.chars().count() == 4
    }

    pub fn has_usable_serial(&self) -> bool {
        SerialRules::is_usable(&self.serial)
    }

    pub fn display_id(&self) -> String {
        if self.has_vid_pid() {
            format!("{}:{}", self.vid, self.pid)
        } else {
            "未知".to_string()
        }
    }
}

impl fmt::Display for DeviceIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "VID_{}&PID_{}", self.vid, self.pid)?;
        if self.has_usable_serial() {
            write!(f, " SN={}", self.serial)
        } else {
            write!(f, " SN=<无>")
        }
    }
}

/// 序列号规范化与可用性判定。
pub struct SerialRules;

impl SerialRules {
    /// 去掉首尾空白与 USBSTOR 实例名尾部的 `&0`（同一个盘在不同机器上可能带或不带）。
    pub fn normalize(raw: &str) -> String {
        if raw.trim().is_empty() {
            return String::new();
        }

        let mut value = raw.trim().to_string();
        if value.ends_with("&0") {
            value.truncate(value.len() - 2);
            value = value.trim().to_string();
        }

        value
    }

    /// 空串、纯零、Windows 生成的总线相对实例号（如 `6&29B12556`）、
    /// 以及明显是固件垃圾的值（如 `[`）都视为不可用。
    pub fn is_usable(raw: &str) -> bool {
        let value = Self::normalize(raw);
        if value.chars().count() < 4 {
            return false;
        }

        // 含 & 的是 PnP 实例名片段（6&29B12556），不是设备上报的序列号。
        if value.contains('&') {
            return false;
        }

        let mut has_alphanumeric = false;
        for ch in value.chars() {
            if ch.is_ascii_alphanumeric() {
                has_alphanumeric = true;
                continue;
            }

            if matches!(ch, ' ' | '-' | '_' | '.') {
                continue;
            }

            // 出现标点/括号等垃圾字符，判定为不可靠。
            return false;
        }

        has_alphanumeric
    }

    /// 判定序列号是否适合当作「跨 USB 端口」的稳定身份键。
    /// `is_usable` 只排除垃圾值；桥接芯片常见的全零、全 F、十六进制递增占位串
    /// 虽然可用，但同型号多块盘会重复，不能单独用来认定同一台设备。
    pub fn is_stable(raw: &str) -> bool {
        let value = Self::normalize(raw);
        if !Self::is_usable(&value) || value.chars().count() < 6 {
            return false;
        }

        // 全同字符（0000000000000000 / FFFFFFFF）不是唯一身份。
        if let Some(first) = value.chars().next() {
            if value.chars().all(|ch| ch == first) {
                return false;
            }
        }

        // 0123456789ABCDEF 这类固件默认递增串同样会重复。
        const HEX_RUN: &[u8] = b"0123456789ABCDEF";
        let upper = value.to_uppercase();
        let chars: Vec<char> = upper.chars().collect();
        if chars.len() >= 8 {
            let is_hex_run = chars
                .iter()
                .enumerate()
                .all(|(index, ch)| *ch == HEX_RUN[index % 16] as char);
            if is_hex_run {
                return false;
            }
        }

        true
    }
}

/// 从 PnP 设备实例名里解析 VID/PID、厂商与序列号。
pub struct PnpIdParser;

impl PnpIdParser {
    /// 解析 USBSTOR 实例名，例如：
    /// `USBSTOR\DISK&VEN_SANDISK&PROD_CRUZER&REV_1.00\4C530001234567890123&0`。
    pub fn from_storage_instance_id(instance_id: &str) -> (String, String, String) {
        if instance_id.trim().is_empty() {
            return (String::new(), String::new(), String::new());
        }

        let trimmed = instance_id.trim();
        let segments: Vec<&str> = trimmed.split('\\').collect();
        let serial = if segments.len() >= 2 {
            SerialRules::normalize(segments[segments.len() - 1])
        } else {
            String::new()
        };

        let mut vendor = String::new();
        let mut product = String::new();

        if segments.len() >= 2 {
            for token in segments[1].split('&') {
                if token
                    .get(..4)
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case("VEN_"))
                {
                    vendor = token[4..].to_string();
                } else if token
                    .get(..5)
                    .is_some_and(|prefix| prefix.eq_ignore_ascii_case("PROD_"))
                {
                    product = token[5..].to_string();
                }
            }
        }

        (vendor, product, serial)
    }

    /// 从 `USB\VID_0781&PID_5581\...` 这类实例名解析 VID/PID。
    pub fn try_parse_vid_pid(device_id: &str) -> Option<(String, String)> {
        if device_id.trim().is_empty() {
            return None;
        }

        // 对应 C# 正则 `VID_([0-9A-Fa-f]{4})&PID_([0-9A-Fa-f]{4})`（区分大小写）。
        let bytes = device_id.as_bytes();
        let mut i = 0usize;
        while i + 17 <= bytes.len() {
            if &bytes[i..i + 4] == b"VID_"
                && bytes[i + 4].is_ascii_hexdigit()
                && bytes[i + 5].is_ascii_hexdigit()
                && bytes[i + 6].is_ascii_hexdigit()
                && bytes[i + 7].is_ascii_hexdigit()
                && &bytes[i + 8..i + 13] == b"&PID_"
                && bytes[i + 13].is_ascii_hexdigit()
                && bytes[i + 14].is_ascii_hexdigit()
                && bytes[i + 15].is_ascii_hexdigit()
                && bytes[i + 16].is_ascii_hexdigit()
            {
                let vid = device_id[i + 4..i + 8].to_ascii_uppercase();
                let pid = device_id[i + 13..i + 17].to_ascii_uppercase();
                return Some((vid, pid));
            }

            i += 1;
        }

        None
    }

    /// 取实例名最后一段（通常是序列号）。
    pub fn tail(device_id: &str) -> String {
        if device_id.trim().is_empty() {
            return String::new();
        }

        let trimmed = device_id.trim();
        match trimmed.split('\\').last() {
            Some(last) => SerialRules::normalize(last),
            None => String::new(),
        }
    }
}

/// 把磁盘的 PnP 实例名解析成设备指纹。VID/PID 在父级 USB 设备节点上，
/// 因此通过调用方提供的父设备查询向上走设备树（最多 10 层）查找。
pub struct DeviceIdentityResolver;

impl DeviceIdentityResolver {
    // 换 USB 口（尤其经过级联 Hub / 不同控制器）后设备树层级会变深，
    // 4 层常常够不到 USB\VID_... 节点，导致指纹为空或取到中间 Hub 的 VID/PID。
    pub const MAX_PARENT_DEPTH: usize = 10;

    pub fn resolve<F>(pnp_device_id: &str, wmi_serial_number: &str, parent_lookup: F) -> DeviceIdentity
    where
        F: Fn(&str) -> Option<String>,
    {
        let (vendor, product, storage_serial) = PnpIdParser::from_storage_instance_id(pnp_device_id);

        let mut serial = SerialRules::normalize(wmi_serial_number);
        if !SerialRules::is_usable(&serial) {
            serial = storage_serial;
        }

        let mut vid = String::new();
        let mut pid = String::new();

        if let Some((parsed_vid, parsed_pid)) = PnpIdParser::try_parse_vid_pid(pnp_device_id) {
            vid = parsed_vid;
            pid = parsed_pid;
        } else {
            let mut current = pnp_device_id.to_string();
            for _ in 0..Self::MAX_PARENT_DEPTH {
                if current.trim().is_empty() {
                    break;
                }

                let parent = match parent_lookup(&current) {
                    Some(parent) if !parent.trim().is_empty() => parent,
                    _ => break,
                };

                if let Some((parsed_vid, parsed_pid)) = PnpIdParser::try_parse_vid_pid(&parent) {
                    vid = parsed_vid;
                    pid = parsed_pid;

                    if !SerialRules::is_usable(&serial) {
                        serial = PnpIdParser::tail(&parent);
                    }

                    break;
                }

                current = parent;
            }
        }

        DeviceIdentity {
            vid,
            pid,
            // 不可靠的序列号直接清空：宁可退化为 VID/PID 匹配，也不要让垃圾值参与精确匹配。
            serial: if SerialRules::is_usable(&serial) {
                serial
            } else {
                String::new()
            },
            vendor,
            product,
        }
    }
}
