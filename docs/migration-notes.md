# M1 核心逻辑 Rust 移植（usbcore）

对应 0.2.7 `src/UsbConfig.Core` 中**与系统无关的纯逻辑**部分：

| Rust 模块 | 对应 C# |
| --- | --- |
| `identity.rs` | `DeviceIdentity.cs`（SerialRules / PnpIdParser / DeviceIdentityResolver） |
| `letters.rs` | `AssignmentDecision.cs` 中的 `DriveLetters` |
| `model.rs` | `Models/*.cs`（DriveRule / AppConfig / UsbDiskInfo / UsbPartition / VolumeOccupant） |
| `config.rs` | `ConfigStore.cs` + `AppPaths.cs` |
| `validator.rs` | `ConfigValidator.cs` |
| `engine.rs` | `AssignmentEngine.cs` + `AssignmentDecision.cs` |

不含任何 Windows API 调用：父设备查询（CfgMgr32）由调用方注入闭包；Windows 枚举层在 `usbwin` crate（见下）。

## 构建与测试

```
cd m1
cargo test        # 57 个测试：usbcore 43（移植自 0.2.7 的 3 个 xUnit 文件 + attach 8）+ usbwin assign 5 + usbsvc 9
cargo build       # 同时产出差分工具 usbcore-diff / usbwin-diff / assign-diff / usbinfo 与服务 usbservice
```

## 差分对比

```
./target/debug/usbcore-diff.exe ../m0/baseline/snapshots/snapshot-20261218-1015.json
```

读取 0.2.7 采的基线快照，用 Rust 重算配置加载/校验、每块盘 × A–Z 的 26 项决策矩阵和现场配置决策，
逐字段与 C# 输出比对。当前结果：**27 项全部一致（DIFF OK）**；已用篡改快照验证过它能报出不一致。

## M1 第二阶段：Windows 枚举层（usbwin）

用 CfgMgr32 / SetupAPI / 存储 IOCTL 替代 0.2.7 的 WMI 查询，结果组装成 `usbcore` 模型：

| Rust 模块 | 替代的 C#/WMI |
| --- | --- |
| `usbwin/src/sys.rs` | `CfgMgr32.cs` + SetupAPI / IOCTL / 句柄封装（含 `sys::pnp_from_interface_path`） |
| `usbwin/src/disk.rs` | `Win32_DiskDrive` / `Win32_DiskPartition` / `MSFT_Partition`（接口枚举 + 存储描述符 + 布局 IOCTL） |
| `usbwin/src/volume.rs` | `Win32_Volume` / `Win32_LogicalDisk` 相关查询（卷 GUID、盘区、挂载点、逻辑盘属性） |
| `usbwin/src/system.rs` | `WmiUsbDiskEnumerator.Enumerate/DescribeAllDisks`、`WmiAllVolumesEnumerator.Enumerate`、`WmiVolumeInspector.Inspect` |
| `usbcore/src/attach.rs` | `UsbAttachment.cs`（PnP 树向上找 USB 祖先，父查询注入） |

实测对齐的关键口径：

- **Model** = SetupAPI `SPDRP_FRIENDLYNAME`（与 WMI `Win32_DiskDrive.Model` 4 块盘全一致；存储描述符的 ProductId 对 UAS 盘不含厂商名，不能直接用）
- **SerialNumber** = `STORAGE_DEVICE_DESCRIPTOR.SerialNumber`（trim 后 4 块盘全一致）
- **Size** = `Cylinders × TracksPerCylinder × SectorsPerTrack × BytesPerSector`（WMI 公式；不是 `DISK_GEOMETRY_EX.DiskSize`，两者差 1–3 MB）
- **InterfaceType**（近似映射）：PnP 以 `USBSTOR`/`USB\` 开头 → `USB`；总线类型 ATA/ATAPI/SATA → `IDE`（SATA 盘实例名是 `SCSI\...` 但 WMI 报 IDE）；其余 → `SCSI`（NVMe、UAS 桥）
- **分区** = `IOCTL_DISK_GET_DRIVE_LAYOUT_EX`：过滤 MBR 布局里的空占位（分区号 0/长度 0）；GPT 类型 GUID 直接取布局条目，MBR 给全零 GUID；按分区号排序
- **卷 GUID ↔ 分区** = `FindFirstVolumeW` 枚举卷 + `IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS`，按「盘号 + 起始偏移」匹配分区（无盘符卷也能对上；Linux 未识别分区没有卷，VolumeId 为空，与快照一致）
- **打开卷句柄**：卷 GUID 路径必须去掉尾斜杠，`access=0`（带斜杠会 `ERROR_PATH_NOT_FOUND`；0 权限标准用户即可，不需要管理员）
- **逻辑盘 / 占用**：`GetLogicalDrives` 位图判存在，`GetDriveTypeW`、`GetVolumeInformationW`（卷标/文件系统）、`GetDiskFreeSpaceExW`（容量/空闲）；描述文案照抄 `BuildDescription`

运行枚举层差分：

```
cd m1
cargo build
./target/debug/usbwin-diff.exe ../m0/baseline/snapshots/snapshot-20261218-1015.json
```

当前结果：**DIFF OK，179 个字段全一致**（AllDisks 4 / UsbDisks 1 / AllVolumes 6 / Letters 26）。`FreeBytes` 会随实时写入漂移，只打 NOTE 不计差异；已用篡改快照验证过每类字段篡改都能报出（10/10）。

限制与待补：

- 基线只有一块 **GPT UAS 硬盘盒**（152D:0583）：MBR 多分区、USB 闪存盘（`USBSTOR`）、读卡器、多块 USB 盘同时插入等场景尚未真机对照；`RefuseCompetition` 同理
- `usbwin/examples/probe.rs` 是开发期原始 API 探针，保留用于排查设备差异

## M1 第三阶段：改盘符写路径（usbwin::assign）

移植 `VolumeAssigner.cs`（`WmiVolumeAssigner`）：`usbwin/src/assign.rs` 的 `WindowsLetterAssigner`
实现 `usbcore::LetterAssigner`。

- **互斥锁**：沿用 C# 的命名与回退顺序 `Global\UsbDriveManager.LetterAssign` → `UsbDriveManager.LetterAssign`，
  `WaitForSingleObject(15000ms)`；`WAIT_ABANDONED` 按已持有处理，超时文案与 C# 一致
- **校验顺序与文案**逐字对齐 C#：非法字母 → 空卷标识 / 无当前盘符 → 同盘符 → 按盘符找不到卷 → 找不到卷；
  管理员权限不足的文案也对齐（`分配盘符需要管理员权限：拒绝访问。` / `移除盘符需要管理员权限：拒绝访问。`）
- **实际改派**：`DeleteVolumeMountPointW` 删除该卷现有盘符挂载点 → `SetVolumeMountPointW` 挂到目标盘符；
  中途失败把删掉的盘符恢复回去。目标已被占用时报 `分配盘符失败（X:）：不可用`（与 WMI 实测文案一致）；
  目标已是本卷时直接返回成功（不删不建，与 WMI 行为一致）
- **只动盘符挂载点**：文件夹挂载点不触碰（对应 WMI 只改 `DriveLetter`）

差分验证（`assign-diff` 重放 `oracle/AssignOracle`（真实 0.2.7 `WmiVolumeAssigner`）的 16 个用例）：

```
cd m1
# 非管理员：只覆盖校验分支与失败分支
oracle/AssignOracle/bin/Release/net8.0-windows/AssignOracle.exe oracle/assign-oracle.json
./target/debug/assign-diff.exe oracle/assign-oracle.json
# 管理员：一条命令跑完整写路径（Z: → Y: → Z:、移除 → 恢复）
powershell -ExecutionPolicy Bypass -File verify-assign.ps1
```

当前状态：

- **非管理员下 DIFF OK**：16 个用例 × 4 字段（success / message / 卷盘符 / 逻辑盘集合）全一致，
  覆盖全部校验分支、非管理员失败分支、同盘符空操作，以及被占盘符 `D:` 的失败文案
- 跨进程互斥已实测：另起进程占住 `UsbDriveManager.LetterAssign` 后，Rust 侧等待 15 秒返回
  `等待盘符分配锁超时（另一个操作正在进行）。`
- **管理员写路径已实测通过**（以管理员运行 `verify-assign.ps1`）：Z:→Y:→Z:、移除 Z: 再恢复全部成功，
  `assign-diff` 比对管理员 oracle `oracle/assign-oracle-admin.json`：**DIFF OK（16 用例 64 字段）**，卷最终回到 Z:

已知口径备注：

- WMI 的 `Win32_Volume.Put()` 在内部怎么组合删除/挂载没有公开细节，Rust 采用「先删旧盘符再挂新盘符、
  失败回滚」；管理员差分若出现行为差异（例如目标被占用时的报错文本），以实测结果为准调整
- 卷标识按 C# 口径**严格匹配**（区分大小写不敏感、要求带尾斜杠），不做宽松归一化

## 与 0.2.7 的已知偏差（刻意保留实际行为）

0.2.7 自带的 xUnit 测试本身就有 **2 个失败**（实测 58 通过 / 2 失败）：

- `SerialUsable_RejectsEmptyAllZeroAndJunk("000000000000", false)`
- `Resolver_WalksToParentUsbNodeForVidPid`（预期全零序列号被清空为 `""`）

原因是 `SerialRules.IsUsable` 的注释/测试都说“纯零视为不可用”，但实现里从未排除全零，实际返回 `true`。
Rust 侧按**实际行为**移植（全零序列号仍保留、`HasUsableSerial=true`），否则规则匹配会与 0.2.7 漂移：
由这种盘生成的规则里存的序列号是全零串，若改成清空就再也匹配不回这块盘。

是否统一修掉这处不一致，待定（涉及老规则迁移）。

## M2 服务层（usbsvc，对应 UsbDriveService）

移植 0.2.7 的 `Program.cs` / `ServiceHost.cs` / `ServiceLog.cs` / `UserNotifier.cs` / `VolumeChangeWatcher.cs`：

| Rust 模块 | 对应 C# |
| --- | --- |
| `usbsvc/src/host.rs` | `ServiceHost.cs`（去抖后的处理、跳过/补挂、冲突弹窗、临时/兜底盘符、2 分钟节流） |
| `usbsvc/src/runtime.rs` | `ServiceHost.Start/Dispose`（工作线程串行处理、1.5s 去抖、10s 巡检、启动扫描） |
| `usbsvc/src/watcher.rs` | `VolumeChangeWatcher.cs`（message-only 窗口 + `RegisterDeviceNotificationW(GUID_DEVINTERFACE_VOLUME)` 替代 WMI 事件） |
| `usbsvc/src/notify.rs` | `UserNotifier.cs`（`WTSSendMessageW`，独立线程 + 30s 超时） |
| `usbsvc/src/log.rs` | `ServiceLog.cs` + `FileLogger.cs`（按天文件 + 事件日志源注册 + 控制台） |
| `usbsvc/src/main.rs` | `Program.cs` + `UsbDriveWindowsService.cs`（`windows-service` 接管 SCM；`--console` 调试模式） |

- 日志文案、弹窗文案、盘符挑选顺序（`DEFGHIJKLMNOPQRSTUVWXYZ`，跳过已用 / 规则保留 / 本盘已有）
  与 0.2.7 逐字对齐；`host_tests.rs` 9 个测试覆盖分配成功、已就位、未命中节流（断言与现场日志逐字一致）、
  冲突补临时盘符 + 弹窗只弹一次、竞争 WARN、EFI/无法识别分区摘盘符、关闭开关补挂、空闲字母挑选、枚举失败
- 实测（非管理员）：
  - 用环境变量 `USBDRIVEMANAGER_DATA` 指向 `usbsvc-testdata` 跑 `usbservice.exe --console`：
    启动日志、4 条磁盘快照、未命中规则警告与 0.2.7 服务当日日志 `service-20261218.log` **逐字一致**（5/5）
  - 卷设备通知订阅成功（日志 `已订阅卷设备通知（插入/拔出）`）
- 与 0.2.7 的差异（文案层面）：订阅成功/失败日志由 “WMI 订阅成功/失败” 改为 “卷设备通知订阅成功/失败”；
  事件里的卷名在尚未拿到盘符时显示卷 GUID 路径而不是盘符
- **服务层已管理员真机闭环**（以管理员运行 `verify-service.ps1`，2026-12-18 10:29）：
  临时停 0.2.7 服务 → 用临时配置（`USBDRIVEMANAGER_DATA`）启动 `usbservice.exe --console` →
  自动 `Z: → Y:`（日志“分配 Y: 给 152D:0583。 盘符已设为 Y:”）→ 换回配置重启 → 恢复 `Z:`
  （日志“分配 Z: 给 152D:0583。 盘符已设为 Z:”）→ 重启 0.2.7 服务；日志中两次“盘符已设为”均命中，
  输出 `[5/5] 服务层验证通过`。测试过程中发现并修复了脚本自身 `foreach` 遍历字符串的 bug
  （PowerShell 会把字符串当成单个元素，导致 `targetLetter` 变成长串配置解析失败），并加了单字母校验。
- 服务以 SCM 方式安装/卸载与事件日志源注册的 ACL 处理尚未实测（`main.rs` 已接 `windows-service`）

## 移动硬盘休眠 / 唤醒行为（与 0.2.7 对齐）

0.2.7 源码里**没有任何主动唤醒或阻止休眠的代码**（全文搜不到电源 IOCTL / 休眠 API），
release/notes.md 的现场结论是：绿联/VIA `2109:0715` 桥接芯片没有 `WAKE_FROM_D3` 能力，
程序无法阻止 Windows 把 USB 设备挂进 D3，只能靠系统侧关闭「USB 选择性暂停」。
所以原版对休眠/唤醒的处理是**被动**的，Rust 侧按同样语义移植：

| 场景 | 0.2.7 实际行为 | Rust 侧 |
| --- | --- | --- |
| 硬盘盒空闲休眠、访问时静默唤醒（没有卷变更） | 收不到插拔事件，不写日志、不做任何动作；盘符保持原样 | 同样无事件即无动作（`GUID_DEVINTERFACE_VOLUME` 也不会触发） |
| 唤醒时重新枚举、PnP 父链漂移 | 精确指纹失配 → `FindMatch` 用稳定序列号回退（两侧稳定且规则内唯一） | `usbcore::model::AppConfig::find_match` 同样两轮匹配 |
| 唤醒后盘在但没有盘符 / 漏事件 | 10 秒兜底巡检发现并分配；1.5 秒去抖避免半枚举状态改盘符 | `runtime.rs` 10s 巡检、1.5s 去抖一致 |
| 改盘符时盘在休眠 | WMI 改 `DriveLetter` 由系统按需把设备拉起（D3→D0） | `SetVolumeMountPointW` 同样由系统按需拉起 |
| 巡检（每 10s）枚举休眠中的盘 | WMI 查询 `Win32_DiskDrive` 等，不报错 | 实测本机 `152D:0583` 空闲挂起时 `SystemSnapshot::capture()` / `usb_disks()` 正常返回型号、序列号、盘符，0 失败（句柄 `access=0`，只发查询 IOCTL，不写设备） |

结论：无需在 Rust 里补"唤醒"代码；保持枚举只读（`access=0`、查询类 IOCTL）即可，
不要为了探测休眠去发 `IOCTL_STORAGE_*` 写/控制类命令（那会主动把 D3 的盘拉起，正是 0.2.7 要避免的）。

## M3 编辑器层（usbui，对应 UsbConfigEditor）

新建 `m1/usbui`：tao 0.38 窗口 + wry 0.58（WebView2）宿主，内嵌 0.2.7 前端构建产物（React + Tailwind + lucide-react，
界面风格与图标未改动），替代 WinForms + WebView2 控件。

| Rust 模块 | 对应 C# |
| --- | --- |
| `usbui/src/host.rs` | `MainForm.cs` 宿主部分（窗口、`app://localhost/` 自定义协议 + rust-embed、IPC 桥、冒烟模式） |
| `usbui/src/bridge.rs` | `EditorBridge.cs` 的 11 个方法（getStatus/listDevices/listVolumes/loadConfig/saveConfig/assignLetter/installService/uninstallService/startService/stopService/openFolder） |
| `usbui/src/service.rs` | `ServiceManager.cs`（SCM 安装/启停/卸载、延迟自启、失败重启、状态文案） |
| `usbui/src/account.rs` | `AccountManager.cs`（专用低权账号、组、服务登录权、拒绝交互登录、数据目录 ACL） |
| `usbui/src/payload.rs` | `ServicePayload.cs`（复制服务文件到 `%ProgramFiles%\UsbDriveManager\service`） |
| `usbui/src/selftest.rs` | `SelfTest.cs`（`--self-test` 5 项，写 `%TEMP%\usbdrive-editor-selftest-*.log`） |

前端交互改动（按需求，样式/图标不变）：
- 设备表新增行内“目标盘符”下拉，选中即写规则并保存、重启服务、刷新；不再有底部目标盘符栏；
- 规则表的启用/删除、设置页开关均为即改即存 + 自动重启服务，去掉“保存并重启服务/放弃修改/保存设置”按钮和规则导入。

验证：
- `usbconfigeditor.exe --self-test`（`USBDRIVEMANAGER_DATA=m1/editor-testdata`）5/5 PASS；
- `--smoke <file>`（冒烟模式：等页面首发 4 个查询全部收到宿主响应后写文件退出）：
  `getStatus/listDevices/loadConfig/listVolumes` 全部 `ok=true`（WebView2 → 自定义协议 → 前端 → IPC → 宿主 → evaluate_script 回推全链路打通）。

排障记录与本地补丁：
- `vendor/wry` 为 wry 0.58.2 本地补丁（`m1/Cargo.toml` 的 `[patch.crates-io]`）：
  `add_script_to_execute_on_document_created` 由“无限期等待完成回调”改为“最多等 5 秒”，
  避免 WebView2 浏览器进程启动失败时 `build()` 永久卡死（表现为窗口不出现、无报错）。
- 在本机 agent 进程树里启动时，Chromium 沙箱子进程会崩溃（浏览器/GPU 进程连带退出，页面停在 about:blank），
  需设 `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS=--no-sandbox` 才能加载页面；系统里其它 WebView2 程序（OneDrive 等）
  沙箱正常，说明是 agent 运行环境（作业对象/令牌）限制，**不要**把 `--no-sandbox` 写进产品代码。
  用户正常双击/开机启动时应按默认沙箱运行。
- 待用户侧实测：安装/卸载服务与 ACL、账号创建、真实桌面双击启动界面。

## 提权与发布（0.3.0）

- 0.2.7 编辑器用 `app.manifest` 声明 `requireAdministrator`；Rust 版初期漏了这份清单，
  导致普通双击运行时不是管理员：改盘符、写 `ProgramData` 配置后重启服务、安装/卸载服务、创建账号全部被拒
  （表现就是“选了盘符没保存 / 没有保存功能”）。
- 现已补齐 `usbui/build.rs`：用 Windows SDK `rc.exe` 编译 `usbui/assets/app.ico`（沿用 0.2.7 图标）
  并通过链接参数嵌入 `/MANIFESTUAC:level='requireAdministrator'`（清单文件 `usbui/assets/usbconfigeditor.exe.manifest`
  保留 Win10/11 兼容性声明）。链接后 exe 内含 `requireAdministrator`，双击即弹 UAC。
- 发布：
  - `m1\deploy\publish.ps1`：构建前端 → `cargo build --release -p usbui -p usbsvc` →
    组装 `m1\dist\UsbConfigEditor.exe` + `m1\dist\service\UsbDriveService.exe`（服务二进制原名 `usbservice.exe`，发布时改名）。
  - `m1\deploy\usborder.iss` + `m1\deploy\build-inno.ps1`：Inno Setup 6/7 编译安装包（AppId 与 0.2.7 相同，可直接覆盖升级）。
  - 已产出：`m1\release\USBOrder-0.3.0-setup.exe`（约 2.9 MB）。

## 安装包启动项修正（0.3.0）

- 首版安装包安装完成后勾选“启动 USB 盘符管理器”报 `CreateProcess failed; code 740`：
  `[Run]` 默认用 `CreateProcess`，而 `UsbConfigEditor.exe` 清单为 `requireAdministrator`，
  该 API 不接受需要提升的目标（740 = ERROR_ELEVATION_REQUIRED）。
- `deploy/usborder.iss` 的 `[Run]` 已补 `shellexec` 标志，改走 `ShellExecuteEx` 由系统弹 UAC 拉起见界面；
  桌面/开始菜单快捷方式双击本来就走 ShellExecute，不受影响。重编后安装包仍为 `release\USBOrder-0.3.0-setup.exe`。

## 设备行内交互修正（0.3.0 安装包 11:21 重编）

- 设备表行内「目标盘符」下拉：未命中规则时**默认显示当前自动分配的盘符**（如 `I: 当前`），不再显示占位符“指定盘符…”；
  命中规则时显示规则目标（下拉选项标注 当前 / 目标 / 占用中 / 空闲）。
- 下拉右侧新增**「保存」按钮**（即用户截图红圈位置）：选择只改草稿，点击「保存」才执行 `assignLetter` + 写入/更新规则 +
  保存配置并自动重启服务；未改动或已与规则一致时按钮置灰。规则表与设置页仍为即改即存。
- `deploy/publish.ps1` 修正：PS 5.1 下 cargo/npm 写 stderr 会被 `ErrorActionPreference=Stop` 误判为终止错误，
  现临时放宽并用退出码判断；组装 dist 不再整目录删除（避免删到预览中的 exe），改为 `-Force` 覆盖。

## 独立运行性（0.3.0 增补）

- 初版 release exe 动态链接了 `VCRUNTIME140.dll`（VC++ 2015–2022 可再发行组件），干净机器上可能缺少；
  已新增 `m1/.cargo/config.toml` 对 `x86_64-pc-windows-msvc` 设置 `-C target-feature=+crt-static`，静态链接 CRT。
  重编后 `dist\UsbConfigEditor.exe` 与 `dist\service\UsbDriveService.exe` 的导入表只剩 Windows 系统 DLL（kernel32/user32/combase 等）。
- 安装包（Inno Setup，`PrivilegesRequired=admin`、`MinVersion=10.0`、x64）自带编辑器（前端已 rust-embed 内嵌）与服务 exe，
  不依赖 `.NET`、`VC++ Redistributable`、也不依赖 m1 工作区目录。
- 唯一外部前提：**WebView2 Runtime**（Windows 11 内置；Windows 10 装了新版 Edge 一般也有，与 0.2.7 相同）；
  以及 `UsbConfigEditor.exe` 需要管理员（UAC 提权）。
