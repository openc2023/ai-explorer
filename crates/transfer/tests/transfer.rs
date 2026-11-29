//! 传输引擎测试：进度、取消、冲突、覆盖、校验。

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use task::{Config, Scheduler, WaitOutcome};
use transfer::{verify_files, Conflict, Engine, Event, Spec};

fn scratch(tag: &str) -> PathBuf {
    let base = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = base.join(format!("xfer-{tag}-{nanos}"));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn engine() -> Engine {
    Engine::new(Arc::new(Scheduler::new(Config::default())))
}

#[test]
fn copies_with_verification_and_reports_progress() {
    let dir = scratch("ok");
    let src = dir.join("a.bin");
    let payload = vec![7u8; 1024 * 1024];
    fs::write(&src, &payload).unwrap();
    let dst_dir = dir.join("dst");
    fs::create_dir_all(&dst_dir).unwrap();

    let engine = engine();
    let t = engine.start(Spec::new(&src, &dst_dir)).expect("start");

    let mut saw_progress = false;
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        match t.events.recv_timeout(Duration::from_millis(200)) {
            Ok(Event::Progress { .. }) => saw_progress = true,
            Ok(Event::Done { path, .. }) => {
                assert_eq!(fs::read(path).unwrap(), payload);
                assert!(saw_progress, "应至少收到一次进度事件");
                let _ = fs::remove_dir_all(&dir);
                return;
            }
            Ok(Event::Failed { error, .. }) => panic!("失败：{error}"),
            Ok(_) => {}
            Err(_) => {}
        }
    }
    panic!("10 秒内未完成");
}

#[test]
fn cancel_leaves_no_target_and_no_partial() {
    let dir = scratch("cancel");
    let src = dir.join("big.bin");
    fs::write(&src, vec![1u8; 64 * 1024 * 1024]).unwrap();
    let dst_dir = dir.join("dst");
    fs::create_dir_all(&dst_dir).unwrap();

    let engine = engine();
    let t = engine.start(Spec::new(&src, &dst_dir)).expect("start");

    // 等到第一次进度，再取消。
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if let Ok(Event::Progress { .. }) = t.events.recv_timeout(Duration::from_millis(100)) {
            break;
        }
    }
    t.cancel();
    let _ = t.wait(Duration::from_secs(5));

    let leftovers: Vec<_> = fs::read_dir(&dst_dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert!(leftovers.is_empty(), "取消后不应留下目标或临时文件：{leftovers:?}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn conflict_rename_keeps_both() {
    let dir = scratch("rename");
    let src = dir.join("a.txt");
    fs::write(&src, b"new").unwrap();
    let dst_dir = dir.join("dst");
    fs::create_dir_all(&dst_dir).unwrap();
    fs::write(dst_dir.join("a.txt"), b"old").unwrap();

    let engine = engine();
    let t = engine.start(Spec::new(&src, &dst_dir)).expect("start");
    assert!(matches!(t.wait(Duration::from_secs(5)), WaitOutcome::Done(Ok(()))));

    assert_eq!(fs::read(dst_dir.join("a.txt")).unwrap(), b"old");
    assert_eq!(fs::read(dst_dir.join("a (2).txt")).unwrap(), b"new");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn overwrite_replaces_target() {
    let dir = scratch("overwrite");
    let src = dir.join("a.txt");
    fs::write(&src, b"new").unwrap();
    let dst_dir = dir.join("dst");
    fs::create_dir_all(&dst_dir).unwrap();
    fs::write(dst_dir.join("a.txt"), b"old").unwrap();

    let mut spec = Spec::new(&src, &dst_dir);
    spec.conflict = Conflict::Overwrite;
    let engine = engine();
    let t = engine.start(spec).expect("start");
    assert!(matches!(t.wait(Duration::from_secs(5)), WaitOutcome::Done(Ok(()))));

    assert_eq!(fs::read(dst_dir.join("a.txt")).unwrap(), b"new");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn verify_detects_difference() {
    let dir = scratch("verify");
    let a = dir.join("a.bin");
    let b = dir.join("b.bin");
    fs::write(&a, b"hello").unwrap();
    fs::write(&b, b"hello").unwrap();
    assert!(verify_files(&a, &b).is_ok());

    fs::write(&b, b"hellp").unwrap();
    assert!(verify_files(&a, &b).is_err());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn overwrite_failure_keeps_original_target() {
    let dir = scratch("overwrite-fail");
    let src = dir.join("a.txt");
    fs::write(&src, b"new").unwrap();
    let dst_dir = dir.join("dst");
    fs::create_dir_all(&dst_dir).unwrap();

    // 目标位置是一个非空目录：remove_file 必然失败，用来看"失败时原目标是否被保住"。
    let target = dst_dir.join("a.txt");
    fs::create_dir_all(&target).unwrap();
    fs::write(target.join("keep.txt"), b"old").unwrap();

    let mut spec = Spec::new(&src, &dst_dir);
    spec.conflict = Conflict::Overwrite;
    spec.verify = false;
    let engine = engine();
    let t = engine.start(spec).expect("start");
    match t.wait(Duration::from_secs(5)) {
        WaitOutcome::Done(Err(_)) => {}
        other => panic!("覆盖非空目录目标应失败，实际 {other:?}"),
    }

    assert!(target.is_dir(), "失败时不得破坏原目标");
    assert_eq!(fs::read(target.join("keep.txt")).unwrap(), b"old");

    let leftovers: Vec<_> = fs::read_dir(&dst_dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains("ae-part"))
        .collect();
    assert!(leftovers.is_empty(), "失败后不应残留临时文件：{leftovers:?}");
    let _ = fs::remove_dir_all(&dir);
}

/// 源被其他程序独占（共享模式 0）时，句柄保护应在打开阶段失败：
/// 源与旧目标都必须原样保留，不能出现"先删旧目标再复制"的破坏。
#[cfg(windows)]
#[test]
fn locked_source_keeps_old_target_on_overwrite() {
    use std::os::windows::fs::OpenOptionsExt;

    let dir = scratch("locked-copy");
    let src = dir.join("a.txt");
    fs::write(&src, b"new").unwrap();
    let dst_dir = dir.join("dst");
    fs::create_dir_all(&dst_dir).unwrap();
    fs::write(dst_dir.join("a.txt"), b"old").unwrap();

    // 独占打开源文件：模拟被其他程序锁定的文件。
    let lock = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&src)
        .unwrap();

    let mut spec = Spec::new(&src, &dst_dir);
    spec.conflict = Conflict::Overwrite;
    let engine = engine();
    let t = engine.start(spec).expect("start");
    match t.wait(Duration::from_secs(5)) {
        WaitOutcome::Done(Err(e)) => assert!(e.contains("打开源文件"), "实际错误：{e}"),
        other => panic!("源被独占时应失败，实际 {other:?}"),
    }

    assert_eq!(
        fs::read(dst_dir.join("a.txt")).unwrap(),
        b"old",
        "失败不得替换旧目标"
    );
    drop(lock);
    assert_eq!(fs::read(&src).unwrap(), b"new", "失败不得改动源");
    let leftovers: Vec<_> = fs::read_dir(&dst_dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains("ae-part"))
        .collect();
    assert!(leftovers.is_empty(), "失败后不应残留临时文件：{leftovers:?}");

    let _ = fs::remove_dir_all(&dir);
}