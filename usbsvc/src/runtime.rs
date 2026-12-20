//! 运行时：把监听、去抖、定时巡检与工作线程串起来。
//! 对应 ServiceHost.cs 的 Start / HandleAsync / Dispose 与 VolumeChangeWatcher.cs。

use std::collections::BTreeSet;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use usbcore::{LetterAssignResult, LetterAssigner, UsbDiskInfo, VolumeInspector, VolumeOccupant};
use usbwin::volume::logical_drive_mask;
use usbwin::{SystemInspector, WindowsLetterAssigner};

use crate::host::{Host, ServiceEnv};
use crate::log::{ServiceLog, SharedLog};
use crate::notify::WtsNotifier;
use crate::watcher::{start_watcher, VolumeEvent, WatcherHandle};

/// 兜底巡检间隔：覆盖“插上了但没拿到盘符、因此没有卷事件”的情况。
pub const RECONCILE_INTERVAL: Duration = Duration::from_secs(10);

/// 插入事件去抖等待：接触不良 / 供电不足时 Windows 会连续涌来插入事件。
pub const ARRIVAL_DEBOUNCE: Duration = Duration::from_millis(1500);

/// 生产环境：实时调用 usbwin 枚举层（与 0.2.7 直接 new WMI 枚举器对应）。
pub struct SystemEnv;

impl VolumeInspector for SystemEnv {
    fn inspect(&self, letter: char) -> VolumeOccupant {
        SystemInspector::capture().inspect(letter)
    }
}

impl ServiceEnv for SystemEnv {
    fn describe_all_disks(&self) -> Result<Vec<String>, String> {
        Ok(SystemInspector::capture().snapshot().describe_all_disks())
    }

    fn usb_disks(&self) -> Result<Vec<UsbDiskInfo>, String> {
        Ok(SystemInspector::capture().snapshot().usb_disks())
    }

    fn used_letters(&self) -> BTreeSet<char> {
        let mask = logical_drive_mask();
        (0..26u8)
            .filter(|index| mask & (1u32 << index) != 0)
            .map(|index| (b'A' + index) as char)
            .collect()
    }
}

enum LoopMsg {
    Process { reason: String, verbose: bool },
    Stop,
}

/// WindowsLetterAssigner 内部持有裸句柄（Mutex），但所有加锁/解锁都在同一次调用内完成，
/// 句柄本身进程内有效；在启动前移到工作线程安全。
struct SendAssigner(WindowsLetterAssigner);

unsafe impl Send for SendAssigner {}

impl LetterAssigner for SendAssigner {
    fn assign(&mut self, target_letter: char, current_letter: Option<char>) -> LetterAssignResult {
        self.0.assign(target_letter, current_letter)
    }

    fn assign_volume(&mut self, volume_id: &str, target_letter: char) -> LetterAssignResult {
        self.0.assign_volume(volume_id, target_letter)
    }

    fn remove_volume(&mut self, volume_id: &str) -> LetterAssignResult {
        self.0.remove_volume(volume_id)
    }
}

/// 运行中的服务实例；`stop()` 之后所有线程退出。
pub struct Runtime {
    proc_tx: Sender<LoopMsg>,
    timer_stop_tx: Sender<()>,
    worker: Option<JoinHandle<()>>,
    timer: Option<JoinHandle<()>>,
    debounce: Option<JoinHandle<()>>,
    watcher: Option<WatcherHandle>,
    log: SharedLog,
}

impl Runtime {
    /// 启动服务主机（控制台模式 / SCM 服务模式共用）。失败时返回错误文本。
    pub fn start(console: bool) -> Result<Self, String> {
        let log: SharedLog = Arc::new(ServiceLog::new(console));

        let mut host = Host::new(
            SystemEnv,
            SendAssigner(WindowsLetterAssigner::new()),
            WtsNotifier::new(log.clone()),
            log.clone(),
        );
        host.start();

        let (proc_tx, proc_rx) = mpsc::channel::<LoopMsg>();
        let worker = thread::Builder::new()
            .name("UsbDriveService.Worker".to_string())
            .spawn(move || {
                while let Ok(message) = proc_rx.recv() {
                    match message {
                        LoopMsg::Process { reason, verbose } => host.process(&reason, verbose),
                        LoopMsg::Stop => {
                            host.stop();
                            break;
                        }
                    }
                }
            })
            .map_err(|error| error.to_string())?;

        // 服务重启时已经插着的盘也要处理一遍。
        let _ = proc_tx.send(LoopMsg::Process {
            reason: "启动扫描".to_string(),
            verbose: true,
        });

        let (watcher, debounce) = match start_watcher() {
            Ok((handle, event_rx)) => {
                log.info("已订阅卷设备通知（插入/拔出）");
                let debounce = spawn_debounce(event_rx, proc_tx.clone(), log.clone())?;
                (Some(handle), Some(debounce))
            }
            Err(error) => {
                log.error(&format!("卷设备通知订阅失败：{error}"));
                (None, None)
            }
        };

        // 兜底巡检：10 秒一次，verbose=false 以免刷屏。
        let (timer_stop_tx, timer_stop_rx) = mpsc::channel::<()>();
        let timer_tx = proc_tx.clone();
        let timer = thread::Builder::new()
            .name("UsbDriveService.Reconcile".to_string())
            .spawn(move || loop {
                match timer_stop_rx.recv_timeout(RECONCILE_INTERVAL) {
                    Err(RecvTimeoutError::Timeout) => {
                        if timer_tx
                            .send(LoopMsg::Process {
                                reason: "定时巡检".to_string(),
                                verbose: false,
                            })
                            .is_err()
                        {
                            break;
                        }
                    }
                    _ => break,
                }
            })
            .map_err(|error| error.to_string())?;

        Ok(Self {
            proc_tx,
            timer_stop_tx,
            worker: Some(worker),
            timer: Some(timer),
            debounce,
            watcher,
            log,
        })
    }

    /// 停止并等待所有线程退出，重复调用安全。
    pub fn stop(&mut self) {
        let _ = self.timer_stop_tx.send(());
        if let Some(timer) = self.timer.take() {
            let _ = timer.join();
        }

        // 停掉监听线程会关闭事件通道，去抖线程随之退出。
        if let Some(watcher) = self.watcher.take() {
            watcher.stop();
        }
        if let Some(debounce) = self.debounce.take() {
            let _ = debounce.join();
        }

        let _ = self.proc_tx.send(LoopMsg::Stop);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }

    pub fn log(&self) -> &SharedLog {
        &self.log
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        self.stop();
    }
}

fn spawn_debounce(
    event_rx: mpsc::Receiver<VolumeEvent>,
    proc_tx: Sender<LoopMsg>,
    log: SharedLog,
) -> Result<JoinHandle<()>, String> {
    thread::Builder::new()
        .name("UsbDriveService.Debounce".to_string())
        .spawn(move || {
            let mut deadline: Option<Instant> = None;

            loop {
                let event = match deadline {
                    Some(at) => {
                        let now = Instant::now();
                        if now >= at {
                            let _ = proc_tx.send(LoopMsg::Process {
                                reason: "插入事件(去抖)".to_string(),
                                verbose: true,
                            });
                            deadline = None;
                            continue;
                        }

                        match event_rx.recv_timeout(at - now) {
                            Ok(event) => event,
                            Err(RecvTimeoutError::Timeout) => continue,
                            Err(RecvTimeoutError::Disconnected) => break,
                        }
                    }
                    None => match event_rx.recv() {
                        Ok(event) => event,
                        Err(_) => break,
                    },
                };

                match event {
                    VolumeEvent::Arrival(name) => {
                        log.info(&format!(
                            "插入事件：{name}，去抖等待 1.5s（设备稳定后再扫描）"
                        ));
                        // 只保留最后一次事件，等设备安静 1.5s 再扫描一遍。
                        deadline = Some(Instant::now() + ARRIVAL_DEBOUNCE);
                    }
                    VolumeEvent::Removal(name) => {
                        // 拔盘只记日志，不触发任何分配动作。
                        log.info(&format!("拔出事件：{name}"));
                    }
                }
            }
        })
        .map_err(|error| error.to_string())
}
