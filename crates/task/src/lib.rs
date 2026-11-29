//! 统一任务调度。
//!
//! 解决三件事：
//! 1. **并发上限**：交互任务与后台任务各有独立工作线程，互不挤占；
//! 2. **优先级**：交互任务优先出队，后台任务填满剩余槽位；
//! 3. **诚实的取消语义**：排队中的任务可以真正取消；**已经开始执行**的阻塞 IO 无法被
//!    Rust 线程强行终止，所以这里不假装能杀它——超时后把任务标记为"遗弃"，
//!    计入 `abandoned`，并在遗弃数超过上限时**拒绝新任务**（快速失败），
//!    而不是让线程数无限膨胀。
//!
//! 这一层只认识闭包与通道，不认识文件系统，方便被 vfs / ops / transfer 共同复用。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Priority {
    /// 用户正在等结果：列目录、预览、粘贴。
    Interactive,
    /// 可以慢：索引、缩略图预取、校验。
    Background,
}

#[derive(Debug, Clone, Copy)]
pub struct Config {
    /// 交互任务的工作线程数（默认 4）。
    pub interactive_workers: usize,
    /// 后台任务的工作线程数（默认 2）。
    pub background_workers: usize,
    /// 允许同时"遗弃"多少条超时仍在跑的线程，超过则拒绝新任务（默认 8）。
    pub max_abandoned: usize,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            interactive_workers: 4,
            background_workers: 2,
            max_abandoned: 8,
        }
    }
}

/// 取消标记。clone 共享。
#[derive(Debug, Default, Clone)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Progress {
    pub done: u64,
    pub total: Option<u64>,
}

/// 任务内上报进度。发送失败（调用方已放弃）时静默忽略。
#[derive(Clone)]
pub struct ProgressSink(Sender<Progress>);

impl ProgressSink {
    pub fn report(&self, done: u64, total: Option<u64>) {
        let _ = self.0.send(Progress { done, total });
    }
}

pub type JobResult = Result<(), String>;
type Job = Box<dyn FnOnce(&Cancel, &ProgressSink) -> JobResult + Send + 'static>;

struct Task {
    job: Job,
    cancel: Cancel,
    shared: Arc<TaskShared>,
    tx: Sender<JobResult>,
    progress: Sender<Progress>,
}

#[derive(Debug, Default)]
struct TaskShared {
    running: AtomicBool,
    timed_out: AtomicBool,
}

#[derive(Default)]
struct Queues {
    interactive: VecDeque<Task>,
    background: VecDeque<Task>,
}

struct Inner {
    queues: Mutex<Queues>,
    cvar: Condvar,
    running: AtomicUsize,
    abandoned: AtomicUsize,
    max_abandoned: usize,
    next_id: AtomicU64,
    closed: AtomicBool,
}

pub struct Scheduler {
    inner: Arc<Inner>,
}

#[derive(Debug)]
pub enum WaitOutcome {
    /// 任务完成（成功或业务失败）。
    Done(JobResult),
    /// 排队阶段就被取消，任务从未执行。
    CancelledQueued,
    /// 超时：任务可能仍在后台线程里跑（无法强杀），已计入 abandoned。
    Timeout { running: bool },
}

#[derive(Debug)]
pub enum SubmitError {
    /// 遗弃线程过多，池已饱和：快速失败，避免无限起线程。
    Busy { abandoned: usize },
    /// 调度器已关闭。
    Closed,
}

impl std::fmt::Display for SubmitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Busy { abandoned } => write!(f, "任务池饱和（卡死线程 {abandoned} 个）"),
            Self::Closed => write!(f, "调度器已关闭"),
        }
    }
}

pub struct TaskHandle {
    id: u64,
    cancel: Cancel,
    shared: Arc<TaskShared>,
    rx: Receiver<JobResult>,
    progress: Receiver<Progress>,
    inner: Arc<Inner>,
}

impl std::fmt::Debug for TaskHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TaskHandle").field("id", &self.id).finish()
    }
}

impl TaskHandle {
    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    /// 非阻塞取一条进度（用于 UI 轮询）。
    pub fn try_progress(&self) -> Option<Progress> {
        self.progress.try_recv().ok()
    }

    pub fn progress_receiver(&self) -> &Receiver<Progress> {
        &self.progress
    }

    /// 等待结果；超时不会杀线程，只会如实返回 `Timeout`。
    /// 用 `&self` 而不是消耗自身，方便调用方在等待后继续读进度。
    pub fn wait(&self, timeout: Duration) -> WaitOutcome {
        match self.rx.recv_timeout(timeout) {
            Ok(result) => {
                if self.shared.timed_out.load(Ordering::Relaxed) {
                    self.inner.abandoned.fetch_sub(1, Ordering::Relaxed);
                }
                WaitOutcome::Done(result)
            }
            Err(RecvTimeoutError::Timeout) => {
                let running = self.shared.running.load(Ordering::Relaxed);
                if running {
                    self.cancel.cancel();
                    if !self.shared.timed_out.swap(true, Ordering::Relaxed) {
                        self.inner.abandoned.fetch_add(1, Ordering::Relaxed);
                    }

                    // 竞态：任务可能刚刚结束，此时应按完成处理并撤销遗弃计数。
                    if let Ok(result) = self.rx.try_recv() {
                        if self.shared.timed_out.swap(false, Ordering::Relaxed) {
                            self.inner.abandoned.fetch_sub(1, Ordering::Relaxed);
                        }
                        return WaitOutcome::Done(result);
                    }

                    WaitOutcome::Timeout { running: true }
                } else if self.cancel.is_cancelled() {
                    WaitOutcome::CancelledQueued
                } else {
                    WaitOutcome::Timeout { running: false }
                }
            }
            Err(RecvTimeoutError::Disconnected) => {
                // 工作线程丢弃了任务（已取消），按排队取消处理。
                WaitOutcome::CancelledQueued
            }
        }
    }
}

impl Scheduler {
    pub fn new(config: Config) -> Self {
        let inner = Arc::new(Inner {
            queues: Mutex::new(Queues::default()),
            cvar: Condvar::new(),
            running: AtomicUsize::new(0),
            abandoned: AtomicUsize::new(0),
            max_abandoned: config.max_abandoned.max(1),
            next_id: AtomicU64::new(1),
            closed: AtomicBool::new(false),
        });

        let interactive = config.interactive_workers.max(1);
        let background = config.background_workers.max(1);

        for _ in 0..interactive {
            spawn_worker(inner.clone(), true);
        }
        for _ in 0..background {
            spawn_worker(inner.clone(), false);
        }

        Self { inner }
    }

    pub fn abandoned(&self) -> usize {
        self.inner.abandoned.load(Ordering::Relaxed)
    }

    pub fn running(&self) -> usize {
        self.inner.running.load(Ordering::Relaxed)
    }

    pub fn submit<F>(&self, priority: Priority, job: F) -> Result<TaskHandle, SubmitError>
    where
        F: FnOnce(&Cancel, &ProgressSink) -> JobResult + Send + 'static,
    {
        if self.inner.closed.load(Ordering::Relaxed) {
            return Err(SubmitError::Closed);
        }

        let abandoned = self.inner.abandoned.load(Ordering::Relaxed);
        if abandoned >= self.inner.max_abandoned {
            return Err(SubmitError::Busy { abandoned });
        }

        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        let (ptx, prx) = mpsc::channel();
        let cancel = Cancel::new();
        let shared = Arc::new(TaskShared::default());

        let task = Task {
            job: Box::new(job),
            cancel: cancel.clone(),
            shared: shared.clone(),
            tx,
            progress: ptx,
        };

        {
            let mut queues = self.inner.queues.lock().expect("queue poisoned");
            match priority {
                Priority::Interactive => queues.interactive.push_back(task),
                Priority::Background => queues.background.push_back(task),
            }
        }
        self.inner.cvar.notify_one();

        Ok(TaskHandle {
            id,
            cancel,
            shared,
            rx,
            progress: prx,
            inner: self.inner.clone(),
        })
    }

    /// 关闭调度器：不再接新任务，未开始的任务直接取消。
    pub fn shutdown(&self) {
        self.inner.closed.store(true, Ordering::Relaxed);
        {
            let mut queues = self.inner.queues.lock().expect("queue poisoned");
            queues.interactive.clear();
            queues.background.clear();
        }
        self.inner.cvar.notify_all();
    }
}

impl Drop for Scheduler {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn spawn_worker(inner: Arc<Inner>, interactive_only: bool) {
    std::thread::Builder::new()
        .name(format!(
            "task-{}",
            if interactive_only { "interactive" } else { "background" }
        ))
        .spawn(move || loop {
            let task = {
                let mut queues = match inner.queues.lock() {
                    Ok(q) => q,
                    Err(_) => return,
                };

                loop {
                    if inner.closed.load(Ordering::Relaxed) {
                        return;
                    }

                    // 交互线程：优先交互，空闲时帮后台；
                    // 后台线程：只做后台，绝不抢交互任务（那是保留给用户的槽位）。
                    let candidate = if interactive_only {
                        if !queues.interactive.is_empty() {
                            queues.interactive.pop_front()
                        } else {
                            queues.background.pop_front()
                        }
                    } else {
                        queues.background.pop_front()
                    };

                    match candidate {
                        Some(t) => break t,
                        None => {
                            let (guard, _) = inner
                                .cvar
                                .wait_timeout(queues, Duration::from_millis(200))
                                .expect("queue poisoned");
                            queues = guard;
                        }
                    }
                }
            };

            if task.cancel.is_cancelled() {
                // 直接丢弃发送端：等待方会收到 Disconnected，按"排队取消"处理。
                continue;
            }

            task.shared.running.store(true, Ordering::Relaxed);
            inner.running.fetch_add(1, Ordering::Relaxed);

            let sink = ProgressSink(task.progress.clone());
            let result = (task.job)(&task.cancel, &sink);

            inner.running.fetch_sub(1, Ordering::Relaxed);
            task.shared.running.store(false, Ordering::Relaxed);
            if task.shared.timed_out.swap(false, Ordering::Relaxed) {
                inner.abandoned.fetch_sub(1, Ordering::Relaxed);
            }

            let _ = task.tx.send(result);
        })
        .expect("spawn task worker");
}
