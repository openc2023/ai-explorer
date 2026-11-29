//! 开机启动（当前用户 `HKCU\Software\Microsoft\Windows\CurrentVersion\Run`，无需管理员）
//! 与单实例。
//!
//! 只由用户在设置页显式打开/关闭；值名固定 `AIExplorer`，内容为 `"<exe>" --background`。

use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS, ERROR_FILE_NOT_FOUND};
use windows::Win32::System::Registry::{
    RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ,
};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, IsIconic, SetForegroundWindow, ShowWindow, SW_RESTORE, SW_SHOW,
};

use crate::ShellError;

const RUN_KEY: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const VALUE: PCWSTR = w!("AIExplorer");
pub const BACKGROUND_FLAG: &str = "--background";

/// 启动项里当前登记的命令行（没有则 `None`）。
pub fn registered() -> Option<String> {
    let mut buf = vec![0u16; 2048];
    let mut size = (buf.len() * 2) as u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            RUN_KEY,
            VALUE,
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
    Some(String::from_utf16_lossy(&buf[..n]).trim_end_matches('\0').to_string())
}

/// 启动项是否指向 `exe`（程序移动过位置时视为未启用，设置页会提示重新打开）。
pub fn is_enabled_for(exe: &Path) -> bool {
    registered().is_some_and(|cmd| {
        cmd.to_lowercase().contains(&exe.display().to_string().to_lowercase())
    })
}

pub fn set(enabled: bool, exe: &Path) -> Result<(), ShellError> {
    if enabled {
        let cmd = format!("\"{}\" {BACKGROUND_FLAG}", exe.display());
        let data: Vec<u16> = cmd.encode_utf16().chain([0]).collect();
        unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                RUN_KEY,
                VALUE,
                REG_SZ.0,
                Some(data.as_ptr().cast()),
                (data.len() * 2) as u32,
            )
        }
        .ok()
        .map_err(|e| ShellError::Os(format!("写入启动项失败：{e}")))
    } else {
        let r = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_KEY, VALUE) };
        if r.is_ok() || r == ERROR_FILE_NOT_FOUND {
            Ok(())
        } else {
            Err(ShellError::Os(format!("删除启动项失败：{}", r.to_hresult().message())))
        }
    }
}

/// 单实例：已有实例时把它的主窗口带到前台并返回 `false`（调用方应直接退出）。
/// 互斥体随进程存活，无需释放。
pub fn claim_single_instance(window_title: &str) -> bool {
    let name: Vec<u16> = "Local\\AIExplorer.SingleInstance"
        .encode_utf16()
        .chain([0])
        .collect();
    let handle = unsafe { CreateMutexW(None, true, PCWSTR(name.as_ptr())) };
    let existed = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    if handle.is_err() || !existed {
        // 拿不到互斥体时也照常启动，宁可多开不可打不开。
        std::mem::forget(handle);
        return true;
    }
    let title: Vec<u16> = std::ffi::OsStr::new(window_title)
        .encode_wide()
        .chain([0])
        .collect();
    if let Ok(hwnd) = unsafe { FindWindowW(None, PCWSTR(title.as_ptr())) } {
        unsafe {
            let _ = ShowWindow(hwnd, if IsIconic(hwnd).as_bool() { SW_RESTORE } else { SW_SHOW });
            let _ = SetForegroundWindow(hwnd);
        }
    }
    false
}
