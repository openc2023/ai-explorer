use std::cmp::Ordering;
use std::path::Path;

use crate::cancel::Cancel;
use crate::caps::Caps;
use crate::entry::{to_unix_ms, Entry, Kind};
use crate::error::{VfsError, VfsResult};
use crate::page::{ListPage, ListReq, Sort, SortKey};
use crate::traits::{BoxFuture, Vfs};

/// 本地磁盘 provider。
#[derive(Debug, Default, Clone, Copy)]
pub struct LocalFs;

impl LocalFs {
    pub fn new() -> Self {
        Self
    }
}

impl Vfs for LocalFs {
    fn caps(&self) -> Caps {
        Caps::local()
    }

    fn label(&self) -> &str {
        "本地"
    }

    fn list<'a>(&'a self, req: ListReq, cancel: &'a Cancel) -> BoxFuture<'a, VfsResult<ListPage>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(VfsError::Cancelled);
            }
            let rd = std::fs::read_dir(&req.dir).map_err(|e| VfsError::from_io(&e))?;

            let mut entries = Vec::new();
            let mut checked = 0usize;
            for item in rd {
                if checked % 256 == 0 && cancel.is_cancelled() {
                    return Err(VfsError::Cancelled);
                }
                checked += 1;

                // 单个条目读不到（权限、竞态删除）不应让整页失败。
                let Ok(item) = item else { continue };
                let path = item.path();
                let Ok(meta) = std::fs::symlink_metadata(&path) else { continue };
                let name = item.file_name().to_string_lossy().into_owned();
                entries.push(entry_from(&name, &meta));
            }

            sort_entries(&mut entries, req.sort);

            let total = entries.len();
            let offset = req.offset().min(total);
            let end = offset.saturating_add(req.limit).min(total);
            let page = entries[offset..end].to_vec();
            let next = if end < total { Some(end.to_string()) } else { None };

            Ok(ListPage { entries: page, next, total: Some(total as u64) })
        })
    }

    fn stat<'a>(&'a self, path: &'a Path, cancel: &'a Cancel) -> BoxFuture<'a, VfsResult<Entry>> {
        Box::pin(async move {
            if cancel.is_cancelled() {
                return Err(VfsError::Cancelled);
            }
            let meta = std::fs::symlink_metadata(path).map_err(|e| VfsError::from_io(&e))?;
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string());
            Ok(entry_from(&name, &meta))
        })
    }
}

fn entry_from(name: &str, meta: &std::fs::Metadata) -> Entry {
    let ft = meta.file_type();
    let kind = if ft.is_dir() {
        Kind::Dir
    } else if ft.is_symlink() {
        Kind::Symlink
    } else if ft.is_file() {
        Kind::File
    } else {
        Kind::Other
    };

    Entry {
        name: name.to_string(),
        kind,
        size: if kind == Kind::File { Some(meta.len()) } else { None },
        mtime_ms: meta.modified().ok().and_then(to_unix_ms),
        readonly: meta.permissions().readonly(),
        hidden: is_hidden(name, meta),
    }
}

#[cfg(windows)]
fn is_hidden(_name: &str, meta: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
    meta.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0
}

#[cfg(not(windows))]
fn is_hidden(name: &str, _meta: &std::fs::Metadata) -> bool {
    name.starts_with('.')
}

fn sort_entries(entries: &mut [Entry], sort: Sort) {
    entries.sort_by(|a, b| {
        if sort.dirs_first {
            let da = a.kind.is_dir();
            let db = b.kind.is_dir();
            if da != db {
                // 目录优先，且不随 `desc` 翻转（与资源管理器一致）。
                return if da { Ordering::Less } else { Ordering::Greater };
            }
        }

        let base = match sort.key {
            SortKey::Name => Ordering::Equal,
            SortKey::Size => cmp_opt(a.size, b.size),
            SortKey::Mtime => cmp_opt(a.mtime_ms, b.mtime_ms),
            SortKey::Extension => {
                let ea = a.ext().unwrap_or_default();
                let eb = b.ext().unwrap_or_default();
                natural_cmp(&ea, &eb)
            }
        };

        // 主键相同则按名字，保证顺序稳定、可复现。
        let ord = if base == Ordering::Equal { natural_cmp(&a.name, &b.name) } else { base };

        if sort.desc {
            ord.reverse()
        } else {
            ord
        }
    });
}

/// 未知值（`None`）排最后，无论升序降序都先比较"有没有值"。
fn cmp_opt<T: Ord>(a: Option<T>, b: Option<T>) -> Ordering {
    match (a, b) {
        (Some(x), Some(y)) => x.cmp(&y),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

/// 自然排序：数字按数值比较（file2 < file10），大小写不敏感。
///
/// 自己实现而不是引入 crate：排序在 10 万项目录上是热路径，
/// 且我们需要稳定的 tiebreak 规则（数字相同则按位数）。
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let mut ai = a.chars().peekable();
    let mut bi = b.chars().peekable();
    // 仅大小写不同的字符不能立刻返回，否则 "abc" vs "ABD" 会在首字符就判错。
    // 记下第一处大小写差异，等整个前缀按不敏感规则相等时再用它做 tiebreak。
    let mut fallback = Ordering::Equal;

    loop {
        match (ai.peek().copied(), bi.peek().copied()) {
            (None, None) => return fallback,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) => {
                if x.is_ascii_digit() && y.is_ascii_digit() {
                    let (an, alen) = take_number(&mut ai);
                    let (bn, blen) = take_number(&mut bi);
                    match an.cmp(&bn) {
                        Ordering::Equal => match alen.cmp(&blen) {
                            Ordering::Equal => continue,
                            other => return other,
                        },
                        other => return other,
                    }
                } else {
                    ai.next();
                    bi.next();
                    let lx = x.to_ascii_lowercase();
                    let ly = y.to_ascii_lowercase();
                    match lx.cmp(&ly) {
                        Ordering::Equal => {
                            if fallback == Ordering::Equal && x != y {
                                fallback = x.cmp(&y);
                            }
                        }
                        other => return other,
                    }
                }
            }
        }
    }
}

fn take_number(it: &mut std::iter::Peekable<std::str::Chars<'_>>) -> (u128, usize) {
    let mut value: u128 = 0;
    let mut len = 0usize;
    while let Some(c) = it.peek().copied() {
        if !c.is_ascii_digit() {
            break;
        }
        value = value.saturating_mul(10).saturating_add((c as u8 - b'0') as u128);
        len += 1;
        it.next();
    }
    (value, len)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn natural_sort_numbers() {
        assert_eq!(natural_cmp("file2.txt", "file10.txt"), Ordering::Less);
        assert_eq!(natural_cmp("file10.txt", "file2.txt"), Ordering::Greater);
        assert_eq!(natural_cmp("a", "a"), Ordering::Equal);
    }

    #[test]
    fn natural_sort_case_insensitive() {
        assert_eq!(natural_cmp("File1.txt", "file2.txt"), Ordering::Less);
        assert_eq!(natural_cmp("abc", "ABD"), Ordering::Less);
    }
}
