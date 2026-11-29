use std::fs;
use std::path::Path;

use vfs::Cancel;

use crate::error::{OpsError, OpsResult};

/// 永久删除（不进回收站）。回收站集成属于平台适配层，这里只做文件系统语义。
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

/// 删除到系统回收站（Windows）。可撤销删除的基础。
///
/// 非 Windows 平台暂不支持，显式返回 `Unsupported`，不静默降级成永久删除。
pub fn remove_to_recycle_bin(path: &Path) -> OpsResult<()> {
    if path.parent().is_none() {
        return Err(OpsError::Refused("拒绝删除根目录"));
    }

    #[cfg(windows)]
    {
        trash::delete(path).map_err(|e| OpsError::Io {
            path: path.to_path_buf(),
            message: format!("回收站操作失败：{e}"),
            raw: 0,
        })
    }

    #[cfg(not(windows))]
    {
        let _ = path;
        Err(OpsError::Unsupported("回收站（仅 Windows）"))
    }
}
