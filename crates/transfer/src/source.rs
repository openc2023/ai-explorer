//! 受保护的源文件句柄。
//!
//! 移动的语义是「确认目标完整后才删源」。如果只是 `File::open` 后在复制的末尾按
//! **路径**删除，复制与删除之间源可能被别的程序改写或替换，最后删掉的就不是刚校验
//! 的那一份。这里把源文件在一个句柄上从打开一直持有到删除：
//!
//! - Windows：`CreateFileW`，共享模式只给 `FILE_SHARE_READ`，并申请 `DELETE` 访问；
//!   其他程序无法在我们持有期间打开写入/删除，唯一能删它的就是我们这个句柄。
//!   校验用同一句柄重新计算 SHA-256，删除用 `SetFileInformationByHandle`
//!   （`FILE_DISPOSITION_INFO`）挂起，关闭句柄时生效。打开失败（被独占、无权限）
//!   立即返回错误，调用方不动源、也不动旧目标。
//! - 非 Windows：退化为普通文件句柄 + 按路径删除，语义可用但没有句柄级保护
//!   （平台移植时再补 flock/unlink 原子性）。
//!
//! 句柄只负责「这一份文件不被替换」。目标侧的原子替换仍由调用方先写临时文件、
//! 校验后再 rename 完成。

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

const HASH_CHUNK: usize = 256 * 1024;

pub struct SourceFile {
    file: File,
    /// 仅非 Windows 的按路径删除需要；Windows 删除走句柄。
    #[cfg_attr(windows, allow(dead_code))]
    path: PathBuf,
}

impl SourceFile {
    /// 只读保护：共享模式 `FILE_SHARE_READ`，用于纯复制（不需要删除权限）。
    pub fn open_read(path: &Path) -> io::Result<Self> {
        open_protected(path, false)
    }

    /// 可删除保护：申请 `DELETE` 访问，用于移动；删除必须走同一个句柄。
    pub fn open_for_move(path: &Path) -> io::Result<Self> {
        open_protected(path, true)
    }

    pub fn metadata(&self) -> io::Result<std::fs::Metadata> {
        self.file.metadata()
    }

    pub fn rewind(&mut self) -> io::Result<()> {
        self.file.seek(SeekFrom::Start(0))?;
        Ok(())
    }

    /// 从当前句柄重新读取并计算 SHA-256（会先回到文件头）。
    ///
    /// 与按路径重开相比，这里保证哈希的就是我们持有的那一份文件。
    pub fn sha256(&mut self) -> io::Result<[u8; 32]> {
        self.rewind()?;
        let mut hasher = Sha256::new();
        let mut buf = vec![0u8; HASH_CHUNK];
        loop {
            let n = self.file.read(&mut buf)?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        Ok(hasher.finalize().into())
    }

    /// 通过句柄删除，失败时源文件保持原样。
    pub fn delete(self) -> io::Result<()> {
        delete_handle(self)
    }
}

impl Read for SourceFile {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.file.read(buf)
    }
}

#[cfg(windows)]
fn open_protected(path: &Path, for_move: bool) -> io::Result<SourceFile> {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::FromRawHandle;

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateFileW(
            lpfilename: *const u16,
            dwdesiredaccess: u32,
            dwsharemode: u32,
            lpsecurityattributes: *mut c_void,
            dwcreationdisposition: u32,
            dwflagsandattributes: u32,
            htemplatefile: *mut c_void,
        ) -> *mut c_void;
    }

    const GENERIC_READ: u32 = 0x8000_0000;
    const DELETE: u32 = 0x0001_0000;
    const FILE_SHARE_READ: u32 = 0x0000_0001;
    const OPEN_EXISTING: u32 = 3;
    const FILE_ATTRIBUTE_NORMAL: u32 = 0x0000_0080;
    const FILE_FLAG_SEQUENTIAL_SCAN: u32 = 0x0800_0000;
    const INVALID_HANDLE_VALUE: *mut c_void = usize::MAX as *mut c_void;

    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    wide.push(0);

    let access = if for_move {
        GENERIC_READ | DELETE
    } else {
        GENERIC_READ
    };

    // SAFETY: wide 以 NUL 结尾且在整个调用期间有效；属性参数均为常量。
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            access,
            FILE_SHARE_READ,
            std::ptr::null_mut(),
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL | FILE_FLAG_SEQUENTIAL_SCAN,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }

    // SAFETY: 句柄有效且所有权交给 File，由 File 负责关闭。
    let file = unsafe { File::from_raw_handle(handle) };
    Ok(SourceFile {
        file,
        path: path.to_path_buf(),
    })
}

#[cfg(not(windows))]
fn open_protected(path: &Path, _for_move: bool) -> io::Result<SourceFile> {
    // 非 Windows 没有对应的共享模式语义；先用普通打开保证功能可用。
    let file = File::open(path)?;
    Ok(SourceFile {
        file,
        path: path.to_path_buf(),
    })
}

#[cfg(windows)]
fn delete_handle(source: SourceFile) -> io::Result<()> {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;

    #[repr(C)]
    struct FileDispositionInfo {
        delete_file: u8,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn SetFileInformationByHandle(
            hfile: *mut c_void,
            fileinformationclass: i32,
            lpfileinformation: *mut c_void,
            dwbuffersize: u32,
        ) -> i32;
    }

    // FILE_INFO_BY_HANDLE_CLASS::FileDispositionInfo
    const FILE_DISPOSITION_INFO_CLASS: i32 = 4;

    let mut info = FileDispositionInfo { delete_file: 1 };
    // SAFETY: 句柄来自 File 且有效；info 是 FILE_DISPOSITION_INFO 的等价布局。
    let ok = unsafe {
        SetFileInformationByHandle(
            source.file.as_raw_handle() as *mut c_void,
            FILE_DISPOSITION_INFO_CLASS,
            &mut info as *mut _ as *mut c_void,
            std::mem::size_of::<FileDispositionInfo>() as u32,
        )
    };
    if ok == 0 {
        // 失败时 File 仍持有句柄，drop 只关闭，不会删除。
        return Err(io::Error::last_os_error());
    }

    // 删除在关闭最后一个句柄时生效；若别的程序还有未共享删除的句柄，
    // 上面的 SetFileInformationByHandle 会先失败，不会走到这里。
    drop(source.file);
    Ok(())
}

#[cfg(not(windows))]
fn delete_handle(source: SourceFile) -> io::Result<()> {
    // 先关闭再按路径删除；非 Windows 上这中间仍有被替换的窗口，见模块注释。
    drop(source.file);
    std::fs::remove_file(&source.path)
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("ae-src-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn protected_handle_blocks_writers_and_path_delete() {
        let dir = scratch("protect");
        let path = dir.join("a.bin");
        std::fs::write(&path, b"payload").unwrap();

        let mut source = SourceFile::open_for_move(&path).expect("open");
        assert!(
            std::fs::OpenOptions::new().write(true).open(&path).is_err(),
            "共享模式只允许读，写入应被拒绝"
        );
        assert!(
            std::fs::remove_file(&path).is_err(),
            "持有句柄期间不得按路径删除"
        );
        assert_eq!(source.sha256().unwrap().len(), 32, "同一句柄应能复核指纹");

        source.delete().unwrap();
        assert!(!path.exists(), "同句柄删除后文件应消失");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_handle_blocks_writers_and_keeps_file() {
        let dir = scratch("read");
        let path = dir.join("a.bin");
        std::fs::write(&path, b"payload").unwrap();

        let source = SourceFile::open_read(&path).expect("open");
        assert!(
            std::fs::OpenOptions::new().write(true).open(&path).is_err(),
            "复制期间源不应被写入"
        );
        drop(source);
        assert!(path.exists(), "只读句柄关闭后文件仍在");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
