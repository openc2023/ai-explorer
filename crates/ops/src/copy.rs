use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use vfs::Cancel;

use crate::error::{OpsError, OpsResult};
use crate::{remove::remove_entry, unique_path, ProgressFn};

const BUF: usize = 256 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Conflict {
    /// 目标已存在就跳过（返回 `Ok(None)` 的语义由调用方通过 `copy_entry` 的返回值判断）。
    Skip,
    /// 目标已存在则先删除再写入。
    Overwrite,
    /// 目标已存在则生成 `name (2).ext`。
    Rename,
}

#[derive(Debug, Clone, Copy)]
pub struct CopyOptions {
    pub conflict: Conflict,
}

impl Default for CopyOptions {
    fn default() -> Self {
        // 默认改名而不是覆盖：宁可再生一个名字，也不静默丢数据。
        Self { conflict: Conflict::Rename }
    }
}

/// 复制一个文件或目录到 `dst_dir` 下，返回最终路径。
/// `Conflict::Skip` 且目标已存在时返回 `Ok(None)`。
pub fn copy_entry(
    src: &Path,
    dst_dir: &Path,
    opts: CopyOptions,
    cancel: &Cancel,
    progress: ProgressFn<'_>,
) -> OpsResult<Option<PathBuf>> {
    if cancel.is_cancelled() {
        return Err(OpsError::Cancelled);
    }

    let meta = fs::symlink_metadata(src).map_err(|e| OpsError::from_io(src, &e))?;
    if meta.file_type().is_symlink() {
        return Err(OpsError::Unsupported("符号链接复制"));
    }

    let name = src
        .file_name()
        .ok_or(OpsError::Refused("源路径没有文件名"))?
        .to_os_string();

    let target = dst_dir.join(&name);
    let target = if target.exists() {
        match opts.conflict {
            Conflict::Skip => return Ok(None),
            Conflict::Overwrite => {
                remove_entry(&target, cancel)?;
                target
            }
            Conflict::Rename => {
                unique_path(dst_dir, &name.to_string_lossy())
            }
        }
    } else {
        target
    };

    if meta.is_dir() {
        copy_dir(src, &target, opts, cancel, progress)?;
    } else {
        copy_file(src, &target, cancel, progress)?;
    }

    Ok(Some(target))
}

fn copy_dir(
    src: &Path,
    target: &Path,
    opts: CopyOptions,
    cancel: &Cancel,
    progress: ProgressFn<'_>,
) -> OpsResult<()> {
    fs::create_dir(target).map_err(|e| OpsError::from_io(target, &e))?;

    let rd = fs::read_dir(src).map_err(|e| OpsError::from_io(src, &e))?;
    for item in rd {
        if cancel.is_cancelled() {
            return Err(OpsError::Cancelled);
        }
        let item = match item {
            Ok(i) => i,
            Err(_) => continue,
        };
        // 目录内部不会再有冲突（目标目录是新建的），统一用 Rename 兜底。
        copy_entry(&item.path(), target, opts, cancel, progress)?;
    }
    Ok(())
}

fn copy_file(
    src: &Path,
    target: &Path,
    cancel: &Cancel,
    progress: ProgressFn<'_>,
) -> OpsResult<()> {
    let total = fs::metadata(src).ok().map(|m| m.len());
    let mut reader = File::open(src).map_err(|e| OpsError::from_io(src, &e))?;
    let mut writer = File::create(target).map_err(|e| OpsError::from_io(target, &e))?;

    let mut buf = vec![0u8; BUF];
    let mut copied: u64 = 0;

    loop {
        if cancel.is_cancelled() {
            drop(writer);
            let _ = fs::remove_file(target);
            return Err(OpsError::Cancelled);
        }

        let n = match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) => {
                drop(writer);
                let _ = fs::remove_file(target);
                return Err(OpsError::from_io(src, &e));
            }
        };

        if let Err(e) = writer.write_all(&buf[..n]) {
            drop(writer);
            let _ = fs::remove_file(target);
            return Err(OpsError::from_io(target, &e));
        }

        copied += n as u64;
        progress(copied, total);
    }

    writer.flush().map_err(|e| OpsError::from_io(target, &e))?;
    Ok(())
}

/// 移动到 `dst_dir` 下：同卷直接用 rename，跨卷（EXDEV）才复制 + 删除。
pub fn move_entry(
    src: &Path,
    dst_dir: &Path,
    opts: CopyOptions,
    cancel: &Cancel,
    progress: ProgressFn<'_>,
) -> OpsResult<Option<PathBuf>> {
    if cancel.is_cancelled() {
        return Err(OpsError::Cancelled);
    }

    let name = src
        .file_name()
        .ok_or(OpsError::Refused("源路径没有文件名"))?
        .to_os_string();

    let base = dst_dir.join(&name);
    let target = if base.exists() {
        match opts.conflict {
            Conflict::Skip => return Ok(None),
            Conflict::Overwrite => {
                remove_entry(&base, cancel)?;
                base
            }
            Conflict::Rename => unique_path(dst_dir, &name.to_string_lossy()),
        }
    } else {
        base
    };

    match fs::rename(src, &target) {
        Ok(()) => return Ok(Some(target)),
        Err(e) if e.raw_os_error() == Some(17) => {
            // EXDEV / ERROR_NOT_SAME_DEVICE：退化到复制 + 删除
        }
        Err(e) => return Err(OpsError::from_io(src, &e)),
    }

    copy_entry(src, dst_dir, opts, cancel, progress)?;
    remove_entry(src, cancel)?;
    Ok(Some(target))
}
