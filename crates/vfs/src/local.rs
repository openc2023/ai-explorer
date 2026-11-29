use std::cmp::Ordering;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::cancel::Cancel;
use crate::caps::Caps;
use crate::entry::{to_unix_ms, Entry, Kind};
use crate::error::{VfsError, VfsResult};
use crate::page::{ListPage, ListReq, Sort, SortKey};
use crate::traits::{BoxFuture, Vfs};

/// 目录缓存有效期：短到能容忍外部变更，长到覆盖一次滚动加载。
const CACHE_TTL: Duration = Duration::from_secs(3);

/// 单目录最多保留多少条。100 万条的目录会吃掉上百 MB，必须设上限并显式告知 UI。
pub const MAX_ENTRIES_PER_DIR: usize = 200_000;

/// 已排序的索引顺序缓存：排序翻页时不再每页重排整个目录。
#[derive(Debug)]
struct OrderCache {
    dir: PathBuf,
    stamp: i64,
    orders: Vec<(Sort, Arc<Vec<usize>>)>,
}

#[derive(Debug)]
struct CacheEntry {
    dir: PathBuf,
    stamp: i64,
    at: Instant,
    /// 已按默认排序（名称、目录优先）排好的条目。
    entries: Arc<Vec<Entry>>,
    truncated: bool,
}

/// 本地磁盘 provider。
///
/// 带一层"单目录"缓存：分页、滚动追加、2 秒自动刷新都会重复列举同一目录，
/// 没有缓存时翻 10 页会把目录扫 10 遍。缓存以目录 mtime 为失效键，TTL 3 秒。
#[derive(Debug, Default)]
pub struct LocalFs {
    cache: Mutex<Option<CacheEntry>>,
    orders: Mutex<Option<OrderCache>>,
}

impl LocalFs {
    pub fn new() -> Self {
        Self { cache: Mutex::new(None), orders: Mutex::new(None) }
    }

    fn cached(&self, dir: &Path, stamp: i64) -> Option<(Arc<Vec<Entry>>, bool)> {
        let guard = self.cache.lock().ok()?;
        let hit = guard.as_ref()?;
        if hit.dir == dir && hit.stamp == stamp && hit.at.elapsed() < CACHE_TTL {
            Some((hit.entries.clone(), hit.truncated))
        } else {
            None
        }
    }

    fn store(&self, dir: &Path, stamp: i64, entries: Arc<Vec<Entry>>, truncated: bool) {
        if let Ok(mut guard) = self.cache.lock() {
            *guard = Some(CacheEntry {
                dir: dir.to_path_buf(),
                stamp,
                at: Instant::now(),
                entries,
                truncated,
            });
        }
        // 目录变了，旧的排序索引全部作废。
        if let Ok(mut orders) = self.orders.lock() {
            *orders = None;
        }
    }

    /// 取（或构建）某个排序下的索引顺序。同一目录 + 同一排序只排一次。
    fn order_for(
        &self,
        dir: &Path,
        stamp: i64,
        entries: &Arc<Vec<Entry>>,
        sort: Sort,
    ) -> Arc<Vec<usize>> {
        let mut guard = match self.orders.lock() {
            Ok(g) => g,
            Err(_) => {
                let mut idx: Vec<usize> = (0..entries.len()).collect();
                idx.sort_by(|&a, &b| cmp_entries(&entries[a], &entries[b], sort));
                return Arc::new(idx);
            }
        };

        let stale = guard
            .as_ref()
            .map(|o| o.dir != dir || o.stamp != stamp)
            .unwrap_or(true);
        if stale {
            *guard = Some(OrderCache {
                dir: dir.to_path_buf(),
                stamp,
                orders: Vec::new(),
            });
        }

        let cache = guard.as_mut().expect("just initialized");
        if let Some((_, arc)) = cache.orders.iter().find(|(s, _)| *s == sort) {
            return arc.clone();
        }

        let mut idx: Vec<usize> = (0..entries.len()).collect();
        idx.sort_by(|&a, &b| cmp_entries(&entries[a], &entries[b], sort));
        let arc = Arc::new(idx);

        cache.orders.push((sort, arc.clone()));
        if cache.orders.len() > 3 {
            cache.orders.remove(0);
        }
        arc
    }
}

fn dir_stamp(dir: &Path) -> VfsResult<i64> {
    let meta = std::fs::metadata(dir).map_err(|e| VfsError::from_io(&e))?;
    // 目录 mtime 不可用的平台上退化为 0：缓存仍可用，只是无法感知外部变更。
    Ok(meta.modified().ok().and_then(to_unix_ms).unwrap_or(0))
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

            let stamp = dir_stamp(&req.dir)?;
            let (all, truncated) = match self.cached(&req.dir, stamp) {
                Some(hit) => hit,
                None => {
                    let (entries, truncated) = scan_dir(&req.dir, cancel)?;
                    let arc = Arc::new(entries);
                    self.store(&req.dir, stamp, arc.clone(), truncated);
                    (arc, truncated)
                }
            };

            // 快速过滤：在排好序的下标上筛名称再分页（每页 O(n) 扫描，10 万项约几毫秒）。
            if let Some(f) = req.filter.as_deref() {
                let order: Arc<Vec<usize>> = if is_default_sort(&req.sort) {
                    Arc::new((0..all.len()).collect())
                } else {
                    self.order_for(&req.dir, stamp, &all, req.sort)
                };
                let hits: Vec<usize> = order
                    .iter()
                    .copied()
                    .filter(|&i| name_matches(&all[i].name, f))
                    .collect();
                let total = hits.len();
                let offset = req.offset().min(total);
                let end = offset.saturating_add(req.limit).min(total);
                return Ok(ListPage {
                    entries: hits[offset..end].iter().map(|&i| all[i].clone()).collect(),
                    next: if end < total { Some(end.to_string()) } else { None },
                    total: Some(total as u64),
                    truncated,
                });
            }

            let total = all.len();
            let offset = req.offset().min(total);
            let end = offset.saturating_add(req.limit).min(total);

            let entries = if is_default_sort(&req.sort) {
                all[offset..end].to_vec()
            } else {
                // 排序索引按（目录, 排序方式）缓存：翻页不再每页重排整个目录。
                let order = self.order_for(&req.dir, stamp, &all, req.sort);
                order[offset..end].iter().map(|&i| all[i].clone()).collect()
            };

            let next = if end < total { Some(end.to_string()) } else { None };
            Ok(ListPage {
                entries,
                next,
                total: Some(total as u64),
                truncated,
            })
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
            Ok(entry_from(&name, Some(meta.file_type()), Some(&meta)))
        })
    }
}

/// 扫描目录并按默认排序返回。取消在条数边界检查；超过单目录上限时截断并标记。
fn scan_dir(dir: &Path, cancel: &Cancel) -> VfsResult<(Vec<Entry>, bool)> {
    let rd = std::fs::read_dir(dir).map_err(|e| VfsError::from_io(&e))?;

    let mut entries = Vec::new();
    let mut checked = 0usize;
    let mut truncated = false;
    for item in rd {
        if checked % 256 == 0 && cancel.is_cancelled() {
            return Err(VfsError::Cancelled);
        }
        checked += 1;

        if entries.len() >= MAX_ENTRIES_PER_DIR {
            truncated = true;
            break;
        }

        // 单个条目读不到（权限、竞态删除）不应让整页失败。
        let Ok(item) = item else { continue };
        let name = item.file_name().to_string_lossy().into_owned();
        let ft = item.file_type().ok();
        // Windows 上 DirEntry::metadata 直接复用目录枚举时缓存的数据，不再逐条 stat；
        // 换成 symlink_metadata(&path) 会让 2 万条目录多出 2 万次系统调用（实测 850ms → 见 bench）。
        let meta = item.metadata().ok();
        entries.push(entry_from(&name, ft, meta.as_ref()));
    }

    entries.sort_by(|a, b| cmp_entries(a, b, Sort::default()));
    Ok((entries, truncated))
}

fn entry_from(
    name: &str,
    ft: Option<std::fs::FileType>,
    meta: Option<&std::fs::Metadata>,
) -> Entry {
    let kind = match ft {
        Some(f) if f.is_dir() => Kind::Dir,
        Some(f) if f.is_symlink() => Kind::Symlink,
        Some(f) if f.is_file() => Kind::File,
        _ => Kind::Other,
    };

    Entry {
        name: name.to_string(),
        kind,
        size: if kind == Kind::File { meta.map(|m| m.len()) } else { None },
        mtime_ms: meta.and_then(|m| m.modified().ok()).and_then(to_unix_ms),
        readonly: meta.map(|m| m.permissions().readonly()).unwrap_or(false),
        hidden: is_hidden(name, meta),
    }
}

#[cfg(windows)]
fn is_hidden(_name: &str, meta: Option<&std::fs::Metadata>) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
    meta.map(|m| m.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0).unwrap_or(false)
}

#[cfg(not(windows))]
fn is_hidden(name: &str, _meta: Option<&std::fs::Metadata>) -> bool {
    name.starts_with('.')
}

fn is_default_sort(sort: &Sort) -> bool {
    sort.key == SortKey::Name && !sort.desc && sort.dirs_first
}

fn cmp_entries(a: &Entry, b: &Entry, sort: Sort) -> Ordering {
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


/// 名称过滤：`filter` 已小写。含 `*` `?` 时整名通配匹配，否则子串匹配。
fn name_matches(name: &str, filter: &str) -> bool {
    let name = name.to_lowercase();
    if !filter.contains(['*', '?']) {
        return name.contains(filter);
    }
    let (t, p) = (name.as_bytes(), filter.as_bytes());
    let (mut ti, mut pi, mut star, mut mark) = (0, 0, None, 0);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == b'?' || p[pi] == t[ti]) {
            ti += 1;
            pi += 1;
        } else if pi < p.len() && p[pi] == b'*' {
            star = Some(pi);
            mark = ti;
            pi += 1;
        } else if let Some(sp) = star {
            pi = sp + 1;
            mark += 1;
            ti = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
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
