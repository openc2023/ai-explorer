//! 全盘秒搜索引（Everything 式）。
//!
//! - 枚举：`FSCTL_ENUM_USN_DATA`，经 [usn-journal-rs](https://github.com/wangfu91/usn-journal-rs)
//!   （MIT，0.5）读取。打开卷句柄需要管理员权限——宿主用一次性提权子进程导出，主程序保持普通权限；
//! - 内存：每个节点只存父下标、名称偏移/长度、标志，外加原名/小写名两份紧凑缓冲，
//!   百万文件约 40MB；路径不存，命中时沿父链现拼；
//! - 查询：空格分隔多关键词（全部命中），支持 `*` `?`；顺序扫描小写缓冲；
//! - 落盘：自定义小端二进制（无额外依赖），加载即用。
//!
//! 不做的：USN 增量（同样要管理员）；当前由宿主按需重新导出。

use std::io::{Read, Write};
use std::path::{Path, PathBuf};

const MAGIC: &[u8; 8] = b"AIEMFT01";
pub const FLAG_DIR: u8 = 1;
pub const FLAG_HIDDEN: u8 = 2;
pub const FLAG_SYSTEM: u8 = 4;
const NO_PARENT: u32 = u32::MAX;

#[derive(Clone, Copy, Debug)]
struct Node {
    parent: u32,
    off: u32,
    len: u16,
    flags: u8,
}

pub struct MftIndex {
    /// 卷根，如 `C:\`。
    root: String,
    nodes: Vec<Node>,
    names: String,
    lower: String,
    /// 每个节点在小写缓冲中的起点（Unicode 大小写可能变长，不能复用原名偏移）。
    lower_off: Vec<u32>,
    pub built_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub path: PathBuf,
    pub name: String,
    pub is_dir: bool,
    pub hidden: bool,
}

impl MftIndex {
    pub fn root(&self) -> &str {
        &self.root
    }
    pub fn len(&self) -> usize {
        self.nodes.len()
    }
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// 由 (id, 父 id, 名称, 标志) 列表构建。父 id 为 `root_id` 或找不到的挂到根下。
    pub fn from_records<K: std::hash::Hash + Eq + Copy>(
        root: &str,
        root_id: Option<K>,
        records: Vec<(K, K, String, u8)>,
    ) -> Self {
        use std::collections::HashMap;
        let mut map: HashMap<K, u32> = HashMap::with_capacity(records.len());
        for (i, r) in records.iter().enumerate() {
            map.insert(r.0, i as u32);
        }
        let mut idx = Self::empty(root);
        idx.nodes.reserve(records.len());
        for (_, parent, name, flags) in &records {
            let parent = if Some(*parent) == root_id {
                NO_PARENT
            } else {
                map.get(parent).copied().unwrap_or(NO_PARENT)
            };
            idx.push(parent, name, *flags);
        }
        idx
    }

    fn empty(root: &str) -> Self {
        let mut root = root.replace('/', "\\");
        if !root.ends_with('\\') {
            root.push('\\');
        }
        Self {
            root,
            nodes: Vec::new(),
            names: String::new(),
            lower: String::new(),
            lower_off: Vec::new(),
            built_at_ms: now_ms(),
        }
    }

    fn push(&mut self, parent: u32, name: &str, flags: u8) {
        let name = if name.len() > u16::MAX as usize { "" } else { name };
        self.nodes.push(Node {
            parent,
            off: self.names.len() as u32,
            len: name.len() as u16,
            flags,
        });
        self.names.push_str(name);
        self.lower_off.push(self.lower.len() as u32);
        self.lower.push_str(&name.to_lowercase());
    }

    fn name(&self, i: usize) -> &str {
        let n = self.nodes[i];
        &self.names[n.off as usize..n.off as usize + n.len as usize]
    }

    fn lower_name(&self, i: usize) -> &str {
        let start = self.lower_off[i] as usize;
        let end = self
            .lower_off
            .get(i + 1)
            .map(|&o| o as usize)
            .unwrap_or(self.lower.len());
        &self.lower[start..end]
    }

    /// 沿父链拼完整路径；父链成环（损坏）时截断。
    pub fn path_of(&self, i: usize) -> PathBuf {
        let mut parts = Vec::new();
        let mut cur = i as u32;
        let mut guard = 0;
        while cur != NO_PARENT && guard < 512 {
            parts.push(self.name(cur as usize));
            cur = self.nodes[cur as usize].parent;
            guard += 1;
        }
        let mut s = self.root.clone();
        for (k, p) in parts.iter().rev().enumerate() {
            if k > 0 {
                s.push('\\');
            }
            s.push_str(p);
        }
        PathBuf::from(s)
    }

    /// 多关键词（空格分隔，全部命中）查询，返回 (前 `limit` 条, 总命中数)。
    /// 隐藏 + 系统（$MFT 等元文件、系统保护文件）始终排除。
    pub fn query(&self, query: &str, include_hidden: bool, limit: usize) -> (Vec<Hit>, usize) {
        let terms: Vec<String> = query.split_whitespace().map(|t| t.to_lowercase()).collect();
        if terms.is_empty() {
            return (Vec::new(), 0);
        }
        let mut hits = Vec::new();
        let mut total = 0usize;
        for i in 0..self.nodes.len() {
            let n = self.nodes[i];
            if n.flags & FLAG_SYSTEM != 0 && n.flags & FLAG_HIDDEN != 0 {
                continue;
            }
            if !include_hidden && n.flags & FLAG_HIDDEN != 0 {
                continue;
            }
            let lname = self.lower_name(i);
            if !terms.iter().all(|t| search::matches_lower(lname, t)) {
                continue;
            }
            total += 1;
            if hits.len() < limit {
                hits.push(i);
            }
        }
        // 目录优先、短名优先（更接近精确命中），再按名称。
        hits.sort_by(|&a, &b| {
            let (na, nb) = (self.nodes[a], self.nodes[b]);
            (nb.flags & FLAG_DIR)
                .cmp(&(na.flags & FLAG_DIR))
                .then(na.len.cmp(&nb.len))
                .then_with(|| self.lower_name(a).cmp(self.lower_name(b)))
        });
        let out = hits
            .into_iter()
            .map(|i| {
                let n = self.nodes[i];
                Hit {
                    path: self.path_of(i),
                    name: self.name(i).to_string(),
                    is_dir: n.flags & FLAG_DIR != 0,
                    hidden: n.flags & FLAG_HIDDEN != 0,
                }
            })
            .collect();
        (out, total)
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("创建索引目录：{e}"))?;
        }
        let tmp = path.with_extension("tmp");
        let mut buf: Vec<u8> = Vec::with_capacity(self.names.len() + self.nodes.len() * 7 + 64);
        buf.extend_from_slice(MAGIC);
        buf.extend_from_slice(&self.built_at_ms.to_le_bytes());
        buf.extend_from_slice(&(self.root.len() as u32).to_le_bytes());
        buf.extend_from_slice(self.root.as_bytes());
        buf.extend_from_slice(&(self.nodes.len() as u32).to_le_bytes());
        buf.extend_from_slice(&(self.names.len() as u32).to_le_bytes());
        buf.extend_from_slice(self.names.as_bytes());
        for n in &self.nodes {
            buf.extend_from_slice(&n.parent.to_le_bytes());
            buf.extend_from_slice(&n.len.to_le_bytes());
            buf.push(n.flags);
        }
        std::fs::File::create(&tmp)
            .and_then(|mut f| f.write_all(&buf).and_then(|_| f.sync_all()))
            .map_err(|e| format!("写索引：{e}"))?;
        std::fs::rename(&tmp, path).map_err(|e| format!("替换索引：{e}"))
    }

    pub fn load(path: &Path) -> Result<Self, String> {
        let mut data = Vec::new();
        std::fs::File::open(path)
            .and_then(|mut f| f.read_to_end(&mut data))
            .map_err(|e| format!("读索引：{e}"))?;
        let mut r = Reader { d: &data, p: 0 };
        if r.take(8)? != MAGIC {
            return Err("索引格式不符".into());
        }
        let built = i64::from_le_bytes(r.take(8)?.try_into().unwrap());
        let rl = r.u32()? as usize;
        let root = String::from_utf8(r.take(rl)?.to_vec()).map_err(|_| "索引损坏")?;
        let count = r.u32()? as usize;
        let nl = r.u32()? as usize;
        let names = std::str::from_utf8(r.take(nl)?).map_err(|_| "索引损坏")?;
        let mut idx = Self::empty(&root);
        idx.built_at_ms = built;
        idx.nodes.reserve(count);
        let mut off = 0usize;
        for _ in 0..count {
            let parent = r.u32()?;
            let len = u16::from_le_bytes(r.take(2)?.try_into().unwrap()) as usize;
            let flags = r.take(1)?[0];
            let name = names.get(off..off + len).ok_or("索引损坏")?;
            off += len;
            if parent != NO_PARENT && parent as usize >= count {
                return Err("索引损坏".into());
            }
            idx.push(parent, name, flags);
        }
        Ok(idx)
    }
}

struct Reader<'a> {
    d: &'a [u8],
    p: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let s = self.d.get(self.p..self.p + n).ok_or("索引截断")?;
        self.p += n;
        Ok(s)
    }
    fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// 当前进程是否已提权（能直接读 MFT）。
pub fn is_elevated() -> bool {
    #[cfg(windows)]
    {
        usn_journal_rs::privilege::is_elevated().unwrap_or(false)
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// 枚举 NTFS 卷 `drive`（如 'C'）的 MFT 构建索引。需要管理员权限；非 NTFS 卷返回错误。
#[cfg(windows)]
pub fn build(drive: char) -> Result<MftIndex, String> {
    use usn_journal_rs::volume::Volume;
    let volume =
        Volume::from_drive_letter(drive).map_err(|e| format!("打开卷 {drive}: 失败：{e}"))?;
    let mft = volume.mft();
    let mut records = Vec::with_capacity(1 << 18);
    for entry in mft.iter() {
        let Ok(e) = entry else { continue };
        let mut flags = 0u8;
        if e.is_dir() {
            flags |= FLAG_DIR;
        }
        if e.is_hidden() {
            flags |= FLAG_HIDDEN;
        }
        if e.is_system() {
            flags |= FLAG_SYSTEM;
        }
        records.push((e.fid, e.parent_fid, e.file_name.to_string_lossy().into_owned(), flags));
    }
    // NTFS 根目录记录号固定为 5；根本身不在枚举结果里。
    let root_fid = records.iter().map(|r| r.1).find(|f| {
        matches!(f, usn_journal_rs::Fid::Standard(v) if v & ((1u64 << 48) - 1) == 5)
    });
    Ok(MftIndex::from_records(&format!("{drive}:\\"), root_fid, records))
}

#[cfg(not(windows))]
pub fn build(_drive: char) -> Result<MftIndex, String> {
    Err("仅支持 Windows NTFS".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> MftIndex {
        MftIndex::from_records(
            "C:",
            Some(5u64),
            vec![
                (10, 5, "Users".into(), FLAG_DIR),
                (11, 10, "Alice".into(), FLAG_DIR),
                (12, 11, "Report Final.docx".into(), 0),
                (13, 11, "report-draft.TXT".into(), 0),
                (14, 5, "$MFT".into(), FLAG_HIDDEN | FLAG_SYSTEM),
                (15, 11, ".secret".into(), FLAG_HIDDEN),
                (16, 999, "orphan.txt".into(), 0),
            ],
        )
    }

    #[test]
    fn resolves_paths_via_parent_chain() {
        let idx = sample();
        let (hits, total) = idx.query("final", false, 10);
        assert_eq!(total, 1);
        assert_eq!(hits[0].path, PathBuf::from(r"C:\Users\Alice\Report Final.docx"));
        let (hits, _) = idx.query("orphan", false, 10);
        assert_eq!(hits[0].path, PathBuf::from(r"C:\orphan.txt"));
    }

    #[test]
    fn multi_term_wildcard_case_insensitive_and_hidden_filter() {
        let idx = sample();
        assert_eq!(idx.query("REPORT", false, 10).1, 2);
        assert_eq!(idx.query("report txt", false, 10).1, 1);
        assert_eq!(idx.query("*.docx", false, 10).1, 1);
        assert_eq!(idx.query("secret", false, 10).1, 0);
        assert_eq!(idx.query("secret", true, 10).1, 1);
        assert_eq!(idx.query("mft", true, 10).1, 0, "系统元文件始终排除");
    }

    #[test]
    fn limit_keeps_total_and_dirs_first() {
        let idx = sample();
        let (hits, total) = idx.query("e", true, 2);
        assert_eq!(hits.len(), 2);
        assert!(total > 2);
        assert!(hits[0].is_dir);
    }

    #[test]
    fn save_load_roundtrip_and_rejects_garbage() {
        let idx = sample();
        let dir = std::env::temp_dir().join("aie_mft_test");
        let f = dir.join("c.idx");
        idx.save(&f).unwrap();
        let back = MftIndex::load(&f).unwrap();
        assert_eq!(back.len(), idx.len());
        assert_eq!(back.query("final", false, 5).0, idx.query("final", false, 5).0);
        std::fs::write(&f, b"AIEMFT01garbage").unwrap();
        assert!(MftIndex::load(&f).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    #[ignore = "需要管理员权限：在提权终端运行 cargo test -p mft -- --ignored --nocapture"]
    fn real_volume_enumeration() {
        let t = std::time::Instant::now();
        let idx = build('C').expect("枚举 C: MFT");
        assert!(idx.len() > 1000);
        let built = t.elapsed();
        let t = std::time::Instant::now();
        let (hits, total) = idx.query("notepad.exe", true, 5);
        eprintln!("{} 项，枚举 {built:?}，查询 {:?}，命中 {total} {:?}", idx.len(), t.elapsed(), hits.first());
        assert!(!hits.is_empty());
    }
}
