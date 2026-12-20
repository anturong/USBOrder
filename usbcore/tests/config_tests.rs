//! 移植自 tests/UsbConfig.Core.Tests/ConfigTests.cs。

use usbcore::{AppConfig, ConfigStore, ConfigValidator, DeviceIdentity, DriveRule, SerialRules, ValidationSeverity};

struct TempStore {
    dir: std::path::PathBuf,
    store: ConfigStore,
}

impl TempStore {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("usbcfg-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = ConfigStore::with_path(dir.join("config.json"));
        Self { dir, store }
    }
}

impl Drop for TempStore {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn save_and_load_round_trips() {
    let temp = TempStore::new();
    let mut config = AppConfig::default();
    config.rules.push(DriveRule {
        name: "产线 U 盘".into(),
        vid: "0951".into(),
        pid: "1666".into(),
        serial: "4C530001234567890123&0".into(),
        target_letter: 'F',
        ..Default::default()
    });

    temp.store.save(&config).unwrap();
    let loaded = temp.store.load().unwrap();

    assert_eq!(1, loaded.rules.len());
    let rule = &loaded.rules[0];
    assert_eq!("0951", rule.vid);
    assert_eq!("1666", rule.pid);
    assert_eq!("4C530001234567890123", rule.serial); // &0 被规范化掉
    assert_eq!('F', rule.target_letter);
    assert!(rule.enabled);
}

#[test]
fn save_writes_only_persisted_properties() {
    let temp = TempStore::new();
    let mut config = AppConfig::default();
    config.rules.push(DriveRule {
        vid: "0951".into(),
        pid: "1666".into(),
        serial: "SN1".into(),
        ..Default::default()
    });

    temp.store.save(&config).unwrap();

    let json = std::fs::read_to_string(temp.store.file_path()).unwrap();
    assert!(!json.to_lowercase().contains("enabledrules"));
    assert!(json.contains("\"rules\""));
}

#[test]
fn load_missing_file_returns_empty_config() {
    let temp = TempStore::new();

    let config = temp.store.load().unwrap();

    assert!(config.rules.is_empty());
}

#[test]
fn load_invalid_json_throws_config_exception() {
    let temp = TempStore::new();
    std::fs::write(temp.store.file_path(), "{ not json ").unwrap();

    let err = temp.store.load().unwrap_err();
    assert!(err.message.contains("JSON"), "message={}", err.message);
}

#[test]
fn load_accepts_comments_and_trailing_commas() {
    let temp = TempStore::new();
    let json = r#"{
        // 注释
        "version": 1,
        "rules": [
            { "name": "U", "vid": "0951", "pid": "1666", "serial": "sn1&0", "targetLetter": "f", },
        ],
        "hideEfiPartitions": false,
    }"#;
    std::fs::write(temp.store.file_path(), json).unwrap();

    let config = temp.store.load().unwrap();

    assert_eq!(1, config.rules.len());
    assert_eq!("0951", config.rules[0].vid);
    assert_eq!("sn1", config.rules[0].serial); // 序列号只去空白和 &0，不改大小写
    assert_eq!('F', config.rules[0].target_letter);
    assert!(!config.hide_efi_partitions);
    assert!(config.hide_unrecognized_partitions);
}

#[test]
fn save_then_load_preserves_site_config_shape() {
    let temp = TempStore::new();
    let json = r#"{
  "version": 1,
  "rules": [
    {
      "id": "8b8bfcef-2e69-43d3-ad01-5d757a66742d",
      "name": "External USB3.0 DISK00 USB Device",
      "vid": "152D",
      "pid": "0567",
      "serial": "20170331000DA",
      "targetLetter": "O",
      "enabled": true
    }
  ],
  "hideEfiPartitions": true,
  "hideUnrecognizedPartitions": true
}"#;
    std::fs::write(temp.store.file_path(), json).unwrap();

    let config = temp.store.load().unwrap();
    assert_eq!(1, config.rules.len());
    assert_eq!("8b8bfcef-2e69-43d3-ad01-5d757a66742d", config.rules[0].id);
    assert_eq!('O', config.rules[0].target_letter);

    temp.store.save(&config).unwrap();
    let reloaded = temp.store.load().unwrap();
    assert_eq!(config, reloaded);
}

fn rule(vid: &str, pid: &str, serial: &str, letter: char) -> DriveRule {
    DriveRule {
        name: "U".into(),
        vid: vid.into(),
        pid: pid.into(),
        serial: serial.into(),
        target_letter: letter,
        ..Default::default()
    }
}

fn config_with(rules: Vec<DriveRule>) -> AppConfig {
    AppConfig {
        rules,
        ..Default::default()
    }
}

#[test]
fn valid_rule_has_no_errors() {
    let issues = ConfigValidator::validate(&config_with(vec![rule("0951", "1666", "SN1", 'F')]));

    assert!(!issues.iter().any(|i| i.severity == ValidationSeverity::Error));
}

#[test]
fn bad_vid_or_pid_is_error() {
    for (vid, pid) in [("95", "1666"), ("0951", "XYZ")] {
        let issues = ConfigValidator::validate(&config_with(vec![rule(vid, pid, "SN1", 'F')]));
        assert!(
            issues.iter().any(|i| i.severity == ValidationSeverity::Error),
            "vid={vid} pid={pid}"
        );
    }
}

#[test]
fn reserved_letter_is_error() {
    for letter in ['A', 'B', 'C'] {
        let issues = ConfigValidator::validate(&config_with(vec![rule("0951", "1666", "SN1", letter)]));
        assert!(
            issues
                .iter()
                .any(|i| i.severity == ValidationSeverity::Error && i.message.contains("盘符")),
            "letter={letter}"
        );
    }
}

#[test]
fn missing_serial_is_warning_with_precision_hint() {
    let issues = ConfigValidator::validate(&config_with(vec![rule("0951", "1666", "", 'F')]));

    let warnings: Vec<_> = issues
        .iter()
        .filter(|i| i.severity == ValidationSeverity::Warning)
        .collect();
    assert_eq!(1, warnings.len());
    assert!(warnings[0].message.contains("VID/PID"));
}

#[test]
fn same_target_letter_is_competition_warning() {
    let issues = ConfigValidator::validate(&config_with(vec![
        rule("0951", "1666", "SN1", 'F'),
        rule("0951", "1666", "SN2", 'F'),
    ]));

    assert!(issues
        .iter()
        .any(|i| i.severity == ValidationSeverity::Warning && i.message.contains("先到先得")));
    assert!(!issues.iter().any(|i| i.severity == ValidationSeverity::Error));
}

#[test]
fn duplicate_fingerprint_is_error() {
    let issues = ConfigValidator::validate(&config_with(vec![
        rule("0951", "1666", "SN1", 'F'),
        rule("0951", "1666", "SN1", 'G'),
    ]));

    assert!(issues
        .iter()
        .any(|i| i.severity == ValidationSeverity::Error && i.message.contains("同一设备指纹")));
}

fn device(vid: &str, pid: &str, serial: &str) -> DeviceIdentity {
    DeviceIdentity {
        vid: vid.into(),
        pid: pid.into(),
        serial: serial.into(),
        ..Default::default()
    }
}

#[test]
fn exact_fingerprint_still_wins() {
    let target = DriveRule {
        vid: "2109".into(),
        pid: "0715".into(),
        serial: "000000136623".into(),
        target_letter: 'D',
        ..Default::default()
    };
    let other = DriveRule {
        vid: "152D".into(),
        pid: "0583".into(),
        serial: "A1B2C3D4E5".into(),
        target_letter: 'M',
        ..Default::default()
    };
    let config = config_with(vec![target.clone(), other]);

    let matched = config.find_match(&device("2109", "0715", "000000136623"));
    assert_eq!(Some(&target), matched);
}

#[test]
fn vid_pid_drift_falls_back_to_stable_serial() {
    // 同一块 UAS 硬盘盒换到另一个 USB 控制器后，父设备树上取到的 VID/PID 变了，
    // 但 SCSI INQUIRY 上报的序列号与端口无关 —— 仍应命中 D: 规则。
    let target = DriveRule {
        vid: "2109".into(),
        pid: "0715".into(),
        serial: "000000136623".into(),
        target_letter: 'D',
        ..Default::default()
    };
    let config = config_with(vec![target.clone()]);

    assert_eq!(
        Some(&target),
        config.find_match(&device("8086", "464E", "000000136623"))
    );
}

#[test]
fn placeholder_serial_does_not_fallback() {
    // 桥接芯片固件默认的占位串不是唯一身份，不能靠它跨端口认设备。
    let config = config_with(vec![DriveRule {
        vid: "152D".into(),
        pid: "0583".into(),
        serial: "0123456789ABCDEF".into(),
        target_letter: 'M',
        ..Default::default()
    }]);

    assert!(config.find_match(&device("2109", "0715", "0123456789ABCDEF")).is_none());
    assert!(config.find_match(&device("2109", "0715", "0000000000000000")).is_none());
}

#[test]
fn ambiguous_stable_serial_does_not_fallback() {
    let a = DriveRule {
        vid: "1111".into(),
        pid: "1111".into(),
        serial: "SN-STABLE-1".into(),
        target_letter: 'D',
        ..Default::default()
    };
    let b = DriveRule {
        vid: "2222".into(),
        pid: "2222".into(),
        serial: "SN-STABLE-1".into(),
        target_letter: 'M',
        ..Default::default()
    };
    let config = config_with(vec![a, b]);

    assert!(config.find_match(&device("3333", "3333", "SN-STABLE-1")).is_none());
}

#[test]
fn stable_serial_rejects_placeholders() {
    let cases = [
        ("000000136623", true),
        ("4E078AD056C9", true),
        ("000000000000", false),
        ("0123456789ABCDEF", false),
        ("6&29B12556", false),
        ("ABC", false),
        ("", false),
    ];

    for (raw, expected) in cases {
        assert_eq!(expected, SerialRules::is_stable(raw), "raw={raw:?}");
    }
}
