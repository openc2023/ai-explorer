//! 目录树传输与续传测试。

use std::fs;
use std::path::{Path, PathBuf};

use task::Cancel;
use transfer::{copy_tree, Conflict, Control, TreeSpec};

fn scratch(tag: &str) -> PathBuf {
    let base = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = base.join(format!("tree-{tag}-{nanos}"));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn spec(src: &Path, dst: &Path) -> TreeSpec {
    TreeSpec {
        src: src.to_path_buf(),
        dst: dst.to_path_buf(),
        conflict: Conflict::Rename,
        verify: true,
        resume: false,
    }
}

fn run(spec: TreeSpec) -> Result<(), String> {
    let cancel = Cancel::new();
    let control = Control::default();
    copy_tree(&spec, &cancel, &control, |_, _| {})
}

#[test]
fn copies_nested_tree_and_drops_journal() {
    let dir = scratch("copy");
    let src = dir.join("src");
    fs::create_dir_all(src.join("sub")).unwrap();
    fs::write(src.join("a.txt"), b"hello").unwrap();
    fs::write(src.join("sub/b.txt"), b"world").unwrap();

    let dst = dir.join("dst");
    run(spec(&src, &dst)).unwrap();

    assert_eq!(fs::read(dst.join("a.txt")).unwrap(), b"hello");
    assert_eq!(fs::read(dst.join("sub/b.txt")).unwrap(), b"world");
    assert!(!dst.join(".ae-resume.json").exists(), "成功后应删除续传记录");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rejects_destination_inside_source() {
    let dir = scratch("inside");
    let src = dir.join("src");
    fs::create_dir_all(src.join("sub")).unwrap();
    fs::write(src.join("a.txt"), b"x").unwrap();

    let inside = src.join("sub");
    let err = run(spec(&src, &inside)).unwrap_err();
    assert!(err.contains("内部"), "实际错误：{err}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rename_conflict_keeps_existing_target() {
    let dir = scratch("rename");
    let src = dir.join("src");
    fs::create_dir_all(&src).unwrap();
    fs::write(src.join("a.txt"), b"new").unwrap();

    let dst = dir.join("dst");
    fs::create_dir_all(&dst).unwrap();
    fs::write(dst.join("a.txt"), b"old").unwrap();

    run(spec(&src, &dst)).unwrap();

    assert_eq!(fs::read(dst.join("a.txt")).unwrap(), b"old");
    assert_eq!(fs::read(dst.join("a (2).txt")).unwrap(), b"new");
    let _ = fs::remove_dir_all(&dir);
}

/// 续传记录说"已完成且源未变"时跳过；源变了则重传。
#[test]
fn resume_skips_unchanged_and_recopies_changed_source() {
    let dir = scratch("resume");
    let src = dir.join("src");
    let dst = dir.join("dst");
    fs::create_dir_all(&src).unwrap();
    fs::create_dir_all(&dst).unwrap();

    fs::write(src.join("same.txt"), b"same").unwrap();
    fs::write(src.join("changed.txt"), b"v1").unwrap();
    fs::write(dst.join("same.txt"), b"already-here").unwrap();

    // 构造续传记录：same.txt 记录的 size/mtime 与源一致 → 应跳过。
    let meta = fs::metadata(src.join("same.txt")).unwrap();
    let mtime = meta
        .modified()
        .unwrap()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64;
    let journal = format!(
        r#"{{"entries":{{"same.txt":{{"size":{},"mtime_ms":{mtime},"done":true}}}}}}"#,
        meta.len()
    );
    fs::write(dst.join(".ae-resume.json"), journal).unwrap();

    // changed.txt 记录的是旧 stamp（size 999），必须重传。
    let mut s = spec(&src, &dst);
    s.resume = true;
    // 追加 changed 的旧记录
    let j = format!(
        r#"{{"entries":{{"same.txt":{{"size":{},"mtime_ms":{mtime},"done":true}},"changed.txt":{{"size":999,"mtime_ms":0,"done":true}}}}}}"#,
        meta.len()
    );
    fs::write(dst.join(".ae-resume.json"), j).unwrap();

    run(s).unwrap();

    // same.txt 被跳过，保留原内容。
    assert_eq!(fs::read(dst.join("same.txt")).unwrap(), b"already-here");
    // changed.txt 因 stamp 不匹配被重传。
    assert_eq!(fs::read(dst.join("changed.txt")).unwrap(), b"v1");
    let _ = fs::remove_dir_all(&dir);
}
