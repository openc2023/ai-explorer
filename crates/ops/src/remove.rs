use std::fs;
use std::path::Path;

use vfs::Cancel;

use crate::error::{OpsError, OpsResult};

/// 永久删除（不可撤销）。
///
/// 默认的"删除"不走这里，而是走 [`crate::Quarantine`]（私有回收区，可还原）。
/// 只有用户在界面里显式选择"永久删除"时才调用本函数。
pub fn remove_entry(path: &Path, cancel: &Cancel) -> OpsResult<()> {
    // 安全护栏：根目录/盘符绝不删除。
    if path.parent().is_none() {
        return Err(OpsError::Refused("拒绝删除根目录"));
    }
    if cancel.is_cancelled() {
        return Err(OpsError::Cancelled);
    }

    let meta = fs::symlink_metadata(path).map_err(|e| OpsError::from_io(path, &e))?;
    let ft = meta.file_type();

    // 符号链接只删链接本身，不跟进目标。
    let result = if ft.is_dir() && !ft.is_symlink() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    };

    result.map_err(|e| OpsError::from_io(path, &e))
}
