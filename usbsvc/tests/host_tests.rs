//! ServiceHost 行为测试：日志文案对照 0.2.7 现场日志，覆盖分配/拒绝/跳过/补挂/节流。

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use usbcore::engine::{LetterAssignResult, LetterAssigner, VolumeInspector};
use usbcore::model::{AppConfig, DriveRule, UsbDiskInfo, UsbPartition, VolumeOccupant};
use usbcore::DeviceIdentity;
use usbsvc::host::{Host, ServiceEnv};
use usbsvc::log::{HostLog, SharedLog};
use usbsvc::notify::Notifier;

#[derive(Default)]
struct TestLog {
    lines: Mutex<Vec<String>>,
}

impl TestLog {
    fn lines(&self) -> Vec<String> {
        self.lines.lock().unwrap().clone()
    }
}

impl HostLog for TestLog {
    fn info(&self, message: &str) {
        self.lines.lock().unwrap().push(format!("INFO|{message}"));
    }

    fn warn(&self, message: &str) {
        self.lines.lock().unwrap().push(format!("WARN|{message}"));
    }

    fn error(&self, message: &str) {
        self.lines.lock().unwrap().push(format!("ERROR|{message}"));
    }
}

#[derive(Default)]
struct FakeEnv {
    disks: Vec<UsbDiskInfo>,
    occupants: HashMap<char, VolumeOccupant>,
    used: BTreeSet<char>,
    /// 设置后模拟生产环境：used 来自实时系统查询，能看到本轮刚分配的盘符。
    used_live: Option<Arc<Mutex<BTreeSet<char>>>>,
    describe: Vec<String>,
    fail_usb: bool,
}

impl VolumeInspector for FakeEnv {
    fn inspect(&self, letter: char) -> VolumeOccupant {
        self.occupants
            .get(&letter)
            .cloned()
            .unwrap_or_else(|| VolumeOccupant::free(letter))
    }
}

impl ServiceEnv for FakeEnv {
    fn describe_all_disks(&self) -> Result<Vec<String>, String> {
        Ok(self.describe.clone())
    }

    fn usb_disks(&self) -> Result<Vec<UsbDiskInfo>, String> {
        if self.fail_usb {
            return Err("模拟枚举失败".to_string());
        }
        Ok(self.disks.clone())
    }

    fn used_letters(&self) -> BTreeSet<char> {
        match &self.used_live {
            Some(live) => live.lock().unwrap().clone(),
            None => self.used.clone(),
        }
    }
}

#[derive(Default)]
struct RecordingAssigner {
    assigned: Vec<(String, char)>,
    removed: Vec<String>,
    results: VecDeque<LetterAssignResult>,
    /// 模拟真实改盘符后系统占用变化：分配成功后把目标盘符计入已用。
    live_used: Option<Arc<Mutex<BTreeSet<char>>>>,
}

impl RecordingAssigner {
    fn ok() -> Self {
        Self::default()
    }
}

impl LetterAssigner for RecordingAssigner {
    fn assign(&mut self, target_letter: char, current_letter: Option<char>) -> LetterAssignResult {
        LetterAssignResult::ok(format!("已改派 {current_letter:?} -> {target_letter}:"))
    }

    fn assign_volume(&mut self, volume_id: &str, target_letter: char) -> LetterAssignResult {
        self.assigned.push((volume_id.to_string(), target_letter));
        if let Some(live) = &self.live_used {
            live.lock().unwrap().insert(target_letter);
        }
        self.results.pop_front().unwrap_or_else(|| {
            // 对应 0.2.7 WMI 成功文案（见 assign.rs 移植）。
            LetterAssignResult::ok(if target_letter == 'Z' {
                "盘符已设为 Z:".to_string()
            } else {
                format!("盘符已设为 {target_letter}:")
            })
        })
    }

    fn remove_volume(&mut self, volume_id: &str) -> LetterAssignResult {
        self.removed.push(volume_id.to_string());
        self.results
            .pop_front()
            .unwrap_or_else(|| LetterAssignResult::ok("盘符已移除。"))
    }
}

#[derive(Default)]
struct RecordingNotifier {
    calls: Mutex<Vec<(String, String)>>,
}

impl Notifier for RecordingNotifier {
    fn notify(&self, title: &str, message: &str) {
        self.calls
            .lock()
            .unwrap()
            .push((title.to_string(), message.to_string()));
    }
}

fn identity(vid: &str, pid: &str, serial: &str) -> DeviceIdentity {
    DeviceIdentity {
        vid: vid.to_string(),
        pid: pid.to_string(),
        serial: serial.to_string(),
        ..Default::default()
    }
}

fn partition(letter: Option<char>, volume_id: &str, label: &str, fs: &str, gpt: &str) -> UsbPartition {
    UsbPartition {
        letter,
        volume_id: volume_id.to_string(),
        label: label.to_string(),
        size_bytes: 4 * 1024 * 1024 * 1024,
        file_system: fs.to_string(),
        gpt_type: gpt.to_string(),
    }
}

fn jmicron_disk() -> UsbDiskInfo {
    UsbDiskInfo {
        device_id: r"\\.\PHYSICALDRIVE3".to_string(),
        pnp_device_id: r"SCSI\DISK&VEN_JMICRON&PROD_GENERIC\6&A58FE88&0&000000".to_string(),
        model: "JMicron Generic SCSI Disk Device".to_string(),
        size_bytes: 1_000_204_886_016,
        identity: identity("152D", "0583", "0123456789ABCDEF"),
        partitions: vec![
            partition(
                Some('Z'),
                r"\\?\Volume{c7a699b9-cdc5-11f1-b0f2-005056c00008}\",
                "BATOCERA",
                "FAT32",
                "",
            ),
            partition(
                None,
                r"\\?\Volume{11111111-2222-3333-4444-555555555555}\",
                "",
                "",
                "",
            ),
        ],
    }
}

fn rule(vid: &str, pid: &str, serial: &str, target: char) -> DriveRule {
    DriveRule {
        id: "rule-1".to_string(),
        name: "测试规则".to_string(),
        vid: vid.to_string(),
        pid: pid.to_string(),
        serial: serial.to_string(),
        target_letter: target,
        enabled: true,
    }
}

struct Fixture {
    host: Host<FakeEnv, RecordingAssigner, RecordingNotifier>,
    log: Arc<TestLog>,
}

fn fixture(config: AppConfig, env: FakeEnv, assigner: RecordingAssigner) -> Fixture {
    let log = Arc::new(TestLog::default());
    let shared: SharedLog = log.clone();
    let host = Host::with_config(env, assigner, RecordingNotifier::default(), shared, config);
    Fixture { host, log }
}

/// 把环境与执行器的已用盘符集合联动起来，模拟生产里的实时查询。
fn fixture_live(
    config: AppConfig,
    mut env: FakeEnv,
    mut assigner: RecordingAssigner,
) -> Fixture {
    let live = Arc::new(Mutex::new(env.used.clone()));
    env.used_live = Some(live.clone());
    assigner.live_used = Some(live);
    fixture(config, env, assigner)
}

fn default_env() -> FakeEnv {
    FakeEnv {
        disks: vec![jmicron_disk()],
        used: "CDEFGZ".chars().collect(),
        ..Default::default()
    }
}

#[test]
fn unmatched_disk_warns_with_exact_0_2_7_log_line_and_throttles() {
    let mut f = fixture(AppConfig::create_default(), default_env(), RecordingAssigner::ok());

    f.host.process("定时巡检", false);
    f.host.process("定时巡检", false);
    f.host.process("插入事件(去抖)", true);

    assert_eq!(
        f.log.lines(),
        vec![
            "WARN|定时巡检：JMicron Generic SCSI Disk Device [152D:0583] Z: — 设备 152D:0583 未命中任何规则。 指纹=VID_152D&PID_0583 SN=0123456789ABCDEF SN稳定=False PNP=SCSI\\DISK&VEN_JMICRON&PROD_GENERIC\\6&A58FE88&0&000000".to_string()
        ]
    );
}

#[test]
fn verbose_snapshots_disks_and_reports_no_usb_disks() {
    let mut env = default_env();
    env.describe = vec!["快照A".to_string(), "快照B".to_string()];
    env.disks = Vec::new();
    let mut f = fixture(AppConfig::create_default(), env, RecordingAssigner::ok());

    f.host.process("启动扫描", true);

    assert_eq!(
        f.log.lines(),
        vec![
            "INFO|启动扫描：磁盘快照 快照A".to_string(),
            "INFO|启动扫描：磁盘快照 快照B".to_string(),
            "INFO|启动扫描：当前没有 USB 磁盘".to_string(),
        ]
    );
}

#[test]
fn enumeration_failure_is_logged_as_error() {
    let mut env = default_env();
    env.fail_usb = true;
    let mut f = fixture(AppConfig::create_default(), env, RecordingAssigner::ok());

    f.host.process("定时巡检", false);

    assert_eq!(
        f.log.lines(),
        vec!["ERROR|定时巡检：枚举 USB 磁盘失败：模拟枚举失败".to_string()]
    );
}

#[test]
fn assign_success_logs_decision_and_result() {
    let config = AppConfig {
        rules: vec![rule("152D", "0583", "0123456789ABCDEF", 'O')],
        ..Default::default()
    };
    let mut f = fixture(config, default_env(), RecordingAssigner::ok());

    f.host.process("插入事件(去抖)", true);

    let lines = f.log.lines();
    // 快照行（describe 为空）+ 分配成功行
    assert_eq!(lines.len(), 1, "lines={lines:?}");
    assert_eq!(
        lines[0],
        "INFO|插入事件(去抖)：JMicron Generic SCSI Disk Device [152D:0583] Z: — 分配 O: 给 152D:0583。 盘符已设为 O:"
    );
}

#[test]
fn assign_already_on_target_logs_info_only_when_verbose() {
    let config = AppConfig {
        rules: vec![rule("152D", "0583", "0123456789ABCDEF", 'Z')],
        ..Default::default()
    };
    let mut f = fixture(config, default_env(), RecordingAssigner::ok());

    f.host.process("定时巡检", false);
    assert!(f.log.lines().is_empty(), "非 verbose 不记录已就位");

    let mut f2 = {
        let log = Arc::new(TestLog::default());
        let shared: SharedLog = log.clone();
        let host = Host::with_config(
            default_env(),
            RecordingAssigner::ok(),
            RecordingNotifier::default(),
            shared,
            AppConfig {
                rules: vec![rule("152D", "0583", "0123456789ABCDEF", 'Z')],
                ..Default::default()
            },
        );
        Fixture { host, log }
    };
    f2.host.process("插入事件(去抖)", true);

    assert!(f2
        .log
        .lines()
        .iter()
        .any(|line| line.ends_with("— 设备已在 Z:，无需调整。")));
}

#[test]
fn conflict_assigns_temporary_letter_logs_error_and_notifies_once() {
    let config = AppConfig {
        rules: vec![rule("152D", "0583", "0123456789ABCDEF", 'O')],
        ..Default::default()
    };
    let mut env = default_env();
    // 盘没有任何盘符，目标 O: 被无关卷占用。
    env.disks[0].partitions[0].letter = None;
    env.used = "CDEFG".chars().collect();
    env.occupants.insert(
        'O',
        VolumeOccupant {
            letter: 'O',
            exists: true,
            drive_type: 3,
            volume_label: "备份盘".to_string(),
            size_bytes: 1,
            is_usb_disk: false,
            disk_model: "WDC WD40".to_string(),
            disk_pnp_device_id: String::new(),
            identity: None,
            description: "O: 本地磁盘 WDC WD40 · 卷标“备份盘”".to_string(),
        },
    );

    let mut f = fixture_live(config, env, RecordingAssigner::ok());

    // 第一轮：先给无盘符分区补挂 H:，随后发现目标 O: 被占，再给临时盘符挑 I:（H 已被占）。
    f.host.process("插入事件(去抖)", true);

    let message = "O: 被无关卷占用（O: 本地磁盘 WDC WD40 · 卷标“备份盘”），拒绝分配，请管理员调整配置或释放该盘符。\r\n本盘当前盘符：I:。";

    let vol = r"\\?\Volume{c7a699b9-cdc5-11f1-b0f2-005056c00008}\".to_string();
    assert_eq!(
        f.host.assigner().assigned,
        vec![(vol.clone(), 'H'), (vol, 'I')]
    );

    let lines = f.log.lines();
    assert_eq!(
        lines,
        vec![
            "INFO|插入事件(去抖)：JMicron Generic SCSI Disk Device [152D:0583] <无盘符> 已补挂分区 <无盘符> BATOCERA FAT32 4 GB 为 H:".to_string(),
            "INFO|插入事件(去抖)：JMicron Generic SCSI Disk Device [152D:0583] <无盘符> 未获得目标盘符，已临时挂载为 I:".to_string(),
            format!("ERROR|插入事件(去抖)：冲突 — {message}"),
        ]
    );

    let calls = f.host.notifier().calls.lock().unwrap().clone();
    assert_eq!(
        calls,
        vec![("USB 盘符分配".to_string(), message.to_string())]
    );

    // 第二轮巡检：盘已经挂在 I: 上，不再补挂、不再弹窗；非 verbose 也不写日志。
    f.host.env_mut().disks[0].partitions[0].letter = Some('I');
    f.host.process("定时巡检", false);
    assert_eq!(f.log.lines().len(), 3);
    assert_eq!(f.host.notifier().calls.lock().unwrap().len(), 1);
}

#[test]
fn competition_refusal_logs_warn_and_uses_existing_letters() {
    let config = AppConfig {
        rules: vec![
            rule("152D", "0583", "0123456789ABCDEF", 'O'),
            rule("152D", "0583", "OTHER", 'O'),
        ],
        ..Default::default()
    };
    let mut env = default_env();
    // 盘在 Z:，目标 O: 被规则内另一台设备占用。
    env.occupants.insert(
        'O',
        VolumeOccupant {
            letter: 'O',
            exists: true,
            drive_type: 2,
            volume_label: "OTHERDISK".to_string(),
            size_bytes: 1,
            is_usb_disk: true,
            disk_model: "USB DISK".to_string(),
            disk_pnp_device_id: r"USBSTOR\DISK&VEN_USB".to_string(),
            identity: Some(identity("152D", "0583", "OTHER")),
            description: "O: U 盘 USB DISK · 卷标“OTHERDISK”".to_string(),
        },
    );

    let mut f = fixture(config, env, RecordingAssigner::ok());

    f.host.process("定时巡检", true);

    let lines = f.log.lines();
    assert_eq!(lines.len(), 1, "lines={lines:?}");
    assert_eq!(
        lines[0],
        "WARN|定时巡检：竞争 — O: 已被规则内的另一台设备占用（O: U 盘 USB DISK · 卷标“OTHERDISK”），按先到先得保持系统临时盘符。\r\n本盘当前盘符：Z:。"
    );
}

#[test]
fn removes_efi_and_unrecognized_partition_letters() {
    let config = AppConfig {
        hide_efi_partitions: true,
        hide_unrecognized_partitions: true,
        ..Default::default()
    };
    let mut env = default_env();
    env.disks[0].partitions = vec![
        partition(
            Some('I'),
            r"\\?\Volume{efi}\",
            "EFI",
            "FAT32",
            "c12a7328-f81f-11d2-ba4b-00a0c93ec93b",
        ),
        partition(Some('J'), r"\\?\Volume{raw}\", "", "", ""),
        partition(Some('Z'), r"\\?\Volume{data}\", "DATA", "FAT32", ""),
    ];
    env.used = "CDEFGIJZ".chars().collect();

    let mut f = fixture(config, env, RecordingAssigner::ok());

    f.host.process("插入事件(去抖)", true);

    assert_eq!(
        f.host.assigner().removed,
        vec![r"\\?\Volume{efi}\".to_string(), r"\\?\Volume{raw}\".to_string()]
    );

    let lines = f.log.lines();
    assert_eq!(
        lines,
        vec![
            "INFO|插入事件(去抖)：JMicron Generic SCSI Disk Device [152D:0583] I:,J:,Z: 已移除EFI/ESP分区 I: 的盘符 — 盘符已移除。".to_string(),
            "INFO|插入事件(去抖)：JMicron Generic SCSI Disk Device [152D:0583] I:,J:,Z: 已移除无法识别分区 J: 的盘符 — 盘符已移除。".to_string(),
            "WARN|插入事件(去抖)：JMicron Generic SCSI Disk Device [152D:0583] I:,J:,Z: — 设备 152D:0583 未命中任何规则。 指纹=VID_152D&PID_0583 SN=0123456789ABCDEF SN稳定=False PNP=SCSI\\DISK&VEN_JMICRON&PROD_GENERIC\\6&A58FE88&0&000000".to_string(),
        ]
    );
}

#[test]
fn restores_unhidden_partition_with_free_letter() {
    let config = AppConfig {
        hide_efi_partitions: false,
        hide_unrecognized_partitions: false,
        ..Default::default()
    };
    let mut env = default_env();
    env.disks[0].partitions = vec![partition(None, r"\\?\Volume{data}\", "", "FAT32", "")];
    env.used = "CDEFG".chars().collect();

    let mut f = fixture(config, env, RecordingAssigner::ok());

    f.host.process("定时巡检", true);

    assert_eq!(
        f.host.assigner().assigned,
        vec![(r"\\?\Volume{data}\".to_string(), 'H')]
    );
    assert_eq!(
        f.log.lines(),
        vec![
            "INFO|定时巡检：JMicron Generic SCSI Disk Device [152D:0583] <无盘符> 已补挂分区 <无盘符>  FAT32 4 GB 为 H:".to_string(),
            "WARN|定时巡检：JMicron Generic SCSI Disk Device [152D:0583] <无盘符> — 设备 152D:0583 未命中任何规则。 指纹=VID_152D&PID_0583 SN=0123456789ABCDEF SN稳定=False PNP=SCSI\\DISK&VEN_JMICRON&PROD_GENERIC\\6&A58FE88&0&000000".to_string(),
        ]
    );
}

#[test]
fn pick_free_letter_skips_used_and_reserved_letters() {
    // 规则保留 O；D..N 全被占用 → 补挂只能挑 P（跳过 I/J/K/L/M/N 与保留的 O）。
    let config = AppConfig {
        rules: vec![rule("152D", "0583", "0123456789ABCDEF", 'O')],
        hide_efi_partitions: false,
        hide_unrecognized_partitions: false,
        ..Default::default()
    };
    let mut env = default_env();
    env.disks[0].partitions = vec![partition(None, r"\\?\Volume{data}\", "DATA", "FAT32", "")];
    env.used = "CDEFGHIJKLMN".chars().collect();
    env.occupants.insert(
        'O',
        VolumeOccupant {
            letter: 'O',
            exists: true,
            drive_type: 3,
            description: "O: 本地磁盘".to_string(),
            ..Default::default()
        },
    );

    let mut f = fixture_live(config, env, RecordingAssigner::ok());
    f.host.process("定时巡检", true);

    let first = f.host.assigner().assigned.first().cloned();
    assert_eq!(first, Some((r"\\?\Volume{data}\".to_string(), 'P')));
}
