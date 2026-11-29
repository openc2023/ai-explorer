use std::fs;
use std::path::{Path, PathBuf};

use vfs::preview::read_text_prefix;
use vfs::VfsError;

struct Scratch {
    dir: PathBuf,
}

impl Scratch {
    fn new(tag: &str) -> Self {
        let base = Path::new(env!("CARGO_TARGET_TMPDIR"));
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = base.join(format!("preview-{tag}-{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        Self { dir }
    }

    fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let p = self.dir.join(name);
        fs::write(&p, bytes).unwrap();
        p
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn reads_plain_text() {
    let s = Scratch::new("text");
    let p = s.write("a.txt", b"hello\nworld\n");
    let out = read_text_prefix(&p, 1024).unwrap();
    assert_eq!(out.text, "hello\nworld\n");
    assert!(!out.truncated);
    assert!(!out.is_binary);
}

#[test]
fn truncates_at_char_boundary() {
    let s = Scratch::new("utf8");
    // "aé" = 61 C3 A9；上限 2 字节会正好切断 é
    let p = s.write("u.txt", "aé".as_bytes());
    let out = read_text_prefix(&p, 2).unwrap();
    assert_eq!(out.text, "a", "不完整的 UTF-8 序列应被截掉");
    assert!(out.truncated);
}

#[test]
fn detects_binary_by_nul() {
    let s = Scratch::new("bin");
    let p = s.write("b.bin", &[0x89, b'P', b'N', b'G', 0x00, 0x01]);
    let out = read_text_prefix(&p, 1024).unwrap();
    assert!(out.is_binary);
    assert_eq!(out.text, "");
}

#[test]
fn flags_truncation_when_file_is_larger() {
    let s = Scratch::new("big");
    let p = s.write("big.txt", &vec![b'x'; 4096]);
    let out = read_text_prefix(&p, 100).unwrap();
    assert!(out.truncated);
    assert_eq!(out.text.len(), 100);
}

#[test]
fn missing_file_is_not_found() {
    let s = Scratch::new("missing");
    let err = read_text_prefix(&s.dir.join("nope.txt"), 64).unwrap_err();
    assert_eq!(err, VfsError::NotFound);
}

#[test]
fn handles_crlf_and_cjk() {
    let s = Scratch::new("cjk");
    let p = s.write("zh.md", "# 标题\r\n正文：测试\r\n".as_bytes());
    let out = read_text_prefix(&p, 4096).unwrap();
    assert!(out.text.contains("标题"));
    assert!(out.text.contains("\r\n"));
}
