//! 移植自 tests/UsbConfig.Core.Tests/AssignmentEngineTests.cs。

use std::cell::RefCell;

use usbcore::{
    AppConfig, AssignmentAction, AssignmentEngine, DeviceIdentity, DriveRule, LetterAssignResult,
    LetterAssigner, UsbDiskInfo, UsbPartition, VolumeInspector, VolumeOccupant,
};

#[derive(Default)]
struct FakeInspector {
    occupant: Option<VolumeOccupant>,
}

impl FakeInspector {
    fn free() -> Self {
        Self {
            occupant: Some(VolumeOccupant::free('F')),
        }
    }

    fn with(occupant: VolumeOccupant) -> Self {
        Self {
            occupant: Some(occupant),
        }
    }
}

impl VolumeInspector for FakeInspector {
    fn inspect(&self, _letter: char) -> VolumeOccupant {
        self.occupant.clone().unwrap_or_default()
    }
}

#[derive(Default)]
struct FakeAssigner {
    target: RefCell<Option<char>>,
    current: RefCell<Option<char>>,
    volume_id: RefCell<Option<String>>,
    result: RefCell<LetterAssignResult>,
}

impl FakeAssigner {
    fn ok() -> Self {
        let fake = Self::default();
        *fake.result.borrow_mut() = LetterAssignResult::ok("ok");
        fake
    }
}

impl LetterAssigner for FakeAssigner {
    fn assign(&mut self, target_letter: char, current_letter: Option<char>) -> LetterAssignResult {
        *self.target.borrow_mut() = Some(target_letter);
        *self.current.borrow_mut() = current_letter;
        self.result.borrow().clone()
    }

    fn assign_volume(&mut self, volume_id: &str, target_letter: char) -> LetterAssignResult {
        *self.target.borrow_mut() = Some(target_letter);
        *self.volume_id.borrow_mut() = Some(volume_id.to_string());
        self.result.borrow().clone()
    }

    fn remove_volume(&mut self, volume_id: &str) -> LetterAssignResult {
        *self.volume_id.borrow_mut() = Some(volume_id.to_string());
        self.result.borrow().clone()
    }
}

fn disk(letter: Option<char>, vid: &str, pid: &str, serial: &str) -> UsbDiskInfo {
    UsbDiskInfo {
        device_id: r"\\.\PHYSICALDRIVE2".into(),
        pnp_device_id: r"USBSTOR\DISK&VEN_KINGSTON&PROD_DATATRAVELER\SN1&0".into(),
        model: "Kingston DataTraveler".into(),
        size_bytes: 0,
        identity: DeviceIdentity {
            vid: vid.into(),
            pid: pid.into(),
            serial: serial.into(),
            ..Default::default()
        },
        partitions: match letter {
            None => Vec::new(),
            Some(letter) => vec![UsbPartition {
                letter: Some(letter),
                volume_id: r"\\?\Volume{11111111-2222-3333-4444-555555555555}\".into(),
                label: "U".into(),
                size_bytes: 16 * 1024 * 1024 * 1024,
                file_system: "FAT32".into(),
                gpt_type: String::new(),
            }],
        },
    }
}

fn default_disk(letter: Option<char>, serial: &str) -> UsbDiskInfo {
    disk(letter, "0951", "1666", serial)
}

fn rule(letter: char, serial: &str) -> DriveRule {
    DriveRule {
        name: "产线 U 盘".into(),
        vid: "0951".into(),
        pid: "1666".into(),
        serial: serial.into(),
        target_letter: letter,
        ..Default::default()
    }
}

fn config(rules: Vec<DriveRule>) -> AppConfig {
    AppConfig {
        rules,
        ..Default::default()
    }
}

#[test]
fn free_letter_assigns() {
    let inspector = FakeInspector::free();
    let engine = AssignmentEngine::new(&inspector);

    let decision = engine.decide(&default_disk(Some('G'), "SN1"), &config(vec![rule('F', "SN1")]));

    assert_eq!(AssignmentAction::Assign, decision.action);
    assert_eq!(Some('F'), decision.target_letter);
    assert!(decision.should_assign());
    assert!(!decision.notify_user());
}

#[test]
fn already_on_target_letter_skips() {
    let inspector = FakeInspector::default();
    let engine = AssignmentEngine::new(&inspector);

    let decision = engine.decide(&default_disk(Some('F'), "SN1"), &config(vec![rule('F', "SN1")]));

    assert_eq!(AssignmentAction::SkipAlreadyAssigned, decision.action);
    assert!(!decision.should_assign());
}

#[test]
fn no_matching_rule_skips_silently() {
    let inspector = FakeInspector::default();
    let engine = AssignmentEngine::new(&inspector);

    let decision = engine.decide(&default_disk(Some('G'), "OTHER"), &config(vec![rule('F', "SN1")]));

    assert_eq!(AssignmentAction::SkipNoRule, decision.action);
    assert!(!decision.notify_user());
}

#[test]
fn occupied_by_rule_device_refuses_as_competition_and_notifies() {
    let other = default_disk(Some('F'), "SN2");
    let inspector = FakeInspector::with(VolumeOccupant {
        letter: 'F',
        exists: true,
        is_usb_disk: true,
        drive_type: 2,
        identity: Some(other.identity.clone()),
        description: "F: U 盘 · Kingston".into(),
        ..Default::default()
    });

    let cfg = config(vec![rule('F', "SN1"), rule('F', "SN2")]);
    let engine = AssignmentEngine::new(&inspector);

    let decision = engine.decide(&default_disk(Some('G'), "SN1"), &cfg);

    assert_eq!(AssignmentAction::RefuseCompetition, decision.action);
    assert!(decision.notify_user());
    assert!(decision.message.contains("先到先得"), "message={}", decision.message);
}

#[test]
fn occupied_by_unrelated_volume_refuses_as_conflict_and_notifies() {
    let inspector = FakeInspector::with(VolumeOccupant {
        letter: 'F',
        exists: true,
        is_usb_disk: false,
        drive_type: 3,
        description: "F: 本地磁盘 · ST2000DM008".into(),
        ..Default::default()
    });

    let engine = AssignmentEngine::new(&inspector);

    let decision = engine.decide(&default_disk(Some('G'), "SN1"), &config(vec![rule('F', "SN1")]));

    assert_eq!(AssignmentAction::RefuseConflict, decision.action);
    assert!(decision.notify_user());
    assert!(decision.message.contains("拒绝分配"), "message={}", decision.message);
}

#[test]
fn invalid_target_letter_refuses() {
    let inspector = FakeInspector::default();
    let engine = AssignmentEngine::new(&inspector);

    let decision = engine.decide(&default_disk(Some('G'), "SN1"), &config(vec![rule('C', "SN1")]));

    assert_eq!(AssignmentAction::RefuseInvalidLetter, decision.action);
    assert!(!decision.should_assign());
}

#[test]
fn apply_moves_volume_by_volume_id() {
    let inspector = FakeInspector::default();
    let mut assigner = FakeAssigner::ok();
    let engine = AssignmentEngine::new(&inspector);
    let disk = default_disk(Some('G'), "SN1");

    let decision = engine.decide(&disk, &config(vec![rule('F', "SN1")]));
    let result = engine.apply(&decision, &mut assigner);

    assert!(result.success);
    assert_eq!(Some('F'), *assigner.target.borrow());
    assert_eq!(
        Some(disk.partitions[0].volume_id.clone()),
        *assigner.volume_id.borrow()
    );
}

#[test]
fn apply_on_refusal_does_nothing() {
    let inspector = FakeInspector::default();
    let mut assigner = FakeAssigner::ok();
    let engine = AssignmentEngine::new(&inspector);
    let decision = engine.decide(&default_disk(Some('G'), "NOPE"), &config(vec![rule('F', "SN1")]));

    let result = engine.apply(&decision, &mut assigner);

    assert!(!result.success);
    assert_eq!(None, *assigner.target.borrow());
}

#[test]
fn apply_skips_efi_and_unrecognized_partitions_when_enabled() {
    let inspector = FakeInspector::free();
    let engine = AssignmentEngine::new(&inspector);

    let disk = UsbDiskInfo {
        device_id: r"\\.\PHYSICALDRIVE3".into(),
        pnp_device_id: r"SCSI\DISK&VEN_JMICRON&PROD_GENERIC\6&A58FE88&0&000000".into(),
        model: "JMicron Generic".into(),
        size_bytes: 0,
        identity: DeviceIdentity {
            vid: "152D".into(),
            pid: "0583".into(),
            serial: "0123456789ABCDEF".into(),
            ..Default::default()
        },
        partitions: vec![
            UsbPartition {
                letter: None,
                volume_id: r"\\?\Volume{aaaaaaaa-0000-0000-0000-000000000001}\".into(),
                file_system: String::new(),
                gpt_type: "0fc63daf-8483-4772-8e79-3d69d8477de4".into(),
                ..Default::default()
            },
            UsbPartition {
                letter: Some('Z'),
                volume_id: r"\\?\Volume{aaaaaaaa-0000-0000-0000-000000000002}\".into(),
                label: "BATOCERA".into(),
                file_system: "FAT32".into(),
                gpt_type: "ebd0a0a2-b9e5-4433-87c0-68b6b72699c7".into(),
                ..Default::default()
            },
        ],
    };

    let cfg = config(vec![DriveRule {
        name: "盒".into(),
        vid: "152D".into(),
        pid: "0583".into(),
        serial: "0123456789ABCDEF".into(),
        target_letter: 'M',
        ..Default::default()
    }]);

    let decision = engine.decide(&disk, &cfg);
    // 序列号 0123456789ABCDEF 是占位串，精确匹配仍然命中（规则里写的就是它）。
    assert_eq!(AssignmentAction::Assign, decision.action, "message={}", decision.message);

    let mut assigner = FakeAssigner::ok();
    let result = engine.apply(&decision, &mut assigner);
    assert!(result.success);
    assert_eq!(
        Some(r"\\?\Volume{aaaaaaaa-0000-0000-0000-000000000002}\".to_string()),
        *assigner.volume_id.borrow()
    );
}
