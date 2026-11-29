//! 全局热键：`RegisterHotKey` + 专用消息线程（无插件、无钩子）。
//!
//! 只注册一个组合键，不安装键盘钩子（钩子会被杀软视为键盘记录，见 docs/ANTIVIRUS.md）。
//! 回调在热键线程上执行，宿主应只做“唤出窗口”这类轻量动作。

use std::sync::mpsc;

use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
    MOD_SHIFT, MOD_WIN,
};
use windows::Win32::UI::WindowsAndMessaging::{GetMessageW, MSG, WM_HOTKEY};

use crate::ShellError;

/// 解析 `Ctrl+Alt+E` 这类文本，返回 (修饰键, 虚拟键码)。
pub fn parse(spec: &str) -> Option<(u32, u32)> {
    let mut mods = 0u32;
    let mut vk = None;
    for part in spec.split('+').map(|p| p.trim().to_ascii_lowercase()) {
        match part.as_str() {
            "ctrl" | "control" => mods |= MOD_CONTROL.0,
            "alt" => mods |= MOD_ALT.0,
            "shift" => mods |= MOD_SHIFT.0,
            "win" | "super" | "meta" => mods |= MOD_WIN.0,
            "space" => vk = Some(0x20),
            "`" | "backquote" => vk = Some(0xC0),
            k if k.len() == 1 && k.as_bytes()[0].is_ascii_alphanumeric() => {
                vk = Some(k.as_bytes()[0].to_ascii_uppercase() as u32)
            }
            k if k.starts_with('f') && k[1..].parse::<u32>().is_ok_and(|n| (1..=24).contains(&n)) => {
                vk = Some(0x6F + k[1..].parse::<u32>().unwrap())
            }
            _ => return None,
        }
    }
    // 必须带修饰键，避免抢占普通按键。
    if mods == 0 {
        return None;
    }
    vk.map(|v| (mods, v))
}

/// 注册全局热键。成功后热键线程常驻，按下时调用 `on_press`。
/// 组合键已被其他程序占用时返回错误（不静默失败）。
pub fn register(spec: &str, on_press: Box<dyn Fn() + Send>) -> Result<(), ShellError> {
    let (mods, vk) = parse(spec).ok_or_else(|| ShellError::Os(format!("无法识别的热键：{spec}")))?;
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("global-hotkey".into())
        .spawn(move || {
            let ok = unsafe {
                RegisterHotKey(None, 1, HOT_KEY_MODIFIERS(mods | MOD_NOREPEAT.0), vk)
            };
            let failed = ok.is_err();
            let _ = tx.send(ok.map_err(|e| e.message()));
            if failed {
                return;
            }
            let mut msg = MSG::default();
            while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
                if msg.message == WM_HOTKEY {
                    on_press();
                }
            }
            let _ = unsafe { UnregisterHotKey(None, 1) };
        })
        .map_err(|e| ShellError::Os(e.to_string()))?;
    match rx.recv() {
        Ok(Ok(())) => Ok(()),
        Ok(Err(m)) => Err(ShellError::Os(format!("热键 {spec} 注册失败（可能已被占用）：{m}"))),
        Err(_) => Err(ShellError::Os("热键线程异常退出".into())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_common_specs() {
        assert_eq!(parse("Ctrl+Alt+E"), Some((MOD_CONTROL.0 | MOD_ALT.0, b'E' as u32)));
        assert_eq!(parse("win+shift+f1"), Some((MOD_WIN.0 | MOD_SHIFT.0, 0x70)));
        assert_eq!(parse("Alt+Space"), Some((MOD_ALT.0, 0x20)));
        assert_eq!(parse("E"), None, "必须有修饰键");
        assert_eq!(parse("Ctrl+Nope"), None);
    }
}
