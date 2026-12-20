//! 配置静态校验。移植自 ConfigValidator.cs。

use std::collections::HashSet;

use crate::identity::SerialRules;
use crate::letters::DriveLetters;
use crate::model::{AppConfig, DriveRule};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValidationSeverity {
    Info,
    Warning,
    Error,
}

impl ValidationSeverity {
    pub fn as_str(&self) -> &'static str {
        match self {
            ValidationSeverity::Info => "Info",
            ValidationSeverity::Warning => "Warning",
            ValidationSeverity::Error => "Error",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationIssue {
    pub severity: ValidationSeverity,
    pub message: String,
    pub rule_id: Option<String>,
}

impl std::fmt::Display for ValidationIssue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[{}] {}", self.severity.as_str(), self.message)
    }
}

/// 保存配置前的静态校验；运行期匹配不依赖这里，但编辑器据此拦截明显错误。
pub struct ConfigValidator;

impl ConfigValidator {
    pub fn validate(config: &AppConfig) -> Vec<ValidationIssue> {
        let mut issues = Vec::new();
        let mut seen_ids: HashSet<String> = HashSet::new();

        for rule in &config.rules {
            let label = describe(rule);

            if rule.id.trim().is_empty() {
                issues.push(ValidationIssue {
                    severity: ValidationSeverity::Error,
                    message: "规则缺少 Id。".to_string(),
                    rule_id: Some(rule.id.clone()),
                });
            } else if !seen_ids.insert(rule.id.to_lowercase()) {
                // 与 C# HashSet<string>(StringComparer.OrdinalIgnoreCase) 等价（Id 为 ASCII）。
                issues.push(ValidationIssue {
                    severity: ValidationSeverity::Error,
                    message: format!("{label} 的 Id 重复。"),
                    rule_id: Some(rule.id.clone()),
                });
            }

            if !is_hex4(&rule.vid) {
                issues.push(ValidationIssue {
                    severity: ValidationSeverity::Error,
                    message: format!("{label} 的 VID 必须是 4 位十六进制。"),
                    rule_id: Some(rule.id.clone()),
                });
            }

            if !is_hex4(&rule.pid) {
                issues.push(ValidationIssue {
                    severity: ValidationSeverity::Error,
                    message: format!("{label} 的 PID 必须是 4 位十六进制。"),
                    rule_id: Some(rule.id.clone()),
                });
            }

            if !DriveLetters::is_assignable(rule.target_letter) {
                issues.push(ValidationIssue {
                    severity: ValidationSeverity::Error,
                    message: format!(
                        "{label} 的目标盘符 {}: 不合法：只允许 D–Z。",
                        rule.target_letter
                    ),
                    rule_id: Some(rule.id.clone()),
                });
            }

            if !rule.uses_serial() {
                issues.push(ValidationIssue {
                    severity: ValidationSeverity::Warning,
                    message: format!(
                        "{label} 未填序列号，将按 VID/PID 通配匹配：同型号的盘都会命中。"
                    ),
                    rule_id: Some(rule.id.clone()),
                });
            }
        }

        // 盘符共用：按首次出现顺序分组。
        let mut target_groups: Vec<(char, Vec<&DriveRule>)> = Vec::new();
        for rule in &config.rules {
            let key = rule.target_letter.to_ascii_uppercase();
            match target_groups.iter_mut().find(|(letter, _)| *letter == key) {
                Some((_, group)) => group.push(rule),
                None => target_groups.push((key, vec![rule])),
            }
        }

        for (letter, group) in target_groups.iter().filter(|(_, group)| group.len() > 1) {
            let names = group
                .iter()
                .map(|rule| describe(rule))
                .collect::<Vec<_>>()
                .join("、");
            issues.push(ValidationIssue {
                severity: ValidationSeverity::Warning,
                message: format!(
                    "盘符 {letter}: 被多条规则共用（{names}）：同时插入时按先到先得处理。"
                ),
                rule_id: None,
            });
        }

        // 重复指纹：按首次出现顺序分组。
        let mut fingerprint_groups: Vec<(String, Vec<&DriveRule>)> = Vec::new();
        for rule in &config.rules {
            let key = format!(
                "{}|{}|{}",
                rule.vid.to_uppercase(),
                rule.pid.to_uppercase(),
                SerialRules::normalize(&rule.serial).to_uppercase()
            );
            match fingerprint_groups.iter_mut().find(|(fp, _)| *fp == key) {
                Some((_, group)) => group.push(rule),
                None => fingerprint_groups.push((key, vec![rule])),
            }
        }

        for (_, group) in fingerprint_groups.iter().filter(|(_, group)| group.len() > 1) {
            let names = group
                .iter()
                .map(|rule| describe(rule))
                .collect::<Vec<_>>()
                .join("、");
            issues.push(ValidationIssue {
                severity: ValidationSeverity::Error,
                message: format!("多条规则使用同一设备指纹：{names}。"),
                rule_id: None,
            });
        }

        issues
    }

    pub fn has_errors(issues: &[ValidationIssue]) -> bool {
        issues
            .iter()
            .any(|issue| issue.severity == ValidationSeverity::Error)
    }
}

/// 对应 C# 正则 `^[0-9A-F]{4}$`（区分大小写，只允许大写十六进制）。
fn is_hex4(value: &str) -> bool {
    value.len() == 4
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'A'..=b'F').contains(&byte))
}

fn describe(rule: &DriveRule) -> String {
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
