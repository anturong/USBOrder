//! 判断磁盘是否通过 USB 挂接。移植自 UsbAttachment.cs。
//!
//! 不能只看 InterfaceType：UASP/SCSI 桥接芯片的移动硬盘会把自己报成 SCSI，
//! 必须沿 PnP 设备树向上找 `USB\` 祖先。

/// 级联 Hub / 前面板 / Thunderbolt 扩展坞会让磁盘到 USB\ 祖先的距离超过 6 层，
/// 深度不足时 UAS/SCSI 盘会被误判成非 USB 磁盘，整块盘从枚举结果里消失。
pub const MAX_PARENT_DEPTH: usize = 12;

/// 按 C# `UsbAttachment.IsUsbAttached` 的行为判定磁盘是否 USB 挂接。
///
/// - `interface_type` 为 `USB`（忽略大小写与首尾空白）→ 直接判真；
/// - PnP 实例名为空 → 假；
/// - PnP 以 `USBSTOR` 开头（忽略大小写）→ 真；
/// - 否则沿父设备向上最多走 [`MAX_PARENT_DEPTH`] 层，祖先以 `USB\` 或 `USBSTOR`
///   开头（忽略大小写）→ 真；中途父节点查不到或为空即判假。
pub fn is_usb_attached<F>(pnp_device_id: &str, interface_type: &str, parent_lookup: F) -> bool
where
    F: Fn(&str) -> Option<String>,
{
    if interface_type.trim().eq_ignore_ascii_case("USB") {
        return true;
    }

    if pnp_device_id.trim().is_empty() {
        return false;
    }

    if starts_with_ignore_case(pnp_device_id, "USBSTOR") {
        return true;
    }

    let mut current = pnp_device_id.to_string();

    for _ in 0..MAX_PARENT_DEPTH {
        let Some(parent) = parent_lookup(&current) else {
            return false;
        };

        if parent.trim().is_empty() {
            return false;
        }

        if starts_with_ignore_case(&parent, "USB\\")
            || starts_with_ignore_case(&parent, "USBSTOR")
        {
            return true;
        }

        current = parent;
    }

    false
}

fn starts_with_ignore_case(value: &str, prefix: &str) -> bool {
    value
        .get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}
