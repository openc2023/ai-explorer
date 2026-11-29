//! 轻量文件索引。
//!
//! 目标不是 Everything 级 MFT 索引，而是：
//! - 第一次搜索某个目录时后台全量扫描一次（`walkdir`，成熟组件）；
//! - 之后靠 `watch` 的事件增量更新；
//! - 内存里按小写路径建表，查询是 O(n) 名称匹配，10 万级足够；
//! - 索引结果落盘为 JSON，下次启动直接加载。
//!
//! 不跟随符号链接/目录联接点，避免循环；扫描失败的文件跳过，不阻塞整棵树。

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};
use task::Cancel;
use walkdir::WalkDir;

const FORMAT_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub path: PathBuf,
    pub name: String,
    pub is_dir: bool,
    pub hidden: bool,
    pub size: u64,
    pub mtime_ms: i64,
}

#[derive(Debug, Serialize, Deserialize)]
struct SavedIndex {
    version: u32,
    root: PathBuf,
    #[serde(default)]
    built_at_ms: i64,
    entries: Vec<Entry>,
}

/// 缓存超过这个时间就重建，避免上次会话的改动在搜索里长期不可见。
const MAX_CACHE_AGE_MS: i64 = 5 * 60 * 1000;

pub struct Index {
    root: PathBuf,
    /// key 是小写路径，保证 Windows 下大小写不敏感。
    entries: HashMap<String, Entry>,
}

impl Index {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            entries: HashMap::new(),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// 全量扫描（会清空现有条目）。`progress` 每扫描一批调用一次。
    pub fn build(
        &mut self,
        cancel: &Cancel,
        mut progress: impl FnMut(usize),
    ) -> Result<(), String> {
        let root = self.root.clone();
        self.entries.clear();
        self.scan_into(&root, cancel, &mut progress, true)
    }

    /// 只扫描一个子树并合并进现有索引（用于新建目录后的增量补充）。
    pub fn scan_tree(&mut self, path: &Path) -> Result<(), String> {
        let cancel = Cancel::new();
        self.scan_into(path, &cancel, &mut |_| {}, false)
    }

    fn scan_into(
        &mut self,
        start: &Path,
        cancel: &Cancel,
        progress: &mut impl FnMut(usize),
        replace: bool,
    ) -> Result<(), String> {
        if replace {
            self.entries.clear();
        }
        let mut seen = 0usize;
        for item in WalkDir::new(start)
            .max_depth(64)
            .follow_links(false)
            .into_iter()
        {
            if cancel.is_cancelled() {
                return Err("cancelled".into());
            }
            let Ok(item) = item else { continue };
            if item.path() == start {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(item.path()) else {
                continue;
            };
            if meta.file_type().is_symlink() || is_reparse(&meta) {
                continue;
            }
            let name = item.file_name().to_string_lossy().into_owned();
            let entry = Entry {
                path: item.path().to_path_buf(),
                name,
                is_dir: meta.is_dir(),
                hidden: is_hidden(item.file_name().to_string_lossy().as_ref(), &meta),
                size: if meta.is_dir() { 0 } else { meta.len() },
                mtime_ms: mtime_ms(&meta),
            };
            self.entries.insert(lower(&entry.path), entry);
            seen += 1;
            if seen % 512 == 0 {
                progress(self.entries.len());
            }
        }
        progress(self.entries.len());
        Ok(())
    }

    /// 新增/更新单个路径；文件不存在时等价于删除。
    pub fn upsert(&mut self, path: &Path) {
        let Ok(meta) = fs::symlink_metadata(path) else {
            self.remove(path);
            return;
        };
        if meta.file_type().is_symlink() || is_reparse(&meta) {
            return;
        }
        if path == self.root {
            return;
        }
        let Some(name) = path.file_name() else { return };
        let entry = Entry {
            path: path.to_path_buf(),
            name: name.to_string_lossy().into_owned(),
            is_dir: meta.is_dir(),
            hidden: is_hidden(name.to_string_lossy().as_ref(), &meta),
            size: if meta.is_dir() { 0 } else { meta.len() },
            mtime_ms: mtime_ms(&meta),
        };
        self.entries.insert(lower(path), entry);
    }

    /// 删除路径；目录会连同所有子项一起移除。
    pub fn remove(&mut self, path: &Path) {
        let key = lower(path);
        self.entries.remove(&key);
        let prefix = format!("{key}\\");
        let prefix_slash = format!("{key}/");
        self.entries
            .retain(|k, _| !k.starts_with(&prefix) && !k.starts_with(&prefix_slash));
    }

    pub fn query(
        &self,
        query: &str,
        include_hidden: bool,
        max_results: usize,
    ) -> Vec<Entry> {
        let query = query.trim();
        if query.is_empty() {
            return Vec::new();
        }
        let mut out: Vec<Entry> = self
            .entries
            .values()
            .filter(|e| include_hidden || !e.hidden)
            .filter(|e| search::matches_name(&e.name, query))
            .cloned()
            .collect();
        out.sort_by(|a, b| {
            a.name
                .to_lowercase()
                .cmp(&b.name.to_lowercase())
                .then_with(|| a.path.cmp(&b.path))
        });
        out.truncate(max_results.max(1));
        out
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("创建索引目录：{e}"))?;
        }
        let mut entries: Vec<Entry> = self.entries.values().cloned().collect();
        entries.sort_by(|a, b| a.path.cmp(&b.path));
        let saved = SavedIndex {
            version: FORMAT_VERSION,
            root: self.root.clone(),
            built_at_ms: now_ms(),
            entries,
        };
        let tmp = path.with_extension("json.tmp");
        let text = serde_json::to_string(&saved).map_err(|e| e.to_string())?;
        fs::write(&tmp, text).map_err(|e| format!("写索引：{e}"))?;
        fs::rename(&tmp, path).map_err(|e| format!("提交索引：{e}"))
    }

    pub fn load(root: &Path, path: &Path) -> Option<Self> {
        let text = fs::read_to_string(path).ok()?;
        let saved: SavedIndex = serde_json::from_str(&text).ok()?;
        if saved.version != FORMAT_VERSION || saved.root != root {
            return None;
        }
        let age = now_ms().saturating_sub(saved.built_at_ms);
        if age > MAX_CACHE_AGE_MS {
            return None;
        }
        let mut index = Index::new(root.to_path_buf());
        for entry in saved.entries {
            index.entries.insert(lower(&entry.path), entry);
        }
        Some(index)
    }
}

fn lower(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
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
    use std::time::{SystemTime, UNIX_EPOCH};

    fn scratch(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "ae-index-{tag}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(dir.join("sub")).unwrap();
        fs::write(dir.join("Alpha.txt"), b"a").unwrap();
        fs::write(dir.join("sub/beta.md"), b"b").unwrap();
        fs::write(dir.join(".hidden.txt"), b"h").unwrap();
        dir
    }

    fn built(dir: &Path) -> Index {
        let mut index = Index::new(dir);
        index.build(&Cancel::new(), |_| {}).unwrap();
        index
    }

    #[test]
    fn build_indexes_tree_and_hidden_flag() {
        let dir = scratch("build");
        let index = built(&dir);
        assert!(index.len() >= 4, "根下 2 文件 + 子目录 + 子文件");
        let hits = index.query("alpha", false, 10);
        assert_eq!(hits.len(), 1);
        assert!(!hits[0].hidden);
        assert!(index.query("hidden", false, 10).is_empty());
        assert_eq!(index.query("hidden", true, 10).len(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn query_supports_wildcards_and_limit() {
        let dir = scratch("query");
        let index = built(&dir);
        assert_eq!(index.query("*.txt", false, 10).len(), 1);
        fs::write(dir.join("Alpha2.txt"), b"a").unwrap();
        let mut index = index;
        index.upsert(&dir.join("Alpha2.txt"));
        assert_eq!(index.query("alpha*", false, 10).len(), 2);
        assert_eq!(index.query("alpha*", false, 1).len(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn incremental_upsert_and_subtree_remove() {
        let dir = scratch("incremental");
        let mut index = built(&dir);
        let nested = dir.join("sub/beta.md");
        assert_eq!(index.query("beta", false, 10).len(), 1);
        index.remove(&dir.join("sub"));
        assert!(index.query("beta", false, 10).is_empty());

        // 文件仍在磁盘上：重新 upsert 应能把它加回索引。
        index.upsert(&nested);
        assert_eq!(index.query("beta", false, 10).len(), 1);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_and_load_roundtrip() {
        let dir = scratch("persist");
        let cache = dir.join("cache/index.json");
        let index = built(&dir);
        index.save(&cache).unwrap();
        let loaded = Index::load(&dir, &cache).expect("load");
        assert_eq!(loaded.len(), index.len());
        assert_eq!(loaded.query("alpha", false, 10).len(), 1);
        assert!(Index::load(Path::new("C:\\other"), &cache).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stale_cache_is_rejected() {
        let dir = scratch("stale");
        let cache = dir.join("cache/index.json");
        let index = built(&dir);
        index.save(&cache).unwrap();

        let text = fs::read_to_string(&cache).unwrap();
        let mut value: serde_json::Value = serde_json::from_str(&text).unwrap();
        value["built_at_ms"] = serde_json::json!(0);
        fs::write(&cache, serde_json::to_string(&value).unwrap()).unwrap();
        assert!(
            Index::load(&dir, &cache).is_none(),
            "过期缓存应触发重建"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn cancellation_stops_build() {
        let dir = scratch("cancel");
        let cancel = Cancel::new();
        cancel.cancel();
        let mut index = Index::new(&dir);
        assert_eq!(
            index.build(&cancel, |_| {}).unwrap_err(),
            "cancelled"
        );
        assert!(index.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }
}
