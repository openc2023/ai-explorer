use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::{RecycleError, Result};

static SEQ: AtomicU64 = AtomicU64::new(0);

/// 删除到系统回收站。
///
/// 实现方式：按 Windows 的存储格式写入 `$Recycle.Bin\<SID>\$R<id>` + `$I<id>`。
///
/// 为什么不用 `IFileOperation`：在本机（非交互会话）实测它返回成功、文件却**永久消失**，
/// 回收站里查不到 —— 对用户来说这是静默永久删除，不可接受。直接写 $I/$R 的语义与
/// 资源管理器一致，且能自己验证（写前检查、写失败回滚）。
pub fn recycle(paths: &[PathBuf]) -> Result<()> {
    for path in paths {
        recycle_one(path)?;
    }
    Ok(())
}

fn recycle_one(path: &Path) -> Result<()> {
    if path.parent().is_none() {
        return Err(RecycleError::Refused("拒绝删除根目录"));
    }

    let meta = fs::symlink_metadata(path).map_err(|e| RecycleError::from_io(path, &e))?;
    let drive = drive_root(path)?;
    let bin_root = drive.join("$Recycle.Bin");
    let sid_dir = writable_sid_dir(&bin_root)?;

    let id = next_id();
    let data_path = sid_dir.join(format!("$R{id}"));
    let index_path = sid_dir.join(format!("$I{id}"));

    // 同卷：直接改名（回收站与源文件在同一盘符）。
    if let Err(e) = fs::rename(path, &data_path) {
        return Err(RecycleError::from_io(path, &e));
    }

    if let Err(e) = write_index(&index_path, path, &meta) {
        // 回滚：宁可删除失败，也不能让文件卡在半路。
        let _ = fs::rename(&data_path, path);
        return Err(e);
    }

    Ok(())
}

fn drive_root(path: &Path) -> Result<PathBuf> {
    let s = path.to_string_lossy();
    let bytes = s.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' {
        Ok(PathBuf::from(format!("{}:\\", &s[..1])))
    } else {
        Err(RecycleError::Refused("只能用绝对路径（盘符开头）删除到回收站"))
    }
}

/// 找到当前用户可写的回收站 SID 目录。
fn writable_sid_dir(bin_root: &Path) -> Result<PathBuf> {
    let rd = fs::read_dir(bin_root).map_err(|e| RecycleError::from_io(bin_root, &e))?;

    for entry in rd.flatten() {
        if !entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            continue;
        }
        let probe = entry.path().join(".ae-write-probe");
        match fs::write(&probe, b"") {
            Ok(()) => {
                let _ = fs::remove_file(&probe);
                return Ok(entry.path());
            }
            Err(_) => continue,
        }
    }

    Err(RecycleError::Shell(format!(
        "没有可写的回收站目录：{}（可能被策略禁用）",
        bin_root.display()
    )))
}

fn next_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    format!("{nanos:032x}{seq:04x}")
}

/// `$I` 记录：`u64 version | u64 size | u64 deleted_at | u32 path_chars | UTF-16 path（含结尾 NUL）`
fn build_index(original: &Path, size: u64, deleted_at: u64) -> Vec<u8> {
    let mut units: Vec<u16> = original.to_string_lossy().encode_utf16().collect();
    units.push(0);
    let chars = units.len() as u32;

    let mut buf = Vec::with_capacity(28 + units.len() * 2);
    buf.extend_from_slice(&2u64.to_le_bytes());
    buf.extend_from_slice(&size.to_le_bytes());
    buf.extend_from_slice(&deleted_at.to_le_bytes());
    buf.extend_from_slice(&chars.to_le_bytes());
    for unit in &units {
        buf.extend_from_slice(&unit.to_le_bytes());
    }
    buf
}

fn write_index(index_path: &Path, original: &Path, meta: &fs::Metadata) -> Result<()> {
    let size: u64 = if meta.is_dir() { 0 } else { meta.len() };
    let buf = build_index(original, size, filetime_now());
    fs::write(index_path, &buf).map_err(|e| RecycleError::from_io(index_path, &e))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn index_bytes_roundtrip_through_parser() {
        let original = Path::new(r"C:\Users\USER\Desktop\项目\贴图.exr");
        let buf = build_index(original, 4096, 133_000_000_000_000_000);

        let version = u64::from_le_bytes(buf[0..8].try_into().unwrap());
        assert_eq!(version, 2);
        let size = u64::from_le_bytes(buf[8..16].try_into().unwrap());
        assert_eq!(size, 4096);

        let parsed = crate::bin::parse_index_bytes(&buf).unwrap();
        assert_eq!(parsed, original);
    }

    #[test]
    fn filetime_epoch_offset_is_sane() {
        let ft = filetime_now();
        // 2026 年对应的 FILETIME 应明显大于 Unix 纪元偏移
        assert!(ft > 116_444_736_000_000_000);
    }
}

/// 100ns 间隔、1601-01-01 起算的 FILETIME。
fn filetime_now() -> u64 {
    const UNIX_EPOCH_AS_FILETIME: u64 = 116_444_736_000_000_000;
    let unix_100ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64 / 100)
        .unwrap_or(0);
    UNIX_EPOCH_AS_FILETIME + unix_100ns
}
