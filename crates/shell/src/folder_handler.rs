//! 文件夹打开方式（只写当前用户 `HKCU\Software\Classes`，不需要管理员，可完全还原）
//! 与单实例之间的“打开路径”转发（命名管道）。
//!
//! 三档：
//! - `off`：不登记任何东西；
//! - `menu`：文件夹/驱动器右键出现“用 AI Explorer 打开”；
//! - `default`：在 `menu` 基础上把它设为 Directory / Drive 的默认动词，双击文件夹、
//!   其他程序“打开文件夹”都会交给本程序。
//!
//! 刻意不碰 `Folder` 类（控制面板、回收站等虚拟文件夹归它管，接管会打不开）。

use std::io::Write;
use std::path::Path;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_PIPE_CONNECTED, HANDLE};
use windows::Win32::Storage::FileSystem::{ReadFile, PIPE_ACCESS_INBOUND};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE,
    PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegGetValueW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_WRITE, REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_REG_SZ,
};
use windows::Win32::UI::Shell::{SHChangeNotify, SHCNE_ASSOCCHANGED, SHCNF_IDLIST};

use crate::ShellError;

const VERB: &str = "AIExplorer";
const CLASSES: [&str; 2] = ["Directory", "Drive"];

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn os(e: impl std::fmt::Display) -> ShellError {
    ShellError::Os(e.to_string())
}

fn read_default(subkey: &str) -> Option<String> {
    let key = wide(subkey);
    let mut buf = vec![0u16; 1024];
    let mut size = (buf.len() * 2) as u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(key.as_ptr()),
            PCWSTR::null(),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    if r.is_err() {
        return None;
    }
    let n = (size as usize / 2).saturating_sub(1).min(buf.len());
    Some(String::from_utf16_lossy(&buf[..n]))
}

/// 写 `subkey` 的值（`name` 为 None 表示默认值）。
fn write_value(subkey: &str, name: Option<&str>, value: &str) -> Result<(), ShellError> {
    let key = wide(subkey);
    let mut h = HKEY::default();
    unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(key.as_ptr()),
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_WRITE,
            None,
            &mut h,
            None,
        )
    }
    .ok()
    .map_err(|e| os(format!("写注册表 {subkey} 失败：{e}")))?;
    let data = wide(value);
    let bytes: &[u8] =
        unsafe { std::slice::from_raw_parts(data.as_ptr().cast(), data.len() * 2) };
    let wname = name.map(wide);
    let r = unsafe {
        RegSetValueExW(
            h,
            wname.as_ref().map(|n| PCWSTR(n.as_ptr())).unwrap_or(PCWSTR::null()),
            None,
            REG_SZ,
            Some(bytes),
        )
    };
    unsafe {
        let _ = RegCloseKey(h);
    }
    r.ok().map_err(|e| os(format!("写注册表 {subkey} 失败：{e}")))
}

fn delete_tree(subkey: &str) -> Result<(), ShellError> {
    let key = wide(subkey);
    let r = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(key.as_ptr())) };
    if r.is_ok() || r == ERROR_FILE_NOT_FOUND {
        Ok(())
    } else {
        Err(os(format!("删除注册表 {subkey} 失败：{}", r.to_hresult().message())))
    }
}

/// 当前档位：`off` / `menu` / `default`。
pub fn mode() -> &'static str {
    let menu = read_default(&format!("Software\\Classes\\Directory\\shell\\{VERB}\\command")).is_some();
    let default = read_default("Software\\Classes\\Directory\\shell").as_deref() == Some(VERB);
    match (menu, default) {
        (true, true) => "default",
        (true, false) => "menu",
        _ => "off",
    }
}

/// 切换档位。`exe` 为本程序路径（便携版移动位置后重新设置即可更新）。
pub fn set_mode(mode: &str, exe: &Path) -> Result<(), ShellError> {
    for class in CLASSES {
        let shell = format!("Software\\Classes\\{class}\\shell");
        let verb = format!("{shell}\\{VERB}");
        if mode == "off" {
            delete_tree(&verb)?;
        } else {
            write_value(&verb, None, "用 AI Explorer 打开")?;
            write_value(&verb, Some("Icon"), &format!("\"{}\",0", exe.display()))?;
            write_value(
                &format!("{verb}\\command"),
                None,
                &format!("\"{}\" \"%1\"", exe.display()),
            )?;
        }
        // 默认动词：只在值是我们自己设的时候清除，避免误删别的程序的设置。
        let current = read_default(&shell);
        if mode == "default" {
            write_value(&shell, None, VERB)?;
        } else if current.as_deref() == Some(VERB) {
            write_value(&shell, None, "")?;
        }
    }
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
    Ok(())
}

// ---------------- 单实例转发：命名管道 ----------------

fn pipe_name() -> String {
    let user = std::env::var("USERNAME").unwrap_or_default();
    format!("\\\\.\\pipe\\AIExplorer.open.{user}")
}

/// 已有实例时把要打开的路径交给它。成功返回 true。
pub fn forward_open(paths: &[String]) -> bool {
    if paths.is_empty() {
        return true;
    }
    for _ in 0..20 {
        if let Ok(mut f) = std::fs::OpenOptions::new().write(true).open(pipe_name()) {
            return f.write_all(paths.join("\n").as_bytes()).is_ok();
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    false
}

/// 首个实例：常驻线程接收转发来的路径。
pub fn serve_open(on_open: Box<dyn Fn(Vec<String>) + Send>) {
    let _ = std::thread::Builder::new().name("open-pipe".into()).spawn(move || {
        let name = wide(&pipe_name());
        loop {
            let pipe = unsafe {
                CreateNamedPipeW(
                    PCWSTR(name.as_ptr()),
                    PIPE_ACCESS_INBOUND,
                    PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                    PIPE_UNLIMITED_INSTANCES,
                    0,
                    64 * 1024,
                    0,
                    None,
                )
            };
            if pipe.is_invalid() {
                return;
            }
            let connected = unsafe { ConnectNamedPipe(pipe, None) }.is_ok()
                || unsafe { windows::Win32::Foundation::GetLastError() } == ERROR_PIPE_CONNECTED;
            if connected {
                let text = read_all(pipe);
                let paths: Vec<String> = text
                    .lines()
                    .map(|l| l.trim().to_string())
                    .filter(|l| !l.is_empty())
                    .collect();
                if !paths.is_empty() {
                    on_open(paths);
                }
            }
            unsafe {
                let _ = DisconnectNamedPipe(pipe);
                let _ = CloseHandle(pipe);
            }
        }
    });
}

fn read_all(pipe: HANDLE) -> String {
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let mut n = 0u32;
        let ok = unsafe { ReadFile(pipe, Some(&mut buf), Some(&mut n), None) }.is_ok();
        if !ok || n == 0 {
            break;
        }
        out.extend_from_slice(&buf[..n as usize]);
        if out.len() > 1 << 20 {
            break;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn pipe_forwarding_delivers_paths() {
        let got = Arc::new(Mutex::new(Vec::<String>::new()));
        let g = got.clone();
        serve_open(Box::new(move |p| g.lock().unwrap().extend(p)));
        assert!(forward_open(&[r"C:\a b".to_string(), r"D:\c".to_string()]));
        for _ in 0..50 {
            if got.lock().unwrap().len() == 2 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(*got.lock().unwrap(), vec![r"C:\a b".to_string(), r"D:\c".to_string()]);
    }
}
