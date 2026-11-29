//! 文件名搜索（无索引版本）。
//!
//! 目标：足够快、可取消、有明确的深度/结果/隐藏项边界，供 UI 在后台池里跑。
//! 不跟随符号链接/目录联接点，避免循环；读不了的目录跳过并计数，不中断搜索。
//!
//! 后续接 NTFS MFT/USN 索引时，本 crate 的 `Options` / `Hit` / 回调形状保持不变。

use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::Serialize;
use task::Cancel;

#[derive(Debug, Clone)]
pub struct Options {
    pub query: String,
    pub include_hidden: bool,
    /// 最多返回多少条（>=1）。
    pub max_results: usize,
    /// 相对根目录的最大深度（根为 0）。
    pub max_depth: usize,
}

impl Options {
    pub fn new(query: impl Into<String>) -> Self {
        Self {
            query: query.into(),
            include_hidden: false,
            max_results: 2_000,
            max_depth: 32,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Hit {
    pub path: PathBuf,
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub mtime_ms: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Stats {
    pub scanned: u64,
    pub matched: u64,
    pub skipped_dirs: u64,
    pub truncated: bool,
    pub cancelled: bool,
}

/// 递归搜索文件名。`on_hit` 每命中一条调用一次。
pub fn search(
    root: &Path,
    options: &Options,
    cancel: &Cancel,
    mut on_hit: impl FnMut(Hit),
) -> Result<Stats, String> {
    let query = options.query.trim();
    if query.is_empty() {
        return Err("搜索词不能为空".into());
    }
    if !root.is_dir() {
        return Err(format!("不是目录：{}", root.display()));
    }

    let mut stats = Stats::default();
    let max_results = options.max_results.max(1);
    let max_depth = options.max_depth.max(1);
    let mut stack: Vec<(PathBuf, usize)> = vec![(root.to_path_buf(), 0)];

    'walk: while let Some((dir, depth)) = stack.pop() {
        if cancel.is_cancelled() {
            stats.cancelled = true;
            break;
        }
        let read_dir = match fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(_) => {
                stats.skipped_dirs += 1;
                continue;
            }
        };

        let mut entries: Vec<_> = read_dir.flatten().collect();
        entries.sort_by_key(|e| e.file_name());

        for entry in entries {
            if cancel.is_cancelled() {
                stats.cancelled = true;
                break 'walk;
            }
            stats.scanned += 1;

            let name = entry.file_name().to_string_lossy().into_owned();
            let meta = match fs::symlink_metadata(entry.path()) {
                Ok(m) => m,
                Err(_) => continue,
            };
            if meta.file_type().is_symlink() || is_reparse(&meta) {
                continue;
            }
            if !options.include_hidden && is_hidden(&name, &meta) {
                continue;
            }

            let is_dir = meta.is_dir();
            if matches_name(&name, query) {
                on_hit(Hit {
                    path: entry.path(),
                    name: name.clone(),
                    is_dir,
                    size: if is_dir { 0 } else { meta.len() },
                    mtime_ms: mtime_ms(&meta),
                });
                stats.matched += 1;
                if stats.matched as usize >= max_results {
                    stats.truncated = true;
                    break 'walk;
                }
            }

            if is_dir && depth + 1 < max_depth {
                stack.push((entry.path(), depth + 1));
            }
        }
    }

    Ok(stats)
}

/// 不含 `*`/`?` 时按子串匹配；含通配符时按 `*`/`?` 匹配，均忽略大小写。
pub fn matches_name(name: &str, query: &str) -> bool {
    let name = name.to_lowercase();
    let query = query.to_lowercase();
    if query.contains('*') || query.contains('?') {
        wildcard_match(name.as_bytes(), query.as_bytes())
    } else {
        name.contains(&query)
    }
}

/// 名称与查询都已小写时的匹配（热路径，不分配）。
pub fn matches_lower(name_lower: &str, query_lower: &str) -> bool {
    if query_lower.contains('*') || query_lower.contains('?') {
        wildcard_match(name_lower.as_bytes(), query_lower.as_bytes())
    } else {
        name_lower.contains(query_lower)
    }
}

fn wildcard_match(text: &[u8], pattern: &[u8]) -> bool {
    let (mut t, mut p) = (0usize, 0usize);
    let (mut star, mut mark) = (None, 0usize);
    while t < text.len() {
        if p < pattern.len() && (pattern[p] == b'?' || pattern[p] == text[t]) {
            t += 1;
            p += 1;
        } else if p < pattern.len() && pattern[p] == b'*' {
            star = Some(p);
            mark = t;
            p += 1;
        } else if let Some(star_pos) = star {
            p = star_pos + 1;
            mark += 1;
            t = mark;
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == b'*' {
        p += 1;
    }
    p == pattern.len()
}

fn is_hidden(name: &str, meta: &fs::Metadata) -> bool {
    if name.starts_with('.') {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
        return meta.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0;
    }
    #[cfg(not(windows))]
    {
        let _ = meta;
        false
    }
}

fn is_reparse(meta: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        return meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0;
    }
    #[cfg(not(windows))]
    {
        let _ = meta;
        false
    }
}

fn mtime_ms(meta: &fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::SystemTime;

    fn scratch(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "ae-search-{tag}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn collect(root: &Path, options: &Options) -> (Vec<Hit>, Stats) {
        let mut hits = Vec::new();
        let stats = search(root, options, &Cancel::new(), |h| hits.push(h)).unwrap();
        (hits, stats)
    }

    #[test]
    fn finds_nested_matches_case_insensitively() {
        let dir = scratch("nested");
        fs::create_dir_all(dir.join("sub/deep")).unwrap();
        fs::write(dir.join("Report.txt"), b"x").unwrap();
        fs::write(dir.join("sub/report_final.md"), b"x").unwrap();
        fs::write(dir.join("sub/deep/notes.txt"), b"x").unwrap();

        let (hits, stats) = collect(&dir, &Options::new("REPORT"));
        let mut names: Vec<&str> = hits.iter().map(|h| h.name.as_str()).collect();
        names.sort();
        assert_eq!(names, vec!["Report.txt", "report_final.md"]);
        assert_eq!(stats.matched, 2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn wildcard_matches_extension() {
        let dir = scratch("glob");
        fs::write(dir.join("a.txt"), b"x").unwrap();
        fs::write(dir.join("b.md"), b"x").unwrap();
        let (hits, _) = collect(&dir, &Options::new("*.TXT"));
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].name, "a.txt");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn hidden_entries_are_optional() {
        let dir = scratch("hidden");
        fs::write(dir.join(".secret.txt"), b"x").unwrap();
        fs::write(dir.join("visible.txt"), b"x").unwrap();

        let (hits, _) = collect(&dir, &Options::new("secret"));
        assert!(hits.is_empty(), "默认应跳过隐藏项");

        let mut options = Options::new("secret");
        options.include_hidden = true;
        let (hits, _) = collect(&dir, &options);
        assert_eq!(hits.len(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn result_limit_truncates() {
        let dir = scratch("limit");
        for i in 0..10 {
            fs::write(dir.join(format!("match-{i}.txt")), b"x").unwrap();
        }
        let mut options = Options::new("match");
        options.max_results = 3;
        let (hits, stats) = collect(&dir, &options);
        assert_eq!(hits.len(), 3);
        assert!(stats.truncated);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cancellation_stops_early() {
        let dir = scratch("cancel");
        fs::write(dir.join("match.txt"), b"x").unwrap();
        let cancel = Cancel::new();
        cancel.cancel();
        let stats = search(&dir, &Options::new("match"), &cancel, |_| {}).unwrap();
        assert!(stats.cancelled);
        assert_eq!(stats.matched, 0);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn depth_limit_is_respected() {
        let dir = scratch("depth");
        fs::create_dir_all(dir.join("a/b/c")).unwrap();
        fs::write(dir.join("a/b/c/match.txt"), b"x").unwrap();
        let mut options = Options::new("match");
        options.max_depth = 2;
        let (hits, _) = collect(&dir, &options);
        assert!(hits.is_empty(), "深度 3 的文件不应被扫到");
        let _ = fs::remove_dir_all(&dir);
    }
}
