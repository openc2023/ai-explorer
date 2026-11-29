//! 统一任务调度：按资源类隔离的工作池。
//!
//! - **资源类**：本地 IO、远程 IO、传输、预览、索引、插件各自独立线程池，按需懒创建；
//!   远程池打满只影响远程，本地浏览永远有自己的槽位。
//! - **优先级**：每个池内交互任务优先于后台任务。
//! - **空闲回收**：worker 空闲超过 `idle_timeout` 自行退出，线程数回落到 0；
//!   `submit` 发现队列无人可用时补建 worker，不会因为线程退出而丢任务。
//! - **全局预算**：所有池共享 `max_running` 个并发执行名额，远程/传输占满时
//!   本地任务排在其后等待名额，而不是各自无限并发拖垮机器。
//! - **取消**：排队中的任务可真正取消；已开始执行的阻塞 IO 无法强杀，超时后计为
//!   "遗弃线程"，遗弃数超限时该池快速失败（`Busy`），不无限起线程。
//! - 只认识闭包与通道，不认识文件系统。

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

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
    /// worker 空闲多久后退出（默认 30 秒）。
    pub idle_timeout: Duration,
    /// 所有资源类合计的并发执行上限（默认 16）。
    pub max_running: usize,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            max_abandoned_per_class: 8,
            max_queue: 4096,
            idle_timeout: Duration::from_secs(30),
            max_running: 16,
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
    /// 正在条件变量上等待任务的 worker 数（按类别）。
    idle_interactive: usize,
    idle_background: usize,
    /// 存活 worker 数（按类别）。空闲超时退出时递减，`submit` 据此补建。
    workers_interactive: usize,
    workers_background: usize,
}

impl Queues {
    fn len(&self) -> usize {
        self.interactive.len() + self.background.len()
    }
}

/// 跨资源类的全局并发预算。
///
/// 任务在执行前先领取一个名额，结束（包括失败）后归还；名额被占满时
/// worker 在条件变量上等待。这样远程池/传输池再忙，也不会让本地任务
/// 无限抢线程，而是排队拿名额。
struct Budget {
    limit: usize,
    running: Mutex<usize>,
    cvar: Condvar,
}

impl Budget {
    fn new(limit: usize) -> Self {
        Self {
            limit,
            running: Mutex::new(0),
            cvar: Condvar::new(),
        }
    }

    /// 领取执行名额。返回 false 表示调度器已关闭。
    fn acquire(&self, pool: &Pool) -> bool {
        let mut running = self.running.lock().expect("budget poisoned");
        loop {
            if pool.closed.load(Ordering::Relaxed) {
                return false;
            }
            if *running < self.limit {
                *running += 1;
                return true;
            }
            let (guard, _) = self
                .cvar
                .wait_timeout(running, Duration::from_millis(50))
                .expect("budget poisoned");
            running = guard;
        }
    }

    fn release(&self) {
        {
            let mut running = self.running.lock().expect("budget poisoned");
            *running = running.saturating_sub(1);
        }
        self.cvar.notify_one();
    }

    fn current(&self) -> usize {
        *self.running.lock().expect("budget poisoned")
    }
}

struct Pool {
    label: &'static str,
    queued: AtomicUsize,
    queues: Mutex<Queues>,
    cvar: Condvar,
    running: AtomicUsize,
    abandoned: AtomicUsize,
    max_abandoned: usize,
    closed: AtomicBool,
    max_interactive: usize,
    max_background: usize,
    idle_timeout: Duration,
    budget: Arc<Budget>,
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
    max_running: usize,
    idle_timeout: Duration,
    budget: Arc<Budget>,
    next_id: AtomicU64,
}

impl Scheduler {
    pub fn new(config: Config) -> Self {
        let max_running = config.max_running.max(1);
        Self {
            pools: Mutex::new(HashMap::new()),
            max_abandoned: config.max_abandoned_per_class.max(1),
            max_queue: config.max_queue.max(1),
            max_running,
            idle_timeout: config.idle_timeout.max(Duration::from_millis(1)),
            budget: Arc::new(Budget::new(max_running)),
            next_id: AtomicU64::new(1),
        }
    }

    /// 懒创建：某个资源类第一次被使用才建池；线程由 `submit` 按需补建。
    fn pool(&self, class: ResourceClass) -> Arc<Pool> {
        let mut pools = self.pools.lock().expect("pools poisoned");
        if let Some(pool) = pools.get(&class) {
            return pool.clone();
        }

        let (interactive, background) = class.workers();
        let pool = Arc::new(Pool {
            label: class.label(),
            queued: AtomicUsize::new(0),
            queues: Mutex::new(Queues::default()),
            cvar: Condvar::new(),
            running: AtomicUsize::new(0),
            abandoned: AtomicUsize::new(0),
            max_abandoned: self.max_abandoned,
            closed: AtomicBool::new(false),
            max_interactive: interactive,
            max_background: background,
            idle_timeout: self.idle_timeout,
            budget: self.budget.clone(),
        });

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

        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        let (ptx, prx) = mpsc::channel();
        let cancel = Cancel::new();
        let shared = Arc::new(TaskShared::default());

        let spawns;
        {
            let mut queues = pool.queues.lock().expect("queue poisoned");
            if pool.closed.load(Ordering::Relaxed) {
                return Err(SubmitError::Closed);
            }
            if queues.len() >= self.max_queue {
                return Err(SubmitError::QueueFull { max: self.max_queue });
            }

            let task = Task {
                job: Box::new(job),
                cancel: cancel.clone(),
                shared: shared.clone(),
                tx,
                progress: ptx,
            };
            match priority {
                Priority::Interactive => queues.interactive.push_back(task),
                Priority::Background => queues.background.push_back(task),
            }
            pool.queued.fetch_add(1, Ordering::Relaxed);

            // 补建：空闲 worker 不够服务当前队列时（例如上次都因空闲超时退出，
            // 或线程被占用），按类别补建，且不超过该池上限。
            spawns = replenish_locked(&pool, &mut queues);
        }

        for interactive_only in spawns {
            spawn_worker(pool.clone(), interactive_only);
        }
        pool.cvar.notify_all();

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

    /// 当前存活的 worker 数（含空闲等待中的）。
    pub fn workers(&self, class: ResourceClass) -> usize {
        self.pools
            .lock()
            .ok()
            .and_then(|p| {
                p.get(&class).map(|pool| {
                    let q = pool.queues.lock().expect("queue poisoned");
                    q.workers_interactive + q.workers_background
                })
            })
            .unwrap_or(0)
    }

    /// 全局正在执行的任务数（受 `Config::max_running` 约束）。
    pub fn running_total(&self) -> usize {
        self.budget.current()
    }

    pub fn max_running(&self) -> usize {
        self.max_running
    }

    pub fn shutdown(&self) {
        if let Ok(pools) = self.pools.lock() {
            for pool in pools.values() {
                pool.closed.store(true, Ordering::Relaxed);
                if let Ok(mut q) = pool.queues.lock() {
                    let dropped = q.len();
                    q.interactive.clear();
                    q.background.clear();
                    pool.queued.fetch_sub(dropped, Ordering::Relaxed);
                }
                pool.cvar.notify_all();
            }
        }
        self.budget.cvar.notify_all();
    }
}

impl Drop for Scheduler {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// 在持有队列锁时决定补建哪些 worker。返回需要创建的 worker 类别列表。
fn replenish_locked(pool: &Pool, q: &mut Queues) -> Vec<bool> {
    let mut spawns = Vec::new();

    // 交互队列只能由交互 worker 处理。
    if q.interactive.len() > q.idle_interactive
        && q.workers_interactive < pool.max_interactive
    {
        q.workers_interactive += 1;
        spawns.push(true);
    }

    // 后台队列可由剩余的空闲交互 worker 或后台 worker 处理。
    let idle_interactive_left = q.idle_interactive.saturating_sub(q.interactive.len());
    let cover = q.idle_background + idle_interactive_left;
    if q.background.len() > cover && q.workers_background < pool.max_background {
        q.workers_background += 1;
        spawns.push(false);
    }

    spawns
}

fn spawn_worker(pool: Arc<Pool>, interactive_only: bool) {
    std::thread::Builder::new()
        .name(format!(
            "task-{}-{}",
            pool.label,
            if interactive_only { "i" } else { "b" }
        ))
        .spawn(move || worker_loop(pool, interactive_only))
        .expect("spawn task worker");
}

fn worker_loop(pool: Arc<Pool>, interactive_only: bool) {
    loop {
        let task = match next_task(&pool, interactive_only) {
            Some(t) => t,
            None => return,
        };

        if task.cancel.is_cancelled() {
            continue;
        }

        task.shared.running.store(true, Ordering::Relaxed);
        pool.running.fetch_add(1, Ordering::Relaxed);

        let sink = ProgressSink(task.progress.clone());
        let result = if pool.budget.acquire(&pool) {
            let result = (task.job)(&task.cancel, &sink);
            pool.budget.release();
            result
        } else {
            Err("调度器已关闭".to_string())
        };

        pool.running.fetch_sub(1, Ordering::Relaxed);
        task.shared.running.store(false, Ordering::Relaxed);
        if task.shared.timed_out.swap(false, Ordering::Relaxed) {
            pool.abandoned.fetch_sub(1, Ordering::Relaxed);
        }

        let _ = task.tx.send(result);
    }
}

/// 取下一个任务；队列空时在条件变量上等待，超过空闲时限则退出并注销 worker。
fn next_task(pool: &Pool, interactive_only: bool) -> Option<Task> {
    let mut queues = pool.queues.lock().ok()?;
    let idle_since = Instant::now();

    loop {
        if pool.closed.load(Ordering::Relaxed) {
            release_worker_slot(&mut queues, interactive_only);
            return None;
        }

        let candidate = if interactive_only {
            queues
                .interactive
                .pop_front()
                .or_else(|| queues.background.pop_front())
        } else {
            queues.background.pop_front()
        };

        if let Some(task) = candidate {
            pool.queued.fetch_sub(1, Ordering::Relaxed);
            return Some(task);
        }

        let idle = idle_since.elapsed();
        if idle >= pool.idle_timeout {
            release_worker_slot(&mut queues, interactive_only);
            return None;
        }

        if interactive_only {
            queues.idle_interactive += 1;
        } else {
            queues.idle_background += 1;
        }
        let wait = pool
            .idle_timeout
            .saturating_sub(idle)
            .max(Duration::from_millis(1));
        let (guard, _) = match pool.cvar.wait_timeout(queues, wait) {
            Ok(v) => v,
            Err(_) => return None,
        };
        queues = guard;
        if interactive_only {
            queues.idle_interactive = queues.idle_interactive.saturating_sub(1);
        } else {
            queues.idle_background = queues.idle_background.saturating_sub(1);
        }
        // 不重置 idle_since：被无关唤醒也继续累计空闲时间，否则永远不回收。
    }
}

fn release_worker_slot(queues: &mut Queues, interactive_only: bool) {
    if interactive_only {
        queues.workers_interactive = queues.workers_interactive.saturating_sub(1);
    } else {
        queues.workers_background = queues.workers_background.saturating_sub(1);
    }
}
