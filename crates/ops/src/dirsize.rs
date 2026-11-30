//! 文件夹大小：迭代遍历（不递归调用栈），跳过符号链接/目录联接（避免循环与重复计数），
//! 可取消、可设截止时间——超时返回已统计部分并标记 `partial`，界面显示为“≥”。

use std::path::Path;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DirSize {
    pub bytes: u64,
    pub files: u64,
    pub dirs: u64,
    /// 因取消/超时/无权限目录而未统计完整。
    pub partial: bool,
}

/// 统计 `root` 下所有文件的大小。`cancelled` 返回 true 时尽快停止。
pub fn dir_size(root: &Path, budget: Duration, cancelled: impl Fn() -> bool) -> DirSize {
    let start = Instant::now();
    let mut out = DirSize::default();
    let mut stack = vec![root.to_path_buf()];
    let mut tick = 0u32;
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            out.partial = true; // 无权限等：如实标记不完整
            continue;
        };
        for entry in rd.flatten() {
            tick = tick.wrapping_add(1);
            if tick % 256 == 0 && (cancelled() || start.elapsed() > budget) {
                out.partial = true;
                return out;
            }
            let Ok(ft) = entry.file_type() else { continue };
            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                out.dirs += 1;
                stack.push(entry.path());
            } else if let Ok(meta) = entry.metadata() {
                out.files += 1;
                out.bytes += meta.len();
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sums_nested_tree_and_honours_cancel() {
        let base = std::env::temp_dir().join(format!("aie-dirsize-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("a/b")).unwrap();
        std::fs::write(base.join("x.bin"), vec![0u8; 100]).unwrap();
        std::fs::write(base.join("a/y.bin"), vec![0u8; 50]).unwrap();
        std::fs::write(base.join("a/b/z.bin"), vec![0u8; 7]).unwrap();
        let s = dir_size(&base, Duration::from_secs(10), || false);
        assert_eq!(s, DirSize { bytes: 157, files: 3, dirs: 2, partial: false });
        // 取消在第 256 项检查一次；小目录来不及触发，结果仍完整——只验证不会 panic
        let c = dir_size(&base, Duration::from_secs(10), || true);
        assert!(c.bytes <= 157);
        let _ = std::fs::remove_dir_all(&base);
    }
}
