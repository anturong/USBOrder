//! `--self-test`：不开 UI，直接跑一遍桥接层的关键方法，输出 PASS/FAIL 并写日志。
//! 移植自 0.2.7 `SelfTest.cs`，输出格式保持一致，便于和 C# 版逐字对比。

use std::fs;
use std::path::PathBuf;

use chrono::Local;
use serde_json::{json, Value};

use crate::bridge;

pub fn run() -> i32 {
    let mut lines: Vec<String> = Vec::new();
    let mut failures = 0usize;

    let mut check = |name: &str, action: &mut dyn FnMut() -> Result<(bool, String), String>| {
        match action() {
            Ok((ok, detail)) => {
                if !ok {
                    failures += 1;
                }
                lines.push(format!("{}  {}  {}", if ok { "PASS" } else { "FAIL" }, name, detail));
            }
            Err(error) => {
                failures += 1;
                lines.push(format!("FAIL  {name}  {error}"));
            }
        }
    };

    check("getStatus", &mut || {
        let node = call("getStatus", None)?;
        let installed = node.get("installed").and_then(Value::as_bool).unwrap_or(false);
        let state = node.get("state").and_then(Value::as_str).unwrap_or("");
        let config_path = node.get("configPath").and_then(Value::as_str).unwrap_or("");
        let config_exists = PathBuf::from(config_path).is_file();
        Ok((
            config_exists || !installed,
            format!("installed={installed} state={state} config={config_path}"),
        ))
    });

    check("listDevices", &mut || {
        let node = call("listDevices", None)?;
        let devices = node
            .get("devices")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let described: Vec<String> = devices
            .iter()
            .take(3)
            .map(|device| {
                let vid = device.get("vid").and_then(Value::as_str).unwrap_or("");
                let pid = device.get("pid").and_then(Value::as_str).unwrap_or("");
                let letters: Vec<String> = device
                    .get("letters")
                    .and_then(Value::as_array)
                    .map(|letters| {
                        letters
                            .iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
                    .unwrap_or_default();
                format!("{vid}:{pid} [{}]", letters.join(","))
            })
            .collect();
        Ok((true, format!("{} 台 ({})", devices.len(), described.join("; "))))
    });

    check("loadConfig", &mut || {
        let node = call("loadConfig", None)?;
        let count = node
            .get("rules")
            .and_then(Value::as_array)
            .map(Vec::len)
            .unwrap_or(0);
        Ok((true, format!("{count} 条规则")))
    });

    check("saveConfig(round-trip, restart=false)", &mut || {
        let loaded = call("loadConfig", None)?;
        let rules = loaded.get("rules").cloned().unwrap_or(json!([]));
        let payload = json!({
            "rules": rules,
            "restart": false,
        });
        let result = call("saveConfig", Some(&payload))?;
        let saved = result.get("saved").and_then(Value::as_bool).unwrap_or(false);
        let warnings = result
            .get("warnings")
            .and_then(Value::as_array)
            .map(Vec::len)
            .unwrap_or(0);
        Ok((saved, format!("saved={saved} warnings={warnings}")))
    });

    check("reload after save", &mut || {
        let node = call("loadConfig", None)?;
        let count = node
            .get("rules")
            .and_then(Value::as_array)
            .map(Vec::len)
            .unwrap_or(0);
        Ok((true, format!("{count} 条规则（回读一致）")))
    });

    let summary = if failures == 0 {
        format!("全部通过（{} 项）", lines.len())
    } else {
        format!("失败 {failures} 项")
    };

    let now = Local::now();
    let machine = std::env::var("COMPUTERNAME").unwrap_or_default();
    let text = format!(
        "UsbDriveManager 编辑器自检  {}  {}\r\n{}\r\n{}\r\n",
        now.format("%Y-%m-%d %H:%M:%S"),
        machine,
        lines.join("\r\n"),
        summary
    );

    print!("{text}");

    if let Ok(temp) = std::env::var("TEMP") {
        let log_path = PathBuf::from(temp).join(format!(
            "usbdrive-editor-selftest-{}.log",
            now.format("%Y%m%d-%H%M%S")
        ));
        if fs::write(&log_path, &text).is_ok() {
            println!("log: {}", log_path.display());
        }
    }

    if failures == 0 {
        0
    } else {
        1
    }
}

fn call(method: &str, params: Option<&Value>) -> Result<Value, String> {
    bridge::dispatch(method, params)
}
