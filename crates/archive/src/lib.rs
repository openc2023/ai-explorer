//! 压缩包浏览（像文件夹一样进入）与解压。
//!
//! - 虚拟路径约定：`C:\dir\pack.zip!` 是压缩包根，`C:\dir\pack.zip!\sub\file` 是包内路径；
//! - zip：`zip` crate 读取中央目录（文件名按 UTF-8 / CP437 正确解码），解压时拒绝越界路径；
//! - 其他格式（7z、rar、tar、gz、bz2、xz、cab、iso）：调用 Windows 10/11 自带的
//!   `C:\Windows\System32\tar.exe`（bsdtar/libarchive），列表按系统代码页解码。
//!   **已知限制**：bsdtar 以系统代码页输出文件名，代码页之外的字符会变成 `?`（zip 不受影响）。
//! - 列表结果按（路径、大小、修改时间）缓存，翻目录不重复读包。

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

pub const EXTS: [&str; 13] =
    ["zip", "7z", "rar", "tar", "gz", "tgz", "bz2", "tbz2", "xz", "txz", "cab", "iso", "jar"];

pub fn is_archive_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| EXTS.contains(&e.to_ascii_lowercase().as_str()))
}

/// 拆分虚拟路径：`C:\a\x.zip!\sub\f` → (`C:\a\x.zip`, `sub/f`)。不是包内路径返回 None。
pub fn split_virtual(path: &str) -> Option<(PathBuf, String)> {
    let lower = path.to_ascii_lowercase();
    for ext in EXTS {
        let marker = format!(".{ext}!");
        if let Some(i) = lower.find(&marker) {
            let end = i + marker.len();
            let rest = &path[end..];
            if !rest.is_empty() && !rest.starts_with(['\\', '/']) {
                continue;
            }
            let archive = PathBuf::from(&path[..end - 1]);
            let inner = rest.trim_matches(['\\', '/']).replace('\\', "/");
            return Some((archive, inner));
        }
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArcEntry {
    /// 包内路径，`/` 分隔，不以 `/` 结尾。
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    pub mtime_ms: Option<i64>,
}

/// 某一层的子项（name, is_dir, size, mtime）。隐式目录（只出现在路径前缀里的）也会生成。
pub fn children(all: &[ArcEntry], dir: &str) -> Vec<(String, bool, u64, Option<i64>)> {
    let prefix = if dir.is_empty() { String::new() } else { format!("{dir}/") };
    let mut out: BTreeMap<String, (bool, u64, Option<i64>)> = BTreeMap::new();
    for e in all {
        let Some(rest) = e.path.strip_prefix(&prefix) else { continue };
        if rest.is_empty() {
            continue;
        }
        match rest.split_once('/') {
            Some((head, _)) => {
                out.entry(head.to_string()).or_insert((true, 0, None)).0 = true;
            }
            None => {
                let slot = out.entry(rest.to_string()).or_insert((e.is_dir, e.size, e.mtime_ms));
                if !e.is_dir {
                    *slot = (false, e.size, e.mtime_ms);
                } else {
                    slot.0 = true;
                    slot.2 = slot.2.or(e.mtime_ms);
                }
            }
        }
    }
    out.into_iter().map(|(n, (d, s, m))| (n, d, s, m)).collect()
}

fn stamp(path: &Path) -> Option<(u64, i64)> {
    let m = std::fs::metadata(path).ok()?;
    let t = m
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    Some((m.len(), t))
}

type Cached = (u64, i64, std::sync::Arc<Vec<ArcEntry>>);
static CACHE: Mutex<Option<HashMap<PathBuf, Cached>>> = Mutex::new(None);

/// 列出整个压缩包（带缓存）。
pub fn list(archive: &Path) -> Result<std::sync::Arc<Vec<ArcEntry>>, String> {
    let (len, mtime) = stamp(archive).ok_or_else(|| format!("压缩包不存在：{}", archive.display()))?;
    if let Ok(g) = CACHE.lock() {
        if let Some((l, m, v)) = g.as_ref().and_then(|c| c.get(archive)) {
            if *l == len && *m == mtime {
                return Ok(v.clone());
            }
        }
    }
    let entries = if is_zip(archive) { list_zip(archive)? } else { list_tar(archive)? };
    let arc = std::sync::Arc::new(entries);
    if let Ok(mut g) = CACHE.lock() {
        let c = g.get_or_insert_with(HashMap::new);
        if c.len() > 16 {
            c.clear();
        }
        c.insert(archive.to_path_buf(), (len, mtime, arc.clone()));
    }
    Ok(arc)
}

fn is_zip(p: &Path) -> bool {
    p.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "zip" | "jar"))
}

fn list_zip(archive: &Path) -> Result<Vec<ArcEntry>, String> {
    let f = std::fs::File::open(archive).map_err(|e| format!("打开压缩包：{e}"))?;
    let mut z = zip::ZipArchive::new(std::io::BufReader::new(f)).map_err(|e| format!("读取 zip：{e}"))?;
    let mut out = Vec::with_capacity(z.len());
    for i in 0..z.len() {
        let Ok(e) = z.by_index_raw(i) else { continue };
        let Ok(name) = e.name() else { continue };
        let name = name.to_string().replace('\\', "/");
        let path = name.trim_end_matches('/').to_string();
        if path.is_empty() || path.split('/').any(|c| c == "..") {
            continue;
        }
        let mtime_ms = e.last_modified().and_then(|d| {
            let days = days_from_civil(d.year() as i64, d.month() as i64, d.day() as i64);
            Some(((days * 86400 + d.hour() as i64 * 3600 + d.minute() as i64 * 60 + d.second() as i64) * 1000) - local_offset_ms())
        });
        out.push(ArcEntry { path, is_dir: e.is_dir(), size: e.size(), mtime_ms });
    }
    Ok(out)
}

/// zip 里的时间是本地时间，粗略换算为 UTC 毫秒（按当前时区偏移）。
fn local_offset_ms() -> i64 {
    #[cfg(windows)]
    {
        #[repr(C)]
        struct Tzi {
            bias: i32,
            _rest: [u8; 168],
        }
        #[link(name = "kernel32")]
        extern "system" {
            fn GetTimeZoneInformation(tz: *mut Tzi) -> u32;
        }
        let mut tz = Tzi { bias: 0, _rest: [0; 168] };
        let r = unsafe { GetTimeZoneInformation(&mut tz) };
        if r == u32::MAX {
            return 0;
        }
        -(tz.bias as i64) * 60_000
    }
    #[cfg(not(windows))]
    {
        0
    }
}

/// 公历日期 → 1970-01-01 起的天数（Howard Hinnant 算法）。
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn system_tar() -> PathBuf {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
    PathBuf::from(root).join("System32").join("tar.exe")
}

/// 系统代码页字节 → String（bsdtar 按代码页输出文件名）。
fn decode_acp(bytes: &[u8]) -> String {
    #[cfg(windows)]
    {
        use windows::Win32::Globalization::{MultiByteToWideChar, CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS};
        if bytes.is_empty() {
            return String::new();
        }
        let n = unsafe { MultiByteToWideChar(CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), bytes, None) };
        if n > 0 {
            let mut w = vec![0u16; n as usize];
            let n = unsafe { MultiByteToWideChar(CP_ACP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), bytes, Some(&mut w)) };
            return String::from_utf16_lossy(&w[..n.max(0) as usize]);
        }
        String::from_utf8_lossy(bytes).into_owned()
    }
    #[cfg(not(windows))]
    {
        String::from_utf8_lossy(bytes).into_owned()
    }
}

fn tar_command() -> std::process::Command {
    let mut c = std::process::Command::new(system_tar());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    c
}

/// `tar -tvf` 一行：`-rw-rw-rw-  0 0      0           6 11 30 09:45 src/a.txt`
/// 前 8 个字段是权限、链接数、uid、gid、大小、日期三段；之后整段是文件名（可含空格）。
pub fn parse_tar_line(line: &str) -> Option<ArcEntry> {
    let line = line.trim_end_matches(['\r', '\n']);
    let mut rest = line;
    let mut fields = Vec::with_capacity(8);
    for _ in 0..8 {
        rest = rest.trim_start();
        let end = rest.find(char::is_whitespace)?;
        fields.push(&rest[..end]);
        rest = &rest[end..];
    }
    let name = rest.trim_start();
    // 符号链接显示为 `a -> b`
    let name = name.split(" -> ").next().unwrap_or(name);
    let is_dir = fields[0].starts_with('d') || name.ends_with('/');
    let path = name.replace('\\', "/").trim_end_matches('/').to_string();
    if path.is_empty() || path.split('/').any(|c| c == "..") {
        return None;
    }
    Some(ArcEntry { path, is_dir, size: fields[4].parse().unwrap_or(0), mtime_ms: None })
}

fn list_tar(archive: &Path) -> Result<Vec<ArcEntry>, String> {
    let out = tar_command()
        .arg("-tvf")
        .arg(archive)
        .output()
        .map_err(|e| format!("调用系统 tar.exe 失败（需要 Windows 10 1803+）：{e}"))?;
    if !out.status.success() && out.stdout.is_empty() {
        return Err(format!("无法读取压缩包：{}", decode_acp(&out.stderr).trim()));
    }
    Ok(decode_acp(&out.stdout).lines().filter_map(parse_tar_line).collect())
}

/// 把包内一个文件解压到 `dest_dir`（保持文件名），返回落地路径。用于“打开包内文件”。
pub fn extract_one(archive: &Path, inner: &str, dest_dir: &Path) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dest_dir).map_err(|e| e.to_string())?;
    let name = inner.rsplit('/').next().unwrap_or(inner);
    let dest = dest_dir.join(name);
    if is_zip(archive) {
        let f = std::fs::File::open(archive).map_err(|e| e.to_string())?;
        let mut z = zip::ZipArchive::new(std::io::BufReader::new(f)).map_err(|e| e.to_string())?;
        let mut src = z.by_name(inner).map_err(|e| format!("包内找不到 {inner}：{e}"))?;
        let mut out = std::fs::File::create(&dest).map_err(|e| e.to_string())?;
        std::io::copy(&mut src, &mut out).map_err(|e| format!("解压失败：{e}"))?;
        return Ok(dest);
    }
    let tmp = dest_dir.join(".ae-x");
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).map_err(|e| e.to_string())?;
    let st = tar_command()
        .arg("-xf")
        .arg(archive)
        .arg("-C")
        .arg(&tmp)
        .arg(inner)
        .status()
        .map_err(|e| e.to_string())?;
    let got = tmp.join(inner.replace('/', "\\"));
    if !st.success() || !got.exists() {
        let _ = std::fs::remove_dir_all(&tmp);
        return Err("解压失败（文件名含系统代码页之外的字符时，系统 tar 无法定位）".into());
    }
    let _ = std::fs::remove_file(&dest);
    std::fs::rename(&got, &dest).map_err(|e| e.to_string())?;
    let _ = std::fs::remove_dir_all(&tmp);
    Ok(dest)
}

/// 整包解压到 `dest_dir`。zip 走 zip crate（拒绝越界路径），其他走系统 tar。
pub fn extract_all(archive: &Path, dest_dir: &Path) -> Result<(), String> {
    std::fs::create_dir_all(dest_dir).map_err(|e| e.to_string())?;
    if is_zip(archive) {
        let f = std::fs::File::open(archive).map_err(|e| e.to_string())?;
        let mut z = zip::ZipArchive::new(std::io::BufReader::new(f)).map_err(|e| e.to_string())?;
        return z.extract(dest_dir).map_err(|e| format!("解压失败：{e}"));
    }
    let st = tar_command()
        .arg("-xf")
        .arg(archive)
        .arg("-C")
        .arg(dest_dir)
        .status()
        .map_err(|e| e.to_string())?;
    if st.success() {
        Ok(())
    } else {
        Err("系统 tar 解压失败".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn splits_virtual_paths() {
        assert_eq!(split_virtual(r"C:\a\x.zip!"), Some((PathBuf::from(r"C:\a\x.zip"), String::new())));
        assert_eq!(
            split_virtual(r"C:\a\X.ZIP!\sub\f.txt"),
            Some((PathBuf::from(r"C:\a\X.ZIP"), "sub/f.txt".to_string()))
        );
        assert_eq!(split_virtual(r"C:\a\x.zip"), None);
        assert_eq!(split_virtual(r"C:\a\x.zip!bad"), None);
        assert_eq!(split_virtual(r"C:\a\b.tar.gz!\in"), Some((PathBuf::from(r"C:\a\b.tar.gz"), "in".into())));
    }

    #[test]
    fn children_synthesize_implicit_dirs() {
        let all = vec![
            ArcEntry { path: "a/b/c.txt".into(), is_dir: false, size: 3, mtime_ms: None },
            ArcEntry { path: "top.md".into(), is_dir: false, size: 9, mtime_ms: None },
            ArcEntry { path: "a/x.bin".into(), is_dir: false, size: 1, mtime_ms: None },
        ];
        let root = children(&all, "");
        assert_eq!(root, vec![("a".into(), true, 0, None), ("top.md".into(), false, 9, None)]);
        let a = children(&all, "a");
        assert_eq!(a, vec![("b".into(), true, 0, None), ("x.bin".into(), false, 1, None)]);
    }

    #[test]
    fn parses_bsdtar_lines() {
        let e = parse_tar_line("-rw-rw-rw-  0 0      0           6 11 30 09:45 src/my file.txt").unwrap();
        assert_eq!(e.path, "src/my file.txt");
        assert_eq!(e.size, 6);
        assert!(!e.is_dir);
        let d = parse_tar_line("drwxrwxrwx  0 0      0           0 Nov 30  2025 src/sub/").unwrap();
        assert!(d.is_dir);
        assert_eq!(d.path, "src/sub");
        assert!(parse_tar_line("-rw-r--r-- 0 0 0 1 1 1 1 ../evil").is_none());
    }

    #[test]
    fn zip_roundtrip_list_extract_with_unicode_names() {
        let dir = std::env::temp_dir().join(format!("aie-arc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let zp = dir.join("t.zip");
        {
            let f = std::fs::File::create(&zp).unwrap();
            let mut w = zip::ZipWriter::new(f);
            let opt = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
            w.start_file("docs/中文 名.txt", opt).unwrap();
            w.write_all(b"hello").unwrap();
            w.start_file("readme.md", opt).unwrap();
            w.write_all(b"# r").unwrap();
            w.finish().unwrap();
        }
        let all = list(&zp).unwrap();
        assert_eq!(all.len(), 2);
        let docs = children(&all, "docs");
        assert_eq!(docs[0].0, "中文 名.txt");
        assert_eq!(docs[0].2, 5);
        let out = extract_one(&zp, "docs/中文 名.txt", &dir.join("open")).unwrap();
        assert_eq!(std::fs::read(out).unwrap(), b"hello");
        extract_all(&zp, &dir.join("all")).unwrap();
        assert!(dir.join("all").join("readme.md").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn system_tar_lists_and_extracts_tar_gz() {
        if !system_tar().exists() {
            return; // 非 Windows 或旧系统
        }
        let dir = std::env::temp_dir().join(format!("aie-tgz-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src/sub")).unwrap();
        std::fs::write(dir.join("src/a.txt"), b"aa").unwrap();
        std::fs::write(dir.join("src/sub/b.md"), b"bbb").unwrap();
        let tgz = dir.join("p.tar.gz");
        let st = tar_command().current_dir(&dir).args(["-czf", "p.tar.gz", "src"]).status().unwrap();
        assert!(st.success());
        let all = list(&tgz).unwrap();
        let sub = children(&all, "src/sub");
        assert_eq!(sub, vec![("b.md".to_string(), false, 3, None)]);
        let got = extract_one(&tgz, "src/sub/b.md", &dir.join("o")).unwrap();
        assert_eq!(std::fs::read(got).unwrap(), b"bbb");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
