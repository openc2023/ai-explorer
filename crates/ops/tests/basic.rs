//! 文件操作的行为测试。测试目录放在 `CARGO_TARGET_TMPDIR`（工作区内）。

use std::fs;
use std::path::{Path, PathBuf};

use ops::{copy_entry, move_entry, remove_entry, Conflict, CopyOptions, OpsError};
use vfs::Cancel;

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
        let dir = base.join(format!("ops-{tag}-{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        Self { dir }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.dir.join(rel)
    }

    fn file(&self, rel: &str, bytes: &[u8]) {
        let p = self.path(rel);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(p, bytes).unwrap();
    }

    fn dir(&self, rel: &str) {
        fs::create_dir_all(self.path(rel)).unwrap();
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn noop_progress(_done: u64, _total: Option<u64>) {}

fn default_opts() -> CopyOptions {
    CopyOptions::default()
}

#[test]
fn copies_file_with_same_content() {
    let s = Scratch::new("file");
    s.file("a.bin", b"hello world");
    s.dir("dst");

    let mut cb = noop_progress;
    let out = copy_entry(&s.path("a.bin"), &s.path("dst"), default_opts(), &Cancel::new(), &mut cb)
        .unwrap()
        .expect("should copy");

    assert_eq!(out, s.path("dst").join("a.bin"));
    assert_eq!(fs::read(out).unwrap(), b"hello world");
}

#[test]
fn copies_directory_tree() {
    let s = Scratch::new("tree");
    s.file("src/a.txt", b"1");
    s.file("src/sub/b.txt", b"2");
    s.file("src/sub/deep/c.txt", b"3");
    s.dir("dst");

    let mut cb = noop_progress;
    let out = copy_entry(&s.path("src"), &s.path("dst"), default_opts(), &Cancel::new(), &mut cb)
        .unwrap()
        .expect("should copy");

    assert_eq!(out, s.path("dst/src"));
    assert_eq!(fs::read(s.path("dst/src/a.txt")).unwrap(), b"1");
    assert_eq!(fs::read(s.path("dst/src/sub/b.txt")).unwrap(), b"2");
    assert_eq!(fs::read(s.path("dst/src/sub/deep/c.txt")).unwrap(), b"3");
}

#[test]
fn conflict_skip_keeps_existing() {
    let s = Scratch::new("skip");
    s.file("a.txt", b"new");
    s.file("dst/a.txt", b"old");

    let opts = CopyOptions { conflict: Conflict::Skip };
    let mut cb = noop_progress;
    let out = copy_entry(&s.path("a.txt"), &s.path("dst"), opts, &Cancel::new(), &mut cb).unwrap();

    assert!(out.is_none(), "Skip 应返回 None");
    assert_eq!(fs::read(s.path("dst/a.txt")).unwrap(), b"old");
}

#[test]
fn conflict_rename_keeps_both() {
    let s = Scratch::new("rename");
    s.file("a.txt", b"new");
    s.file("dst/a.txt", b"old");

    let mut cb = noop_progress;
    let out = copy_entry(&s.path("a.txt"), &s.path("dst"), default_opts(), &Cancel::new(), &mut cb)
        .unwrap()
        .expect("should copy");

    assert_eq!(out, s.path("dst/a (2).txt"));
    assert_eq!(fs::read(s.path("dst/a.txt")).unwrap(), b"old");
    assert_eq!(fs::read(s.path("dst/a (2).txt")).unwrap(), b"new");
}

#[test]
fn conflict_overwrite_replaces() {
    let s = Scratch::new("overwrite");
    s.file("a.txt", b"new");
    s.file("dst/a.txt", b"old");

    let opts = CopyOptions { conflict: Conflict::Overwrite };
    let mut cb = noop_progress;
    copy_entry(&s.path("a.txt"), &s.path("dst"), opts, &Cancel::new(), &mut cb).unwrap();

    assert_eq!(fs::read(s.path("dst/a.txt")).unwrap(), b"new");
}

#[test]
fn cancel_midway_leaves_no_partial_file() {
    let s = Scratch::new("cancel");
    s.file("big.bin", &vec![7u8; 8 * 1024 * 1024]);
    s.dir("dst");

    let cancel = Cancel::new();
    let trip = cancel.clone();
    let mut cb = |done: u64, _total: Option<u64>| {
        if done > 0 {
            trip.cancel();
        }
    };

    let err = copy_entry(&s.path("big.bin"), &s.path("dst"), default_opts(), &cancel, &mut cb)
        .unwrap_err();

    assert!(err.is_cancelled(), "应返回 Cancelled，实际 {err:?}");
    assert!(!s.path("dst/big.bin").exists(), "取消后不应留下半成品");
}

#[test]
fn move_moves_file_out_of_source() {
    let s = Scratch::new("move");
    s.file("src/a.txt", b"payload");
    s.dir("dst");

    let mut cb = noop_progress;
    let out = move_entry(&s.path("src/a.txt"), &s.path("dst"), default_opts(), &Cancel::new(), &mut cb)
        .unwrap()
        .expect("should move");

    assert_eq!(out, s.path("dst/a.txt"));
    assert!(!s.path("src/a.txt").exists(), "源文件应已移走");
    assert_eq!(fs::read(out).unwrap(), b"payload");
}

#[test]
fn move_conflict_skip_keeps_both() {
    let s = Scratch::new("moveskip");
    s.file("src/a.txt", b"src");
    s.file("dst/a.txt", b"dst");

    let opts = CopyOptions { conflict: Conflict::Skip };
    let mut cb = noop_progress;
    let out = move_entry(&s.path("src/a.txt"), &s.path("dst"), opts, &Cancel::new(), &mut cb).unwrap();

    assert!(out.is_none());
    assert!(s.path("src/a.txt").exists());
    assert_eq!(fs::read(s.path("dst/a.txt")).unwrap(), b"dst");
}

#[test]
fn removes_tree() {
    let s = Scratch::new("remove");
    s.file("doomed/a.txt", b"x");
    s.file("doomed/sub/b.txt", b"y");

    remove_entry(&s.path("doomed"), &Cancel::new()).unwrap();
    assert!(!s.path("doomed").exists());
}

#[test]
fn refuses_to_remove_root() {
    let root = if cfg!(windows) {
        PathBuf::from("C:\\")
    } else {
        PathBuf::from("/")
    };

    let err = remove_entry(&root, &Cancel::new()).unwrap_err();
    assert!(matches!(err, OpsError::Refused(_)), "实际 {err:?}");
}

#[test]
fn cancelled_before_start_returns_cancelled() {
    let s = Scratch::new("precancel");
    s.file("a.txt", b"x");
    s.dir("dst");

    let cancel = Cancel::new();
    cancel.cancel();
    let mut cb = noop_progress;
    let err = copy_entry(&s.path("a.txt"), &s.path("dst"), default_opts(), &cancel, &mut cb)
        .unwrap_err();
    assert!(err.is_cancelled());
}

/// 会在系统回收站留下一个临时文件，因此默认不跑：`cargo test -p ops -- --ignored`
#[test]
#[ignore = "会写入系统回收站，按需手动执行"]
fn recycle_moves_file_to_bin() {
    let s = Scratch::new("recycle");
    s.file("trashme.txt", b"x");

    ops::remove_to_recycle_bin(&s.path("trashme.txt")).unwrap();
    assert!(!s.path("trashme.txt").exists(), "文件应已进入回收站");
}
