//! 文件操作。
//!
//! 设计要点：
//! - 每个长操作都接受 [`Cancel`]，在块边界检查，取消后清理半成品；
//! - 冲突策略显式（跳过 / 覆盖 / 改名），绝不静默覆盖；
//! - 复制是流式的，不整块读入内存；
//! - 同卷移动用 rename，跨卷（EXDEV）才退化为复制 + 删除。

mod copy;
mod dirsize;
mod error;
mod quarantine;
mod remove;

pub use copy::{copy_entry, move_entry, Conflict, CopyOptions};
pub use dirsize::{dir_size, DirSize};
pub use error::{OpsError, OpsResult};
pub use quarantine::{Quarantine, Quarantined};
pub use remove::remove_entry;

use std::path::{Path, PathBuf};

/// 进度回调：已复制字节数 + 已知总字节数（目录递归时总量可能未知）。
pub type ProgressFn<'a> = &'a mut dyn FnMut(u64, Option<u64>);

/// 生成不冲突的目标路径：`name.ext` → `name (2).ext`。
pub(crate) fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let candidate = dir.join(name);
    if !candidate.exists() {
        return candidate;
    }

    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name, ""),
    };

    for n in 2..10_000 {
        let candidate = dir.join(format!("{stem} ({n}){ext}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    dir.join(format!("{stem} (overflow){ext}"))
}
