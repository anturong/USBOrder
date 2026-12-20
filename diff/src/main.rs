//! 差分对比工具：读取 0.2.7 基线快照（m0/baseline/snapshots/*.json），
//! 用 Rust usbcore 重算配置加载/校验与「每块盘 × A–Z」决策矩阵，
//! 与 C# 0.2.7 的输出逐项比对。退出码 0 = 全部一致。

use std::collections::HashMap;
use std::process::ExitCode;

use serde_json::Value;
use usbcore::{
    AppConfig, AssignmentEngine, ConfigStore, ConfigValidator, DeviceIdentity, DriveRule,
    LetterAssignResult, LetterAssigner, UsbDiskInfo, UsbPartition, VolumeInspector,
    VolumeOccupant,
};

struct SnapshotInspector {
    occupants: HashMap<char, VolumeOccupant>,
}

impl VolumeInspector for SnapshotInspector {
    fn inspect(&self, letter: char) -> VolumeOccupant {
        self.occupants
            .get(&letter.to_ascii_uppercase())
            .cloned()
            .unwrap_or_else(|| VolumeOccupant::free(letter.to_ascii_uppercase()))
    }
}

#[derive(Default)]
struct RecordingAssigner {
    volume_id: Option<String>,
    target_letter: Option<char>,
}

impl LetterAssigner for RecordingAssigner {
    fn assign(&mut self, target_letter: char, _current_letter: Option<char>) -> LetterAssignResult {
        self.target_letter = Some(target_letter);
        LetterAssignResult::ok("dry-run")
    }

    fn assign_volume(&mut self, volume_id: &str, target_letter: char) -> LetterAssignResult {
        self.volume_id = Some(volume_id.to_string());
        self.target_letter = Some(target_letter);
        LetterAssignResult::ok("dry-run")
    }

    fn remove_volume(&mut self, volume_id: &str) -> LetterAssignResult {
        self.volume_id = Some(volume_id.to_string());
        LetterAssignResult::ok("dry-run")
    }
}

fn s<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or("")
}

fn b(value: &Value, key: &str) -> bool {
    value.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn u(value: &Value, key: &str) -> u64 {
    value.get(key).and_then(Value::as_u64).unwrap_or(0)
}

fn i(value: &Value, key: &str) -> i64 {
    value.get(key).and_then(Value::as_i64).unwrap_or(0)
}

fn identity_from_json(value: &Value) -> Option<DeviceIdentity> {
    if !value.is_object() {
        return None;
    }

    Some(DeviceIdentity {
        vid: s(value, "Vid").to_string(),
        pid: s(value, "Pid").to_string(),
        serial: s(value, "Serial").to_string(),
        vendor: s(value, "Vendor").to_string(),
        product: s(value, "Product").to_string(),
    })
}

fn build_inspector(snapshot: &Value) -> SnapshotInspector {
    let mut occupants = HashMap::new();

    if let Some(letters) = snapshot.get("Letters").and_then(Value::as_array) {
        for letter in letters {
            if !b(letter, "Exists") {
                continue;
            }

            let ch = s(letter, "Letter").chars().next().unwrap_or('\0');
            if ch == '\0' {
                continue;
            }

            occupants.insert(
                ch,
                VolumeOccupant {
                    letter: ch,
                    exists: true,
                    drive_type: i(letter, "DriveType") as i32,
                    volume_label: s(letter, "VolumeLabel").to_string(),
                    size_bytes: u(letter, "SizeBytes"),
                    is_usb_disk: b(letter, "IsUsbDisk"),
                    disk_model: s(letter, "DiskModel").to_string(),
                    disk_pnp_device_id: s(letter, "DiskPnpDeviceId").to_string(),
                    identity: letter.get("Identity").and_then(identity_from_json),
                    description: s(letter, "Description").to_string(),
                },
            );
        }
    }

    SnapshotInspector { occupants }
}

fn build_disks(snapshot: &Value) -> Vec<UsbDiskInfo> {
    let mut disks = Vec::new();

    if let Some(items) = snapshot.get("UsbDisks").and_then(Value::as_array) {
        for item in items {
            let identity = item
                .get("Identity")
                .and_then(identity_from_json)
                .unwrap_or_default();

            let mut partitions = Vec::new();
            if let Some(parts) = item.get("Partitions").and_then(Value::as_array) {
                for part in parts {
                    let letter_str = s(part, "Letter");
                    partitions.push(UsbPartition {
                        letter: letter_str.chars().next(),
                        volume_id: s(part, "VolumeId").to_string(),
                        label: s(part, "Label").to_string(),
                        size_bytes: u(part, "SizeBytes"),
                        file_system: s(part, "FileSystem").to_string(),
                        gpt_type: s(part, "GptType").to_string(),
                    });
                }
            }

            disks.push(UsbDiskInfo {
                device_id: s(item, "DeviceId").to_string(),
                pnp_device_id: s(item, "PnpDeviceId").to_string(),
                model: s(item, "Model").to_string(),
                size_bytes: u(item, "SizeBytes"),
                identity,
                partitions,
            });
        }
    }

    disks
}

fn check_config(snapshot: &Value, mismatches: &mut Vec<String>) -> Option<AppConfig> {
    let Some(config) = snapshot.get("Config") else {
        return None;
    };

    let raw = s(config, "RawJson");
    let temp_path = std::env::temp_dir().join(format!(
        "usbcore-diff-{}.json",
        std::process::id()
    ));
    let _ = std::fs::write(&temp_path, raw);

    let store = ConfigStore::with_path(&temp_path);
    let loaded = match store.load() {
        Ok(loaded) => loaded,
        Err(error) => {
            mismatches.push(format!("config: Rust 加载失败: {error}"));
            return None;
        }
    };
    let _ = std::fs::remove_file(&temp_path);

    // 与 C# 的 Model（PascalCase）逐字段比对。
    if let Some(model) = config.get("Model").filter(|m| m.is_object()) {
        if i(model, "Version") as i32 != loaded.version {
            mismatches.push(format!(
                "config.version: C#={} Rust={}",
                i(model, "Version"),
                loaded.version
            ));
        }
        if b(model, "HideEfiPartitions") != loaded.hide_efi_partitions {
            mismatches.push("config.hideEfiPartitions 不一致".to_string());
        }
        if b(model, "HideUnrecognizedPartitions") != loaded.hide_unrecognized_partitions {
            mismatches.push("config.hideUnrecognizedPartitions 不一致".to_string());
        }

        let csharp_rules = model
            .get("Rules")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);

        if csharp_rules.len() != loaded.rules.len() {
            mismatches.push(format!(
                "config.rules 数量: C#={} Rust={}",
                csharp_rules.len(),
                loaded.rules.len()
            ));
        } else {
            for (index, (c_rule, r_rule)) in
                csharp_rules.iter().zip(loaded.rules.iter()).enumerate()
            {
                let c_target = s(c_rule, "TargetLetter");
                let r_target = r_rule.target_letter.to_string();
                let pairs = [
                    ("Id", s(c_rule, "Id"), r_rule.id.as_str()),
                    ("Name", s(c_rule, "Name"), r_rule.name.as_str()),
                    ("Vid", s(c_rule, "Vid"), r_rule.vid.as_str()),
                    ("Pid", s(c_rule, "Pid"), r_rule.pid.as_str()),
                    ("Serial", s(c_rule, "Serial"), r_rule.serial.as_str()),
                    ("TargetLetter", c_target, r_target.as_str()),
                    (
                        "Enabled",
                        if b(c_rule, "Enabled") { "true" } else { "false" },
                        if r_rule.enabled { "true" } else { "false" },
                    ),
                ];
                for (field, c_value, r_value) in pairs {
                    if c_value != r_value {
                        mismatches.push(format!(
                            "config.rules[{index}].{field}: C#={c_value:?} Rust={r_value:?}"
                        ));
                    }
                }
            }
        }
    }

    // 校验结果比对。
    let csharp_issues = config
        .get("Issues")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let rust_issues = ConfigValidator::validate(&loaded);

    if csharp_issues.len() != rust_issues.len() {
        mismatches.push(format!(
            "config.issues 数量: C#={} Rust={}",
            csharp_issues.len(),
            rust_issues.len()
        ));
    } else {
        for (index, (c_issue, r_issue)) in csharp_issues.iter().zip(rust_issues.iter()).enumerate() {
            if s(c_issue, "Severity") != r_issue.severity.as_str() {
                mismatches.push(format!(
                    "config.issues[{index}].Severity: C#={:?} Rust={:?}",
                    s(c_issue, "Severity"),
                    r_issue.severity.as_str()
                ));
            }
            if s(c_issue, "Message") != r_issue.message {
                mismatches.push(format!(
                    "config.issues[{index}].Message: C#={:?} Rust={:?}",
                    s(c_issue, "Message"),
                    r_issue.message
                ));
            }
            let c_rule_id = c_issue.get("RuleId").and_then(Value::as_str);
            if c_rule_id != r_issue.rule_id.as_deref() {
                mismatches.push(format!(
                    "config.issues[{index}].RuleId: C#={c_rule_id:?} Rust={:?}",
                    r_issue.rule_id
                ));
            }
        }
    }

    let c_has_errors = b(config, "HasErrors");
    if c_has_errors != ConfigValidator::has_errors(&rust_issues) {
        mismatches.push(format!(
            "config.hasErrors: C#={c_has_errors} Rust={}",
            ConfigValidator::has_errors(&rust_issues)
        ));
    }

    Some(loaded)
}

fn check_site_decisions(
    snapshot: &Value,
    config: &AppConfig,
    mismatches: &mut Vec<String>,
    checked: &mut usize,
) {
    let inspector = build_inspector(snapshot);
    let disks = build_disks(snapshot);
    let engine = AssignmentEngine::new(&inspector);

    let entries = snapshot
        .get("SiteDecisions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    for c in &entries {
        let device_id = s(c, "DeviceId");
        let Some(disk) = disks.iter().find(|d| d.device_id == device_id) else {
            mismatches.push(format!("siteDecision: 找不到磁盘 {device_id}"));
            continue;
        };

        let decision = engine.decide(disk, config);
        let mut assigner = RecordingAssigner::default();
        let apply = engine.apply(&decision, &mut assigner);
        *checked += 1;

        let label = format!("site {device_id}:");
        let expect = |field: &str, csharp: String, rust: String, out: &mut Vec<String>| {
            if csharp != rust {
                out.push(format!("{label} {field}: C#={csharp:?} Rust={rust:?}"));
            }
        };

        expect("Action", s(c, "Action").to_string(), format!("{:?}", decision.action), mismatches);
        expect(
            "TargetLetter",
            s(c, "TargetLetter").to_string(),
            decision.target_letter.map(|ch| ch.to_string()).unwrap_or_default(),
            mismatches,
        );
        expect("Message", s(c, "Message").to_string(), decision.message.clone(), mismatches);
        expect("NotifyUser", b(c, "NotifyUser").to_string(), decision.notify_user().to_string(), mismatches);
        expect("ShouldAssign", b(c, "ShouldAssign").to_string(), decision.should_assign().to_string(), mismatches);
        expect("ApplySuccess", b(c, "ApplySuccess").to_string(), apply.success.to_string(), mismatches);
        expect("ApplyMessage", s(c, "ApplyMessage").to_string(), apply.message.clone(), mismatches);
        expect(
            "AppliedVolumeId",
            s(c, "AppliedVolumeId").to_string(),
            assigner.volume_id.clone().unwrap_or_default(),
            mismatches,
        );
        expect(
            "AppliedLetter",
            s(c, "AppliedLetter").to_string(),
            assigner.target_letter.map(|ch| ch.to_string()).unwrap_or_default(),
            mismatches,
        );
    }
}

fn check_decisions(snapshot: &Value, mismatches: &mut Vec<String>, checked: &mut usize) {
    let inspector = build_inspector(snapshot);
    let disks = build_disks(snapshot);
    let engine = AssignmentEngine::new(&inspector);

    let matrices = snapshot
        .get("DecisionMatrix")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();

    for matrix in &matrices {
        let device_id = s(matrix, "DeviceId");
        let Some(disk) = disks.iter().find(|d| d.device_id == device_id) else {
            mismatches.push(format!("decision: 找不到磁盘 {device_id} 的 UsbDisks 数据"));
            continue;
        };

        let decisions = matrix
            .get("Decisions")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();

        for c in &decisions {
            let target_char = s(c, "TargetLetter").chars().next().unwrap_or('?');
            let rule = DriveRule {
                name: "oracle".to_string(),
                vid: disk.identity.vid.clone(),
                pid: disk.identity.pid.clone(),
                serial: disk.identity.serial.clone(),
                target_letter: target_char,
                enabled: true,
                ..Default::default()
            };
            let config = AppConfig {
                rules: vec![rule],
                ..Default::default()
            };

            let decision = engine.decide(disk, &config);
            let mut assigner = RecordingAssigner::default();
            let apply = engine.apply(&decision, &mut assigner);
            *checked += 1;

            let label = format!("{device_id} -> {target_char}:");
            let mut expect = |field: &str, csharp: String, rust: String| {
                if csharp != rust {
                    mismatches.push(format!("{label} {field}: C#={csharp:?} Rust={rust:?}"));
                }
            };

            expect("Action", s(c, "Action").to_string(), format!("{:?}", decision.action));
            expect(
                "DecisionTargetLetter",
                s(c, "DecisionTargetLetter").to_string(),
                decision
                    .target_letter
                    .map(|ch| ch.to_string())
                    .unwrap_or_default(),
            );
            expect("Message", s(c, "Message").to_string(), decision.message.clone());
            expect(
                "NotifyUser",
                b(c, "NotifyUser").to_string(),
                decision.notify_user().to_string(),
            );
            expect(
                "ShouldAssign",
                b(c, "ShouldAssign").to_string(),
                decision.should_assign().to_string(),
            );
            expect(
                "OccupantDescription",
                s(c, "OccupantDescription").to_string(),
                decision
                    .occupant
                    .as_ref()
                    .map(|o| o.description.clone())
                    .unwrap_or_default(),
            );
            expect(
                "OccupantExists",
                b(c, "OccupantExists").to_string(),
                decision
                    .occupant
                    .as_ref()
                    .map(|o| o.exists)
                    .unwrap_or(false)
                    .to_string(),
            );
            expect(
                "OccupantIsUsbDisk",
                b(c, "OccupantIsUsbDisk").to_string(),
                decision
                    .occupant
                    .as_ref()
                    .map(|o| o.is_usb_disk)
                    .unwrap_or(false)
                    .to_string(),
            );
            expect(
                "OccupantDriveType",
                i(c, "OccupantDriveType").to_string(),
                decision
                    .occupant
                    .as_ref()
                    .map(|o| o.drive_type)
                    .unwrap_or(0)
                    .to_string(),
            );
            expect(
                "OccupantIdentity",
                s(c, "OccupantIdentity").to_string(),
                decision
                    .occupant
                    .as_ref()
                    .and_then(|o| o.identity.as_ref())
                    .map(|id| id.to_string())
                    .unwrap_or_default(),
            );
            expect(
                "ApplySuccess",
                b(c, "ApplySuccess").to_string(),
                apply.success.to_string(),
            );
            expect("ApplyMessage", s(c, "ApplyMessage").to_string(), apply.message.clone());
            expect(
                "AppliedVolumeId",
                s(c, "AppliedVolumeId").to_string(),
                assigner.volume_id.clone().unwrap_or_default(),
            );
            expect(
                "AppliedLetter",
                s(c, "AppliedLetter").to_string(),
                assigner
                    .target_letter
                    .map(|ch| ch.to_string())
                    .unwrap_or_default(),
            );
        }
    }
}

fn main() -> ExitCode {
    let Some(path) = std::env::args().nth(1) else {
        eprintln!("用法: usbcore-diff <snapshot.json>");
        return ExitCode::from(2);
    };

    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) => {
            eprintln!("读取快照失败: {error}");
            return ExitCode::from(2);
        }
    };
    let snapshot: Value = match serde_json::from_str(&text) {
        Ok(value) => value,
        Err(error) => {
            eprintln!("快照不是合法 JSON: {error}");
            return ExitCode::from(2);
        }
    };

    let mut mismatches = Vec::new();
    let mut checked = 0usize;

    let loaded_config = check_config(&snapshot, &mut mismatches);
    check_decisions(&snapshot, &mut mismatches, &mut checked);
    if let Some(loaded_config) = &loaded_config {
        check_site_decisions(&snapshot, loaded_config, &mut mismatches, &mut checked);
    }

    println!("快照: {path}");
    println!("决策矩阵已比对: {checked} 项");
    if mismatches.is_empty() {
        println!("DIFF OK：Rust usbcore 与 0.2.7 C# Core 输出完全一致");
        ExitCode::SUCCESS
    } else {
        println!("DIFF FAILED：{} 处不一致", mismatches.len());
        for item in mismatches.iter().take(60) {
            println!("  - {item}");
        }
        ExitCode::from(1)
    }
}
