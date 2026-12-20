//! WebView ↔ Rust 的最小 JSON-RPC 桥（移植 0.2.7 `EditorBridge.cs`）。
//!
//! 前端 `postMessage({id, method, params})`，宿主回 `{id, ok, result|error}`；
//! 方法名、参数、返回字段与 C# 版逐一对齐。

use std::collections::HashSet;
use std::process::Command;

use serde_json::{json, Value};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

use usbcore::config::{config_file, log_directory, ConfigStore};
use usbcore::engine::{AssignmentAction, LetterAssigner};
use usbcore::DriveLetters;
use usbcore::identity::SerialRules;
use usbcore::{AppConfig, ConfigValidator, DriveRule, ValidationSeverity};
use usbwin::volume::logical_drive_mask;
use usbwin::{SystemInspector, SystemSnapshot, WindowsLetterAssigner};

use crate::{account, payload, service};

pub fn dispatch(method: &str, params: Option<&Value>) -> Result<Value, String> {
    match method {
        "getStatus" => Ok(get_status()),
        "listDevices" => list_devices(),
        "listVolumes" => Ok(list_volumes()),
        "loadConfig" => load_config(),
        "saveConfig" => save_config(params),
        "assignLetter" => assign_letter(params),
        "installService" => install_service(params),
        "uninstallService" => uninstall_service(),
        "startService" => start_service(),
        "stopService" => stop_service(),
        "openFolder" => open_folder(params),
        other => Err(format!("未知方法：{other}")),
    }
}

fn param_str<'a>(params: Option<&'a Value>, key: &str) -> &'a str {
    params
        .and_then(|value| value.get(key))
        .and_then(Value::as_str)
        .unwrap_or("")
}

fn param_bool(params: Option<&Value>, key: &str, default: bool) -> bool {
    params
        .and_then(|value| value.get(key))
        .and_then(Value::as_bool)
        .unwrap_or(default)
}

fn try_load_config() -> Option<AppConfig> {
    ConfigStore::new().load().ok()
}

fn try_enumerate() -> Vec<usbcore::UsbDiskInfo> {
    let snapshot = SystemSnapshot::capture();
    snapshot.usb_disks()
}

// ---------------- 查询 ----------------

fn get_status() -> Value {
    let installed = service::is_installed();
    let rule_count = try_load_config().map(|config| config.rules.len()).unwrap_or(0);

    json!({
        "installed": installed,
        "state": service::status_string(),
        "exePath": service::installed_exe_path().to_string_lossy(),
        "account": service::read_service_account(),
        "configPath": config_file().to_string_lossy(),
        "logPath": log_directory().to_string_lossy(),
        "ruleCount": rule_count,
    })
}

fn map_status(action: AssignmentAction) -> &'static str {
    match action {
        AssignmentAction::Assign => "ready",
        AssignmentAction::SkipAlreadyAssigned => "assigned",
        AssignmentAction::RefuseCompetition => "competition",
        AssignmentAction::RefuseConflict => "conflict",
        AssignmentAction::RefuseInvalidLetter => "error",
        _ => "unmanaged",
    }
}

fn list_devices() -> Result<Value, String> {
    let config = ConfigStore::new()
        .load()
        .map_err(|error| error.to_string())?;
    let inspector = SystemInspector::capture();
    let disks = inspector.snapshot().usb_disks();
    let engine = usbcore::AssignmentEngine::new(&inspector);

    let mut items = Vec::new();
    for disk in disks {
        let decision = engine.decide(&disk, &config);
        let volume_id = disk
            .partitions
            .iter()
            .find(|partition| !partition.volume_id.is_empty())
            .map(|partition| partition.volume_id.clone())
            .unwrap_or_default();

        items.push(json!({
            "id": disk.pnp_device_id,
            "name": disk.model,
            "vid": disk.identity.vid,
            "pid": disk.identity.pid,
            "serial": if disk.identity.has_usable_serial() { disk.identity.serial.clone() } else { String::new() },
            "serialUsable": disk.identity.has_usable_serial(),
            "letters": disk.letters().map(|letter| letter.to_string()).collect::<Vec<_>>(),
            "volumeId": volume_id,
            "partitions": disk.partitions.len(),
            "sizeBytes": disk.size_bytes,
            "status": map_status(decision.action),
            "note": decision.message,
            "targetLetter": decision.target_letter.map(|letter| letter.to_string()).unwrap_or_default(),
        }));
    }

    let mask = logical_drive_mask();
    let used_letters: Vec<String> = (0..26u8)
        .filter(|index| mask & (1u32 << index) != 0)
        .map(|index| ((b'A' + index) as char).to_string())
        .collect();

    Ok(json!({
        "devices": items,
        "usedLetters": used_letters,
    }))
}

fn list_volumes() -> Value {
    let snapshot = SystemSnapshot::capture();
    let volumes: Vec<Value> = snapshot
        .all_volumes()
        .into_iter()
        .map(|volume| {
            json!({
                "letter": volume.letter.to_string(),
                "driveType": volume.drive_type,
                "label": volume.label,
                "sizeBytes": volume.size_bytes,
                "freeBytes": volume.free_bytes,
                "isUsb": volume.is_usb_disk,
                "diskModel": volume.disk_model,
                "fileSystem": volume.file_system,
            })
        })
        .collect();

    json!({ "volumes": volumes })
}

fn load_config() -> Result<Value, String> {
    let config = ConfigStore::new()
        .load()
        .map_err(|error| error.to_string())?;
    let devices = try_enumerate();

    let rules: Vec<Value> = config
        .rules
        .iter()
        .map(|rule| {
            // 名称统一用当前设备的型号：上下两处（设备表 / 规则表）对同一台盘显示同一个名字。
            let matched = devices
                .iter()
                .find(|device| rule.matches(&device.identity))
                .map(|device| device.model.clone());

            json!({
                "id": rule.id,
                "name": matched.unwrap_or_else(|| rule.name.clone()),
                "vid": rule.vid,
                "pid": rule.pid,
                "serial": rule.serial,
                "target": rule.target_letter.to_string(),
                "enabled": rule.enabled,
            })
        })
        .collect();

    Ok(json!({
        "hideEfiPartitions": config.hide_efi_partitions,
        "hideUnrecognizedPartitions": config.hide_unrecognized_partitions,
        "rules": rules,
    }))
}

// ---------------- 命令 ----------------

fn save_config(params: Option<&Value>) -> Result<Value, String> {
    let mut config = AppConfig::default();
    config.hide_efi_partitions = param_bool(params, "hideEfiPartitions", true);
    config.hide_unrecognized_partitions = param_bool(params, "hideUnrecognizedPartitions", true);

    if let Some(rules) = params.and_then(|value| value.get("rules")).and_then(Value::as_array) {
        for node in rules {
            let mut rule = DriveRule::default();
            rule.id = node
                .get("id")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or(rule.id);
            rule.name = node
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            rule.vid = node.get("vid").and_then(Value::as_str).unwrap_or("").to_string();
            rule.pid = node.get("pid").and_then(Value::as_str).unwrap_or("").to_string();
            rule.serial = node
                .get("serial")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            rule.target_letter = parse_letter(node.get("target").and_then(Value::as_str));
            rule.enabled = node.get("enabled").and_then(Value::as_bool).unwrap_or(true);
            config.rules.push(rule);
        }
    }

    // 保存时把名称对齐到当前设备型号（插着的设备），保证配置里的名字和设备表一致。
    let devices = try_enumerate();
    for rule in &mut config.rules {
        if let Some(matched) = devices
            .iter()
            .find(|device| rule.matches(&device.identity))
        {
            rule.name = matched.model.clone();
        }
    }

    // 同指纹重复规则没有意义，保存时去重（保留第一条），并提示。
    let mut deduped: Vec<DriveRule> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for rule in config.rules.iter().cloned() {
        let key = format!(
            "{}|{}|{}",
            rule.vid,
            rule.pid,
            SerialRules::normalize(&rule.serial)
        )
        .to_lowercase();
        if seen.insert(key) {
            deduped.push(rule);
        }
    }

    let removed_duplicates = config.rules.len() - deduped.len();
    config.rules = deduped;

    let issues = ConfigValidator::validate(&config);
    let errors: Vec<&str> = issues
        .iter()
        .filter(|issue| issue.severity == ValidationSeverity::Error)
        .map(|issue| issue.message.as_str())
        .collect();

    if !errors.is_empty() {
        return Err(errors.join("\r\n"));
    }

    ConfigStore::new()
        .save(&config)
        .map_err(|error| error.to_string())?;

    let restart = param_bool(params, "restart", true);
    let mut restarted = false;
    if restart && service::is_installed() {
        service::stop()?;
        service::start()?;
        restarted = true;
    }

    let mut warnings: Vec<String> = issues
        .iter()
        .filter(|issue| issue.severity == ValidationSeverity::Warning)
        .map(|issue| issue.message.clone())
        .collect();
    if removed_duplicates > 0 {
        warnings.insert(
            0,
            format!("已自动忽略 {removed_duplicates} 条重复指纹的规则。"),
        );
    }

    Ok(json!({
        "saved": true,
        "restarted": restarted,
        "warnings": warnings,
    }))
}

fn assign_letter(params: Option<&Value>) -> Result<Value, String> {
    let device_id = param_str(params, "deviceId");
    let letter_text = param_str(params, "letter");
    let force = param_bool(params, "force", false);

    let Some(letter) = DriveLetters::try_normalize(letter_text) else {
        return Err(format!("盘符不合法：{letter_text}"));
    };

    let snapshot = SystemSnapshot::capture();
    let disks = snapshot.usb_disks();
    if !disks.iter().any(|disk| disk.pnp_device_id == device_id) {
        return Err("设备已不在线，请刷新后重试。".to_string());
    }

    let occupant = snapshot.inspect(letter);
    if occupant.exists && !force {
        return Err(format!("{letter}: 已被 {} 占用。", occupant.description));
    }

    let config = try_load_config().unwrap_or_default();

    let disk = disks
        .iter()
        .find(|disk| disk.pnp_device_id == device_id)
        .expect("上面已确认存在");

    let volume_id = disk
        .partitions
        .iter()
        .filter(|partition| {
            !(config.hide_efi_partitions && partition.is_efi())
                && !(config.hide_unrecognized_partitions && partition.is_unrecognized())
        })
        .find(|partition| !partition.volume_id.is_empty())
        .map(|partition| partition.volume_id.clone())
        .ok_or_else(|| "该设备没有可用的卷（可能未分区或未格式化）。".to_string())?;

    let mut assigner = WindowsLetterAssigner::new();
    let result = assigner.assign_volume(&volume_id, letter);
    if !result.success {
        return Err(result.message);
    }

    Ok(json!({
        "assigned": true,
        "letter": letter.to_string(),
        "message": result.message,
    }))
}

fn install_service(params: Option<&Value>) -> Result<Value, String> {
    let mode = {
        let value = param_str(params, "mode");
        if value.is_empty() {
            "existing".to_string()
        } else {
            value.to_string()
        }
    };
    let account_name = param_str(params, "account").trim().to_string();
    let password = param_str(params, "password").to_string();

    if account_name.is_empty() {
        return Err("账号不能为空。".to_string());
    }
    if password.is_empty() {
        return Err("密码不能为空。".to_string());
    }

    service::stop()?;
    let executable = payload::prepare_install_files()?;
    let mut warnings: Vec<String> = Vec::new();

    if mode.eq_ignore_ascii_case("create") {
        if password.chars().count() < 12 {
            return Err("新建账号的密码至少 12 位。".to_string());
        }

        if account::exists(&account_name) {
            return Err("该账号已存在。请改用“使用已有账号”，或换一个账号名。".to_string());
        }

        account::ensure_account(&account_name, &password)?;
        account::ensure_administrators(&account_name)?;
        account::grant_service_logon_right(&account_name)?;
        account::deny_interactive_logon(&account_name)?;
        account::ensure_data_directory_acl(&account_name)?;

        service::install(
            &executable,
            &account::domain_account(&account_name),
            &password,
        )?;
    } else {
        if !account::exists(&account_name) {
            return Err(format!(
                "本机不存在账号 {account_name}。请检查拼写，或改用“新建专用账号”。"
            ));
        }

        account::validate_logon(&account_name, &password)?;

        if !account::is_administrator(&account_name) {
            return Err("该账号不在 Administrators 组。改盘符需要管理员权限，请先把它加入该组。"
                .to_string());
        }

        if !account::password_never_expires(&account_name) {
            warnings.push("该账号密码未设为“永不过期”，密码到期后服务会启动失败。".to_string());
        }

        // 已有账号只补授服务登录权，绝不修改它的密码或标志位。
        account::grant_service_logon_right(&account_name)?;
        account::ensure_data_directory_acl(&account_name)?;

        service::install(
            &executable,
            &account::domain_account(&account_name),
            &password,
        )?;
    }

    service::start()?;
    Ok(json!({
        "installed": true,
        "mode": mode,
        "warnings": warnings,
    }))
}

fn uninstall_service() -> Result<Value, String> {
    service::uninstall()?;
    Ok(json!({ "installed": false }))
}

fn start_service() -> Result<Value, String> {
    service::start()?;
    Ok(json!({ "state": service::status_string() }))
}

fn stop_service() -> Result<Value, String> {
    service::stop()?;
    Ok(json!({ "state": service::status_string() }))
}

fn open_folder(params: Option<&Value>) -> Result<Value, String> {
    let path = param_str(params, "path");
    let path_buf = std::path::Path::new(path);

    if path_buf.is_dir() {
        Command::new("explorer.exe")
            .arg(path)
            .spawn()
            .map_err(|error| error.to_string())?;
    } else if path_buf.is_file() {
        let operation = usbwin::sys::to_wide("open");
        let target = usbwin::sys::to_wide(path);
        let result = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                operation.as_ptr(),
                target.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            )
        };
        if (result as isize) <= 32 {
            return Err(format!("打开文件失败：{path}"));
        }
    } else {
        return Err(format!("路径不存在：{path}"));
    }

    Ok(json!({ "opened": true }))
}

fn parse_letter(text: Option<&str>) -> char {
    text.and_then(DriveLetters::try_normalize).unwrap_or('F')
}
