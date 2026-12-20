//! 冲突决策与分配：纯逻辑，不直接碰系统——依赖 [`VolumeInspector`] / [`LetterAssigner`]，
//! 便于用假实现覆盖所有分支做单元测试。移植自 AssignmentEngine.cs / AssignmentDecision.cs。

use crate::letters::DriveLetters;
use crate::model::{AppConfig, DriveRule, UsbDiskInfo, VolumeOccupant};

/// 反查盘符占用者。
pub trait VolumeInspector {
    fn inspect(&self, letter: char) -> VolumeOccupant;
}

pub fn is_usable_letter(letter: char) -> bool {
    DriveLetters::is_assignable(letter)
}

/// 改盘符结果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LetterAssignResult {
    pub success: bool,
    pub message: String,
}

impl LetterAssignResult {
    pub fn ok(message: impl Into<String>) -> Self {
        Self {
            success: true,
            message: message.into(),
        }
    }

    pub fn fail(message: impl Into<String>) -> Self {
        Self {
            success: false,
            message: message.into(),
        }
    }
}

/// 改盘符执行器。
pub trait LetterAssigner {
    fn assign(&mut self, target_letter: char, current_letter: Option<char>) -> LetterAssignResult;

    fn assign_volume(&mut self, volume_id: &str, target_letter: char) -> LetterAssignResult;

    fn remove_volume(&mut self, volume_id: &str) -> LetterAssignResult;
}

/// 一次插入事件的决策结果；由 [`AssignmentEngine`] 产出，服务与编辑器共同消费。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssignmentAction {
    /// 可以分配。
    Assign,
    /// 没有规则命中，静默跳过。
    SkipNoRule,
    /// 已经在该盘符上，无需动作。
    SkipAlreadyAssigned,
    /// 目标盘符非法（A/B/C 或非字母）。
    RefuseInvalidLetter,
    /// 目标盘符被规则内的另一台设备占用（先到先得）。
    RefuseCompetition,
    /// 目标盘符被无关卷占用（真冲突，需人工处理）。
    RefuseConflict,
}

#[derive(Debug, Clone)]
pub struct AssignmentDecision {
    pub action: AssignmentAction,
    pub disk: UsbDiskInfo,
    pub target_letter: Option<char>,
    pub rule: Option<DriveRule>,
    pub occupant: Option<VolumeOccupant>,
    /// 产出本次决策所用的配置（供 apply 按全局开关过滤分区）。
    pub config: Option<AppConfig>,
    pub message: String,
}

impl AssignmentDecision {
    /// 是否需要给当前登录用户弹系统消息框。
    pub fn notify_user(&self) -> bool {
        matches!(
            self.action,
            AssignmentAction::RefuseCompetition | AssignmentAction::RefuseConflict
        )
    }

    pub fn should_assign(&self) -> bool {
        self.action == AssignmentAction::Assign
    }
}

impl std::fmt::Display for AssignmentDecision {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}: {}", self.action, self.message)
    }
}

/// 冲突决策与分配引擎。
pub struct AssignmentEngine<'a, I: VolumeInspector + ?Sized> {
    inspector: &'a I,
}

impl<'a, I: VolumeInspector + ?Sized> AssignmentEngine<'a, I> {
    pub fn new(inspector: &'a I) -> Self {
        Self { inspector }
    }

    /// 根据配置与目标盘符的占用情况给出决策。
    pub fn decide(&self, disk: &UsbDiskInfo, config: &AppConfig) -> AssignmentDecision {
        let Some(rule) = config.find_match(&disk.identity) else {
            return AssignmentDecision {
                action: AssignmentAction::SkipNoRule,
                disk: disk.clone(),
                target_letter: None,
                rule: None,
                occupant: None,
                config: None,
                message: format!("设备 {} 未命中任何规则。", disk.identity.display_id()),
            };
        };

        let target = rule.target_letter.to_ascii_uppercase();

        if !DriveLetters::is_assignable(target) {
            return AssignmentDecision {
                action: AssignmentAction::RefuseInvalidLetter,
                disk: disk.clone(),
                target_letter: Some(target),
                rule: Some(rule.clone()),
                occupant: None,
                config: None,
                message: format!(
                    "规则 {} 的目标盘符 {target}: 不合法：只允许 D–Z。",
                    describe_rule(rule)
                ),
            };
        }

        if disk.is_assigned_to(target) {
            return AssignmentDecision {
                action: AssignmentAction::SkipAlreadyAssigned,
                disk: disk.clone(),
                target_letter: Some(target),
                rule: Some(rule.clone()),
                occupant: None,
                config: None,
                message: format!("设备已在 {target}:，无需调整。"),
            };
        }

        let occupant = self.inspector.inspect(target);

        if !occupant.exists {
            return AssignmentDecision {
                action: AssignmentAction::Assign,
                disk: disk.clone(),
                target_letter: Some(target),
                rule: Some(rule.clone()),
                occupant: Some(occupant),
                config: Some(config.clone()),
                message: format!(
                    "分配 {target}: 给 {}。",
                    disk.identity.display_id()
                ),
            };
        }

        let occupant_is_rule_device = occupant.is_usb_disk
            && occupant
                .identity
                .as_ref()
                .is_some_and(|identity| config.find_match(identity).is_some());

        if occupant_is_rule_device {
            return AssignmentDecision {
                action: AssignmentAction::RefuseCompetition,
                disk: disk.clone(),
                target_letter: Some(target),
                rule: Some(rule.clone()),
                message: format!(
                    "{target}: 已被规则内的另一台设备占用（{}），按先到先得保持系统临时盘符。",
                    occupant.description
                ),
                occupant: Some(occupant),
                config: None,
            };
        }

        AssignmentDecision {
            action: AssignmentAction::RefuseConflict,
            disk: disk.clone(),
            target_letter: Some(target),
            rule: Some(rule.clone()),
            message: format!(
                "{target}: 被无关卷占用（{}），拒绝分配，请管理员调整配置或释放该盘符。",
                occupant.description
            ),
            occupant: Some(occupant),
            config: None,
        }
    }

    /// 执行分配（仅 [`AssignmentAction::Assign`] 会真正改盘符）。
    pub fn apply<A: LetterAssigner + ?Sized>(
        &self,
        decision: &AssignmentDecision,
        assigner: &mut A,
    ) -> LetterAssignResult {
        let Some(target) = decision.target_letter else {
            return LetterAssignResult::fail("当前决策不需要分配。");
        };

        if !decision.should_assign() {
            return LetterAssignResult::fail("当前决策不需要分配。");
        }

        // 先按全局开关过滤掉应跳过的分区（EFI/ESP、无法识别），再挑目标分区。
        let candidates: Vec<&crate::model::UsbPartition> = decision
            .disk
            .partitions
            .iter()
            .filter(|partition| match &decision.config {
                Some(config) => {
                    !(config.hide_efi_partitions && partition.is_efi())
                        && !(config.hide_unrecognized_partitions && partition.is_unrecognized())
                }
                None => true,
            })
            .collect();

        // 优先选已经有盘符的分区（多分区盘保持原有语义），否则选第一个有卷标识的分区。
        let partition = candidates
            .iter()
            .find(|partition| partition.letter.is_some() && !partition.volume_id.is_empty())
            .or_else(|| {
                candidates
                    .iter()
                    .find(|partition| !partition.volume_id.is_empty())
            });

        let Some(partition) = partition else {
            return LetterAssignResult::fail(
                "找不到可分配的卷：磁盘可能未分区、未格式化，或卷信息尚未就绪。",
            );
        };

        assigner.assign_volume(&partition.volume_id, target)
    }
}

fn describe_rule(rule: &DriveRule) -> String {
    let name = if rule.name.trim().is_empty() {
        "(未命名)".to_string()
    } else {
        rule.name.trim().to_string()
    };
    let serial = if rule.uses_serial() {
        rule.serial.as_str()
    } else {
        "*"
    };
    format!("{name}[{}:{} SN={serial}]", rule.vid, rule.pid)
}
