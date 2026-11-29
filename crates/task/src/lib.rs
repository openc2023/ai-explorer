//! 统一任务调度：按资源类隔离的工作池。
//!
//! - **资源类**：本地 IO、远程 IO、传输、预览、索引、插件各自独立线程池，按需懒创建；
//!   远程池打满只影响远程，本地浏览永远有自己的槽位。
//! - **优先级**：每个池内交互任务优先于后台任务。
//! - **取消**：排队中的任务可真正取消；已开始执行的阻塞 IO 无法强杀，超时后计为
//!   "遗弃线程"，遗弃数超限时该池快速失败（`Busy`），不无限起线程。
//! - 只认识闭包与通道，不认识文件系统。

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResourceClass {
    LocalIo,
    RemoteIo,
    Transfer,
    Preview,
    Index,
    Plugin,
}

impl ResourceClass {
    /// (交互线程, 后台线程)
    fn workers(self) -> (usize, usize) {
        match self {
            ResourceClass::LocalIo => (4, 2),
            ResourceClass::RemoteIo => (2, 2),
            ResourceClass::Transfer => (2, 2),
            ResourceClass::Preview => (2, 1),
            ResourceClass::Index => (1, 1),
            ResourceClass::Plugin => (2, 1),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ResourceClass::LocalIo => "local-io",
            ResourceClass::RemoteIo => "remote-io",
            ResourceClass::Transfer => "transfer",
            ResourceClass::Preview => "preview",
            ResourceClass::Index => "index",
            ResourceClass::Plugin => "plugin",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Priority {
    Interactive,
    Background,
}

#[derive(Debug, Clone, Copy)]
pub struct Config {
    /// 每个资源类允许的遗弃线程上限（默认 8）。
    pub max_abandoned_per_class: usize,
    /// 每个资源类允许排队的任务上限（默认 4096）。
    pub max_queue: usize,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            max_abandoned_per_class: 8,
            max_queue: 4096,
        }
    }
}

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

// 需要在文件顶部导入
use std::collections::VecDeque;

struct Pool {
    queued: AtomicUsize,
    queues: Mutex<Queues>,
    cvar: Condvar,
    running: AtomicUsize,
    abandoned: AtomicUsize,
    max_abandoned: usize,
    closed: AtomicBool,
}

#[derive(Debug)]
pub enum WaitOutcome {
    Done(JobResult),
    CancelledQueued,
    Timeout { running: bool },
}

#[derive(Debug)]
pub enum SubmitError {
    Busy { abandoned: usize },
    QueueFull { max: usize },
    Closed,
}

impl std::fmt::Display for SubmitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Busy { abandoned } => write!(f, "资源池饱和（卡死线程 {abandoned} 个）"),
            Self::QueueFull { max } => write!(f, "队列已满（上限 {max}）"),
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
    pool: Arc<Pool>,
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

    pub fn try_progress(&self) -> Option<Progress> {
        self.progress.try_recv().ok()
    }

    pub fn progress_receiver(&self) -> &Receiver<Progress> {
        &self.progress
    }

    pub fn wait(&self, timeout: Duration) -> WaitOutcome {
        match self.rx.recv_timeout(timeout) {
            Ok(result) => {
                if self.shared.timed_out.swap(false, Ordering::Relaxed) {
                    self.pool.abandoned.fetch_sub(1, Ordering::Relaxed);
                }
                WaitOutcome::Done(result)
            }
            Err(RecvTimeoutError::Timeout) => {
                let running = self.shared.running.load(Ordering::Relaxed);
                if running {
                    self.cancel.cancel();
                    if !self.shared.timed_out.swap(true, Ordering::Relaxed) {
                        self.pool.abandoned.fetch_add(1, Ordering::Relaxed);
                    }
                    if let Ok(result) = self.rx.try_recv() {
                        if self.shared.timed_out.swap(false, Ordering::Relaxed) {
                            self.pool.abandoned.fetch_sub(1, Ordering::Relaxed);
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
            Err(RecvTimeoutError::Disconnected) => WaitOutcome::CancelledQueued,
        }
    }
}

pub struct Scheduler {
    pools: Mutex<HashMap<ResourceClass, Arc<Pool>>>,
    max_abandoned: usize,
    max_queue: usize,
    next_id: AtomicU64,
}

impl Scheduler {
    pub fn new(config: Config) -> Self {
        Self {
            pools: Mutex::new(HashMap::new()),
            max_abandoned: config.max_abandoned_per_class.max(1),
            max_queue: config.max_queue.max(1),
            next_id: AtomicU64::new(1),
        }
    }

    /// 懒创建：某个资源类第一次被使用才起线程。
    fn pool(&self, class: ResourceClass) -> Arc<Pool> {
        let mut pools = self.pools.lock().expect("pools poisoned");
        if let Some(pool) = pools.get(&class) {
            return pool.clone();
        }

        let pool = Arc::new(Pool {
            queued: AtomicUsize::new(0),
            queues: Mutex::new(Queues::default()),
            cvar: Condvar::new(),
            running: AtomicUsize::new(0),
            abandoned: AtomicUsize::new(0),
            max_abandoned: self.max_abandoned,
            closed: AtomicBool::new(false),
        });

        let (interactive, background) = class.workers();
        for _ in 0..interactive {
            spawn_worker(class, pool.clone(), true);
        }
        for _ in 0..background {
            spawn_worker(class, pool.clone(), false);
        }

        pools.insert(class, pool.clone());
        pool
    }

    pub fn submit<F>(
        &self,
        class: ResourceClass,
        priority: Priority,
        job: F,
    ) -> Result<TaskHandle, SubmitError>
    where
        F: FnOnce(&Cancel, &ProgressSink) -> JobResult + Send + 'static,
    {
        let pool = self.pool(class);
        if pool.closed.load(Ordering::Relaxed) {
            return Err(SubmitError::Closed);
        }

        let abandoned = pool.abandoned.load(Ordering::Relaxed);
        if abandoned >= pool.max_abandoned {
            return Err(SubmitError::Busy { abandoned });
        }

        if pool.queued.load(Ordering::Relaxed) >= self.max_queue {
            let max = self.max_queue;
            return Err(SubmitError::QueueFull { max });
        }

        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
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
            let mut queues = pool.queues.lock().expect("queue poisoned");
            match priority {
                Priority::Interactive => queues.interactive.push_back(task),
                Priority::Background => queues.background.push_back(task),
            }
            pool.queued.fetch_add(1, Ordering::Relaxed);
        }
        pool.cvar.notify_one();

        Ok(TaskHandle {
            id,
            cancel,
            shared,
            rx,
            progress: prx,
            pool,
        })
    }

    pub fn abandoned(&self, class: ResourceClass) -> usize {
        self.pools
            .lock()
            .ok()
            .and_then(|p| p.get(&class).map(|pool| pool.abandoned.load(Ordering::Relaxed)))
            .unwrap_or(0)
    }

    pub fn queued(&self, class: ResourceClass) -> usize {
        self.pools
            .lock()
            .ok()
            .and_then(|p| p.get(&class).map(|pool| pool.queued.load(Ordering::Relaxed)))
            .unwrap_or(0)
    }

    pub fn running(&self, class: ResourceClass) -> usize {
        self.pools
            .lock()
            .ok()
            .and_then(|p| p.get(&class).map(|pool| pool.running.load(Ordering::Relaxed)))
            .unwrap_or(0)
    }

    pub fn shutdown(&self) {
        if let Ok(pools) = self.pools.lock() {
            for pool in pools.values() {
                pool.closed.store(true, Ordering::Relaxed);
                if let Ok(mut q) = pool.queues.lock() {
                    q.interactive.clear();
                    q.background.clear();
                }
                pool.cvar.notify_all();
            }
        }
    }
}

impl Drop for Scheduler {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn spawn_worker(class: ResourceClass, pool: Arc<Pool>, interactive_only: bool) {
    std::thread::Builder::new()
        .name(format!(
            "task-{}-{}",
            class.label(),
            if interactive_only { "i" } else { "b" }
        ))
        .spawn(move || loop {
            let task = {
                let mut queues = match pool.queues.lock() {
                    Ok(q) => q,
                    Err(_) => return,
                };

                loop {
                    if pool.closed.load(Ordering::Relaxed) {
                        return;
                    }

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
                        Some(t) => {
                            pool.queued.fetch_sub(1, Ordering::Relaxed);
                            break t;
                        }
                        None => {
                            let (guard, _) = pool
                                .cvar
                                .wait_timeout(queues, Duration::from_millis(200))
                                .expect("queue poisoned");
                            queues = guard;
                        }
                    }
                }
            };

            if task.cancel.is_cancelled() {
                continue;
            }

            task.shared.running.store(true, Ordering::Relaxed);
            pool.running.fetch_add(1, Ordering::Relaxed);

            let sink = ProgressSink(task.progress.clone());
            let result = (task.job)(&task.cancel, &sink);

            pool.running.fetch_sub(1, Ordering::Relaxed);
            task.shared.running.store(false, Ordering::Relaxed);
            if task.shared.timed_out.swap(false, Ordering::Relaxed) {
                pool.abandoned.fetch_sub(1, Ordering::Relaxed);
            }

            let _ = task.tx.send(result);
        })
        .expect("spawn task worker");
}
