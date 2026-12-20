//! config.json 读写与固定路径约定。移植自 ConfigStore.cs 与 AppPaths.cs。

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use crate::identity::SerialRules;
use crate::model::AppConfig;

const DATA_DIR_ENV: &str = "USBDRIVEMANAGER_DATA";
const DEFAULT_DATA_FOLDER_NAME: &str = "UsbDriveManager";

/// 固定路径约定：配置与日志统一放在 ProgramData\UsbDriveManager。
/// 环境变量 `USBDRIVEMANAGER_DATA` 可覆盖根目录（测试/绿色部署用）。
pub fn data_directory() -> PathBuf {
    if let Ok(overridden) = std::env::var(DATA_DIR_ENV) {
        let trimmed = overridden.trim();
        if !trimmed.is_empty() {
            return std::path::absolute(trimmed).unwrap_or_else(|_| PathBuf::from(trimmed));
        }
    }

    let program_data = std::env::var("ProgramData")
        .unwrap_or_else(|_| r"C:\ProgramData".to_string());
    PathBuf::from(program_data).join(DEFAULT_DATA_FOLDER_NAME)
}

pub fn config_file() -> PathBuf {
    data_directory().join("config.json")
}

pub fn log_directory() -> PathBuf {
    data_directory().join("logs")
}

/// 配置读写失败（对应 C# ConfigException）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigError {
    pub message: String,
}

impl ConfigError {
    fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ConfigError {}

/// config.json 读写：写入走“临时文件 + 覆盖替换”，避免服务读到半截文件。
/// 注意：按方案约定不做热加载，改完配置必须重启服务。
#[derive(Debug, Clone)]
pub struct ConfigStore {
    file_path: PathBuf,
}

impl Default for ConfigStore {
    fn default() -> Self {
        Self::new()
    }
}

impl ConfigStore {
    /// 使用默认路径 ProgramData\UsbDriveManager\config.json。
    pub fn new() -> Self {
        Self {
            file_path: config_file(),
        }
    }

    /// 指定路径（对应 C# `new ConfigStore(filePath)`）；路径会被转为绝对路径。
    pub fn with_path<P: AsRef<Path>>(path: P) -> Self {
        let path = path.as_ref();
        let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
        Self {
            file_path: absolute,
        }
    }

    pub fn file_path(&self) -> &Path {
        &self.file_path
    }

    pub fn exists(&self) -> bool {
        self.file_path.exists()
    }

    pub fn load(&self) -> Result<AppConfig, ConfigError> {
        if !self.file_path.exists() {
            return Ok(AppConfig::create_default());
        }

        let json = fs::read_to_string(&self.file_path).map_err(|_| {
            ConfigError::new(format!(
                "读取配置文件失败：{}",
                self.file_path.display()
            ))
        })?;

        if json.trim().is_empty() {
            return Ok(AppConfig::create_default());
        }

        let cleaned = sanitize_json(&json);
        if cleaned.trim() == "null" {
            return Err(ConfigError::new("配置文件内容为空。"));
        }

        let mut config: AppConfig = serde_json::from_str(&cleaned).map_err(|_| {
            ConfigError::new(format!(
                "配置文件不是合法 JSON：{}",
                self.file_path.display()
            ))
        })?;

        for rule in &mut config.rules {
            rule.vid = rule.vid.trim().to_uppercase();
            rule.pid = rule.pid.trim().to_uppercase();
            rule.serial = SerialRules::normalize(&rule.serial);
            rule.target_letter = rule.target_letter.to_ascii_uppercase();
        }

        Ok(config)
    }

    pub fn save(&self, config: &AppConfig) -> Result<(), ConfigError> {
        if let Some(directory) = self.file_path.parent() {
            if !directory.as_os_str().is_empty() {
                fs::create_dir_all(directory).map_err(|_| {
                    ConfigError::new(format!("写入配置文件失败：{}", self.file_path.display()))
                })?;
            }
        }

        let json = serde_json::to_string_pretty(config)
            .map_err(|_| ConfigError::new("序列化配置失败。"))?;

        let mut temp = self.file_path.clone().into_os_string();
        temp.push(".tmp");
        let temp = PathBuf::from(temp);

        fs::write(&temp, json).map_err(|_| {
            ConfigError::new(format!("写入配置文件失败：{}", self.file_path.display()))
        })?;

        let result = if self.file_path.exists() {
            replace_file(&temp, &self.file_path)
        } else {
            fs::rename(&temp, &self.file_path)
        };

        result.map_err(|_| {
            ConfigError::new(format!("写入配置文件失败：{}", self.file_path.display()))
        })
    }

    /// 首次运行时生成一份空配置（幂等）。
    pub fn load_or_create(&self) -> Result<AppConfig, ConfigError> {
        if !self.file_path.exists() {
            let config = AppConfig::create_default();
            self.save(&config)?;
            return Ok(config);
        }

        self.load()
    }
}

/// 与 C# 的 `File.Replace` 等价：原子替换已存在的目标文件。
#[cfg(windows)]
fn replace_file(temp: &Path, dest: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{
        MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };

    let temp_wide: Vec<u16> = temp
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let dest_wide: Vec<u16> = dest
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let ok = unsafe {
        MoveFileExW(
            temp_wide.as_ptr(),
            dest_wide.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if ok == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(windows))]
fn replace_file(temp: &Path, dest: &Path) -> std::io::Result<()> {
    fs::rename(temp, dest)
}

/// 对齐 C# 的 JsonSerializerOptions（ReadCommentHandling.Skip、AllowTrailingCommas）：
/// 去掉字符串外的 `//`、`/* */` 注释与 `}`/`]` 前多余的尾随逗号。
fn sanitize_json(input: &str) -> String {
    let without_comments = strip_comments(input);
    strip_trailing_commas(&without_comments)
}

fn strip_comments(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut output: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    let mut in_string = false;

    while i < bytes.len() {
        let byte = bytes[i];

        if in_string {
            output.push(byte);
            if byte == b'\\' && i + 1 < bytes.len() {
                output.push(bytes[i + 1]);
                i += 2;
                continue;
            }
            if byte == b'"' {
                in_string = false;
            }
            i += 1;
            continue;
        }

        if byte == b'"' {
            in_string = true;
            output.push(byte);
            i += 1;
            continue;
        }

        if byte == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }

        if byte == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }

        output.push(byte);
        i += 1;
    }

    String::from_utf8(output).unwrap_or_else(|_| input.to_string())
}

fn strip_trailing_commas(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut output: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    let mut in_string = false;

    while i < bytes.len() {
        let byte = bytes[i];

        if in_string {
            output.push(byte);
            if byte == b'\\' && i + 1 < bytes.len() {
                output.push(bytes[i + 1]);
                i += 2;
                continue;
            }
            if byte == b'"' {
                in_string = false;
            }
            i += 1;
            continue;
        }

        if byte == b'"' {
            in_string = true;
            output.push(byte);
            i += 1;
            continue;
        }

        if byte == b',' {
            let mut j = i + 1;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < bytes.len() && (bytes[j] == b'}' || bytes[j] == b']') {
                i += 1;
                continue;
            }
        }

        output.push(byte);
        i += 1;
    }

    String::from_utf8(output).unwrap_or_else(|_| input.to_string())
}
