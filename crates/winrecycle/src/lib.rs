//! Windows 系统回收站集成。
//!
//! 两件事：
//! 1. **删除进回收站**：走官方 `IFileOperation`（`FOF_ALLOWUNDO`），并在删除前用临时文件
//!    做一次探针，确认"删掉后能在回收站里按原路径查到"。探针失败就返回 `Unavailable`，
//!    由调用方回退私有回收区 —— 不直接写 `$I/$R`，也不静默永久删除。
//! 2. **按原路径还原**：只读解析 `$I` 记录拿到原路径，把对应 `$R` 移回原位（官方没有还原 API）。
#![cfg(windows)]

use std::fmt;
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecycleError {
    Io { path: PathBuf, message: String, raw: i32 },
    Shell(String),
    /// 回收站里找不到这个原始路径。
    NotFound(PathBuf),
    /// 原位置已被占用，拒绝覆盖。
    Conflict(PathBuf),
    /// 探针失败：系统回收站当前不可用（受限会话/策略/第三方接管）。
    Unavailable(String),
    /// 官方接口返回成功，但回收站里查不到该文件：视为未真正回收。
    NotRecycled(PathBuf),
    Refused(&'static str),
}

pub type Result<T> = std::result::Result<T, RecycleError>;

impl RecycleError {
    pub(crate) fn from_io(path: &std::path::Path, e: &std::io::Error) -> Self {
        Self::Io {
            path: path.to_path_buf(),
            message: e.to_string(),
            raw: e.raw_os_error().unwrap_or(0),
        }
    }
}

impl fmt::Display for RecycleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, message, raw } => {
                write!(f, "{}：{message}（os error {raw}）", path.display())
            }
            Self::Shell(m) => write!(f, "Shell 操作失败：{m}"),
            Self::NotFound(p) => write!(f, "回收站里找不到 {} 的原路径记录", p.display()),
            Self::Conflict(p) => write!(f, "原位置已被占用，拒绝覆盖：{}", p.display()),
            Self::Unavailable(why) => write!(f, "系统回收站不可用：{why}"),
            Self::NotRecycled(p) => write!(f, "文件未被回收站接收（可能已永久删除）：{}", p.display()),
            Self::Refused(why) => write!(f, "已拒绝：{why}"),
        }
    }
}

impl std::error::Error for RecycleError {}

mod bin;
mod recycle;

pub use bin::{entries, restore, BinEntry};
pub use recycle::{probe, recycle};
