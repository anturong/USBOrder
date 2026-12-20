//! USBOrder 的 Windows 枚举层（M1 第二阶段）：用 CfgMgr32 / SetupAPI / 存储 IOCTL
//! 替代 0.2.7 里的 WMI 查询，并把结果组装成 usbcore 模型。
//!
//! 模块划分：
//! - [`sys`]：底层 Win32 安全封装（句柄、IOCTL、CfgMgr32、SetupAPI、GUID 格式化）
//! - [`disk`]：物理磁盘、分区表、存储描述符
//! - [`volume`]：卷 GUID、盘区、挂载点、逻辑盘属性
//! - [`system`]：组合成 `UsbDiskInfo` / `VolumeInfo` / `VolumeOccupant` 与诊断文本

pub mod assign;
pub mod disk;
pub mod sys;
pub mod system;
pub mod volume;

pub use assign::WindowsLetterAssigner;
pub use system::{SystemInspector, SystemSnapshot};
