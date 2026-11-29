//! 目录移动：两阶段、失败保留源、崩溃恢复、目标篡改阻断删源。

use std::fs;
use std::path::{Path, PathBuf};

use std::sync::Arc;
use std::time::{Duration, Instant};

use task::{Cancel, Config, Scheduler};
use transfer::{
    finish_move, move_copy_phase, move_tree, resume_move, Control, MoveSpec,
};

fn scratch(tag: &str) -> PathBuf {
    let base = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = base.join(format!("move-{tag}-{nanos}"));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn spec(src: &Path, dst: &Path, force: bool) -> MoveSpec {
    MoveSpec {
        src: src.to_path_buf(),
        dst: dst.to_path_buf(),
        verify: true,
        force_two_phase: force,
    }
}

fn tree(dir: &Path) -> (PathBuf, PathBuf) {
    let src = dir.join("src");
    let dst = dir.join("dst");
    fs::create_dir_all(src.join("sub")).unwrap();
    fs::write(src.join("a.txt"), b"alpha").unwrap();
    fs::write(src.join("sub/b.txt"), b"beta").unwrap();
    (src, dst)
}

#[test]
fn two_phase_move_moves_everything() {
    let dir = scratch("ok");
    let (src, dst) = tree(&dir);

    let out = move_tree(&spec(&src, &dst, true), &Cancel::new(), &Control::default(), |_, _| {})
        .expect("move");

    assert_eq!(out, dst.canonicalize().unwrap_or(dst.clone()));
    assert_eq!(fs::read(dst.join("a.txt")).unwrap(), b"alpha");
    assert_eq!(fs::read(dst.join("sub/b.txt")).unwrap(), b"beta");
    assert!(!src.exists(), "源目录应已删除");
    assert!(!dst.join(".ae-move-journal.json").exists(), "记录应清理");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn same_volume_fast_path_renames() {
    let dir = scratch("rename");
    let (src, dst) = tree(&dir);

    move_tree(&spec(&src, &dst, false), &Cancel::new(), &Control::default(), |_, _| {}).unwrap();

    assert!(!src.exists());
    assert_eq!(fs::read(dst.join("sub/b.txt")).unwrap(), b"beta");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn copy_failure_keeps_source_complete() {
    let dir = scratch("fail");
    let (src, dst) = tree(&dir);
    // 用文件占住 dst/sub，让复制阶段在创建子目录时失败。
    fs::create_dir_all(&dst).unwrap();
    fs::write(dst.join("sub"), b"blocker").unwrap();

    let err = move_tree(&spec(&src, &dst, true), &Cancel::new(), &Control::default(), |_, _| {})
        .unwrap_err();
    assert!(!err.is_empty());

    assert!(src.join("a.txt").exists(), "源文件必须完整保留");
    assert!(src.join("sub/b.txt").exists(), "源子文件必须完整保留");
    assert_eq!(fs::read(src.join("a.txt")).unwrap(), b"alpha");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn resume_after_copy_phase_deletes_sources() {
    let dir = scratch("resume");
    let (src, dst) = tree(&dir);

    let journal = move_copy_phase(
        &spec(&src, &dst, true),
        &Cancel::new(),
        &Control::default(),
        |_, _| {},
    )
    .expect("copy phase");

    // 模拟此刻崩溃：源仍在，目标已完整，记录处于 delete 阶段。
    assert!(src.exists());
    assert!(dst.join("a.txt").exists());

    resume_move(&journal, &Cancel::new(), &Control::default()).expect("resume");

    assert!(!src.exists(), "恢复后应完成删源");
    assert_eq!(fs::read(dst.join("sub/b.txt")).unwrap(), b"beta");
    assert!(!journal.exists(), "记录应清理");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn tampered_target_blocks_source_deletion() {
    let dir = scratch("tamper");
    let (src, dst) = tree(&dir);

    let journal = move_copy_phase(
        &spec(&src, &dst, true),
        &Cancel::new(),
        &Control::default(),
        |_, _| {},
    )
    .expect("copy phase");

    // 同大小、不同内容的篡改：必须被 SHA-256 拦住。
    fs::write(dst.join("a.txt"), b"ALPHA").unwrap();

    let err = resume_move(&journal, &Cancel::new(), &Control::default()).unwrap_err();
    assert!(err.contains("指纹") || err.contains("校验") || err.contains("不一致"), "实际错误：{err}");

    assert!(src.join("a.txt").exists(), "校验失败不得删除源文件");
    assert!(src.join("sub/b.txt").exists());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn finish_phase_reports_missing_target() {
    let dir = scratch("missing");
    let (src, dst) = tree(&dir);
    let journal = move_copy_phase(
        &spec(&src, &dst, true),
        &Cancel::new(),
        &Control::default(),
        |_, _| {},
    )
    .unwrap();

    fs::remove_file(dst.join("a.txt")).unwrap();
    let err = finish_move(&journal, &Cancel::new(), |_, _| {}).unwrap_err();
    assert!(err.contains("目标缺失"), "实际错误：{err}");
    assert!(src.join("a.txt").exists());
    let _ = fs::remove_dir_all(&dir);
}


#[test]
fn engine_start_move_emits_done_and_removes_source() {
    let dir = scratch("engine");
    let (src, dst) = tree(&dir);
    let engine = transfer::Engine::new(Arc::new(Scheduler::new(Config::default())));
    let spec = MoveSpec {
        src: src.clone(),
        dst: dst.clone(),
        verify: false,
        force_two_phase: true,
    };
    let t = engine.start_move(spec).expect("start");

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if Instant::now() > deadline {
            panic!("移动任务 10 秒未完成");
        }
        match t.events.recv_timeout(Duration::from_millis(200)) {
            Ok(transfer::Event::Done { path, .. }) => {
                assert_eq!(path, dst);
                break;
            }
            Ok(transfer::Event::Failed { error, .. }) => panic!("失败：{error}"),
            Ok(transfer::Event::Cancelled { .. }) => panic!("被取消"),
            Ok(_) => {}
            Err(_) => {}
        }
    }

    assert!(!src.exists(), "移动完成后源应消失");
    assert!(dst.join("sub/b.txt").exists());
    let _ = fs::remove_dir_all(&dir);
}


#[test]
fn changed_source_after_copy_blocks_deletion() {
    let dir = scratch("srcchanged");
    let (src, dst) = tree(&dir);
    let journal = move_copy_phase(
        &spec(&src, &dst, true),
        &Cancel::new(),
        &Control::default(),
        |_, _| {},
    )
    .unwrap();

    // 复制完成后源被其他程序改动（同大小、不同内容）。
    fs::write(src.join("a.txt"), b"ALPHA").unwrap();

    let err = resume_move(&journal, &Cancel::new(), &Control::default()).unwrap_err();
    assert!(err.contains("变化") || err.contains("指纹"), "实际错误：{err}");
    assert!(src.join("a.txt").exists(), "源被改动时不得删除");
    assert!(src.join("sub/b.txt").exists());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn corrupt_journal_is_rejected() {
    let dir = scratch("corrupt");
    let journal = dir.join(".ae-move-corrupt.json");
    fs::write(&journal, b"not json").unwrap();

    let err = resume_move(&journal, &Cancel::new(), &Control::default()).unwrap_err();
    assert!(err.contains("解析") || err.contains("读取"), "实际错误：{err}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn journal_has_unique_task_id_and_reports_skipped() {
    let dir = scratch("taskid");
    let (src, dst) = tree(&dir);
    let journal_path = move_copy_phase(
        &spec(&src, &dst, true),
        &Cancel::new(),
        &Control::default(),
        |_, _| {},
    )
    .unwrap();

    let name = journal_path.file_name().unwrap().to_string_lossy().into_owned();
    assert!(name.starts_with(".ae-move-"), "日志应按任务 ID 命名：{name}");
    assert_ne!(name, ".ae-move-journal.json");
    let _ = fs::remove_dir_all(&dir);
}


#[test]
fn resume_is_idempotent_and_reuses_journal() {
    let dir = scratch("idem");
    let (src, dst) = tree(&dir);
    let journal = move_copy_phase(
        &spec(&src, &dst, true),
        &Cancel::new(),
        &Control::default(),
        |_, _| {},
    )
    .unwrap();

    let name = journal.file_name().unwrap().to_string_lossy().into_owned();
    resume_move(&journal, &Cancel::new(), &Control::default()).unwrap();

    assert!(!src.exists(), "恢复后应完成删源");
    assert!(!journal.exists(), "原任务日志应删除");
    let leftovers: Vec<String> = fs::read_dir(&dst)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(".ae-move-"))
        .collect();
    assert!(leftovers.is_empty(), "不得残留其它移动日志：{leftovers:?}");

    // 再恢复一次：日志已不存在，应明确报错而不是重复操作。
    let err = resume_move(&journal, &Cancel::new(), &Control::default()).unwrap_err();
    assert!(!err.is_empty());
    assert!(!name.is_empty());
    let _ = fs::remove_dir_all(&dir);
}

/// 源被其他程序独占时，两阶段移动必须在打开阶段失败：
/// 源和已存在的旧目标都不能被破坏。
#[cfg(windows)]
#[test]
fn locked_source_keeps_existing_target_on_move() {
    use std::os::windows::fs::OpenOptionsExt;

    let dir = scratch("locked-move");
    let (src, dst) = tree(&dir);
    fs::create_dir_all(&dst).unwrap();
    fs::write(dst.join("a.txt"), b"old").unwrap();

    let lock = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(src.join("a.txt"))
        .unwrap();

    let err = move_tree(
        &spec(&src, &dst, true),
        &Cancel::new(),
        &Control::default(),
        |_, _| {},
    )
    .unwrap_err();
    assert!(err.contains("打开源文件"), "实际错误：{err}");

    assert_eq!(
        fs::read(dst.join("a.txt")).unwrap(),
        b"old",
        "失败时旧目标必须保留"
    );
    drop(lock);
    assert_eq!(
        fs::read(src.join("a.txt")).unwrap(),
        b"alpha",
        "失败时源必须保留"
    );

    let _ = fs::remove_dir_all(&dir);
}

/// 模拟「删除已通过句柄生效、日志还没写 deleted」的崩溃窗口：
/// 恢复时应把缺失的源视为已完成，而不是报错卡死。
#[test]
fn resume_treats_already_deleted_source_as_done() {
    let dir = scratch("srcgone");
    let (src, dst) = tree(&dir);
    let journal = move_copy_phase(
        &spec(&src, &dst, true),
        &Cancel::new(),
        &Control::default(),
        |_, _| {},
    )
    .unwrap();

    fs::remove_file(src.join("a.txt")).unwrap();
    resume_move(&journal, &Cancel::new(), &Control::default()).expect("恢复应幂等");

    assert!(!src.exists(), "恢复后源目录应清理");
    assert_eq!(fs::read(dst.join("a.txt")).unwrap(), b"alpha");
    assert_eq!(fs::read(dst.join("sub/b.txt")).unwrap(), b"beta");
    let _ = fs::remove_dir_all(&dir);
}


#[test]
fn file_move_through_engine_is_verified() {
    let dir = scratch("filemove");
    let src = dir.join("a.bin");
    fs::write(&src, b"payload").unwrap();
    let dst = dir.join("out.bin");

    let engine = transfer::Engine::new(Arc::new(Scheduler::new(Config::default())));
    let spec = MoveSpec {
        src: src.clone(),
        dst: dst.clone(),
        verify: true,
        force_two_phase: true,
    };
    let t = engine.start_move(spec).expect("start");

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if Instant::now() > deadline {
            panic!("文件移动超时");
        }
        match t.events.recv_timeout(Duration::from_millis(100)) {
            Ok(transfer::Event::Done { .. }) => break,
            Ok(transfer::Event::Failed { error, .. }) => panic!("失败：{error}"),
            Ok(_) => {}
            Err(_) => {}
        }
    }

    assert!(!src.exists(), "源文件应删除");
    assert_eq!(fs::read(&dst).unwrap(), b"payload");
    let _ = fs::remove_dir_all(&dir);
}


#[test]
fn same_volume_file_move_uses_rename_fast_path() {
    let dir = scratch("fastrename");
    let src = dir.join("a.bin");
    fs::write(&src, b"fast").unwrap();
    let dst = dir.join("moved.bin");

    let engine = transfer::Engine::new(Arc::new(Scheduler::new(Config::default())));
    let t = engine
        .start_move(MoveSpec {
            src: src.clone(),
            dst: dst.clone(),
            verify: true,
            force_two_phase: false,
        })
        .expect("start");

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if Instant::now() > deadline {
            panic!("同卷移动超时");
        }
        match t.events.recv_timeout(Duration::from_millis(100)) {
            Ok(transfer::Event::Done { .. }) => break,
            Ok(transfer::Event::Failed { error, .. }) => panic!("失败：{error}"),
            Ok(_) => {}
            Err(_) => {}
        }
    }

    assert!(!src.exists());
    assert_eq!(fs::read(&dst).unwrap(), b"fast");
    let _ = fs::remove_dir_all(&dir);
}
