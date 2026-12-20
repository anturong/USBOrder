//! UsbAttachment 移植测试（对照 0.2.7 UsbAttachment.cs 的行为）。

use std::collections::HashMap;

use usbcore::attach::is_usb_attached;

fn lookup_from(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
    let map: HashMap<String, String> = pairs
        .iter()
        .map(|(child, parent)| (child.to_string(), parent.to_string()))
        .collect();
    move |id: &str| map.get(id).cloned()
}

#[test]
fn interface_type_usb_is_enough() {
    assert!(is_usb_attached("SOME\\OTHER\\ID", "USB", |_| None));
    assert!(is_usb_attached("SOME\\OTHER\\ID", " usb ", |_| None));
}

#[test]
fn usbstor_instance_id_is_usb_even_without_interface_type() {
    assert!(is_usb_attached(
        "USBSTOR\\DISK&VEN_SANDISK&PROD_CRUZER\\4C530001&0",
        "SCSI",
        |_| None
    ));
    // 大小写不敏感
    assert!(is_usb_attached("usbstor\\disk&ven_x\\123456", "", |_| None));
}

#[test]
fn empty_pnp_is_not_usb() {
    assert!(!is_usb_attached("", "", |_| None));
    assert!(!is_usb_attached("   ", "SCSI", |_| None));
}

#[test]
fn uas_scsi_bridge_walks_up_to_usb_ancestor() {
    let root = r"SCSI\DISK&VEN_JMICRON&PROD_GENERIC\6&A58FE88&0&000000";
    let pci = r"PCI\VEN_1022&DEV_43EE&SUBSYS_11421B21&REV_01\4&2B2D4A24&0&000A";
    let usb = r"USB\VID_152D&PID_0583\0123456789ABCDEF";
    let pnp = lookup_from(&[(root, pci), (pci, usb)]);

    assert!(is_usb_attached(root, "SCSI", pnp));
}

#[test]
fn usbstor_ancestor_also_counts() {
    let root = r"SCSI\DISK&VEN_X\1";
    let parent = r"USBSTOR\DISK&VEN_X&PROD_Y\0001";
    let pnp = lookup_from(&[(root, parent)]);

    assert!(is_usb_attached(root, "IDE", pnp));
}

#[test]
fn internal_disk_is_not_usb() {
    let root = r"SCSI\DISK&VEN_NVME&PROD_WDS100T3XHC-00SJ\5&358DDD7F&0&000000";
    let pci = r"PCI\VEN_144D&DEV_A808&SUBSYS_A801144D&REV_00\4&1A2B3C4D&0&00E0";
    let pnp = lookup_from(&[(root, pci)]);

    assert!(!is_usb_attached(root, "SCSI", pnp));
}

#[test]
fn missing_parent_stops_as_not_usb() {
    assert!(!is_usb_attached(r"SCSI\DISK&VEN_X\1", "SCSI", |_| None));
}

#[test]
fn depth_limit_is_twelve_lookups() {
    // 造一条链：n0 -> n1 -> ... -> n12（USB\VID_...）；USB 祖先在第 13 次查询才会看到。
    let mut pairs: Vec<(String, String)> = Vec::new();
    for i in 0..12 {
        pairs.push((format!(r"BUS{i}\DEV{i}"), format!(r"BUS{}\DEV{}", i + 1, i + 1)));
    }
    pairs.push((r"BUS12\DEV12".to_string(), r"USB\VID_0001&PID_0002\SN".to_string()));
    let map: HashMap<String, String> = pairs.into_iter().collect();

    // 从 n0 出发：depth=0..11 共 12 次查询，第 12 次查到的是 BUS12\DEV12（还不是 USB），循环结束 → false
    assert!(!is_usb_attached(r"BUS0\DEV0", "SCSI", |id| map.get(id).cloned()));

    // 从 n1 出发：第 11 次查询就拿到了 USB 祖先 → true
    assert!(is_usb_attached(r"BUS1\DEV1", "SCSI", |id| map.get(id).cloned()));
}
