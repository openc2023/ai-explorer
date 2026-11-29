//! 端到端验证：删除 → 回收站里出现可解析的条目 → 按原路径还原。
//! 会写入真实回收站，默认不跑：`cargo test -p winrecycle -- --ignored --nocapture`
#![cfg(windows)]

use std::fs;
use std::path::{Path, PathBuf};

fn scratch(tag: &str) -> PathBuf {
    let base = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = base.join(format!("wr-{tag}-{nanos}"));
    fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
#[ignore = "会写入系统回收站，按需手动执行"]
fn recycle_then_restore_roundtrip() {
    let dir = scratch("roundtrip");
    let file = dir.join("recycle_me.txt");
    fs::write(&file, b"payload").unwrap();

    let before = winrecycle::entries().len();

    if let Err(winrecycle::RecycleError::Unavailable(why)) = winrecycle::recycle(std::slice::from_ref(&file), &dir) {
        eprintln!("跳过：系统回收站不可用（{why}）");
        let _ = fs::remove_dir_all(&dir);
        return;
    }
    assert!(!file.exists(), "文件应已从原位置消失");

    let all = winrecycle::entries();
    eprintln!("回收站可解析条目：{before} → {}", all.len());

    let found = all.iter().find(|e| e.original == file);
    assert!(found.is_some(), "回收站里应能按原路径找到该文件");

    let restored = winrecycle::restore(&file).expect("restore");
    assert_eq!(restored, file);
    assert_eq!(fs::read(&file).unwrap(), b"payload", "还原后内容应一致");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
#[ignore = "会写入系统回收站，按需手动执行"]
fn recycle_directory_roundtrip() {
    let dir = scratch("dir");
    let tree = dir.join("tree");
    fs::create_dir_all(tree.join("sub")).unwrap();
    fs::write(tree.join("sub").join("a.txt"), b"deep").unwrap();

    if let Err(winrecycle::RecycleError::Unavailable(why)) = winrecycle::recycle(std::slice::from_ref(&tree), &dir) {
        eprintln!("跳过：系统回收站不可用（{why}）");
        let _ = fs::remove_dir_all(&dir);
        return;
    }
    assert!(!tree.exists());

    winrecycle::restore(&tree).expect("restore dir");
    assert_eq!(fs::read(tree.join("sub").join("a.txt")).unwrap(), b"deep");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
#[ignore = "会写入系统回收站，按需手动执行"]
fn restore_refuses_when_target_exists() {
    let dir = scratch("conflict");
    let file = dir.join("a.txt");
    fs::write(&file, b"old").unwrap();

    if winrecycle::recycle(std::slice::from_ref(&file), &dir).is_err() { return; }
    fs::write(&file, b"new").unwrap();

    let err = winrecycle::restore(&file).unwrap_err();
    assert!(
        matches!(err, winrecycle::RecycleError::Conflict(_)),
        "实际 {err:?}"
    );
    assert_eq!(fs::read(&file).unwrap(), b"new", "不能覆盖新文件");

    let _ = fs::remove_dir_all(&dir);
}
