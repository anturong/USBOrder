//! 盘符合法性与显示格式。移植自 AssignmentDecision.cs 中的 DriveLetters。

/// 盘符合法性规则：只允许 D–Z（A/B 为软驱保留、C 为系统盘）。
pub struct DriveLetters;

impl DriveLetters {
    pub fn is_assignable(letter: char) -> bool {
        let upper = letter.to_ascii_uppercase();
        ('D'..='Z').contains(&upper)
    }

    /// 把用户输入规整为单个大写字母；失败返回 None。
    pub fn try_normalize(text: &str) -> Option<char> {
        if text.trim().is_empty() {
            return None;
        }

        let mut trimmed = text.trim();
        if let Some(stripped) = trimmed.strip_suffix(':') {
            trimmed = stripped.trim();
        }

        let mut chars = trimmed.chars();
        let ch = chars.next()?;
        if chars.next().is_some() || !ch.is_alphabetic() {
            return None;
        }

        Some(ch.to_ascii_uppercase())
    }

    pub fn to_display(letter: char) -> String {
        format!("{}:", letter.to_ascii_uppercase())
    }

    pub fn format_size(bytes: u64) -> String {
        if bytes == 0 {
            return "0 B".to_string();
        }

        const UNITS: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
        let mut value = bytes as f64;
        let mut unit = 0usize;
        while value >= 1024.0 && unit < UNITS.len() - 1 {
            value /= 1024.0;
            unit += 1;
        }

        if unit == 0 {
            return format!("{bytes} B");
        }

        // 对应 C# 的 "{value:0.##}"：最多两位小数，去掉尾随零。
        let formatted = format!("{value:.2}");
        let formatted = formatted.trim_end_matches('0').trim_end_matches('.');
        format!("{formatted} {}", UNITS[unit])
    }
}
