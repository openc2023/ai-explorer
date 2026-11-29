//! 全盘秒搜索引（Everything 式），带增量更新。
//!
//! - 全量：`FSCTL_ENUM_USN_DATA` 枚举 MFT，经 [usn-journal-rs](https://github.com/wangfu91/usn-journal-rs)
//!   （MIT，0.5）读取。打开卷句柄需要管理员权限——宿主用一次性提权子进程导出，主程序保持普通权限；
//! - 增量（两条路）：
//!   1. **在线**（普通权限）：宿主监视盘根，[`MftIndex::apply_paths`] 用文件 ID（FRN）精确定位新建/改名/移动，
//!      删除按“父目录 + 名称”成批处理（一次线性扫描）；
//!   2. **离线补读**（需管理员）：全量时记下 USN 日志 `journal_id + next_usn`，之后 [`catch_up`]
//!      只读这之后的记录；日志被重建或已覆盖时返回 [`CatchUp::NeedRebuild`]。
//! - 内存：每节点约 24 字节 + 原名/小写名两份紧凑缓冲；删除打墓碑，落盘时压实；
//! - 查询：空格分隔多关键词（全部命中），支持 `*` `?`；顺序扫描小写缓冲；
//! - 落盘：自定义小端二进制（无额外依赖）。

use std::collections::{HashMap, HashSet};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

const MAGIC: &[u8; 8] = b"AIEMFT02";
pub const FLAG_DIR: u8 = 1;
pub const FLAG_HIDDEN: u8 = 2;
pub const FLAG_SYSTEM: u8 = 4;
const FLAG_DELETED: u8 = 0x80;
const NO_PARENT: u32 = u32::MAX;

#[derive(Clone, Copy, Debug)]
struct Node {
    frn: u64,
    parent: u32,
    off: u32,
    lower_off: u32,
    len: u16,
    lower_len: u16,
    flags: u8,
}

pub struct MftIndex {
    /// 卷根，如 `C:\`。
    root: String,
    root_frn: u64,
    nodes: Vec<Node>,
    names: String,
    lower: String,
    /// FRN → 下标，首次增量时懒建。
    by_frn: Option<HashMap<u64, u32>>,
    pub built_at_ms: i64,
    /// USN 日志位置（0 表示卷未启用日志，无法离线补读）。
    pub journal_id: u64,
    pub next_usn: i64,
    /// 最近一次增量（在线或补读）的时间。
    pub synced_at_ms: i64,
    dirty: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub path: PathBuf,
    pub name: String,
    pub is_dir: bool,
    pub hidden: bool,
}

/// 文件 ID（与 MFT 枚举、USN 记录中的 FileReferenceNumber 一致）。ReFS 的 128 位 ID 折叠为 64 位。
#[cfg(windows)]
fn fid64(f: usn_journal_rs::Fid) -> u64 {
    match f {
        usn_journal_rs::Fid::Standard(v) => v,
        usn_journal_rs::Fid::Extended(v) => (v as u64) ^ ((v >> 64) as u64),
    }
}

impl MftIndex {
    pub fn root(&self) -> &str {
        &self.root
    }
    /// 有效（未删除）条目数。
    pub fn len(&self) -> usize {
        self.nodes.iter().filter(|n| n.flags & FLAG_DELETED == 0).count()
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    /// 由 (frn, 父 frn, 名称, 标志) 列表构建。父为 `root_frn` 或找不到的挂到根下。
    pub fn from_records(root: &str, root_frn: u64, records: Vec<(u64, u64, String, u8)>) -> Self {
        let mut map: HashMap<u64, u32> = HashMap::with_capacity(records.len());
        for (i, r) in records.iter().enumerate() {
            map.insert(r.0, i as u32);
        }
        let mut idx = Self::empty(root, root_frn);
        idx.nodes.reserve(records.len());
        for (frn, parent, name, flags) in &records {
            let parent = if *parent == root_frn {
                NO_PARENT
            } else {
                map.get(parent).copied().unwrap_or(NO_PARENT)
            };
            idx.push(*frn, parent, name, *flags);
        }
        idx.by_frn = Some(map);
        idx
    }

    fn empty(root: &str, root_frn: u64) -> Self {
        let mut root = root.replace('/', "\\");
        if !root.ends_with('\\') {
            root.push('\\');
        }
        let now = now_ms();
        Self {
            root,
            root_frn,
            nodes: Vec::new(),
            names: String::new(),
            lower: String::new(),
            by_frn: None,
            built_at_ms: now,
            journal_id: 0,
            next_usn: 0,
            synced_at_ms: now,
            dirty: false,
        }
    }

    fn store_name(&mut self, name: &str) -> (u32, u16, u32, u16) {
        let name = if name.len() > u16::MAX as usize { "" } else { name };
        let lower = name.to_lowercase();
        let lower = if lower.len() > u16::MAX as usize { String::new() } else { lower };
        let off = self.names.len() as u32;
        let lower_off = self.lower.len() as u32;
        self.names.push_str(name);
        self.lower.push_str(&lower);
        (off, name.len() as u16, lower_off, lower.len() as u16)
    }

    fn push(&mut self, frn: u64, parent: u32, name: &str, flags: u8) -> u32 {
        let (off, len, lower_off, lower_len) = self.store_name(name);
        self.nodes.push(Node { frn, parent, off, lower_off, len, lower_len, flags });
        let i = (self.nodes.len() - 1) as u32;
        if let Some(m) = self.by_frn.as_mut() {
            m.insert(frn, i);
        }
        i
    }

    fn frn_map(&mut self) -> &mut HashMap<u64, u32> {
        if self.by_frn.is_none() {
            let mut m = HashMap::with_capacity(self.nodes.len());
            for (i, n) in self.nodes.iter().enumerate() {
                m.insert(n.frn, i as u32);
            }
            self.by_frn = Some(m);
        }
        self.by_frn.as_mut().unwrap()
    }

    fn name(&self, i: usize) -> &str {
        let n = self.nodes[i];
        &self.names[n.off as usize..n.off as usize + n.len as usize]
    }

    fn lower_name(&self, i: usize) -> &str {
        let n = self.nodes[i];
        &self.lower[n.lower_off as usize..n.lower_off as usize + n.lower_len as usize]
    }

    /// 自身及所有祖先都未删除。父链成环（损坏）视为不可用。
    fn alive(&self, i: usize) -> bool {
        let mut cur = i as u32;
        let mut guard = 0;
        while cur != NO_PARENT {
            if self.nodes[cur as usize].flags & FLAG_DELETED != 0 || guard > 512 {
                return false;
            }
            cur = self.nodes[cur as usize].parent;
            guard += 1;
        }
        true
    }

    /// 沿父链拼完整路径。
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

    // ---------------- 增量 ----------------

    /// 新建 / 改名 / 移动 / 属性变化：按 FRN 定位，已有则就地更新（目录改名后子项路径自动跟随）。
    /// 父目录不在索引里（例如被排除或尚未见过）时返回 false，不插入错误路径。
    pub fn upsert(&mut self, frn: u64, parent_frn: u64, name: &str, flags: u8) -> bool {
        if frn == self.root_frn || name.is_empty() {
            return false;
        }
        let parent = if parent_frn == self.root_frn {
            NO_PARENT
        } else {
            match self.frn_map().get(&parent_frn) {
                Some(&p) => p,
                None => return false,
            }
        };
        let existing = self.frn_map().get(&frn).copied();
        self.dirty = true;
        match existing {
            Some(i) => {
                let i = i as usize;
                if self.name(i) != name {
                    let (off, len, lower_off, lower_len) = self.store_name(name);
                    let n = &mut self.nodes[i];
                    n.off = off;
                    n.len = len;
                    n.lower_off = lower_off;
                    n.lower_len = lower_len;
                }
                let n = &mut self.nodes[i];
                n.parent = parent;
                n.flags = flags & !FLAG_DELETED;
            }
            None => {
                self.push(frn, parent, name, flags);
            }
        }
        true
    }

    /// 按 FRN 删除（USN 记录给出 FRN）。
    pub fn delete_frn(&mut self, frn: u64) {
        if let Some(&i) = self.frn_map().get(&frn) {
            self.nodes[i as usize].flags |= FLAG_DELETED;
            self.dirty = true;
        }
    }

    /// 按“父 FRN + 名称”成批删除（目录监视只给出已消失的路径，拿不到 FRN）。一次线性扫描。
    pub fn delete_names(&mut self, items: &[(u64, String)]) -> usize {
        if items.is_empty() {
            return 0;
        }
        let mut want: HashSet<(u32, String)> = HashSet::new();
        for (parent_frn, name) in items {
            let p = if *parent_frn == self.root_frn {
                NO_PARENT
            } else {
                match self.frn_map().get(parent_frn) {
                    Some(&p) => p,
                    None => continue,
                }
            };
            want.insert((p, name.to_lowercase()));
        }
        let mut hit = 0;
        for i in 0..self.nodes.len() {
            let n = self.nodes[i];
            if n.flags & FLAG_DELETED != 0 {
                continue;
            }
            if want.contains(&(n.parent, self.lower_name(i).to_string())) {
                self.nodes[i].flags |= FLAG_DELETED;
                hit += 1;
            }
        }
        if hit > 0 {
            self.dirty = true;
        }
        hit
    }

    /// 应用目录监视给出的一批路径变化（普通权限即可）。
    /// `changed`：新建/修改/改名后的新路径；`removed`：已消失的路径。返回实际生效条数。
    pub fn apply_paths(&mut self, changed: &[PathBuf], removed: &[PathBuf]) -> usize {
        let root_lower = self.root.to_lowercase();
        let under = |p: &Path| p.to_string_lossy().to_lowercase().starts_with(&root_lower);
        let mut n = 0;
        // 浅的先处理，保证父目录先入索引。
        let mut changed: Vec<&PathBuf> = changed.iter().filter(|p| under(p)).collect();
        changed.sort_by_key(|p| p.components().count());
        changed.dedup();
        for p in changed {
            let (Some(parent), Some(name)) = (p.parent(), p.file_name()) else { continue };
            let (Some((frn, flags)), Some((pfrn, _))) = (file_id(p), file_id(parent)) else {
                continue;
            };
            if self.upsert(frn, pfrn, &name.to_string_lossy(), flags) {
                n += 1;
            }
        }
        let mut dels = Vec::new();
        for p in removed.iter().filter(|p| under(p)) {
            if p.exists() {
                continue; // 删后又建（编辑器原子保存）：以现状为准
            }
            let (Some(parent), Some(name)) = (p.parent(), p.file_name()) else { continue };
            if let Some((pfrn, _)) = file_id(parent) {
                dels.push((pfrn, name.to_string_lossy().into_owned()));
            }
        }
        n += self.delete_names(&dels);
        if n > 0 {
            self.synced_at_ms = now_ms();
        }
        n
    }

    // ---------------- 查询 ----------------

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
            if n.flags & FLAG_DELETED != 0 {
                continue;
            }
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
            // 祖先被删的孤儿只在命中时检查（命中很少，代价可忽略）。
            if !self.alive(i) {
                continue;
            }
            total += 1;
            if hits.len() < limit {
                hits.push(i);
            }
        }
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

    // ---------------- 落盘 ----------------

    /// 落盘前压实：丢弃墓碑与孤儿、重排名称缓冲（改名产生的旧名不再占空间）。
    fn compacted(&self) -> Vec<(u64, u32, &str, u8)> {
        let mut remap = vec![NO_PARENT; self.nodes.len()];
        let mut keep = Vec::with_capacity(self.nodes.len());
        // 父可能排在子之后（改名/移动后），先按 alive 判定，再映射下标。
        for i in 0..self.nodes.len() {
            if self.alive(i) {
                remap[i] = keep.len() as u32;
                keep.push(i);
            }
        }
        keep.iter()
            .map(|&i| {
                let n = self.nodes[i];
                let p = if n.parent == NO_PARENT { NO_PARENT } else { remap[n.parent as usize] };
                (n.frn, p, self.name(i), n.flags)
            })
            .collect()
    }

    pub fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("创建索引目录：{e}"))?;
        }
        let rows = self.compacted();
        let names_len: usize = rows.iter().map(|r| r.2.len()).sum();
        let mut buf: Vec<u8> = Vec::with_capacity(names_len + rows.len() * 15 + 96);
        buf.extend_from_slice(MAGIC);
        buf.extend_from_slice(&self.built_at_ms.to_le_bytes());
        buf.extend_from_slice(&self.synced_at_ms.to_le_bytes());
        buf.extend_from_slice(&self.journal_id.to_le_bytes());
        buf.extend_from_slice(&self.next_usn.to_le_bytes());
        buf.extend_from_slice(&self.root_frn.to_le_bytes());
        buf.extend_from_slice(&(self.root.len() as u32).to_le_bytes());
        buf.extend_from_slice(self.root.as_bytes());
        buf.extend_from_slice(&(rows.len() as u32).to_le_bytes());
        buf.extend_from_slice(&(names_len as u32).to_le_bytes());
        for r in &rows {
            buf.extend_from_slice(r.2.as_bytes());
        }
        for r in &rows {
            buf.extend_from_slice(&r.0.to_le_bytes());
            buf.extend_from_slice(&r.1.to_le_bytes());
            buf.extend_from_slice(&(r.2.len() as u16).to_le_bytes());
            buf.push(r.3);
        }
        let tmp = path.with_extension("tmp");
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
            return Err("索引格式不符（旧版本），请重建".into());
        }
        let built = r.i64()?;
        let synced = r.i64()?;
        let journal_id = r.i64()? as u64;
        let next_usn = r.i64()?;
        let root_frn = r.i64()? as u64;
        let rl = r.u32()? as usize;
        let root = String::from_utf8(r.take(rl)?.to_vec()).map_err(|_| "索引损坏")?;
        let count = r.u32()? as usize;
        let nl = r.u32()? as usize;
        let names = std::str::from_utf8(r.take(nl)?).map_err(|_| "索引损坏")?;
        let mut idx = Self::empty(&root, root_frn);
        idx.built_at_ms = built;
        idx.synced_at_ms = synced;
        idx.journal_id = journal_id;
        idx.next_usn = next_usn;
        idx.nodes.reserve(count);
        idx.names.reserve(nl);
        idx.lower.reserve(nl);
        let mut off = 0usize;
        for _ in 0..count {
            let frn = r.i64()? as u64;
            let parent = r.u32()?;
            let len = u16::from_le_bytes(r.take(2)?.try_into().unwrap()) as usize;
            let flags = r.take(1)?[0];
            let name = names.get(off..off + len).ok_or("索引损坏")?;
            off += len;
            if parent != NO_PARENT && parent as usize >= count {
                return Err("索引损坏".into());
            }
            idx.push(frn, parent, name, flags);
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
    fn i64(&mut self) -> Result<i64, String> {
        Ok(i64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// 路径的文件 ID 与标志（普通权限：只请求属性，目录用 BACKUP_SEMANTICS 打开）。
#[cfg(windows)]
pub fn file_id(path: &Path) -> Option<(u64, u8)> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
        FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_SYSTEM,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    let w: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let h = unsafe {
        CreateFileW(
            PCWSTR(w.as_ptr()),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            None,
        )
    }
    .ok()?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    let ok = unsafe { GetFileInformationByHandle(h, &mut info) }.is_ok();
    let _ = unsafe { CloseHandle(h) };
    if !ok {
        return None;
    }
    let frn = ((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64;
    let a = info.dwFileAttributes;
    let mut flags = 0;
    if a & FILE_ATTRIBUTE_DIRECTORY.0 != 0 {
        flags |= FLAG_DIR;
    }
    if a & FILE_ATTRIBUTE_HIDDEN.0 != 0 {
        flags |= FLAG_HIDDEN;
    }
    if a & FILE_ATTRIBUTE_SYSTEM.0 != 0 {
        flags |= FLAG_SYSTEM;
    }
    Some((frn, flags))
}

#[cfg(not(windows))]
pub fn file_id(_path: &Path) -> Option<(u64, u8)> {
    None
}

/// 当前进程是否已提权（能直接读 MFT / USN）。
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

/// 枚举 NTFS 卷 `drive`（如 'C'）的 MFT 构建索引，并记下 USN 日志位置。需要管理员权限。
#[cfg(windows)]
pub fn build(drive: char) -> Result<MftIndex, String> {
    use usn_journal_rs::volume::Volume;
    let volume =
        Volume::from_drive_letter(drive).map_err(|e| format!("打开卷 {drive}: 失败：{e}"))?;
    // 先记日志位置再枚举：枚举期间的改动会在下次补读时重放（按 FRN 幂等）。
    // 只查询不创建：卷未启用日志时不改动系统设置，只是不能离线补读。
    let journal = volume.journal().query().ok();
    let root_frn = file_id(Path::new(&format!("{drive}:\\"))).map(|x| x.0).unwrap_or(5);
    let mut records = Vec::with_capacity(1 << 18);
    for entry in volume.mft().iter() {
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
        records.push((fid64(e.fid), fid64(e.parent_fid), e.file_name.to_string_lossy().into_owned(), flags));
    }
    let mut idx = MftIndex::from_records(&format!("{drive}:\\"), root_frn, records);
    if let Some(j) = journal {
        idx.journal_id = j.journal_id;
        idx.next_usn = j.next_usn.0;
    }
    Ok(idx)
}

#[cfg(not(windows))]
pub fn build(_drive: char) -> Result<MftIndex, String> {
    Err("仅支持 Windows NTFS".into())
}

#[derive(Debug, PartialEq, Eq)]
pub enum CatchUp {
    /// 补读完成：应用了多少条记录。
    Applied(usize),
    /// 日志被重建 / 已覆盖 / 未启用：必须全量重建。
    NeedRebuild(String),
}

/// 从索引记下的位置补读 USN 日志（需要管理员权限）。
#[cfg(windows)]
pub fn catch_up(idx: &mut MftIndex, drive: char) -> Result<CatchUp, String> {
    use usn_journal_rs::journal::JournalIterOptions;
    use usn_journal_rs::volume::Volume;
    use usn_journal_rs::{Usn, UsnReason};
    if idx.journal_id == 0 {
        return Ok(CatchUp::NeedRebuild("建索引时该卷未启用 USN 日志".into()));
    }
    let volume =
        Volume::from_drive_letter(drive).map_err(|e| format!("打开卷 {drive}: 失败：{e}"))?;
    let journal = volume.journal();
    let data = journal.query().map_err(|e| format!("查询 USN 日志：{e}"))?;
    if data.journal_id != idx.journal_id {
        return Ok(CatchUp::NeedRebuild("USN 日志已被重建".into()));
    }
    if idx.next_usn < data.lowest_valid_usn.0 {
        return Ok(CatchUp::NeedRebuild("离线太久，USN 日志已覆盖".into()));
    }
    let end = data.next_usn.0;
    let opts = JournalIterOptions::builder()
        .start_usn(Usn::new(idx.next_usn))
        .build()
        .map_err(|e| e.to_string())?;
    let mut n = 0;
    for rec in journal.iter_with_options(opts).map_err(|e| format!("读取 USN 日志：{e}"))? {
        let Ok(e) = rec else { continue };
        if e.usn.0 >= end {
            break;
        }
        let frn = fid64(e.fid);
        if e.reason.contains(UsnReason::FILE_DELETE) {
            idx.delete_frn(frn);
            n += 1;
            continue;
        }
        // 改名的旧名记录忽略，以新名记录为准。
        if e.reason.contains(UsnReason::RENAME_OLD_NAME) && !e.reason.contains(UsnReason::RENAME_NEW_NAME) {
            continue;
        }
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
        if idx.upsert(frn, fid64(e.parent_fid), &e.file_name.to_string_lossy(), flags) {
            n += 1;
        }
    }
    idx.next_usn = end;
    idx.synced_at_ms = now_ms();
    idx.dirty = true;
    Ok(CatchUp::Applied(n))
}

#[cfg(not(windows))]
pub fn catch_up(_idx: &mut MftIndex, _drive: char) -> Result<CatchUp, String> {
    Err("仅支持 Windows NTFS".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> MftIndex {
        MftIndex::from_records(
            "C:",
            5,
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
    fn upsert_creates_renames_and_moves_by_frn() {
        let mut idx = sample();
        assert!(idx.upsert(20, 11, "new.md", 0));
        assert_eq!(idx.query("new.md", false, 5).0[0].path, PathBuf::from(r"C:\Users\Alice\new.md"));
        // 目录改名：子项路径跟随
        assert!(idx.upsert(11, 10, "Bob", FLAG_DIR));
        assert_eq!(idx.query("final", false, 5).0[0].path, PathBuf::from(r"C:\Users\Bob\Report Final.docx"));
        assert_eq!(idx.query("alice", false, 5).1, 0);
        // 移动到根
        assert!(idx.upsert(12, 5, "Report Final.docx", 0));
        assert_eq!(idx.query("final", false, 5).0[0].path, PathBuf::from(r"C:\Report Final.docx"));
        // 父未知不插入
        assert!(!idx.upsert(30, 777, "ghost.txt", 0));
        assert_eq!(idx.query("ghost", false, 5).1, 0);
        assert!(idx.is_dirty());
    }

    #[test]
    fn deletes_by_frn_and_by_names_hide_subtree() {
        let mut idx = sample();
        idx.delete_names(&[(10, "ALICE".into())]);
        assert_eq!(idx.query("report", true, 5).1, 0, "删目录后子项也不可见");
        assert_eq!(idx.query("users", false, 5).1, 1);
        // 删后同 FRN 再出现（撤销删除 / 移回）复活
        assert!(idx.upsert(11, 10, "Alice", FLAG_DIR));
        assert_eq!(idx.query("report", false, 5).1, 2);
        idx.delete_frn(13);
        assert_eq!(idx.query("draft", false, 5).1, 0);
    }

    #[test]
    fn save_compacts_and_roundtrips_journal_state() {
        let mut idx = sample();
        idx.journal_id = 77;
        idx.next_usn = 12345;
        idx.upsert(11, 10, "Bob", FLAG_DIR);
        idx.delete_frn(13);
        idx.upsert(21, 11, "later.txt", 0);
        let dir = std::env::temp_dir().join("aie_mft_test2");
        let f = dir.join("c.mft");
        idx.save(&f).unwrap();
        let mut back = MftIndex::load(&f).unwrap();
        assert_eq!(back.journal_id, 77);
        assert_eq!(back.next_usn, 12345);
        assert_eq!(back.len(), idx.len());
        assert_eq!(back.query("later", false, 5).0[0].path, PathBuf::from(r"C:\Users\Bob\later.txt"));
        assert_eq!(back.query("draft", false, 5).1, 0);
        // 加载后仍可按 FRN 增量
        assert!(back.upsert(22, 11, "after-load.txt", 0));
        assert_eq!(back.query("after-load", false, 5).1, 1);
        std::fs::write(&f, b"AIEMFT02garbage").unwrap();
        assert!(MftIndex::load(&f).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn apply_paths_tracks_real_files_without_admin() {
        let base = std::env::temp_dir().join("aie_mft_live");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        // 以临时目录为“卷根”构造索引
        let root_frn = file_id(&base).unwrap().0;
        let mut idx = MftIndex::from_records(&base.to_string_lossy(), root_frn, vec![]);
        let d = base.join("proj");
        std::fs::create_dir(&d).unwrap();
        let f = d.join("main.rs");
        std::fs::write(&f, b"fn main(){}").unwrap();
        assert_eq!(idx.apply_paths(&[f.clone(), d.clone()], &[]), 2, "浅的先处理");
        assert_eq!(idx.query("main.rs", false, 5).0[0].path, f);
        // 改名目录：FRN 不变，子项跟随
        let d2 = base.join("renamed");
        std::fs::rename(&d, &d2).unwrap();
        idx.apply_paths(&[d2.clone()], &[d.clone()]);
        assert_eq!(idx.query("main.rs", false, 5).0[0].path, d2.join("main.rs"));
        // 删除
        std::fs::remove_file(d2.join("main.rs")).unwrap();
        idx.apply_paths(&[], &[d2.join("main.rs")]);
        assert_eq!(idx.query("main.rs", false, 5).1, 0);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    #[ignore = "需要管理员权限：在提权终端运行 cargo test -p mft -- --ignored --nocapture"]
    fn real_volume_build_and_catch_up() {
        let t = std::time::Instant::now();
        let mut idx = build('C').expect("枚举 C: MFT");
        assert!(idx.len() > 1000);
        let built = t.elapsed();
        let t = std::time::Instant::now();
        let (hits, total) = idx.query("notepad.exe", true, 5);
        eprintln!("{} 项，枚举 {built:?}，查询 {:?}，命中 {total} {:?}", idx.len(), t.elapsed(), hits.first());
        assert!(!hits.is_empty());
        let probe = std::env::temp_dir().join("aie_usn_probe_file.txt");
        std::fs::write(&probe, b"x").unwrap();
        let r = catch_up(&mut idx, 'C').unwrap();
        eprintln!("补读：{r:?}");
        assert_eq!(idx.query("aie_usn_probe_file", true, 5).1, 1);
        let _ = std::fs::remove_file(probe);
    }
}
