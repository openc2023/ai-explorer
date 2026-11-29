use std::fmt;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpsError {
    NotFound(PathBuf),
    PermissionDenied(PathBuf),
    Cancelled,
    Io { path: PathBuf, message: String, raw: i32 },
    /// 拒绝执行的危险操作（例如删除根目录）。
    Refused(&'static str),
    /// 目标已存在（还原时不覆盖用户的新文件）。
    Conflict(PathBuf),
    /// 暂不支持的对象类型（符号链接等）。
    Unsupported(&'static str),
}

pub type OpsResult<T> = Result<T, OpsError>;

impl OpsError {
    pub fn from_io(path: &Path, e: &std::io::Error) -> Self {
        use std::io::ErrorKind;
        let path = path.to_path_buf();
        match e.kind() {
            ErrorKind::NotFound => OpsError::NotFound(path),
            ErrorKind::PermissionDenied => OpsError::PermissionDenied(path),
            _ => OpsError::Io {
                path,
                message: e.to_string(),
                raw: e.raw_os_error().unwrap_or(0),
            },
        }
    }

    pub fn is_cancelled(&self) -> bool {
        matches!(self, OpsError::Cancelled)
    }
}

impl fmt::Display for OpsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            OpsError::NotFound(p) => write!(f, "不存在：{}", p.display()),
            OpsError::PermissionDenied(p) => write!(f, "权限不足：{}", p.display()),
            OpsError::Cancelled => write!(f, "操作已取消"),
            OpsError::Io { path, message, raw } => {
                write!(f, "{}：{message}（os error {raw}）", path.display())
            }
            OpsError::Refused(why) => write!(f, "已拒绝：{why}"),
            OpsError::Conflict(p) => write!(f, "目标已存在：{}", p.display()),
            OpsError::Unsupported(what) => write!(f, "暂不支持：{what}"),
        }
    }
}

impl std::error::Error for OpsError {}
