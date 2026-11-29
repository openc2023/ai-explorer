//! 传输引擎（本地 MVP）。
//!
//! 设计目标：
//! - **失败不污染目标**：先写 `<target>.ae-part-<id>`，成功后再 rename；
//! - **失败不丢源**：只读源文件；
//! - 进度、暂停/恢复、取消、冲突策略、重试、SHA-256 校验；
//! - 跑在 `task` 调度器的后台/交互池里，不阻塞调用方；
//! - 远程（SMB/SFTP）后续实现同一 `Spec`/`Event`，这里先打通本地到本地。

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::time::Duration;

use sha2::{Digest, Sha256};
use task::{
    Cancel, Priority, ProgressSink, ResourceClass, Scheduler, SubmitError, TaskHandle, WaitOutcome,
};

const CHUNK: usize = 256 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Conflict {
    Skip,
    Overwrite,
    Rename,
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
    Done { id: u64, path: PathBuf },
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
                let _ = tx.send(Event::Done { id, path });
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

    let meta = fs::metadata(&spec.src).map_err(|e| CopyError::Failed(format!("读取源文件：{e}")))?;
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

    let mut reader =
        File::open(&spec.src).map_err(|e| CopyError::Failed(format!("打开源文件：{e}")))?;
    let mut writer =
        File::create(&part).map_err(|e| CopyError::Failed(format!("创建临时文件：{e}")))?;

    let mut buf = vec![0u8; CHUNK];
    let mut done: u64 = 0;

    loop {
        if !control.wait_if_paused(cancel) {
            drop(writer);
            let _ = fs::remove_file(&part);
            return Err(CopyError::Cancelled);
        }
        if cancel.is_cancelled() {
            drop(writer);
            let _ = fs::remove_file(&part);
            return Err(CopyError::Cancelled);
        }

        let n = match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) => {
                drop(writer);
                let _ = fs::remove_file(&part);
                return Err(CopyError::Failed(format!("读取失败：{e}")));
            }
        };

        if let Err(e) = writer.write_all(&buf[..n]) {
            drop(writer);
            let _ = fs::remove_file(&part);
            return Err(CopyError::Failed(format!("写入失败：{e}")));
        }

        done += n as u64;
        sink.report(done, Some(meta.len()));
        let _ = tx.send(Event::Progress {
            id,
            done,
            total: Some(meta.len()),
        });
    }

    if let Err(e) = writer.sync_all() {
        drop(writer);
        let _ = fs::remove_file(&part);
        return Err(CopyError::Failed(format!("落盘失败：{e}")));
    }
    drop(writer);

    if cancel.is_cancelled() {
        let _ = fs::remove_file(&part);
        return Err(CopyError::Cancelled);
    }

    if spec.conflict == Conflict::Overwrite && target.exists() {
        // 显式失败：不能把"删不掉旧目标"吞掉，否则 rename 可能覆盖或行为不确定。
        fs::remove_file(&target).map_err(|e| {
            let _ = fs::remove_file(&part);
            CopyError::Failed(format!("覆盖前删除旧目标失败：{e}"))
        })?;
    }

    if let Err(e) = fs::rename(&part, &target) {
        let _ = fs::remove_file(&part);
        return Err(CopyError::Failed(format!("提交目标文件：{e}")));
    }

    if spec.verify {
        if let Err(e) = verify_files(&spec.src, &target) {
            let _ = fs::remove_file(&target);
            return Err(CopyError::Failed(format!("完整性校验失败：{e}")));
        }
    }

    Ok(Outcome::Done(target))
}

fn part_path(target: &Path, id: u64) -> PathBuf {
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "transfer".to_string());
    target.with_file_name(format!("{name}.ae-part-{id}"))
}

fn resolve_target(dir: &Path, name: &std::ffi::OsStr, conflict: Conflict) -> Result<Option<PathBuf>, String> {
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
