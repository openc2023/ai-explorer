//! 缩略图生成与缓存。
//!
//! Windows 上直接用系统外壳的缩略图（`IShellItemImageFactory`），因此图片、
//! 视频首帧、PDF 等只要资源管理器能出图，这里就能出图，且复用系统缩略图缓存。
//! 输出的位图转成 RGBA 后用 `png` 编码，前端以 data URL 显示。
//!
//! 非 Windows 返回 `Unsupported`；`Cache` 是平台无关的按 mtime 失效 LRU。

use std::collections::{HashMap, VecDeque};
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ThumbError {
    Unsupported,
    Failed(String),
}

impl std::fmt::Display for ThumbError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unsupported => write!(f, "当前平台不支持系统缩略图"),
            Self::Failed(msg) => write!(f, "{msg}"),
        }
    }
}

impl std::error::Error for ThumbError {}

/// 生成最长边不超过 `max_edge` 的 PNG。失败不缓存。
pub fn thumbnail_png(path: &Path, max_edge: u32) -> Result<Vec<u8>, ThumbError> {
    if max_edge == 0 {
        return Err(ThumbError::Failed("缩略图尺寸必须大于 0".into()));
    }
    #[cfg(windows)]
    {
        windows_impl::thumbnail_png(path, max_edge)
    }
    #[cfg(not(windows))]
    {
        let _ = (path, max_edge);
        Err(ThumbError::Unsupported)
    }
}

/// 按路径 + mtime 失效的 LRU 缓存。容量按条目数计。
pub struct Cache {
    cap: usize,
    map: HashMap<String, (i64, Vec<u8>)>,
    order: VecDeque<String>,
}

impl Cache {
    pub fn new(cap: usize) -> Self {
        Self {
            cap: cap.max(1),
            map: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub fn get(&mut self, path: &Path, mtime_ms: i64) -> Option<Vec<u8>> {
        let key = cache_key(path);
        let valid = self
            .map
            .get(&key)
            .map(|(cached_mtime, _)| *cached_mtime == mtime_ms)
            .unwrap_or(false);
        if !valid {
            self.remove(&key);
            return None;
        }
        self.order.retain(|k| k != &key);
        self.order.push_back(key.clone());
        self.map.get(&key).map(|(_, bytes)| bytes.clone())
    }

    pub fn insert(&mut self, path: &Path, mtime_ms: i64, png: Vec<u8>) {
        let key = cache_key(path);
        self.remove(&key);
        self.map.insert(key.clone(), (mtime_ms, png));
        self.order.push_back(key);
        while self.map.len() > self.cap {
            if let Some(old) = self.order.pop_front() {
                self.map.remove(&old);
            } else {
                break;
            }
        }
    }

    fn remove(&mut self, key: &str) {
        self.map.remove(key);
        self.order.retain(|k| k != key);
    }
}

fn cache_key(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

/// 磁盘缩略图缓存：按“路径哈希 + mtime”命名，旧版本自然失效；总量超限时按修改时间清理。
pub struct DiskCache {
    dir: std::path::PathBuf,
    cap_bytes: u64,
    writes: u64,
}

impl DiskCache {
    pub fn new(dir: impl Into<std::path::PathBuf>, cap_bytes: u64) -> Self {
        Self {
            dir: dir.into(),
            cap_bytes: cap_bytes.max(1024),
            writes: 0,
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn file_for(&self, path: &Path, mtime_ms: i64) -> std::path::PathBuf {
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        for byte in cache_key(path).as_bytes() {
            hash ^= *byte as u64;
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
        self.dir
            .join(format!("{hash:016x}-{mtime_ms}.png"))
    }

    pub fn get(&self, path: &Path, mtime_ms: i64) -> Option<Vec<u8>> {
        std::fs::read(self.file_for(path, mtime_ms)).ok()
    }

    pub fn put(
        &mut self,
        path: &Path,
        mtime_ms: i64,
        bytes: &[u8],
    ) -> Result<(), String> {
        std::fs::create_dir_all(&self.dir).map_err(|e| format!("创建缩略图缓存：{e}"))?;
        let file = self.file_for(path, mtime_ms);
        if !file.exists() {
            let tmp = file.with_extension("png.tmp");
            std::fs::write(&tmp, bytes).map_err(|e| format!("写缩略图缓存：{e}"))?;
            std::fs::rename(&tmp, &file).map_err(|e| format!("提交缩略图缓存：{e}"))?;
        }
        self.writes += 1;
        if self.writes % 32 == 0 {
            self.cleanup();
        }
        Ok(())
    }

    /// 超过容量时删除最旧的缓存文件（best effort）。
    pub fn cleanup(&mut self) {
        let Ok(read_dir) = std::fs::read_dir(&self.dir) else {
            return;
        };
        let mut files: Vec<(std::time::SystemTime, u64, std::path::PathBuf)> = read_dir
            .flatten()
            .filter_map(|entry| {
                let meta = entry.metadata().ok()?;
                if !meta.is_file() {
                    return None;
                }
                Some((meta.modified().ok()?, meta.len(), entry.path()))
            })
            .collect();
        let total: u64 = files.iter().map(|(_, size, _)| *size).sum();
        if total <= self.cap_bytes {
            return;
        }
        files.sort_by_key(|(time, _, _)| *time);
        let mut current = total;
        for (_, size, path) in files {
            if current <= self.cap_bytes {
                break;
            }
            if std::fs::remove_file(&path).is_ok() {
                current = current.saturating_sub(size);
            }
        }
    }
}

fn encode_png(rgba: &[u8], width: u32, height: u32) -> Result<Vec<u8>, ThumbError> {
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder
            .write_header()
            .map_err(|e| ThumbError::Failed(format!("PNG 头写入失败：{e}")))?;
        writer
            .write_image_data(rgba)
            .map_err(|e| ThumbError::Failed(format!("PNG 数据写入失败：{e}")))?;
    }
    Ok(out)
}

#[cfg(windows)]
mod windows_impl {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    use windows::core::PCWSTR;
    use windows::Win32::Foundation::SIZE;
    use windows::Win32::Graphics::Gdi::{
        DeleteObject, GetDIBits, GetObjectW, BITMAP, BITMAPINFO, BITMAPINFOHEADER, BI_RGB,
        DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ,
    };
    use windows::Win32::System::Com::{
        CoInitializeEx, CoUninitialize, IBindCtx, COINIT_APARTMENTTHREADED,
    };
    use windows::Win32::UI::Shell::{
        IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_BIGGERSIZEOK,
        SIIGBF_RESIZETOFIT,
    };

    use crate::{encode_png, ThumbError};

    struct ComScope {
        uninitialize: bool,
    }

    impl ComScope {
        fn new() -> Self {
            let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
            // RPC_E_CHANGED_MODE 说明线程已在另一种套间里，COM 仍可用，只是本作用域不负责反初始化。
            Self {
                uninitialize: hr.is_ok(),
            }
        }
    }

    impl Drop for ComScope {
        fn drop(&mut self) {
            if self.uninitialize {
                unsafe { CoUninitialize() };
            }
        }
    }

    pub fn thumbnail_png(path: &Path, max_edge: u32) -> Result<Vec<u8>, ThumbError> {
        let _com = ComScope::new();
        let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
        wide.push(0);

        let factory: IShellItemImageFactory = unsafe {
            SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None::<&IBindCtx>)
        }
        .map_err(|e| ThumbError::Failed(format!("打开缩略图源失败：{e}")))?;

        let size = SIZE {
            cx: max_edge as i32,
            cy: max_edge as i32,
        };
        let bitmap = unsafe {
            factory.GetImage(size, SIIGBF_RESIZETOFIT | SIIGBF_BIGGERSIZEOK)
        }
        .map_err(|e| ThumbError::Failed(format!("生成缩略图失败：{e}")))?;

        let result = bitmap_to_png(bitmap);
        unsafe {
            let _ = DeleteObject(HGDIOBJ(bitmap.0));
        }
        result
    }

    fn bitmap_to_png(bitmap: HBITMAP) -> Result<Vec<u8>, ThumbError> {
        let mut info = BITMAP::default();
        let copied = unsafe {
            GetObjectW(
                HGDIOBJ(bitmap.0),
                std::mem::size_of::<BITMAP>() as i32,
                Some(&mut info as *mut _ as *mut c_void),
            )
        };
        if copied == 0 || info.bmWidth <= 0 || info.bmHeight <= 0 {
            return Err(ThumbError::Failed("读取位图尺寸失败".into()));
        }

        let width = info.bmWidth as u32;
        let height = info.bmHeight as u32;
        let mut bitmap_info = BITMAPINFO::default();
        bitmap_info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bitmap_info.bmiHeader.biWidth = width as i32;
        // 负高度 = 自上而下，避免再翻转。
        bitmap_info.bmiHeader.biHeight = -(height as i32);
        bitmap_info.bmiHeader.biPlanes = 1;
        bitmap_info.bmiHeader.biBitCount = 32;
        bitmap_info.bmiHeader.biCompression = BI_RGB.0;

        let mut pixels = vec![0u8; width as usize * height as usize * 4];
        let lines = unsafe {
            GetDIBits(
                HDC(std::ptr::null_mut()),
                bitmap,
                0,
                height,
                Some(pixels.as_mut_ptr() as *mut c_void),
                &mut bitmap_info,
                DIB_RGB_COLORS,
            )
        };
        if lines == 0 {
            return Err(ThumbError::Failed("读取缩略图像素失败".into()));
        }

        // BGRA -> RGBA；没有 alpha 的图（多数 JPEG/视频帧）补成不透明。
        let mut any_alpha = false;
        for px in pixels.chunks_exact_mut(4) {
            px.swap(0, 2);
            any_alpha |= px[3] != 0;
        }
        if !any_alpha {
            for px in pixels.chunks_exact_mut(4) {
                px[3] = 255;
            }
        }

        encode_png(&pixels, width, height)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn scratch(tag: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "ae-thumbs-{tag}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn cache_evicts_and_invalidates_by_mtime() {
        let mut cache = Cache::new(2);
        let a = Path::new("a.png");
        let b = Path::new("b.png");
        let c = Path::new("c.png");
        cache.insert(a, 1, vec![1]);
        cache.insert(b, 1, vec![2]);
        assert_eq!(cache.get(a, 1), Some(vec![1]), "访问后 a 变新");
        cache.insert(c, 1, vec![3]);
        assert_eq!(cache.len(), 2);
        assert_eq!(cache.get(b, 1), None, "最久未使用的 b 应被淘汰");
        assert_eq!(cache.get(a, 2), None, "mtime 变化应失效");
        assert_eq!(cache.get(c, 1), Some(vec![3]));
    }

    #[test]
    fn disk_cache_roundtrip_and_mtime_invalidation() {
        let dir = scratch("disk");
        let mut cache = DiskCache::new(dir.join("thumbs"), 1024 * 1024);
        let path = Path::new(r"C:\pics\a.jpg");
        assert!(cache.get(path, 1).is_none());
        cache.put(path, 1, b"png-a").unwrap();
        assert_eq!(cache.get(path, 1), Some(b"png-a".to_vec()));
        assert!(cache.get(path, 2).is_none(), "mtime 变化后旧文件不应命中");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn disk_cache_cleanup_enforces_cap() {
        let dir = scratch("cap");
        let mut cache = DiskCache::new(dir.join("thumbs"), 2048);
        for i in 0..4 {
            cache
                .put(Path::new(&format!("C:\\pics\\{i}.jpg")), i, &vec![7u8; 900])
                .unwrap();
        }
        cache.cleanup();
        let total: u64 = std::fs::read_dir(cache.dir())
            .unwrap()
            .flatten()
            .map(|e| e.metadata().unwrap().len())
            .sum();
        assert!(total <= 2048, "清理后总量 {total} 应不超过上限");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn windows_shell_thumbnail_is_png() {
        let dir = scratch("png");
        let path = dir.join("sample.png");

        // 用 png crate 生成一张 64x32 的红蓝渐变图。
        let width = 64u32;
        let height = 32u32;
        let mut rgba = Vec::with_capacity((width * height * 4) as usize);
        for y in 0..height {
            for x in 0..width {
                rgba.extend_from_slice(&[(x * 4) as u8, (y * 8) as u8, 200, 255]);
            }
        }
        {
            let file = std::fs::File::create(&path).unwrap();
            let mut encoder = png::Encoder::new(file, width, height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header().unwrap();
            writer.write_image_data(&rgba).unwrap();
        }

        let bytes = match thumbnail_png(&path, 32) {
            Ok(b) => b,
            Err(e) => {
                // 受限会话可能没有可用的缩略图提供程序；格式与缓存测试仍然有效。
                eprintln!("跳过：当前会话无法生成系统缩略图（{e}）");
                let _ = std::fs::remove_dir_all(&dir);
                return;
            }
        };

        let decoder = png::Decoder::new(std::io::Cursor::new(&bytes));
        let mut reader = decoder.read_info().unwrap();
        let mut buf = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut buf).unwrap();
        assert!(info.width <= 32 && info.height <= 32, "尺寸 {}x{}", info.width, info.height);
        assert!(info.width > 0 && info.height > 0);
        assert!(!bytes.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
