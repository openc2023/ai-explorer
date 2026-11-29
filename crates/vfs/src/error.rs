use std::fmt;

/// 结构化错误。UI 据此决定"重试 / 跳过 / 改设置"，而不是弹一句原始的 OS 错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VfsError {
    NotFound,
    PermissionDenied,
    /// 远程连接不可用（断线、主机不可达）。
    Offline(String),
    Timeout,
    Cancelled,
    /// provider 不支持该操作（例如 S3 没有目录语义）。
    Unsupported(&'static str),
    Io { message: String, raw: i32 },
}

impl VfsError {
    pub fn from_io(e: &std::io::Error) -> Self {
        use std::io::ErrorKind;
        match e.kind() {
            ErrorKind::NotFound => VfsError::NotFound,
            ErrorKind::PermissionDenied => VfsError::PermissionDenied,
            ErrorKind::TimedOut | ErrorKind::WouldBlock => VfsError::Timeout,
            ErrorKind::Interrupted => VfsError::Cancelled,
            _ => VfsError::Io { message: e.to_string(), raw: e.raw_os_error().unwrap_or(0) },
        }
    }

    /// 是否值得自动重试。注意：写/删除类操作不应盲目重放（避免重复副作用）。
    pub fn is_retriable(&self) -> bool {
        matches!(self, VfsError::Timeout | VfsError::Offline(_) | VfsError::Io { .. })
    }

    pub fn is_cancelled(&self) -> bool {
        matches!(self, VfsError::Cancelled)
    }
}

impl fmt::Display for VfsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            VfsError::NotFound => write!(f, "路径不存在"),
            VfsError::PermissionDenied => write!(f, "权限不足"),
            VfsError::Offline(why) => write!(f, "连接不可用：{why}"),
            VfsError::Timeout => write!(f, "操作超时"),
            VfsError::Cancelled => write!(f, "操作已取消"),
            VfsError::Unsupported(what) => write!(f, "当前文件系统不支持：{what}"),
            VfsError::Io { message, raw } => write!(f, "{message}（os error {raw}）"),
        }
    }
}

impl std::error::Error for VfsError {}

pub type VfsResult<T> = Result<T, VfsError>;
