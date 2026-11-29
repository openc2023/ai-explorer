//! Windows 系统回收站集成。
//!
//! 两件事：
//! 1. **删除进回收站**：按 Windows 的存储格式写 `$Recycle.Bin\<SID>\$R<id>` 与 `$I<id>`。
//!    这样资源管理器里能看到、能还原。
//! 2. **按原路径还原**：解析 `$I` 头部的原始路径，把 `$R` 移回原位。
//!
//! 刻意**不用** `IFileOperation` 与 `IEnumShellItems`：在非交互会话里实测前者返回成功但
//! 文件永久消失、后者返回空列表。直接读写回收站数据结构可以自己验证，失败能回滚。
#![cfg(windows)]

use std::fmt;
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecycleError {
    Io { path: PathBuf, message: String, raw: i32 },
    Shell(String),
    /// 回收站里找不到这个原始路径。
    NotFound(PathBuf),
    /// 原位置已经被新文件占用，拒绝覆盖。
    Conflict(PathBuf),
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
            Self::Refused(why) => write!(f, "已拒绝：{why}"),
        }
    }
}

impl std::error::Error for RecycleError {}

mod bin;
mod recycle;

pub use bin::{entries, restore, BinEntry};
pub use recycle::recycle;
