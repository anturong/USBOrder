//! 编译 Windows 资源：应用图标（沿用 0.2.7 的 app.ico）与提权清单
//! （requireAdministrator，与 0.2.7 编辑器一致——改盘符 / 服务安装卸载 / 账号创建都需要管理员权限）。
//!
//! 不依赖 winresource（它要调 reg.exe 找 SDK，可能被安全策略拦截），
//! 这里直接扫描 Windows Kits 目录找 rc.exe，并把 manifest 通过链接参数嵌入。

use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn find_rc() -> Option<PathBuf> {
    if let Ok(exe) = std::env::var("RC_EXE") {
        let path = PathBuf::from(exe);
        if path.is_file() {
            return Some(path);
        }
    }

    let kits = std::env::var("WindowsSdkDir")
        .map(PathBuf::from)
        .ok()
        .filter(|path| path.is_dir())
        .or_else(|| {
            [
                r"C:\Program Files (x86)\Windows Kits\10",
                r"C:\Program Files\Windows Kits\10",
            ]
            .iter()
            .map(PathBuf::from)
            .find(|path| path.is_dir())
        })?;

    let bin = kits.join("bin");
    let mut versions: Vec<PathBuf> = fs::read_dir(&bin)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .collect();
    versions.sort();
    versions.reverse();

    for version in versions {
        let rc = version.join("x64").join("rc.exe");
        if rc.is_file() {
            return Some(rc);
        }
    }
    None
}

fn main() {
    println!("cargo:rerun-if-changed=assets/app.ico");
    println!("cargo:rerun-if-changed=assets/usbconfigeditor.exe.manifest");
    println!("cargo:rerun-if-env-changed=RC_EXE");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap());

    // 图标：rc.exe 编译 .rc 成 .res，再交给链接器。
    let icon = manifest_dir.join("assets").join("app.ico");
    let rc_file = out_dir.join("usbconfigeditor.rc");
    let res_file = out_dir.join("usbconfigeditor.res");
    // RC 字符串里反斜杠是转义符，路径统一用正斜杠。
    let icon_text = icon.display().to_string().replace('\\', "/");
    fs::write(&rc_file, format!("1 ICON \"{icon_text}\"\n")).expect("写入 .rc 失败");

    let rc_exe = find_rc().expect("找不到 Windows SDK 的 rc.exe（可用环境变量 RC_EXE 指定）");
    let status = Command::new(&rc_exe)
        .arg("/nologo")
        .arg("/fo")
        .arg(&res_file)
        .arg(&rc_file)
        .status()
        .expect("运行 rc.exe 失败");
    if !status.success() {
        panic!("rc.exe 编译资源失败：{status}");
    }
    println!("cargo:rustc-link-arg-bins={}", res_file.display());

    // 提权清单：链接器默认 UAC 片段是 asInvoker，这里覆盖为 requireAdministrator
    // （与 0.2.7 的 app.manifest 一致），并把兼容性清单一起嵌入。
    let manifest = manifest_dir
        .join("assets")
        .join("usbconfigeditor.exe.manifest");
    println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
    println!("cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}", manifest.display());
    println!("cargo:rustc-link-arg-bins=/MANIFESTUAC:level='requireAdministrator' uiAccess='false'");
}
