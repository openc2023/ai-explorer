use std::path::PathBuf;

use crate::entry::Entry;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SortKey {
    Name,
    Size,
    Mtime,
    Extension,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sort {
    pub key: SortKey,
    pub desc: bool,
    /// 目录优先。默认开，与资源管理器一致。
    pub dirs_first: bool,
}

impl Default for Sort {
    fn default() -> Self {
        Self { key: SortKey::Name, desc: false, dirs_first: true }
    }
}

/// 一次列举请求。
///
/// `cursor` 是不透明字符串，由 provider 解释。v1 本地 provider 用偏移量；
/// 远程 provider 可以换成 name/version 游标，UI 不需要知道。
#[derive(Debug, Clone)]
pub struct ListReq {
    pub dir: PathBuf,
    pub cursor: Option<String>,
    pub limit: usize,
    pub sort: Sort,
    /// 名称过滤（忽略大小写；含 `*` `?` 时按通配符，否则子串）。`None`/空串为不过滤。
    pub filter: Option<String>,
}

impl ListReq {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into(), cursor: None, limit: 500, sort: Sort::default(), filter: None }
    }

    pub fn limit(mut self, n: usize) -> Self {
        self.limit = n.max(1);
        self
    }

    pub fn sort(mut self, sort: Sort) -> Self {
        self.sort = sort;
        self
    }

    pub fn filter(mut self, f: Option<String>) -> Self {
        self.filter = f.map(|s| s.trim().to_lowercase()).filter(|s| !s.is_empty());
        self
    }

    pub fn cursor(mut self, c: Option<String>) -> Self {
        self.cursor = c;
        self
    }

    /// 游标解析为偏移量；非法游标按第一页处理（宁可从头发，也不要卡死）。
    pub(crate) fn offset(&self) -> usize {
        self.cursor.as_deref().and_then(|c| c.parse::<usize>().ok()).unwrap_or(0)
    }
}

/// 一页结果。`next` 为 `None` 表示已到末尾。
#[derive(Debug, Clone)]
pub struct ListPage {
    pub entries: Vec<Entry>,
    pub next: Option<String>,
    /// 已知总数（本地 provider 能在一次 read_dir 里得到；远程可能为 `None`）。
    pub total: Option<u64>,
    /// 目录条目超过单目录上限，只返回了前 N 条。
    pub truncated: bool,
}
