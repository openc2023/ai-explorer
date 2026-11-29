//! Windows 外壳集成：系统剪贴板（CF_HDROP）与 OLE 拖拽。
//!
//! - 剪贴板读写使用 CF_HDROP（与资源管理器一致），读写都是文件路径列表；
//! - 拖入：注册 `IDropTarget`，从 `IDataObject` 取 CF_HDROP，回调给宿主；
//! - 拖出：用自己的 `IDataObject`（只提供 CF_HDROP）调 `DoDragDrop`，
//!   目标（资源管理器等）按 `DROPEFFECT_COPY`/`MOVE` 执行。
//!
//! 非 Windows 平台返回 [`ShellError::Unsupported`]，调用方据此禁用相关功能。
//! OLE 拖拽依赖窗口句柄与 STA 线程，只能在桌面会话里实机验证；剪贴板逻辑
//! 有单元测试覆盖编码格式。

use std::path::PathBuf;

pub const CF_HDROP: u16 = 15;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShellError {
    Unsupported,
    /// 剪贴板被其他程序占用（OpenClipboard 重试后仍失败）。
    ClipboardBusy,
    Os(String),
}

impl std::fmt::Display for ShellError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unsupported => write!(f, "当前平台不支持系统剪贴板/拖拽"),
            Self::ClipboardBusy => write!(f, "系统剪贴板被其他程序占用"),
            Self::Os(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for ShellError {}

/// DROPFILES 头长度：`pFiles(4) + pt(8) + fNC(4) + fWide(4)`。
const DROPFILES_HEADER: usize = 20;

/// 编码为 Windows CF_HDROP 的 HGLOBAL 内容（DROPFILES + 宽字符路径 + 双 NUL）。
pub fn encode_hdrop(paths: &[PathBuf]) -> Vec<u8> {
    #[cfg(windows)]
    use std::os::windows::ffi::OsStrExt;

    let mut units: Vec<u16> = Vec::new();
    for path in paths {
        // Windows 路径本身就是 UTF-16；非 Windows 上 os_str 也按 UTF-8 转宽字符，
        // 仅用于单元测试与格式校验。
        #[cfg(windows)]
        {
            units.extend(path.as_os_str().encode_wide());
        }
        #[cfg(not(windows))]
        {
            units.extend(path.to_string_lossy().encode_utf16());
        }
        units.push(0);
    }
    units.push(0);

    let mut out = Vec::with_capacity(DROPFILES_HEADER + units.len() * 2);
    out.extend_from_slice(&(DROPFILES_HEADER as u32).to_le_bytes());
    out.extend_from_slice(&0i32.to_le_bytes()); // POINT.x
    out.extend_from_slice(&0i32.to_le_bytes()); // POINT.y
    out.extend_from_slice(&0i32.to_le_bytes()); // fNC = FALSE
    out.extend_from_slice(&1i32.to_le_bytes()); // fWide = TRUE
    for unit in units {
        out.extend_from_slice(&unit.to_le_bytes());
    }
    out
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClipboardContent {
    pub paths: Vec<PathBuf>,
    /// true = 剪切（Preferred DropEffect 为 MOVE）。
    pub moving: bool,
}

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::{
    open_path, read_clipboard, read_clipboard_files, reveal_in_explorer, run_self_elevated,
    write_clipboard_files, write_clipboard_files_effect,
};

#[cfg(windows)]
pub mod drag {
    pub use super::windows::drag::*;
}

/// 系统右键菜单 / 属性对话框（移植自 Keel，见 ctxmenu.rs 文件头）。
#[cfg(windows)]
pub mod ctxmenu;
/// 文件夹默认打开方式（HKCU Classes）与单实例路径转发（命名管道）。
#[cfg(windows)]
pub mod folder_handler;
#[cfg(not(windows))]
pub mod folder_handler {
    use crate::ShellError;
    use std::path::Path;
    pub fn mode() -> &'static str {
        "off"
    }
    pub fn set_mode(_mode: &str, _exe: &Path) -> Result<(), ShellError> {
        Err(ShellError::Unsupported)
    }
    pub fn forward_open(_paths: &[String]) -> bool {
        false
    }
    pub fn serve_open(_on_open: Box<dyn Fn(Vec<String>) + Send>) {}
}

/// 开机启动（HKCU Run）与单实例。
#[cfg(windows)]
pub mod autostart;
#[cfg(not(windows))]
pub mod autostart {
    use crate::ShellError;
    use std::path::Path;
    pub const BACKGROUND_FLAG: &str = "--background";
    pub fn registered() -> Option<String> {
        None
    }
    pub fn is_enabled_for(_exe: &Path) -> bool {
        false
    }
    pub fn set(_enabled: bool, _exe: &Path) -> Result<(), ShellError> {
        Err(ShellError::Unsupported)
    }
    pub fn claim_single_instance(_title: &str) -> bool {
        true
    }
}

/// 全局热键（RegisterHotKey，无钩子）。
#[cfg(windows)]
pub mod hotkey;
#[cfg(not(windows))]
pub mod hotkey {
    use crate::ShellError;
    pub struct HotkeyHandle;
    pub fn register(_spec: &str, _on_press: Box<dyn Fn() + Send>) -> Result<HotkeyHandle, ShellError> {
        Err(ShellError::Unsupported)
    }
}
#[cfg(not(windows))]
pub mod ctxmenu {
    use crate::ShellError;
    use std::path::PathBuf;
    pub const HELPER_FLAG: &str = "--shell-menu";
    pub fn helper_main() -> Option<i32> {
        None
    }
    pub fn show_context_menu(
        _paths: &[PathBuf],
        _at: Option<(i32, i32)>,
        _extended: bool,
    ) -> Result<Option<String>, ShellError> {
        Err(ShellError::Unsupported)
    }
    pub fn show_properties(_paths: &[PathBuf]) -> Result<(), ShellError> {
        Err(ShellError::Unsupported)
    }
}

#[cfg(not(windows))]
mod unsupported;
#[cfg(not(windows))]
pub use unsupported::{
    open_path, read_clipboard, read_clipboard_files, reveal_in_explorer, run_self_elevated,
    write_clipboard_files, write_clipboard_files_effect,
};
#[cfg(not(windows))]
pub mod drag {
    pub use super::unsupported::drag::*;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(bytes: &[u8]) -> (u32, bool, Vec<String>) {
        assert!(bytes.len() >= DROPFILES_HEADER);
        let offset = u32::from_le_bytes(bytes[0..4].try_into().unwrap());
        let wide = i32::from_le_bytes(bytes[16..20].try_into().unwrap()) != 0;
        let units: Vec<u16> = bytes[DROPFILES_HEADER..]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let mut paths = Vec::new();
        let mut cur = Vec::new();
        for unit in units {
            if unit == 0 {
                if cur.is_empty() {
                    break; // 双 NUL 结束
                }
                paths.push(String::from_utf16(&cur).unwrap());
                cur.clear();
            } else {
                cur.push(unit);
            }
        }
        (offset, wide, paths)
    }

    #[test]
    fn hdrop_header_is_wide_and_points_past_header() {
        let bytes = encode_hdrop(&[PathBuf::from(r"C:\a\b.txt")]);
        let (offset, wide, paths) = decode(&bytes);
        assert_eq!(offset as usize, DROPFILES_HEADER);
        assert!(wide, "必须使用宽字符路径");
        assert_eq!(paths, vec![r"C:\a\b.txt".to_string()]);
    }

    #[test]
    fn hdrop_roundtrips_multiple_and_cjk_paths() {
        let input = vec![
            PathBuf::from(r"C:\one.txt"),
            PathBuf::from(r"D:\资料\二.txt"),
        ];
        let bytes = encode_hdrop(&input);
        let (_, _, paths) = decode(&bytes);
        assert_eq!(paths, vec![r"C:\one.txt".to_string(), r"D:\资料\二.txt".to_string()]);
        // 末尾必须是双 NUL。
        assert_eq!(&bytes[bytes.len() - 4..], &[0, 0, 0, 0]);
    }
}
