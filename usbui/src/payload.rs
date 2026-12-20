//! 把服务程序文件复制到 Program Files\UsbDriveManager 后再注册。
//! 移植自 0.2.7 `Services/ServicePayload.cs`。

use std::fs;
use std::path::{Path, PathBuf};

use crate::service;

fn base_directory() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// 优先用编辑器同目录下的 service 子目录，其次用编辑器所在目录。
pub fn resolve_source_directory() -> PathBuf {
    let base = base_directory();
    let sibling = base.join("service");
    if sibling.join("UsbDriveService.exe").is_file() {
        return sibling;
    }
    base
}

fn trim_end_separator(path: &Path) -> String {
    path.to_string_lossy()
        .trim_end_matches(['\\', '/'])
        .to_string()
}

/// 复制服务程序到安装目录；返回安装后的 exe 路径。
pub fn prepare_install_files() -> Result<String, String> {
    let source = resolve_source_directory();
    let source_exe = source.join("UsbDriveService.exe");

    if !source_exe.is_file() {
        return Err(format!(
            "未找到服务程序：{}\n把 UsbDriveService.exe 放在编辑器的 service 子目录，或与编辑器同目录。",
            source_exe.display()
        ));
    }

    let target = service::install_directory();
    fs::create_dir_all(&target).map_err(|error| format!("创建服务目录失败：{error}"))?;

    // 编辑器就是从目标目录的上一级运行时，source 和 target 可能重合，直接跳过复制。
    if trim_end_separator(&source).eq_ignore_ascii_case(&trim_end_separator(&target)) {
        return Ok(target.join("UsbDriveService.exe").to_string_lossy().to_string());
    }

    let mut stack = vec![source.clone()];
    while let Some(directory) = stack.pop() {
        let entries = fs::read_dir(&directory)
            .map_err(|error| format!("读取目录失败：{}（{error}）", directory.display()))?;
        for entry in entries {
            let entry = entry.map_err(|error| error.to_string())?;
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }

            let relative = path.strip_prefix(&source).unwrap_or(&path);
            let destination = target.join(relative);
            if let Some(parent) = destination.parent() {
                fs::create_dir_all(parent)
                    .map_err(|error| format!("创建目录失败：{}（{error}）", parent.display()))?;
            }
            fs::copy(&path, &destination).map_err(|error| {
                format!("复制文件失败：{}\n（{error}）", destination.display())
            })?;
        }
    }

    Ok(target.join("UsbDriveService.exe").to_string_lossy().to_string())
}
