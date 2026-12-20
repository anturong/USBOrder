# USB 盘符管理器（USBOrder）

给 USB 移动硬盘 / U 盘固定盘符的小工具：插入后自动把盘符改成你指定的字母，避免每次插拔后盘符乱跳。
0.3.0 起整个程序用 Rust 重写（核心逻辑、Windows 枚举与改盘符、Windows 服务、桌面配置编辑器），
原来的 C# / .NET 0.2.7 实现保留在 [`legacy/`](legacy/) 目录，仅作历史参照。

## 功能

- **设备与规则**：按 VID:PID + 序列号识别设备（序列号可用时优先序列号，换 USB 口不丢匹配）；
  命中规则后自动把卷改到目标盘符。设备行内可直接选目标盘符并点「保存」应用、写入规则。
- **规则表 / 设置页**：改目标盘符、启用/停用、删除规则、隐藏 EFI/无法识别分区等均即改即存，
  服务在跑时自动重启生效。
- **Windows 服务**：监听卷插入/拔出与 10 秒兜底巡检；盘符冲突时自动分配临时/兜底盘符并弹窗提示；
  空闲休眠的移动硬盘被系统唤醒后通过稳定序列号回退匹配与巡检恢复。
- **编辑器**：管理服务安装/卸载/启停，界面内嵌 React + Tailwind + lucide-react 前端（WebView2 宿主），
  启动需要管理员权限（UAC）。

## 目录结构

| 路径 | 说明 |
| --- | --- |
| `usbcore/` | 与系统无关的纯逻辑：设备指纹、盘符决策引擎、配置模型与校验 |
| `usbwin/` | Windows 枚举与写路径：CfgMgr32/SetupAPI/存储 IOCTL、卷盘符改派 |
| `usbsvc/` | Windows 服务 `UsbDriveService`（scm 宿主、卷变更通知、巡检、日志、弹窗） |
| `usbui/` | 配置编辑器 `UsbConfigEditor`（tao + wry/WebView2 宿主 + 内嵌前端） |
| `usbui/web/` | 编辑器前端源码（React + Vite + Tailwind） |
| `vendor/wry/` | wry 0.58.2 本地补丁（WebView2 脚本注入等待超时，见 `docs/migration-notes.md`） |
| `deploy/` | 发布脚本 `publish.ps1`、`build-inno.ps1`、Inno Setup 脚本 `usborder.iss` |
| `diff/`、`oracle/` | 与 0.2.7 C# 行为做差分对照的工具与快照用例（开发用） |
| `verify-service.ps1`、`verify-assign.ps1` | 管理员真机验证脚本 |
| `legacy/` | 0.2.7 C# 实现与文档、截图（只读留存） |
| `docs/migration-notes.md` | 迁移过程记录、口径对照与已知差异 |

## 环境要求

- Windows 10 1809+ / Windows 11 x64
- [Rust](https://rustup.rs/)（`x86_64-pc-windows-msvc` 工具链，含 MSVC 生成工具）
- Node.js 18+（构建前端）
- [Inno Setup 6](https://jrsoftware.org/isdl.php)（仅打安装包时需要）
- 运行时：WebView2 Runtime（Windows 11 内置，Windows 10 一般随 Edge 已装）

## 构建与发布

```powershell
# 单元测试（usbcore / usbwin / usbsvc 共 57 个测试）
cargo test

# 先构建前端，再编译 release 并组装 dist\（UsbConfigEditor.exe + service\UsbDriveService.exe）
powershell -ExecutionPolicy Bypass -File deploy\publish.ps1

# 打安装包：release\USBOrder-0.3.0-setup.exe
powershell -ExecutionPolicy Bypass -File deploy\build-inno.ps1 -Version 0.3.0
```

说明：

- `.cargo/config.toml` 对 `x86_64-pc-windows-msvc` 启用 `+crt-static`，静态链接 C 运行时，
  发布的 exe 不依赖 VC++ 可再发行组件。
- 安装包 AppId 与 0.2.7 相同，可直接覆盖升级；清单声明 `requireAdministrator`，启动会弹 UAC。
- 直接运行编辑器：先 `cargo build -p usbui --bin usbconfigeditor`，再运行
  `target\debug\usbconfigeditor.exe`（需管理员；`--self-test` 可跑自检，`--smoke <文件>` 可做界面冒烟）。
  调试时可用环境变量 `USBDRIVEMANAGER_DATA` 指向临时数据目录，不碰 `ProgramData` 正式配置。

## 已知说明

- 0.2.7 的 `SerialRules.IsUsable` 对全零序列号实际返回 `true`（与其注释和自带测试不符）。
  Rust 版按**实际行为**移植，避免老规则里存的全零序列号失配；是否统一修正待定。
- 移动硬盘休眠/唤醒不做任何主动操作（0.2.7 亦无）；详见 `docs/migration-notes.md`。
