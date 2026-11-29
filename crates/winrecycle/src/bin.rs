use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use crate::{RecycleError, Result};

/// 回收站里的一条记录：`$I` 头文件 + 对应的 `$R` 数据。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BinEntry {
    pub index_file: PathBuf,
    pub data_file: PathBuf,
    pub original: PathBuf,
}

fn drives() -> Vec<PathBuf> {
    (b'A'..=b'Z')
        .map(|c| PathBuf::from(format!("{}:\\", c as char)))
        .filter(|p| p.exists())
        .collect()
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "不是有效的 $I 记录")
}

/// 解析 `$I` 文件头，取出原始路径。
fn parse_index(path: &Path) -> io::Result<PathBuf> {
    parse_index_bytes(&fs::read(path)?)
}

/// 从 `$I` 字节解析原始路径（供单元测试与 restore 共用）。
pub(crate) fn parse_index_bytes(buf: &[u8]) -> io::Result<PathBuf> {
    if buf.len() < 28 {
        return Err(invalid());
    }

    let version = u64::from_le_bytes(buf[0..8].try_into().unwrap());
    if version != 1 && version != 2 {
        return Err(invalid());
    }

    let chars = u32::from_le_bytes(buf[24..28].try_into().unwrap()) as usize;
    if chars == 0 || chars > 4096 {
        return Err(invalid());
    }

    let start = 28;
    let end = start + chars * 2;
    if buf.len() < end {
        return Err(invalid());
    }

    let mut units: Vec<u16> = buf[start..end]
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    while units.last() == Some(&0) {
        units.pop();
    }
    if units.len() < 3 {
        return Err(invalid());
    }

    Ok(PathBuf::from(OsString::from_wide(&units)))
}

/// 枚举所有盘符回收站里能解析出原路径的条目。
pub fn entries() -> Vec<BinEntry> {
    let mut out = Vec::new();

    for drive in drives() {
        let root = drive.join("$Recycle.Bin");
        let Ok(sids) = fs::read_dir(&root) else {
            continue;
        };

        for sid in sids.flatten() {
            if !sid.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                continue;
            }
            let Ok(files) = fs::read_dir(sid.path()) else {
                continue;
            };

            for file in files.flatten() {
                let name = file.file_name();
                let name = name.to_string_lossy();
                if !name.starts_with("$I") {
                    continue;
                }
                let Ok(original) = parse_index(&file.path()) else {
                    continue;
                };

                let data_name = format!("$R{}", &name[2..]);
                let data_file = file.path().with_file_name(data_name);
                out.push(BinEntry {
                    index_file: file.path(),
                    data_file,
                    original,
                });
            }
        }
    }

    out
}

/// 按原始路径从回收站还原。目标已存在时拒绝，绝不覆盖。
pub fn restore(original: &Path) -> Result<PathBuf> {
    if original.exists() {
        return Err(RecycleError::Conflict(original.to_path_buf()));
    }

    let needle = original.to_string_lossy().to_lowercase();
    let entry = entries()
        .into_iter()
        .find(|e| e.original.to_string_lossy().to_lowercase() == needle)
        .ok_or_else(|| RecycleError::NotFound(original.to_path_buf()))?;

    if !entry.data_file.exists() {
        return Err(RecycleError::Io {
            path: entry.data_file.clone(),
            message: "回收站数据文件缺失".to_string(),
            raw: 0,
        });
    }

    if let Some(parent) = original.parent() {
        fs::create_dir_all(parent).map_err(|e| RecycleError::from_io(parent, &e))?;
    }

    match fs::rename(&entry.data_file, original) {
        Ok(()) => {}
        Err(e) if e.raw_os_error() == Some(17) => {
            copy_any(&entry.data_file, original)?;
            fs::remove_dir_all(&entry.data_file)
                .or_else(|_| fs::remove_file(&entry.data_file))
                .map_err(|e| RecycleError::from_io(&entry.data_file, &e))?;
        }
        Err(e) => return Err(RecycleError::from_io(&entry.data_file, &e)),
    }

    let _ = fs::remove_file(&entry.index_file);
    Ok(original.to_path_buf())
}

fn copy_any(src: &Path, dst: &Path) -> Result<()> {
    let meta = fs::metadata(src).map_err(|e| RecycleError::from_io(src, &e))?;
    if meta.is_dir() {
        fs::create_dir_all(dst).map_err(|e| RecycleError::from_io(dst, &e))?;
        for item in fs::read_dir(src).map_err(|e| RecycleError::from_io(src, &e))?.flatten() {
            let name = item.file_name();
            copy_any(&item.path(), &dst.join(name))?;
        }
        Ok(())
    } else {
        fs::copy(src, dst)
            .map(|_| ())
            .map_err(|e| RecycleError::from_io(dst, &e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_short_index_file() {
        let dir = std::env::temp_dir().join(format!("wr-{}-short", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("$Iabc");
        std::fs::write(&f, [0u8; 10]).unwrap();
        assert!(parse_index(&f).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_v2_index_file() {
        let original = r"C:\Users\USER\Desktop\sample.txt";
        let mut buf = Vec::new();
        buf.extend_from_slice(&2u64.to_le_bytes());
        buf.extend_from_slice(&123u64.to_le_bytes());
        buf.extend_from_slice(&0u64.to_le_bytes());
        let units: Vec<u16> = original.encode_utf16().chain(std::iter::once(0)).collect();
        buf.extend_from_slice(&(units.len() as u32).to_le_bytes());
        for u in &units {
            buf.extend_from_slice(&u.to_le_bytes());
        }

        let dir = std::env::temp_dir().join(format!("wr-{}-ok", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("$Ixyz.txt");
        std::fs::write(&f, &buf).unwrap();

        assert_eq!(parse_index(&f).unwrap(), PathBuf::from(original));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
