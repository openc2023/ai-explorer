//! 传输引擎（本地 MVP）。
//!
//! 设计目标：
//! - **失败不污染目标**：先写 `<target>.ae-part-<id>`，成功后再 rename；
//! - **失败不丢源**：只读源文件；
//! - 进度、暂停/恢复、取消、冲突策略、重试、SHA-256 校验；
//! - 跑在 `task` 调度器的后台/交互池里，不阻塞调用方；
//! - 远程（SMB/SFTP）后续实现同一 `Spec`/`Event`，这里先打通本地到本地。

use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::time::Duration;

use sha2::{Digest, Sha256};
use task::{
    Cancel, Priority, ProgressSink, ResourceClass, Scheduler, SubmitError, TaskHandle, WaitOutcome,
};

mod source;
use source::SourceFile;

const CHUNK: usize = 256 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Conflict {
    Skip,
    Overwrite,
    Rename,
}

/// 面向 UI/剪贴板/拖拽的四种冲突策略。
///
/// `Ask` 表示必须先让用户选择；它没有对应的自动行为，调用方在提交传输前
/// 应先用 [`ConflictPolicy::concrete`] 判断，为 `None` 时弹窗询问。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictPolicy {
    Ask,
    Overwrite,
    Skip,
    Rename,
}

impl ConflictPolicy {
    pub fn parse(value: &str) -> Self {
        match value {
            "overwrite" => Self::Overwrite,
            "skip" => Self::Skip,
            "ask" => Self::Ask,
            _ => Self::Rename,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ask => "ask",
            Self::Overwrite => "overwrite",
            Self::Skip => "skip",
            Self::Rename => "rename",
        }
    }

    /// 可直接执行的策略；`Ask` 返回 `None`。
    pub fn concrete(self) -> Option<Conflict> {
        match self {
            Self::Ask => None,
            Self::Overwrite => Some(Conflict::Overwrite),
            Self::Skip => Some(Conflict::Skip),
            Self::Rename => Some(Conflict::Rename),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Spec {
    pub src: PathBuf,
    pub dst_dir: PathBuf,
    pub conflict: Conflict,
    pub verify: bool,
    pub max_retries: u32,
    pub priority: Priority,
}

impl Spec {
    pub fn new(src: impl Into<PathBuf>, dst_dir: impl Into<PathBuf>) -> Self {
        Self {
            src: src.into(),
            dst_dir: dst_dir.into(),
            conflict: Conflict::Rename,
            verify: true,
            max_retries: 1,
            priority: Priority::Interactive,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Started { id: u64, total: Option<u64> },
    Progress { id: u64, done: u64, total: Option<u64> },
    Retrying { id: u64, attempt: u32, error: String },
    Done { id: u64, path: PathBuf, skipped: Vec<String> },
    Skipped { id: u64, path: PathBuf },
    Cancelled { id: u64 },
    Failed { id: u64, error: String },
}

/// 暂停/恢复控制。跨线程共享。
#[derive(Clone, Debug, Default)]
pub struct Control {
    state: Arc<(Mutex<bool>, Condvar)>,
}

impl Control {
    pub fn pause(&self) {
        let (lock, cvar) = &*self.state;
        *lock.lock().expect("pause poisoned") = true;
        cvar.notify_all();
    }

    pub fn resume(&self) {
        let (lock, _) = &*self.state;
        *lock.lock().expect("pause poisoned") = false;
        self.state.1.notify_all();
    }

    pub fn is_paused(&self) -> bool {
        *self.state.0.lock().expect("pause poisoned")
    }

    /// 若暂停则等待；返回 false 表示期间被取消。
    fn wait_if_paused(&self, cancel: &Cancel) -> bool {
        loop {
            if cancel.is_cancelled() {
                return false;
            }
            if !self.is_paused() {
                return true;
            }
            let (lock, cvar) = &*self.state;
            let guard = lock.lock().expect("pause poisoned");
            let _ = cvar.wait_timeout(guard, Duration::from_millis(50));
        }
    }
}

pub struct Transfer {
    pub id: u64,
    pub handle: TaskHandle,
    pub events: mpsc::Receiver<Event>,
    pub control: Control,
}

impl Transfer {
    pub fn cancel(&self) {
        self.handle.cancel();
    }

    pub fn wait(self, timeout: Duration) -> WaitOutcome {
        self.handle.wait(timeout)
    }
}

pub struct Engine {
    scheduler: Arc<Scheduler>,
    next_id: AtomicU64,
}

impl Engine {
    pub fn new(scheduler: Arc<Scheduler>) -> Self {
        Self {
            scheduler,
            next_id: AtomicU64::new(1),
        }
    }

    pub fn start(&self, spec: Spec) -> Result<Transfer, SubmitError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        let control = Control::default();
        let job_control = control.clone();

        let handle = self
            .scheduler
            .submit(ResourceClass::Transfer, spec.priority, move |cancel, sink| {
                run_job(id, &spec, cancel, sink, &tx, &job_control)
            })?;

        Ok(Transfer {
            id,
            handle,
            events: rx,
            control,
        })
    }
}

fn run_job(
    id: u64,
    spec: &Spec,
    cancel: &Cancel,
    sink: &ProgressSink,
    tx: &mpsc::Sender<Event>,
    control: &Control,
) -> Result<(), String> {
    let total = fs::metadata(&spec.src).ok().map(|m| m.len());
    let _ = tx.send(Event::Started { id, total });

    let mut attempt = 0u32;
    loop {
        match copy_once(id, spec, cancel, sink, tx, control) {
            Ok(Outcome::Done(path)) => {
                let _ = tx.send(Event::Done { id, path, skipped: Vec::new() });
                return Ok(());
            }
            Ok(Outcome::Skipped(path)) => {
                let _ = tx.send(Event::Skipped { id, path });
                return Ok(());
            }
            Err(CopyError::Cancelled) => {
                let _ = tx.send(Event::Cancelled { id });
                return Err("cancelled".to_string());
            }
            Err(CopyError::Failed(msg)) => {
                attempt += 1;
                if attempt > spec.max_retries {
                    let _ = tx.send(Event::Failed { id, error: msg.clone() });
                    return Err(msg);
                }
                let _ = tx.send(Event::Retrying {
                    id,
                    attempt,
                    error: msg,
                });
                if !control.wait_if_paused(cancel) {
                    let _ = tx.send(Event::Cancelled { id });
                    return Err("cancelled".to_string());
                }
                std::thread::sleep(Duration::from_millis(100 * attempt as u64));
            }
        }
    }
}

enum Outcome {
    Done(PathBuf),
    Skipped(PathBuf),
}

enum CopyError {
    Cancelled,
    Failed(String),
}

fn copy_once(
    id: u64,
    spec: &Spec,
    cancel: &Cancel,
    sink: &ProgressSink,
    tx: &mpsc::Sender<Event>,
    control: &Control,
) -> Result<Outcome, CopyError> {
    if cancel.is_cancelled() {
        return Err(CopyError::Cancelled);
    }

    // 句柄保护：源从打开到校验结束都只允许别人读。打开失败时源与旧目标都不动。
    let mut source = SourceFile::open_read(&spec.src)
        .map_err(|e| CopyError::Failed(format!("打开源文件：{e}")))?;
    let meta = source
        .metadata()
        .map_err(|e| CopyError::Failed(format!("读取源文件：{e}")))?;
    if !meta.is_file() {
        return Err(CopyError::Failed("当前只支持单文件传输".into()));
    }

    let name = spec
        .src
        .file_name()
        .ok_or_else(|| CopyError::Failed("源路径没有文件名".into()))?
        .to_os_string();

    let target = match resolve_target(&spec.dst_dir, &name, spec.conflict)
        .map_err(CopyError::Failed)?
    {
        Some(t) => t,
        None => return Ok(Outcome::Skipped(spec.dst_dir.join(&name))),
    };

    let part = part_path(&target, id);
    let mut done: u64 = 0;

    copy_open_source(
        &mut source,
        meta.len(),
        &part,
        &target,
        spec.verify,
        cancel,
        control,
        |n| {
            done += n;
            sink.report(done, Some(meta.len()));
            let _ = tx.send(Event::Progress {
                id,
                done,
                total: Some(meta.len()),
            });
        },
    )
    .map_err(|e| {
        if e == "cancelled" {
            CopyError::Cancelled
        } else {
            CopyError::Failed(e)
        }
    })?;

    Ok(Outcome::Done(target))
}

fn part_path(target: &Path, id: u64) -> PathBuf {
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "transfer".to_string());
    target.with_file_name(format!("{name}.ae-part-{id}"))
}

/// 按冲突策略计算最终目标路径；`Skip` 且已存在时返回 `None`。
pub fn resolve_target(
    dir: &Path,
    name: &std::ffi::OsStr,
    conflict: Conflict,
) -> Result<Option<PathBuf>, String> {
    let base = dir.join(name);
    if !base.exists() {
        return Ok(Some(base));
    }
    match conflict {
        Conflict::Skip => Ok(None),
        Conflict::Overwrite => Ok(Some(base)),
        Conflict::Rename => {
            let text = name.to_string_lossy().into_owned();
            let (stem, ext) = match text.rfind('.') {
                Some(i) if i > 0 => (&text[..i], &text[i..]),
                _ => (text.as_str(), ""),
            };
            for n in 2..10_000 {
                let candidate = dir.join(format!("{stem} ({n}){ext}"));
                if !candidate.exists() {
                    return Ok(Some(candidate));
                }
            }
            Err("同名文件过多".into())
        }
    }
}

/// SHA-256 流式比对两个文件。
pub fn verify_files(a: &Path, b: &Path) -> Result<(), String> {
    let ha = sha256_file(a)?;
    let hb = sha256_file(b)?;
    if ha == hb {
        Ok(())
    } else {
        Err("源与目标的 SHA-256 不一致".into())
    }
}

pub fn sha256_file(path: &Path) -> Result<[u8; 32], String> {
    let mut file = File::open(path).map_err(|e| format!("{}：{e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; CHUNK];
    loop {
        let n = file.read(&mut buf).map_err(|e| format!("{}：{e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher.finalize().into())
}

// ---------------- 目录树传输 + 断点续传 ----------------

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Debug, Clone)]
pub struct TreeSpec {
    pub src: PathBuf,
    pub dst: PathBuf,
    pub conflict: Conflict,
    pub verify: bool,
    /// 读取/写入 `.ae-resume.json`，续传时校验源文件是否变化。
    pub resume: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Stamp {
    size: u64,
    mtime_ms: i64,
    done: bool,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Journal {
    entries: BTreeMap<String, Stamp>,
}

fn abs(p: &Path) -> PathBuf {
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(p)
    }
}

fn canonical_or_parent(p: &Path) -> PathBuf {
    if let Ok(c) = p.canonicalize() {
        return c;
    }
    let parent = p.parent().unwrap_or(Path::new("."));
    let name = p.file_name().map(|n| n.to_os_string());
    match (parent.canonicalize(), name) {
        (Ok(cp), Some(n)) => cp.join(n),
        _ => abs(p),
    }
}

fn is_reparse(meta: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        return meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0;
    }
    #[cfg(not(windows))]
    {
        let _ = meta;
        false
    }
}

fn mtime_ms(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// 收集普通文件；跳过符号链接与目录联接点，防止循环与意外递归。
fn collect_files(root: &Path) -> Result<(Vec<(PathBuf, u64, i64)>, Vec<String>), String> {
    let mut out = Vec::new();
    let mut skipped = Vec::new();
    let mut stack = vec![(root.to_path_buf(), PathBuf::new(), 0usize)];

    while let Some((dir, rel, depth)) = stack.pop() {
        if depth > 128 {
            return Err("目录层级过深（疑似循环引用）".into());
        }
        let rd = fs::read_dir(&dir).map_err(|e| format!("读取 {}：{e}", dir.display()))?;
        for entry in rd.flatten() {
            let meta = match fs::symlink_metadata(entry.path()) {
                Ok(m) => m,
                Err(_) => continue,
            };
            let child_name = entry.file_name();
            if meta.file_type().is_symlink() || is_reparse(&meta) {
                skipped.push(rel.join(&child_name).to_string_lossy().replace('\\', "/"));
                continue; // 不跟随链接/联接点，但必须上报
            }
            let child_rel = rel.join(entry.file_name());
            if meta.is_dir() {
                stack.push((entry.path(), child_rel, depth + 1));
            } else if meta.is_file() {
                out.push((child_rel, meta.len(), mtime_ms(&meta)));
            }
        }
    }
    Ok((out, skipped))
}

fn load_journal(path: &Path) -> Journal {
    fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn save_journal(path: &Path, journal: &Journal) -> Result<(), String> {
    let tmp = path.with_extension("json.tmp");
    let text = serde_json::to_string_pretty(journal).map_err(|e| e.to_string())?;
    fs::write(&tmp, text).map_err(|e| format!("写续传记录：{e}"))?;
    fs::rename(&tmp, path).map_err(|e| format!("提交续传记录：{e}"))
}

fn simple_part_path(target: &Path) -> PathBuf {
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "transfer".to_string());
    target.with_file_name(format!("{name}.ae-part"))
}

/// 从已打开的受保护源句柄写临时文件，校验通过后再原子替换目标。
///
/// 关键顺序：**先校验临时文件、后 rename**。因此覆盖已有目标时，任何失败
/// （读错、写错、落盘错、校验不一致、取消）都不会碰旧目标。
///
/// `verify = true` 时返回复制期间从源句柄算出的 SHA-256（移动日志用它记录
/// 源指纹，避免复制完成后按路径重开、读到另一个文件）。
/// 临时文件写入器。生产路径是 `File`；单元测试可注入中途失败的实现来模拟磁盘满。
trait PartWriter: Write {
    fn sync_all(&mut self) -> io::Result<()>;
}

impl PartWriter for File {
    fn sync_all(&mut self) -> io::Result<()> {
        File::sync_all(self)
    }
}

fn copy_open_source(
    source: &mut SourceFile,
    expected_len: u64,
    part: &Path,
    target: &Path,
    verify: bool,
    cancel: &Cancel,
    control: &Control,
    on_bytes: impl FnMut(u64),
) -> Result<Option<[u8; 32]>, String> {
    let writer = File::create(part).map_err(|e| format!("创建临时文件：{e}"))?;
    copy_open_source_with(
        source,
        expected_len,
        part,
        target,
        verify,
        cancel,
        control,
        Box::new(writer),
        on_bytes,
    )
}

thread_local! {
    /// 纯复制目录树时为 true：跳过每个文件的 `sync_all`（FlushFileBuffers 每次 2–5 ms，
    /// 小文件复制会被它拖到每秒两百个）。与资源管理器一致，交给系统缓存回写。
    /// 移动不受影响——源文件要在数据确认落盘后才能删除，必须逐个刷盘。
    static SKIP_SYNC: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

struct SkipSyncGuard;
impl SkipSyncGuard {
    fn new() -> Self {
        SKIP_SYNC.with(|c| c.set(true));
        Self
    }
}
impl Drop for SkipSyncGuard {
    fn drop(&mut self) {
        SKIP_SYNC.with(|c| c.set(false));
    }
}

fn copy_open_source_with(
    source: &mut SourceFile,
    expected_len: u64,
    part: &Path,
    target: &Path,
    verify: bool,
    cancel: &Cancel,
    control: &Control,
    mut writer: Box<dyn PartWriter>,
    mut on_bytes: impl FnMut(u64),
) -> Result<Option<[u8; 32]>, String> {
    source
        .rewind()
        .map_err(|e| format!("定位源文件：{e}"))?;

    let mut buf = vec![0u8; CHUNK];
    let mut hasher = Sha256::new();
    let mut done: u64 = 0;

    loop {
        if !control.wait_if_paused(cancel) || cancel.is_cancelled() {
            drop(writer);
            let _ = fs::remove_file(part);
            return Err("cancelled".into());
        }

        let n = match source.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) => {
                drop(writer);
                let _ = fs::remove_file(part);
                return Err(format!("读取失败：{e}"));
            }
        };

        if let Err(e) = writer.write_all(&buf[..n]) {
            drop(writer);
            let _ = fs::remove_file(part);
            return Err(format!("写入失败：{e}"));
        }

        if verify {
            hasher.update(&buf[..n]);
        }
        done += n as u64;
        on_bytes(n as u64);
    }

    if !SKIP_SYNC.with(|c| c.get()) {
        if let Err(e) = writer.sync_all() {
            drop(writer);
            let _ = fs::remove_file(part);
            return Err(format!("落盘失败：{e}"));
        }
    }
    drop(writer);

    if cancel.is_cancelled() {
        let _ = fs::remove_file(part);
        return Err("cancelled".into());
    }

    if done != expected_len {
        let _ = fs::remove_file(part);
        return Err(format!(
            "源文件大小在复制过程中变化：期望 {expected_len} 字节，实际 {done} 字节"
        ));
    }

    let src_hash = if verify {
        let expected: [u8; 32] = hasher.finalize().into();
        let actual = match sha256_file(part) {
            Ok(h) => h,
            Err(e) => {
                let _ = fs::remove_file(part);
                return Err(format!("校验临时文件失败：{e}"));
            }
        };
        if actual != expected {
            let _ = fs::remove_file(part);
            return Err("完整性校验失败：临时文件与源内容不一致".into());
        }
        Some(expected)
    } else {
        None
    };

    // 旧目标在这里才被替换；rename 失败时临时文件删除、旧目标原样保留。
    if let Err(e) = fs::rename(part, target) {
        let _ = fs::remove_file(part);
        return Err(format!("提交目标文件：{e}"));
    }
    Ok(src_hash)
}

fn copy_file_to(
    src: &Path,
    target: &Path,
    verify: bool,
    cancel: &Cancel,
    control: &Control,
    on_bytes: impl FnMut(u64),
) -> Result<Option<[u8; 32]>, String> {
    let mut source = SourceFile::open_read(src).map_err(|e| format!("打开源文件：{e}"))?;
    let meta = source
        .metadata()
        .map_err(|e| format!("读取源文件：{e}"))?;
    if !meta.is_file() {
        return Err(format!("源不是普通文件：{}", src.display()));
    }
    let part = simple_part_path(target);
    copy_open_source(
        &mut source,
        meta.len(),
        &part,
        target,
        verify,
        cancel,
        control,
        on_bytes,
    )
}

/// 目录树复制：跳过链接/联接点，拒绝目标位于源内部，支持可校验的续传。
pub fn copy_tree(
    spec: &TreeSpec,
    cancel: &Cancel,
    control: &Control,
    mut progress: impl FnMut(u64, Option<u64>),
) -> Result<(), String> {
    let src = canonical_or_parent(&spec.src);
    let dst = canonical_or_parent(&spec.dst);
    if !src.is_dir() {
        return Err("源必须是目录".into());
    }
    if dst.starts_with(&src) {
        return Err("目标目录不能位于源目录内部".into());
    }

    let (files, _skipped) = collect_files(&src)?;
    let total: u64 = files.iter().map(|(_, size, _)| *size).sum();
    let journal_path = dst.join(".ae-resume.json");
    let mut journal = if spec.resume {
        load_journal(&journal_path)
    } else {
        Journal::default()
    };

    fs::create_dir_all(&dst).map_err(|e| format!("创建目标目录：{e}"))?;

    let _no_sync = SkipSyncGuard::new();
    let mut made_dirs: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
    let mut done: u64 = 0;
    for (rel, size, mtime) in files {
        let rel_key = rel.to_string_lossy().replace('\\', "/");
        let target = dst.join(&rel);
        if let Some(parent) = target.parent() {
            // 同一子目录只建一次，省掉每个文件一次的逐级 stat。
            if made_dirs.insert(parent.to_path_buf()) {
                fs::create_dir_all(parent).map_err(|e| format!("创建子目录：{e}"))?;
            }
        }

        if spec.resume {
            if let Some(stamp) = journal.entries.get(&rel_key) {
                if stamp.done && stamp.size == size && stamp.mtime_ms == mtime && target.exists() {
                    done += size;
                    progress(done, Some(total));
                    continue;
                }
            }
        }

        // 目标已存在（且不在续传命中里）时按冲突策略处理。
        let target = if target.exists() {
            match spec.conflict {
                Conflict::Skip => {
                    done += size;
                    progress(done, Some(total));
                    continue;
                }
                Conflict::Rename => resolve_target(target.parent().unwrap_or(&dst), target.file_name().unwrap(), Conflict::Rename)
                    .map_err(|e| e.to_string())?
                    .ok_or_else(|| "无法生成冲突名".to_string())?,
                Conflict::Overwrite => target,
            }
        } else {
            target
        };

        let _ = copy_file_to(&src.join(&rel), &target, spec.verify, cancel, control, |n| {
            progress(done + n, Some(total));
        })?;

        done += size;
        progress(done, Some(total));

        journal.entries.insert(
            rel_key,
            Stamp {
                size,
                mtime_ms: mtime,
                done: true,
            },
        );
        if spec.resume {
            let _ = save_journal(&journal_path, &journal);
        }
    }

    if spec.resume {
        let _ = fs::remove_file(&journal_path);
    }
    Ok(())
}

impl Engine {
    /// 目录树传输：复用同一套事件/暂停/取消语义。
    pub fn start_tree(&self, spec: TreeSpec) -> Result<Transfer, SubmitError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        let control = Control::default();
        let job_control = control.clone();
        let spec_copy = spec.clone();

        let handle = self.scheduler.submit(ResourceClass::Transfer, Priority::Background, move |cancel, _sink| {
            let _ = tx.send(Event::Started { id, total: None });
            let events = tx.clone();
            let result = copy_tree(&spec_copy, cancel, &job_control, |done, total| {
                let _ = events.send(Event::Progress { id, done, total });
            });
            match result {
                Ok(_skipped) => {
                    let _ = tx.send(Event::Done { id, path: spec_copy.dst.clone(), skipped: Vec::new() });
                    Ok(())
                }
                Err(e) if e == "cancelled" => {
                    let _ = tx.send(Event::Cancelled { id });
                    Err(e)
                }
                Err(e) => {
                    let _ = tx.send(Event::Failed { id, error: e.clone() });
                    Err(e)
                }
            }
        })?;

        Ok(Transfer { id, handle, events: rx, control })
    }
}

// ---------------- 目录移动：两阶段（复制校验 → 删源） ----------------

#[derive(Debug, Clone)]
pub struct MoveSpec {
    pub src: PathBuf,
    pub dst: PathBuf,
    pub verify: bool,
    /// 强制走两阶段（测试用；同卷默认 rename 快路径）。
    pub force_two_phase: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MoveEntry {
    pub rel: String,
    pub size: u64,
    pub mtime_ms: i64,
    /// 复制时源文件的 SHA-256（十六进制）。删源前必须复核。
    pub src_sha: Option<String>,
    pub copied: bool,
    pub verified: bool,
    pub deleted: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MoveJournal {
    pub task_id: String,
    pub src_root: String,
    pub dst_root: String,
    pub verify: bool,
    /// copy | delete
    pub phase: String,
    pub skipped: Vec<String>,
    pub entries: Vec<MoveEntry>,
}

fn journal_path(dst: &Path, task_id: &str) -> PathBuf {
    dst.join(format!(".ae-move-{task_id}.json"))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn save_move_journal(path: &Path, journal: &MoveJournal) -> Result<(), String> {
    let tmp = path.with_extension("json.tmp");
    let text = serde_json::to_string_pretty(journal).map_err(|e| e.to_string())?;
    fs::write(&tmp, text).map_err(|e| format!("写移动记录：{e}"))?;
    fs::rename(&tmp, path).map_err(|e| format!("提交移动记录：{e}"))
}

fn load_move_journal(path: &Path) -> Result<MoveJournal, String> {
    let text = fs::read_to_string(path).map_err(|e| format!("读取移动记录：{e}"))?;
    serde_json::from_str(&text).map_err(|e| format!("解析移动记录：{e}"))
}

/// 第一阶段：复制 + 校验，写持久化记录。失败时源目录完整保留。
pub fn move_copy_phase(
    spec: &MoveSpec,
    cancel: &Cancel,
    control: &Control,
    mut progress: impl FnMut(u64, Option<u64>),
) -> Result<PathBuf, String> {
    let src = canonical_or_parent(&spec.src);
    let dst = canonical_or_parent(&spec.dst);
    if !src.is_dir() {
        return Err("源必须是目录".into());
    }
    if dst.starts_with(&src) {
        return Err("目标目录不能位于源目录内部".into());
    }

    let (files, skipped) = collect_files(&src)?;
    let total: u64 = files.iter().map(|(_, size, _)| *size).sum();
    fs::create_dir_all(&dst).map_err(|e| format!("创建目标目录：{e}"))?;

    let task_id = format!(
        "{}-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0),
        std::process::id()
    );
    let jpath = journal_path(&dst, &task_id);
    // 允许从已有记录继续复制（崩溃恢复）。
    let mut journal = load_move_journal(&jpath).unwrap_or(MoveJournal {
        task_id,
        skipped,
        src_root: src.to_string_lossy().into_owned(),
        dst_root: dst.to_string_lossy().into_owned(),
        verify: spec.verify,
        phase: "copy".into(),
        entries: Vec::new(),
    });

    let mut done: u64 = 0;
    for (rel, size, mtime) in files {
        let rel_key = rel.to_string_lossy().replace('\\', "/");
        let target = dst.join(&rel);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("创建子目录：{e}"))?;
        }

        if let Some(existing) = journal.entries.iter().find(|e| e.rel == rel_key) {
            let same = target.exists()
                && fs::metadata(&target).map(|m| m.len() == size).unwrap_or(false);
            if existing.copied && existing.verified && same {
                done += size;
                progress(done, Some(total));
                continue;
            }
        }
        // 不预删已有目标：copy_file_to 先写临时文件、校验通过后才原子替换，
        // 这样复制失败时旧目标和源都保持原样。

        let src_hash = copy_file_to(&src.join(&rel), &target, true, cancel, control, |n| {
            progress(done + n, Some(total));
        })?
        .ok_or_else(|| format!("移动复制未返回源指纹：{}", target.display()))?;

        let meta = fs::metadata(&target).map_err(|e| format!("读取目标：{e}"))?;
        if meta.len() != size {
            return Err(format!("目标大小不一致：{}", target.display()));
        }

        done += size;
        progress(done, Some(total));

        journal.entries.retain(|e| e.rel != rel_key);
        journal.entries.push(MoveEntry {
            rel: rel_key,
            size,
            mtime_ms: mtime,
            src_sha: Some(hex(&src_hash)),
            copied: true,
            verified: true,
            deleted: false,
        });
        save_move_journal(&jpath, &journal)?;
    }

    journal.phase = "delete".into();
    save_move_journal(&jpath, &journal)?;
    Ok(jpath)
}

/// 第二阶段：逐个再校验目标，然后删源；任何一项失败立即停止，源保留。
pub fn finish_move(
    journal_path: &Path,
    cancel: &Cancel,
    progress: impl FnMut(u64, Option<u64>),
) -> Result<Vec<String>, String> {
    let mut journal = load_move_journal(journal_path)?;
    let src_root = PathBuf::from(&journal.src_root);
    let dst_root = PathBuf::from(&journal.dst_root);

    let total: u64 = journal.entries.iter().map(|e| e.size).sum();
    let mut done: u64 = 0;
    let mut progress = progress;

    for i in 0..journal.entries.len() {
        if journal.entries[i].deleted {
            done += journal.entries[i].size;
            progress(done, Some(total));
            continue;
        }
        if cancel.is_cancelled() {
            return Err("cancelled".into());
        }

        let target = dst_root.join(journal.entries[i].rel.replace('/', "\\"));
        let meta = match fs::metadata(&target) {
            Ok(m) => m,
            Err(_) => return Err(format!("目标缺失，停止删除源：{}", target.display())),
        };
        if meta.len() != journal.entries[i].size {
            return Err(format!("目标大小变化，停止删除源：{}", target.display()));
        }

        let src_path = src_root.join(journal.entries[i].rel.replace('/', "\\"));

        // 用受保护句柄校验并删除同一个文件：从打开到删除之间别人不能写/删它。
        let mut source = match SourceFile::open_for_move(&src_path) {
            Ok(s) => Some(s),
            // 崩溃前删除挂起已生效、但日志还没来得及记 deleted：只要目标仍匹配，按已完成处理。
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(format!("源文件不可读，停止删除：{e}")),
        };

        if let Some(src) = source.as_mut() {
            // 复核源文件身份：大小、mtime、内容指纹都必须与复制时一致。
            let src_meta = src
                .metadata()
                .map_err(|e| format!("读取源文件失败，停止删除：{e}"))?;
            if src_meta.len() != journal.entries[i].size
                || mtime_ms(&src_meta) != journal.entries[i].mtime_ms
            {
                return Err(format!(
                    "源文件在复制后发生变化，停止删除：{}",
                    src_path.display()
                ));
            }
            if let Some(expected) = &journal.entries[i].src_sha {
                let actual = hex(
                    &src
                        .sha256()
                        .map_err(|e| format!("计算源文件指纹失败，停止删除：{e}"))?,
                );
                if &actual != expected {
                    return Err(format!(
                        "源或目标内容指纹不一致，停止删除：{}",
                        src_path.display()
                    ));
                }
            }
        }

        if let Some(expected) = &journal.entries[i].src_sha {
            let target_hash = hex(&sha256_file(&target)?);
            if &target_hash != expected {
                return Err(format!(
                    "源或目标内容指纹不一致，停止删除：{}",
                    src_path.display()
                ));
            }
        }

        if let Some(src) = source {
            src.delete()
                .map_err(|e| format!("删除源文件失败，已停止：{e}"))?;
        }
        journal.entries[i].deleted = true;
        save_move_journal(journal_path, &journal)?;
        done += journal.entries[i].size;
        progress(done, Some(total));
    }

    // 源目录按深度倒序清理空目录，最后删除根。
    let skipped = journal.skipped.clone();
    remove_empty_dirs(&src_root);
    let _ = fs::remove_dir(&src_root);
    let _ = fs::remove_file(journal_path);
    Ok(skipped)
}

fn remove_empty_dirs(root: &Path) {
    fn walk(dir: &Path, depth: usize) {
        if depth > 128 {
            return;
        }
        if let Ok(rd) = fs::read_dir(dir) {
            for entry in rd.flatten() {
                if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                    walk(&entry.path(), depth + 1);
                }
            }
        }
        let _ = fs::remove_dir(dir);
    }
    walk(root, 0);
}

/// 两阶段移动：同卷且目标不存在时走 rename 快路径，否则复制校验后删源。
pub fn move_tree(
    spec: &MoveSpec,
    cancel: &Cancel,
    control: &Control,
    progress: impl FnMut(u64, Option<u64>),
) -> Result<PathBuf, String> {
    let src = canonical_or_parent(&spec.src);
    let dst = canonical_or_parent(&spec.dst);

    if !spec.force_two_phase && !dst.exists() {
        if let Some(parent) = dst.parent() {
            fs::create_dir_all(parent).ok();
        }
        match fs::rename(&src, &dst) {
            Ok(()) => return Ok(dst),
            Err(e) if e.raw_os_error() == Some(17) => {}
            Err(_) => {}
        }
    }

    let journal = move_copy_phase(spec, cancel, control, progress)?;
    let _ = finish_move(&journal, cancel, |_, _| {})?;
    Ok(dst)
}

/// 崩溃恢复入口：读记录，复制未完成的项，再执行删除阶段。
pub fn resume_move(
    journal_path: &Path,
    cancel: &Cancel,
    control: &Control,
) -> Result<(), String> {
    let mut journal = load_move_journal(journal_path)?;
    let src_root = PathBuf::from(&journal.src_root);
    let dst_root = PathBuf::from(&journal.dst_root);

    // 复制阶段未完成：在原日志上继续，绝不生成新 task_id。
    //
    // 日志是「每复制完一个文件追加一条」，强杀时只记录已完成的项。因此不能只遍历
    // 日志，必须重新扫描源目录：日志里的项用于跳过已完成文件，扫描结果补上
    // 崩溃前还没轮到复制的文件。复制阶段尚未开始删源，源目录仍然是完整的。
    if journal.phase == "copy" {
        if !src_root.is_dir() {
            return Err(format!(
                "复制阶段日志存在但源目录不可用，无法恢复：{}",
                src_root.display()
            ));
        }

        let (files, skipped) = collect_files(&src_root)?;
        for s in skipped {
            if !journal.skipped.contains(&s) {
                journal.skipped.push(s);
            }
        }

        for (rel, size, mtime) in files {
            if cancel.is_cancelled() {
                return Err("cancelled".into());
            }
            let rel_key = rel.to_string_lossy().replace('\\', "/");
            let src = src_root.join(&rel);
            let target = dst_root.join(&rel);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).map_err(|e| format!("创建子目录：{e}"))?;
            }

            let already_done = journal
                .entries
                .iter()
                .find(|e| e.rel == rel_key)
                .map(|e| {
                    e.copied
                        && e.verified
                        && e.size == size
                        && target.exists()
                        && fs::metadata(&target)
                            .map(|m| m.len() == size)
                            .unwrap_or(false)
                })
                .unwrap_or(false);
            if already_done {
                continue;
            }

            let hash = copy_file_to(&src, &target, true, cancel, control, |_| {})?
                .ok_or_else(|| format!("恢复复制未返回源指纹：{}", target.display()))?;
            let meta = fs::metadata(&target).map_err(|e| format!("读取目标：{e}"))?;
            if meta.len() != size {
                return Err(format!("目标大小不一致：{}", target.display()));
            }

            journal.entries.retain(|e| e.rel != rel_key);
            journal.entries.push(MoveEntry {
                rel: rel_key,
                size,
                mtime_ms: mtime,
                src_sha: Some(hex(&hash)),
                copied: true,
                verified: true,
                deleted: false,
            });
            save_move_journal(journal_path, &journal)?;
        }

        journal.phase = "delete".into();
        save_move_journal(journal_path, &journal)?;
    }

    let _ = finish_move(journal_path, cancel, |_, _| {})?;
    Ok(())
}

impl Engine {
    /// 目录移动：两阶段（复制校验 → 删源），事件/暂停/取消与其他传输一致。
    pub fn start_move(&self, spec: MoveSpec) -> Result<Transfer, SubmitError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        let control = Control::default();
        let job_control = control.clone();
        let spec_copy = spec.clone();

        let handle = self.scheduler.submit(ResourceClass::Transfer, Priority::Background, move |cancel, _sink| {
            let _ = tx.send(Event::Started { id, total: None });
            let events = tx.clone();
            let result = (|| {
                if spec_copy.src.is_file() {
                    // 同卷且目标不存在：直接用 rename，零拷贝、零哈希。
                    if !spec_copy.force_two_phase && !spec_copy.dst.exists() {
                        if fs::rename(&spec_copy.src, &spec_copy.dst).is_ok() {
                            return Ok::<Vec<String>, String>(Vec::new());
                        }
                    }
                    let total = fs::metadata(&spec_copy.src).ok().map(|m| m.len());
                    move_file_once(&spec_copy.src, &spec_copy.dst, cancel, &job_control, |done| {
                        let _ = events.send(Event::Progress { id, done, total });
                    })?;
                    Ok::<Vec<String>, String>(Vec::new())
                } else {
                    let journal = move_copy_phase(&spec_copy, cancel, &job_control, |done, total| {
                        let _ = events.send(Event::Progress { id, done, total });
                    })?;
                    let skipped = finish_move(&journal, cancel, |_, _| {})?;
                    Ok::<Vec<String>, String>(skipped)
                }
            })();

            match result {
                Ok(_skipped) => {
                    let _ = tx.send(Event::Done { id, path: spec_copy.dst.clone(), skipped: Vec::new() });
                    Ok(())
                }
                Err(e) if e == "cancelled" => {
                    let _ = tx.send(Event::Cancelled { id });
                    Err(e)
                }
                Err(e) => {
                    let _ = tx.send(Event::Failed { id, error: e.clone() });
                    Err(e)
                }
            }
        })?;

        Ok(Transfer { id, handle, events: rx, control })
    }
}


fn move_file_once(
    src: &Path,
    dst: &Path,
    cancel: &Cancel,
    control: &Control,
    on_bytes: impl FnMut(u64),
) -> Result<(), String> {
    if dst.exists() {
        return Err("目标已存在".into());
    }
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("创建目标目录：{e}"))?;
    }

    // 从打开到删除都持有同一个受保护句柄：复制、校验、删源针对的是同一份文件，
    // 期间其他程序不能写入或替换它。任何一步失败都保留源（目标若已存在也未被预删）。
    let mut source = SourceFile::open_for_move(src).map_err(|e| format!("打开源文件：{e}"))?;
    let meta = source
        .metadata()
        .map_err(|e| format!("读取源文件：{e}"))?;
    if !meta.is_file() {
        return Err(format!("源不是普通文件：{}", src.display()));
    }
    let part = simple_part_path(dst);
    // 移动一律强校验：目标内容与源句柄算出的 SHA-256 一致后才删源。
    copy_open_source(
        &mut source,
        meta.len(),
        &part,
        dst,
        true,
        cancel,
        control,
        on_bytes,
    )?;

    source
        .delete()
        .map_err(|e| format!("删除源文件失败：{e}"))?;
    Ok(())
}

#[cfg(test)]
mod policy_tests {
    use super::*;

    #[test]
    fn ask_requires_a_decision_and_others_are_concrete() {
        assert_eq!(ConflictPolicy::Ask.concrete(), None);
        assert_eq!(
            ConflictPolicy::Overwrite.concrete(),
            Some(Conflict::Overwrite)
        );
        assert_eq!(ConflictPolicy::Skip.concrete(), Some(Conflict::Skip));
        assert_eq!(ConflictPolicy::Rename.concrete(), Some(Conflict::Rename));
    }

    #[test]
    fn policy_strings_roundtrip_and_default_to_rename() {
        for policy in [
            ConflictPolicy::Ask,
            ConflictPolicy::Overwrite,
            ConflictPolicy::Skip,
            ConflictPolicy::Rename,
        ] {
            assert_eq!(ConflictPolicy::parse(policy.as_str()), policy);
        }
        assert_eq!(ConflictPolicy::parse("unknown"), ConflictPolicy::Rename);
    }
}

#[cfg(test)]
mod fault_tests {
    use super::*;
    use std::time::UNIX_EPOCH;

    fn scratch(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "ae-transfer-{tag}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 中途失败/落盘失败的临时文件写入器，用来注入磁盘故障。
    struct FailingWriter {
        file: File,
        written: u64,
        fail_after: u64,
        fail_sync: bool,
    }

    impl Write for FailingWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            if self.written + buf.len() as u64 > self.fail_after {
                return Err(io::Error::new(io::ErrorKind::Other, "磁盘已满（注入）"));
            }
            let n = self.file.write(buf)?;
            self.written += n as u64;
            Ok(n)
        }

        fn flush(&mut self) -> io::Result<()> {
            self.file.flush()
        }
    }

    impl PartWriter for FailingWriter {
        fn sync_all(&mut self) -> io::Result<()> {
            if self.fail_sync {
                Err(io::Error::new(io::ErrorKind::Other, "落盘失败（注入）"))
            } else {
                Ok(())
            }
        }
    }

    #[test]
    fn injected_disk_full_keeps_source_and_old_target() {
        let dir = scratch("diskfull");
        let src = dir.join("src.bin");
        let payload = vec![3u8; 1024 * 1024];
        fs::write(&src, &payload).unwrap();
        let target = dir.join("out.bin");
        fs::write(&target, b"old-target").unwrap();

        let part = simple_part_path(&target);
        let mut source = SourceFile::open_read(&src).unwrap();
        let part_file = File::create(&part).unwrap();
        let writer = FailingWriter {
            file: part_file,
            written: 0,
            fail_after: 400 * 1024,
            fail_sync: false,
        };

        let err = copy_open_source_with(
            &mut source,
            payload.len() as u64,
            &part,
            &target,
            true,
            &Cancel::new(),
            &Control::default(),
            Box::new(writer),
            |_| {},
        )
        .unwrap_err();

        assert!(err.contains("写入失败"), "实际错误：{err}");
        assert_eq!(
            fs::read(&target).unwrap(),
            b"old-target",
            "写盘失败不得替换旧目标"
        );
        assert_eq!(fs::read(&src).unwrap(), payload, "源必须完整保留");
        assert!(!part.exists(), "失败后临时文件应清理");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn injected_sync_failure_keeps_old_target() {
        let dir = scratch("syncfail");
        let src = dir.join("src.bin");
        fs::write(&src, vec![4u8; 256 * 1024]).unwrap();
        let target = dir.join("out.bin");
        fs::write(&target, b"old-target").unwrap();

        let part = simple_part_path(&target);
        let mut source = SourceFile::open_read(&src).unwrap();
        let part_file = File::create(&part).unwrap();
        let writer = FailingWriter {
            file: part_file,
            written: 0,
            fail_after: u64::MAX,
            fail_sync: true,
        };

        let err = copy_open_source_with(
            &mut source,
            256 * 1024,
            &part,
            &target,
            true,
            &Cancel::new(),
            &Control::default(),
            Box::new(writer),
            |_| {},
        )
        .unwrap_err();

        assert!(err.contains("落盘失败"), "实际错误：{err}");
        assert_eq!(fs::read(&target).unwrap(), b"old-target");
        assert!(!part.exists(), "落盘失败后临时文件应清理");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn part_create_failure_keeps_old_target() {
        let dir = scratch("partfail");
        let src = dir.join("src.bin");
        let payload = vec![6u8; 128 * 1024];
        fs::write(&src, &payload).unwrap();
        let target = dir.join("out.bin");
        fs::write(&target, b"old-target").unwrap();

        // 用同名目录占住临时文件路径，模拟"磁盘/目录不可写"导致 File::create 失败。
        let part = simple_part_path(&target);
        fs::create_dir(&part).unwrap();

        let mut source = SourceFile::open_read(&src).unwrap();
        let err = copy_open_source(
            &mut source,
            payload.len() as u64,
            &part,
            &target,
            true,
            &Cancel::new(),
            &Control::default(),
            |_| {},
        )
        .unwrap_err();

        assert!(err.contains("创建临时文件"), "实际错误：{err}");
        assert_eq!(fs::read(&target).unwrap(), b"old-target");
        assert_eq!(fs::read(&src).unwrap(), payload);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pause_blocks_commit_until_resume() {
        let dir = scratch("pause");
        let src = dir.join("big.bin");
        let payload = vec![5u8; 2 * 1024 * 1024];
        fs::write(&src, &payload).unwrap();
        let target = dir.join("out.bin");

        let control = Control::default();
        control.pause();
        let cancel = Cancel::new();
        let control2 = control.clone();
        let cancel2 = cancel.clone();
        let src2 = src.clone();
        let target2 = target.clone();

        let worker = std::thread::spawn(move || {
            copy_file_to(&src2, &target2, true, &cancel2, &control2, |_| {})
        });

        std::thread::sleep(Duration::from_millis(150));
        assert!(!target.exists(), "暂停期间不得提交目标");
        assert!(!worker.is_finished(), "暂停期间复制线程不应结束");

        control.resume();
        let hash = worker.join().expect("worker panic").expect("恢复后应完成");
        assert!(hash.is_some(), "校验模式应返回源指纹");
        assert_eq!(fs::read(&target).unwrap(), payload, "恢复后内容应完整");
        let _ = fs::remove_dir_all(&dir);
    }
}
