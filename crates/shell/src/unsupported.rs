//! 非 Windows 占位实现：接口保持编译通过，调用时返回 `Unsupported`。

use std::path::PathBuf;
use std::sync::Arc;

use crate::{ClipboardContent, ShellError};

pub fn read_clipboard() -> Result<ClipboardContent, ShellError> {
    Err(ShellError::Unsupported)
}

pub fn read_clipboard_files() -> Result<Vec<PathBuf>, ShellError> {
    Err(ShellError::Unsupported)
}

pub fn write_clipboard_files(_paths: &[PathBuf]) -> Result<(), ShellError> {
    Err(ShellError::Unsupported)
}

pub fn write_clipboard_files_effect(_paths: &[PathBuf], _moving: bool) -> Result<(), ShellError> {
    Err(ShellError::Unsupported)
}

pub fn open_path(_path: &std::path::Path) -> Result<(), ShellError> {
    Err(ShellError::Unsupported)
}

pub fn reveal_in_explorer(_path: &std::path::Path) -> Result<(), ShellError> {
    Err(ShellError::Unsupported)
}

pub fn run_self_elevated(
    _args: &[String],
    _timeout: std::time::Duration,
) -> Result<u32, ShellError> {
    Err(ShellError::Unsupported)
}

pub mod drag {
    use super::*;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum DropEffect {
        None,
        Copy,
        Move,
    }

    pub struct DropRegistration;

    pub fn init_ole() -> Result<(), ShellError> {
        Err(ShellError::Unsupported)
    }

    pub fn register_drop_target(
        _hwnd: isize,
        _handler: Arc<dyn Fn(Vec<PathBuf>, bool, i32, i32) + Send + Sync>,
    ) -> Result<DropRegistration, ShellError> {
        Err(ShellError::Unsupported)
    }

    pub fn do_drag(
        _hwnd: isize,
        _paths: &[PathBuf],
        _allow_move: bool,
        _moving: bool,
    ) -> Result<DropEffect, ShellError> {
        Err(ShellError::Unsupported)
    }
}
