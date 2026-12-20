//! USBOrder 服务层（M2）：插拔监听、自动分配、兜底盘符、定时巡检与用户弹窗。
//!
//! 模块划分：
//! - [`host`]：服务主体逻辑（对应 ServiceHost.cs），依赖注入、可单测
//! - [`runtime`]：监听 / 去抖 / 巡检 / 工作线程的编排（对应 Start/Dispose）
//! - [`watcher`]：卷设备通知订阅（替代 WMI Win32_VolumeChangeEvent）
//! - [`notify`]：Session 0 弹窗（WTSSendMessage）
//! - [`log`]：文件 + 事件日志 + 控制台三写日志

pub mod host;
pub mod log;
pub mod notify;
pub mod runtime;
pub mod watcher;
