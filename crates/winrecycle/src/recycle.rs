//! 官方回收站删除：`IFileOperation` + `FOF_ALLOWUNDO`。
//!
//! 为什么还要"探针"：在受限会话/被策略接管的机器上，`IFileOperation` 会返回成功但文件
//! **永久消失**（实测过）。所以删除真实文件前，先用一个临时文件验证"删除后确实能在
//! 回收站里按原路径查到"，验证失败就返回 `Unavailable`，由调用方回退私有回收区。
//! 这样既用官方接口，又不会静默永久删除。

use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use windows::core::PCWSTR;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_APARTMENTTHREADED,
};
use windows::Win32::UI::Shell::{
    FileOperation, IFileOperation, IShellItem, SHCreateItemFromParsingName, FOF_ALLOWUNDO,
    FOF_NOCONFIRMATION, FOF_NO_UI,
};

use crate::{bin, RecycleError, Result};

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(std::iter::once(0)).collect()
}

fn shell_delete(path: &Path) -> Result<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);

        let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)
            .map_err(|e| RecycleError::Shell(e.message()))?;
        op.SetOperationFlags(FOF_ALLOWUNDO | FOF_NO_UI | FOF_NOCONFIRMATION)
            .map_err(|e| RecycleError::Shell(e.message()))?;

        let w = wide(path);
        let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(w.as_ptr()), None)
            .map_err(|e| RecycleError::Shell(format!("{}：{}", path.display(), e.message())))?;
        op.DeleteItem(&item, None)
            .map_err(|e| RecycleError::Shell(format!("{}：{}", path.display(), e.message())))?;
        op.PerformOperations()
            .map_err(|e| RecycleError::Shell(e.message()))?;
    }
    Ok(())
}

/// 删除到系统回收站。会先做一次探针，不可用则返回 `Unavailable`，绝不假装成功。
pub fn recycle(paths: &[PathBuf], probe_dir: &Path) -> Result<()> {
    if paths.is_empty() {
        return Ok(());
    }
    if !probe(probe_dir) {
        return Err(RecycleError::Unavailable(
            "系统回收站未通过探针（受限会话或被策略接管），改用私有回收区".to_string(),
        ));
    }

    for path in paths {
        if path.parent().is_none() {
            return Err(RecycleError::Refused("拒绝删除根目录"));
        }
        shell_delete(path)?;

        // 删除后必须能在回收站记录里按原路径找到，否则视为"未真正回收"。
        let needle = path.to_string_lossy().to_lowercase();
        let found = bin::entries()
            .iter()
            .any(|e| e.original.to_string_lossy().to_lowercase() == needle);
        if !found {
            return Err(RecycleError::NotRecycled(path.to_path_buf()));
        }
    }

    Ok(())
}

/// 用临时文件验证：删除后能否在回收站里查到原路径。
pub fn probe(probe_dir: &Path) -> bool {
    let _ = std::fs::create_dir_all(probe_dir);
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let file = probe_dir.join(format!("ae-recycle-probe-{stamp}.tmp"));

    if std::fs::write(&file, b"probe").is_err() {
        return false;
    }

    if shell_delete(&file).is_err() {
        let _ = std::fs::remove_file(&file);
        return false;
    }

    let needle = file.to_string_lossy().to_lowercase();
    let found = bin::entries()
        .iter()
        .any(|e| e.original.to_string_lossy().to_lowercase() == needle);

    if found {
        // 清理探针：优先还原再删除；失败也不影响结论。
        if bin::restore(&file).is_err() {
            let _ = std::fs::remove_file(&file);
        } else {
            let _ = std::fs::remove_file(&file);
        }
    }

    found
}
