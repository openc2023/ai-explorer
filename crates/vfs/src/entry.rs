use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Dir,
    File,
    Symlink,
    Other,
}

impl Kind {
    pub fn is_dir(self) -> bool {
        matches!(self, Kind::Dir)
    }
}

/// 一条文件系统条目。
///
/// `size` / `mtime_ms` 是 `Option`：远程 provider 可能拿不到，
/// UI 必须能显示"未知"而不是显示 0（0 会误导用户）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub kind: Kind,
    pub size: Option<u64>,
    pub mtime_ms: Option<i64>,
    pub readonly: bool,
    pub hidden: bool,
}

impl Entry {
    pub fn dir(name: impl Into<String>) -> Self {
        Self { name: name.into(), kind: Kind::Dir, size: None, mtime_ms: None, readonly: false, hidden: false }
    }

    pub fn file(name: impl Into<String>, size: u64) -> Self {
        Self { name: name.into(), kind: Kind::File, size: Some(size), mtime_ms: None, readonly: false, hidden: false }
    }

    /// 扩展名（小写、不含点）。目录返回 `None`。
    pub fn ext(&self) -> Option<String> {
        if self.kind != Kind::File {
            return None;
        }
        let idx = self.name.rfind('.')?;
        if idx == 0 || idx + 1 == self.name.len() {
            return None;
        }
        Some(self.name[idx + 1..].to_ascii_lowercase())
    }
}

pub fn to_unix_ms(t: SystemTime) -> Option<i64> {
    let d = t.duration_since(UNIX_EPOCH).ok()?;
    i64::try_from(d.as_millis()).ok()
}
