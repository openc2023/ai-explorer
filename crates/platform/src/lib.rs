//! 平台适配层。
//!
//! 第一个能力是**路径分类**：把「这个路径的 IO 该进哪个资源池」的判断从 UI /
//! 命令层收拢到一个可测试的地方，避免每个命令各写一套字符串判断。
//!
//! 规则（Windows）：
//! - `\\server\share\...`、`\\?\UNC\server\share\...`、`//server/share/...` → 远程；
//! - 盘符路径 `X:\...`：调用 `GetDriveTypeW`，`DRIVE_REMOTE`（映射网络盘）与
//!   `DRIVE_REMOVABLE`（U 盘/移动硬盘，延迟同样不可控）→ 远程；
//!   固定盘 / 光驱 / 内存盘 → 本地；
//! - `\\.\...` 设备路径、卷 GUID、相对路径 → 本地。
//!
//! 非 Windows 只做 UNC 文本识别，盘符分类无意义（`drive_type` 返回 `None`）。
//! 后续 SMB/SFTP provider 复用同一分类结果，调用方不需要改。

use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathClass {
    /// 本机磁盘（固定盘、SSD、光驱等）。
    Local,
    /// 网络路径或慢速可移动介质：IO 必须进远程池，不能堵住本地浏览。
    Remote,
}

impl PathClass {
    pub fn is_remote(self) -> bool {
        matches!(self, Self::Remote)
    }
}

// 与 Win32 GetDriveTypeW 的返回值保持一致。
pub const DRIVE_UNKNOWN: u32 = 0;
pub const DRIVE_NO_ROOT_DIR: u32 = 1;
pub const DRIVE_REMOVABLE: u32 = 2;
pub const DRIVE_FIXED: u32 = 3;
pub const DRIVE_REMOTE: u32 = 4;
pub const DRIVE_CDROM: u32 = 5;
pub const DRIVE_RAMDISK: u32 = 6;

/// 使用当前平台的真实驱动器信息分类路径。
pub fn classify(path: &Path) -> PathClass {
    classify_with(path, platform::drive_type)
}

/// 可注入驱动器类型查询的分类入口（测试用）。
///
/// `drive_type` 接收 `"C:\"` 这样的根路径，返回 `GetDriveTypeW` 语义的值。
pub fn classify_with(path: &Path, drive_type: impl Fn(&str) -> Option<u32>) -> PathClass {
    let text = path.as_os_str().to_string_lossy();
    if let Some(class) = classify_text(&text) {
        return class;
    }
    classify_drive(&text, drive_type).unwrap_or(PathClass::Local)
}

/// 纯文本规则：设备路径 / verbatim 前缀 / UNC。
fn classify_text(text: &str) -> Option<PathClass> {
    let normalized = text.replace('/', "\\");
    let s = normalized.as_str();

    if s.starts_with("\\\\.\\") {
        // \\.\C: 这类设备命名空间路径不是网络路径。
        return Some(PathClass::Local);
    }

    if let Some(rest) = strip_prefix_ci(s, "\\\\?\\") {
        if strip_prefix_ci(rest, "UNC\\").is_some() {
            return Some(PathClass::Remote);
        }
        // \\?\C:\... 交给盘符规则。
        return None;
    }

    if s.starts_with("\\\\") {
        // \\server\share（包括只有服务器名的半成品路径）都按网络处理。
        return Some(PathClass::Remote);
    }

    None
}

fn classify_drive(text: &str, drive_type: impl Fn(&str) -> Option<u32>) -> Option<PathClass> {
    let normalized = text.replace('/', "\\");
    let rest = strip_prefix_ci(&normalized, "\\\\?\\").unwrap_or(&normalized);
    let bytes = rest.as_bytes();

    // 只认绝对盘符路径 `X:\`；`X:foo` 是驱动器相对路径，归属当前目录所在盘，按本地处理。
    if bytes.len() < 2 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' {
        return None;
    }
    if bytes.len() > 2 && bytes[2] != b'\\' {
        return None;
    }

    let letter = (bytes[0] as char).to_ascii_uppercase();
    let root = format!("{letter}:\\");
    let ty = drive_type(&root)?;
    Some(match ty {
        DRIVE_REMOTE | DRIVE_REMOVABLE => PathClass::Remote,
        _ => PathClass::Local,
    })
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.get(..prefix.len())
        .map(|head| head.eq_ignore_ascii_case(prefix))
        .unwrap_or(false)
    {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

#[cfg(windows)]
mod platform {
    /// 调用 `GetDriveTypeW`。只为一个函数走 FFI，避免为此重新编译整个 `windows` crate。
    pub fn drive_type(root: &str) -> Option<u32> {
        #[link(name = "kernel32")]
        extern "system" {
            fn GetDriveTypeW(lprootpathname: *const u16) -> u32;
        }

        let mut wide: Vec<u16> = root.encode_utf16().collect();
        wide.push(0);
        // SAFETY: wide 以 NUL 结尾且在整个调用期间有效；GetDriveTypeW 只读取该缓冲区。
        let ty = unsafe { GetDriveTypeW(wide.as_ptr()) };
        Some(ty)
    }

    /// `GetDiskFreeSpaceExW`：(可用字节, 总字节)。只应对本地盘调用（网络盘可能阻塞）。
    pub fn disk_space(root: &str) -> Option<(u64, u64)> {
        #[link(name = "kernel32")]
        extern "system" {
            fn GetDiskFreeSpaceExW(
                dir: *const u16,
                free_to_caller: *mut u64,
                total: *mut u64,
                total_free: *mut u64,
            ) -> i32;
        }
        let mut wide: Vec<u16> = root.encode_utf16().collect();
        wide.push(0);
        let (mut free, mut total, mut total_free) = (0u64, 0u64, 0u64);
        // SAFETY: 三个输出指针都指向本函数栈上的 u64。
        let ok = unsafe { GetDiskFreeSpaceExW(wide.as_ptr(), &mut free, &mut total, &mut total_free) };
        (ok != 0 && total > 0).then_some((free, total))
    }
}

#[cfg(not(windows))]
mod platform {
    pub fn drive_type(_root: &str) -> Option<u32> {
        None
    }
    pub fn disk_space(_root: &str) -> Option<(u64, u64)> {
        None
    }
}

/// 卷的 (可用字节, 总字节)。调用方应先确认是本地盘。
pub fn disk_space(root: &str) -> Option<(u64, u64)> {
    platform::disk_space(root)
}

/// `GetDriveTypeW` 原始值：0 未知、1 无根目录、2 可移动、3 固定、4 网络、5 光驱、6 内存盘。
pub fn drive_kind(root: &str) -> Option<u32> {
    platform::drive_type(root)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixed(_: &str) -> Option<u32> {
        Some(DRIVE_FIXED)
    }

    #[test]
    fn unc_paths_are_remote() {
        for p in [
            r"\\server\share",
            r"\\server\share\dir\a.txt",
            "//server/share/dir",
            r"\\nas",
        ] {
            assert_eq!(classify(Path::new(p)), PathClass::Remote, "{p}");
        }
    }

    #[test]
    fn verbatim_unc_is_remote() {
        assert_eq!(
            classify(Path::new(r"\\?\UNC\nas\media\a.txt")),
            PathClass::Remote
        );
        assert_eq!(classify(Path::new(r"\\?\unc\nas\media")), PathClass::Remote);
    }

    #[test]
    fn device_path_is_local() {
        assert_eq!(classify(Path::new(r"\\.\C:")), PathClass::Local);
        assert_eq!(
            classify(Path::new(r"\\?\Volume{01234567-89ab-cdef-0123-456789abcdef}\")),
            PathClass::Local
        );
    }

    #[test]
    fn drive_type_decides_network_and_removable() {
        assert_eq!(classify_with(Path::new(r"C:\Users"), fixed), PathClass::Local);
        assert_eq!(
            classify_with(Path::new(r"Z:\share\file"), |_| Some(DRIVE_REMOTE)),
            PathClass::Remote
        );
        assert_eq!(
            classify_with(Path::new(r"E:\stick"), |_| Some(DRIVE_REMOVABLE)),
            PathClass::Remote
        );
        assert_eq!(
            classify_with(Path::new(r"D:\iso"), |_| Some(DRIVE_CDROM)),
            PathClass::Local
        );
        assert_eq!(
            classify_with(Path::new(r"Q:\x"), |_| Some(DRIVE_UNKNOWN)),
            PathClass::Local
        );
        assert_eq!(classify_with(Path::new(r"R:\x"), |_| None), PathClass::Local);
    }

    #[test]
    fn verbatim_drive_uses_drive_type() {
        assert_eq!(
            classify_with(Path::new(r"\\?\Z:\share"), |_| Some(DRIVE_REMOTE)),
            PathClass::Remote
        );
        assert_eq!(
            classify_with(Path::new(r"\\?\C:\Users"), fixed),
            PathClass::Local
        );
    }

    #[test]
    fn forward_slashes_and_case_are_normalized() {
        assert_eq!(
            classify_with(Path::new("z:/share/file"), |_| Some(DRIVE_REMOTE)),
            PathClass::Remote
        );
    }

    #[test]
    fn relative_paths_are_local() {
        for p in ["foo\\bar.txt", ".\\x", "..\\parent", "C:relative", "plain"] {
            assert_eq!(classify(Path::new(p)), PathClass::Local, "{p}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn system_drive_is_local_on_this_machine() {
        let sys = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".to_string());
        let root = format!("{sys}\\");
        assert_eq!(classify(Path::new(&root)), PathClass::Local, "{root}");
    }
}
