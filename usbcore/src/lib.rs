//! USBOrder 核心逻辑的 Rust 移植（M1）。
//!
//! 与 USBOrder 0.2.7 的 `UsbConfig.Core` 纯逻辑部分保持行为等价：
//! 设备指纹解析、规则匹配、盘符决策、配置读写与校验。
//! 不包含任何 Windows API 调用（父设备查询由调用方注入），可在任意平台测试。

pub mod attach;
pub mod config;
pub mod engine;
pub mod identity;
pub mod letters;
pub mod model;
pub mod validator;

pub use attach::is_usb_attached;
pub use identity::{DeviceIdentity, DeviceIdentityResolver, PnpIdParser, SerialRules};
pub use letters::DriveLetters;
pub use model::{AppConfig, DriveRule, UsbDiskInfo, UsbPartition, VolumeInfo, VolumeOccupant};
pub use engine::{AssignmentAction, AssignmentDecision, AssignmentEngine, LetterAssignResult, LetterAssigner, VolumeInspector};
pub use config::{ConfigError, ConfigStore};
pub use validator::{ConfigValidator, ValidationIssue, ValidationSeverity};
