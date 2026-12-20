//! 服务主体逻辑（服务模式与控制台模式共用），移植自 ServiceHost.cs：
//! 订阅插拔 → 延迟 1.5s 去抖 → 串行处理 → 决策 → 分配 / 记录 / 弹窗。
//! 另有 10 秒一次的兜底巡检（见 runtime.rs）；配置只在启动时加载一次。
//!
//! 为了可测试，环境（枚举/占用反查）、改盘符执行器、弹窗与日志都通过 trait 注入。

use std::collections::{BTreeSet, HashMap, HashSet};
use std::time::{Duration, Instant};

use usbcore::config::ConfigStore;
use usbcore::engine::{
    AssignmentAction, AssignmentDecision, AssignmentEngine, LetterAssigner, VolumeInspector,
};
use usbcore::model::{AppConfig, UsbDiskInfo, UsbPartition};
use usbcore::{ConfigValidator, DriveLetters, SerialRules};

use crate::log::SharedLog;
use crate::notify::Notifier;

pub const DEFAULT_NOTIFY_THROTTLE: Duration = Duration::from_secs(2 * 60);

/// 服务所需的环境能力（对应 C# 直接 new 的 Wmi 枚举器 / 占用反查器）。
pub trait ServiceEnv: VolumeInspector {
    /// 全部物理磁盘的诊断快照（含被 USB 判定过滤掉的盘）。
    fn describe_all_disks(&self) -> Result<Vec<String>, String>;

    /// 只返回 USB 挂接的磁盘及其全部分区。
    fn usb_disks(&self) -> Result<Vec<UsbDiskInfo>, String>;

    /// 当前已被占用的盘符（对应 DriveLetterMap.GetUsedLetters）。
    fn used_letters(&self) -> BTreeSet<char>;
}

pub fn csharp_bool(value: bool) -> &'static str {
    if value {
        "True"
    } else {
        "False"
    }
}

/// 对应 `UsbDiskInfo.ToString()`：`{Model} [{DisplayId}] {Z: 或 <无盘符>}`。
pub fn disk_display(disk: &UsbDiskInfo) -> String {
    let letters: Vec<String> = disk.letters().map(|letter| format!("{letter}:")).collect();
    let letters_text = if letters.is_empty() {
        "<无盘符>".to_string()
    } else {
        letters.join(",")
    };
    format!(
        "{} [{}] {}",
        disk.model,
        disk.identity.display_id(),
        letters_text
    )
}

/// 对应 `UsbPartition.ToString()`：`{Z: 或 <无盘符>} {Label} {FileSystem} {Size}`（Trim）。
pub fn partition_display(partition: &UsbPartition) -> String {
    let letter = match partition.letter {
        Some(letter) => format!("{letter}:"),
        None => "<无盘符>".to_string(),
    };
    format!(
        "{letter} {} {} {}",
        partition.label,
        partition.file_system,
        DriveLetters::format_size(partition.size_bytes)
    )
    .trim()
    .to_string()
}

pub struct Host<E, A, N>
where
    E: ServiceEnv,
    A: LetterAssigner,
    N: Notifier,
{
    env: E,
    assigner: A,
    notifier: N,
    log: SharedLog,
    config: AppConfig,
    last_notify: HashMap<String, Instant>,
    last_unmatched_log: HashMap<String, Instant>,
    throttle: Duration,
}

impl<E, A, N> Host<E, A, N>
where
    E: ServiceEnv,
    A: LetterAssigner,
    N: Notifier,
{
    pub fn new(env: E, assigner: A, notifier: N, log: SharedLog) -> Self {
        Self::with_config(env, assigner, notifier, log, AppConfig::create_default())
    }

    pub fn with_config(
        env: E,
        assigner: A,
        notifier: N,
        log: SharedLog,
        config: AppConfig,
    ) -> Self {
        Self {
            env,
            assigner,
            notifier,
            log,
            config,
            last_notify: HashMap::new(),
            last_unmatched_log: HashMap::new(),
            throttle: DEFAULT_NOTIFY_THROTTLE,
        }
    }

    /// 启动：记录启动日志、加载并校验配置（失败时以空规则运行）。
    pub fn start(&mut self) {
        self.log.info("USB 盘符管理服务启动");

        match self.load_config() {
            Ok(config) => {
                let path = usbcore::config::config_file();
                self.log.info(&format!(
                    "配置已加载：{} 条规则（{}）",
                    config.rules.len(),
                    path.display()
                ));

                for issue in ConfigValidator::validate(&config) {
                    self.log.warn(&format!("配置校验：{issue}"));
                }

                self.config = config;
            }
            Err(error) => {
                self.log
                    .error(&format!("加载配置失败，服务将以空规则运行\n{error}"));
                self.config = AppConfig::create_default();
            }
        }
    }

    fn load_config(&self) -> Result<AppConfig, usbcore::ConfigError> {
        let directory = usbcore::config::data_directory();
        std::fs::create_dir_all(&directory).map_err(|error| usbcore::ConfigError {
            message: format!("创建数据目录失败（{}）：{error}", directory.display()),
        })?;
        ConfigStore::new().load_or_create()
    }

    pub fn stop(&mut self) {
        self.log.info("USB 盘符管理服务停止");
    }

    /// 测试观测入口：改盘符执行器（查看调用记录）。
    pub fn assigner(&self) -> &A {
        &self.assigner
    }

    /// 测试观测入口：弹窗器（查看调用记录）。
    pub fn notifier(&self) -> &N {
        &self.notifier
    }

    /// 测试观测入口：可变环境（模拟两次处理之间系统状态变化）。
    pub fn env_mut(&mut self) -> &mut E {
        &mut self.env
    }

    /// 处理一轮：对应 `ServiceHost.ProcessAsync`。
    pub fn process(&mut self, reason: &str, verbose: bool) {
        if verbose {
            match self.env.describe_all_disks() {
                Ok(lines) => {
                    for line in lines {
                        self.log.info(&format!("{reason}：磁盘快照 {line}"));
                    }
                }
                Err(error) => {
                    self.log
                        .error(&format!("{reason}：枚举 Win32_DiskDrive 失败：{error}"));
                }
            }
        }

        let disks = match self.env.usb_disks() {
            Ok(disks) => disks,
            Err(error) => {
                self.log
                    .error(&format!("{reason}：枚举 USB 磁盘失败：{error}"));
                return;
            }
        };

        if disks.is_empty() {
            if verbose {
                self.log.info(&format!("{reason}：当前没有 USB 磁盘"));
            }
            return;
        }

        for disk in &disks {
            self.process_disk(disk, reason, verbose);
        }
    }

    fn process_disk(&mut self, disk: &UsbDiskInfo, reason: &str, verbose: bool) {
        // 先处理「跳过」逻辑：开关开启时摘掉应跳过分区的盘符；开关关闭时给
        // 不再被跳过、但当前无盘符的分区补挂一个空闲盘符（相当于重新插入）。
        self.remove_skipped_partition_letters(disk, reason, verbose);
        self.restore_unhidden_partition_letters(disk, reason, verbose);

        let decision = {
            let engine = AssignmentEngine::new(&self.env);
            engine.decide(disk, &self.config)
        };

        match decision.action {
            AssignmentAction::Assign => {
                let result = {
                    let engine = AssignmentEngine::new(&self.env);
                    engine.apply(&decision, &mut self.assigner)
                };

                if result.success {
                    self.log.info(&format!(
                        "{reason}：{} — {} {}",
                        disk_display(disk),
                        decision.message,
                        result.message
                    ));
                } else {
                    self.log.error(&format!(
                        "{reason}：{} — 分配失败：{}",
                        disk_display(disk),
                        result.message
                    ));
                }
            }

            AssignmentAction::RefuseCompetition | AssignmentAction::RefuseConflict => {
                self.handle_refusal(disk, &decision, reason, verbose);
            }

            AssignmentAction::RefuseInvalidLetter => {
                if verbose {
                    self.log
                        .error(&format!("{reason}：配置错误 — {}", decision.message));
                }
            }

            _ => {
                if decision.action == AssignmentAction::SkipNoRule {
                    // 换口后指纹漂移会静默走到这里；以前完全不留日志，现场无从判断。
                    if self.should_log_unmatched(&disk.pnp_device_id) {
                        self.log.warn(&format!(
                            "{reason}：{} — {} 指纹={} SN稳定={} PNP={}",
                            disk_display(disk),
                            decision.message,
                            disk.identity,
                            csharp_bool(SerialRules::is_stable(&disk.identity.serial)),
                            disk.pnp_device_id
                        ));
                    }
                } else if verbose {
                    self.log.info(&format!(
                        "{reason}：{} — {}",
                        disk_display(disk),
                        decision.message
                    ));
                }
            }
        }
    }

    fn should_log_unmatched(&mut self, key: &str) -> bool {
        let now = Instant::now();

        if let Some(last) = self.last_unmatched_log.get(key) {
            if now.duration_since(*last) < self.throttle {
                return false;
            }
        }

        self.last_unmatched_log.insert(key.to_string(), now);
        true
    }

    /// 移除「应跳过」分区的盘符，让它们从资源管理器里消失。
    fn remove_skipped_partition_letters(
        &mut self,
        disk: &UsbDiskInfo,
        reason: &str,
        verbose: bool,
    ) {
        for partition in &disk.partitions {
            let Some(letter) = partition.letter else {
                continue;
            };

            let skip_as_efi = self.config.hide_efi_partitions && partition.is_efi();
            let skip_as_unrecognized =
                self.config.hide_unrecognized_partitions && partition.is_unrecognized();

            if !skip_as_efi && !skip_as_unrecognized {
                continue;
            }

            if partition.volume_id.is_empty() {
                continue;
            }

            let kind = if skip_as_efi { "EFI/ESP" } else { "无法识别" };
            let result = self.assigner.remove_volume(&partition.volume_id);

            if result.success {
                self.log.info(&format!(
                    "{reason}：{} 已移除{kind}分区 {letter}: 的盘符 — {}",
                    disk_display(disk),
                    result.message
                ));
            } else if verbose {
                self.log.warn(&format!(
                    "{reason}：{} 移除{kind}分区 {letter}: 失败 — {}",
                    disk_display(disk),
                    result.message
                ));
            }
        }
    }

    /// 关闭「跳过」开关后，给「不再被跳过、但当前没有盘符」的分区补挂一个空闲盘符。
    fn restore_unhidden_partition_letters(
        &mut self,
        disk: &UsbDiskInfo,
        reason: &str,
        verbose: bool,
    ) {
        for partition in &disk.partitions {
            if partition.letter.is_some() {
                continue;
            }

            if (self.config.hide_efi_partitions && partition.is_efi())
                || (self.config.hide_unrecognized_partitions && partition.is_unrecognized())
            {
                continue;
            }

            if partition.volume_id.is_empty() {
                continue;
            }

            let Some(free) = self.pick_free_letter(disk) else {
                if verbose {
                    self.log.warn(&format!(
                        "{reason}：{} 找不到空闲盘符，无法补挂分区 {}。",
                        disk_display(disk),
                        partition_display(partition)
                    ));
                }
                continue;
            };

            let result = self.assigner.assign_volume(&partition.volume_id, free);
            if result.success {
                self.log.info(&format!(
                    "{reason}：{} 已补挂分区 {} 为 {free}:",
                    disk_display(disk),
                    partition_display(partition)
                ));
            } else if verbose {
                self.log.warn(&format!(
                    "{reason}：{} 补挂分区 {} 失败：{}",
                    disk_display(disk),
                    partition_display(partition),
                    result.message
                ));
            }
        }
    }

    fn handle_refusal(
        &mut self,
        disk: &UsbDiskInfo,
        decision: &AssignmentDecision,
        reason: &str,
        verbose: bool,
    ) {
        // 竞争/冲突失败后，如果这块盘压根没有盘符，补一个空闲临时盘符，
        // 免得盘在资源管理器里“消失”；弹窗里同时告诉用户它现在叫什么。
        let mut assigned: Option<char> = None;

        if disk.letters().next().is_none() {
            assigned = self.ensure_temporary_letter(disk, reason, verbose);
        }

        let letters: Vec<String> = match assigned {
            Some(letter) => vec![format!("{letter}:")],
            None => disk.letters().map(|letter| format!("{letter}:")).collect(),
        };

        let suffix = if letters.is_empty() {
            "本盘当前没有盘符，请手动处理。".to_string()
        } else {
            format!("本盘当前盘符：{}。", letters.join("、"))
        };

        let message = format!("{}\r\n{suffix}", decision.message);
        let kind = if decision.action == AssignmentAction::RefuseCompetition {
            "竞争"
        } else {
            "冲突"
        };

        if !verbose {
            return;
        }

        if decision.action == AssignmentAction::RefuseCompetition {
            self.log.warn(&format!("{reason}：{kind} — {message}"));
        } else {
            self.log.error(&format!("{reason}：{kind} — {message}"));
        }

        // 同一块盘 2 分钟内只弹一次：分配临时盘符本身会再触发一次卷事件，避免连弹两个框。
        if self.should_notify(&disk.pnp_device_id) {
            self.notifier.notify("USB 盘符分配", &message);
        }
    }

    fn should_notify(&mut self, key: &str) -> bool {
        let now = Instant::now();

        if let Some(last) = self.last_notify.get(key) {
            if now.duration_since(*last) < self.throttle {
                return false;
            }
        }

        self.last_notify.insert(key.to_string(), now);
        true
    }

    fn ensure_temporary_letter(
        &mut self,
        disk: &UsbDiskInfo,
        reason: &str,
        verbose: bool,
    ) -> Option<char> {
        let partition = disk.partitions.iter().find(|partition| {
            !(self.config.hide_efi_partitions && partition.is_efi())
                && !(self.config.hide_unrecognized_partitions && partition.is_unrecognized())
                && !partition.volume_id.is_empty()
        });

        let Some(partition) = partition else {
            if verbose {
                self.log.warn(&format!(
                    "{reason}：{} 没有可用卷，无法分配临时盘符。",
                    disk_display(disk)
                ));
            }
            return None;
        };

        let Some(free) = self.pick_free_letter(disk) else {
            if verbose {
                self.log.warn(&format!(
                    "{reason}：{} 找不到空闲盘符，无法分配临时盘符。",
                    disk_display(disk)
                ));
            }
            return None;
        };

        let result = self.assigner.assign_volume(&partition.volume_id, free);
        if result.success {
            self.log.info(&format!(
                "{reason}：{} 未获得目标盘符，已临时挂载为 {free}:",
                disk_display(disk)
            ));
            return Some(free);
        }

        if verbose {
            self.log.warn(&format!(
                "{reason}：{} 临时盘符分配失败：{}",
                disk_display(disk),
                result.message
            ));
        }

        None
    }

    fn pick_free_letter(&self, disk: &UsbDiskInfo) -> Option<char> {
        let used = self.env.used_letters();
        let reserved: HashSet<char> = self
            .config
            .enabled_rules()
            .map(|rule| rule.target_letter.to_ascii_uppercase())
            .collect();

        for candidate in "DEFGHIJKLMNOPQRSTUVWXYZ".chars() {
            if used.contains(&candidate)
                || reserved.contains(&candidate)
                || disk.is_assigned_to(candidate)
            {
                continue;
            }
            return Some(candidate);
        }

        None
    }
}
