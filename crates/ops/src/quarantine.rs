//! 私有回收区（quarantine）。
//!
//! 为什么不用系统回收站：Windows 的回收站依赖 Shell（IFileOperation / 回收站文件夹枚举）。
//! 在非交互会话里实测 `trash::os_limited::list()` 永远返回 0，删除后文件也从不出现在回收站 ——
//! 也就是"删除"退化成静默永久删除。这不能作为默认行为。
//!
//! 因此默认删除 = 移动到私有回收区：
//! - 一定可撤销（原路径写在 meta 里）；
//! - 不依赖 Shell / 不弹 UI / 不受会话类型影响；
//! - 代价是文件不在系统回收站里，系统回收站集成留到 M4 的平台层。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use vfs::Cancel;

use crate::error::{OpsError, OpsResult};
use crate::{copy_entry, remove_entry, Conflict, CopyOptions};

static SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Quarantined {
    pub id: String,
    pub original: PathBuf,
}

#[derive(Debug, Clone)]
pub struct Quarantine {
    root: PathBuf,
}

impl Quarantine {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn item_dir(&self, id: &str) -> PathBuf {
        self.root.join(id)
    }

    /// 把路径移入回收区，返回可用于还原的句柄。
    pub fn trash(&self, path: &Path, cancel: &Cancel) -> OpsResult<Quarantined> {
        if path.parent().is_none() {
            return Err(OpsError::Refused("拒绝删除根目录"));
        }
        if cancel.is_cancelled() {
            return Err(OpsError::Cancelled);
        }

        let name = path
            .file_name()
            .ok_or(OpsError::Refused("源路径没有文件名"))?
            .to_os_string();

        let ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let id = format!("{ms}-{}", SEQ.fetch_add(1, Ordering::Relaxed));

        let item_dir = self.item_dir(&id);
        fs::create_dir_all(&item_dir).map_err(|e| OpsError::from_io(&item_dir, &e))?;

        let dest = item_dir.join(&name);

        // 同卷直接 rename；跨卷（EXDEV）退化为复制 + 删除。
        match fs::rename(path, &dest) {
            Ok(()) => {}
            Err(e) if e.raw_os_error() == Some(17) => {
                let mut progress = |_done: u64, _total: Option<u64>| {};
                let opts = CopyOptions { conflict: Conflict::Rename };
                copy_entry(path, &item_dir, opts, cancel, &mut progress)?;
                remove_entry(path, cancel)?;
            }
            Err(e) => {
                let _ = fs::remove_dir_all(&item_dir);
                return Err(OpsError::from_io(path, &e));
            }
        }

        let meta = item_dir.join("meta.txt");
        fs::write(&meta, path.to_string_lossy().as_bytes())
            .map_err(|e| OpsError::from_io(&meta, &e))?;

        Ok(Quarantined {
            id,
            original: path.to_path_buf(),
        })
    }

    /// 还原到原路径。目标已存在时拒绝（不覆盖用户的新文件）。
    pub fn restore(&self, id: &str) -> OpsResult<PathBuf> {
        let item_dir = self.item_dir(id);
        let meta = item_dir.join("meta.txt");
        let raw = fs::read_to_string(&meta).map_err(|e| OpsError::from_io(&meta, &e))?;
        let original = PathBuf::from(raw.trim_end_matches(['\r', '\n']));

        if original.exists() {
            return Err(OpsError::Conflict(original));
        }
        if let Some(parent) = original.parent() {
            fs::create_dir_all(parent).map_err(|e| OpsError::from_io(parent, &e))?;
        }

        let payload = self.payload_of(&item_dir)?;

        match fs::rename(&payload, &original) {
            Ok(()) => {}
            Err(e) if e.raw_os_error() == Some(17) => {
                let cancel = Cancel::new();
                let mut progress = |_done: u64, _total: Option<u64>| {};
                let opts = CopyOptions { conflict: Conflict::Skip };
                let parent = original.parent().unwrap_or(Path::new("."));
                copy_entry(&payload, parent, opts, &cancel, &mut progress)?;
                remove_entry(&payload, &cancel)?;
            }
            Err(e) => return Err(OpsError::from_io(&payload, &e)),
        }

        let _ = fs::remove_dir_all(&item_dir);
        Ok(original)
    }

    /// 彻底删除某一项（不可撤销）。
    pub fn purge(&self, id: &str) -> OpsResult<()> {
        let item_dir = self.item_dir(id);
        fs::remove_dir_all(&item_dir).map_err(|e| OpsError::from_io(&item_dir, &e))
    }

    /// 列出回收区里的 id（按名字倒序，最近的在前）。
    pub fn ids(&self) -> OpsResult<Vec<String>> {
        let rd = match fs::read_dir(&self.root) {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(OpsError::from_io(&self.root, &e)),
        };

        let mut out: Vec<String> = Vec::new();
        for item in rd.flatten() {
            if item.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                out.push(item.file_name().to_string_lossy().into_owned());
            }
        }
        out.sort_by(|a, b| b.cmp(a));
        Ok(out)
    }

    fn payload_of(&self, item_dir: &Path) -> OpsResult<PathBuf> {
        let rd = fs::read_dir(item_dir).map_err(|e| OpsError::from_io(item_dir, &e))?;
        for item in rd.flatten() {
            if item.file_name() == "meta.txt" {
                continue;
            }
            return Ok(item.path());
        }
        Err(OpsError::Refused("回收区条目缺少内容"))
    }
}
