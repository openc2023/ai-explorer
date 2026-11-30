#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! AI Explorer 桌面外壳。
//!
//! 这一层只做两件事：把 UI 的请求转给 `vfs`，把结果转成可序列化的 DTO。
//! 不在这里写文件操作逻辑，也不在这里做任何阻塞式等待（后续会改为 spawn_blocking）。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ops::{Conflict, CopyOptions, Quarantine};
use plugin::{PluginHost, PluginView};
use serde::{Deserialize, Serialize};
use tauri::State;
use task::{Priority, ResourceClass, Scheduler, WaitOutcome};
use transfer::{
    ConflictPolicy, Conflict as XConflict, Engine, Event, Spec, Transfer, TreeSpec,
};
use vfs::{Cancel, Kind, ListReq, LocalFs, Sort, SortKey, Vfs};

struct TransferEntry {
    transfer: Transfer,
    state: String,
    done: u64,
    total: Option<u64>,
    path: Option<String>,
    error: Option<String>,
    skipped: Vec<String>,
}

/// 一个根目录的索引状态。构建在后台线程里进行，完成后整体替换。
struct IndexShared {
    root: PathBuf,
    cache_path: PathBuf,
    index: Mutex<index::Index>,
    building: AtomicBool,
    ready: AtomicBool,
    entries: AtomicU64,
    error: Mutex<Option<String>>,
    cancel: task::Cancel,
}

impl IndexShared {
    fn new(root: PathBuf, cache_path: PathBuf) -> Self {
        Self {
            index: Mutex::new(index::Index::new(root.clone())),
            root,
            cache_path,
            building: AtomicBool::new(false),
            ready: AtomicBool::new(false),
            entries: AtomicU64::new(0),
            error: Mutex::new(None),
            cancel: task::Cancel::new(),
        }
    }
}

struct SearchShared {
    index: Arc<IndexShared>,
    query: String,
    include_hidden: bool,
    seen: Mutex<HashSet<String>>,
}

struct SearchJob {
    shared: Arc<SearchShared>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct DropZone {
    path: String,
    left: f64,
    top: f64,
    right: f64,
    bottom: f64,
}

struct PendingDrop {
    id: u64,
    paths: Vec<PathBuf>,
    dst_dir: PathBuf,
    moving: bool,
    conflicts: Vec<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PendingDropDto {
    id: u64,
    paths: Vec<String>,
    dst_dir: String,
    moving: bool,
    conflicts: Vec<String>,
}

struct AppState {
    plugins: Mutex<PluginHost>,
    scheduler: Arc<Scheduler>,
    transfers: Arc<Mutex<HashMap<u64, TransferEntry>>>,
    engine: Arc<Engine>,
    /// 最近一次列出的目录。剪贴板/拖拽落到窗口时用它作为目标目录。
    last_dir: Arc<Mutex<Option<PathBuf>>>,
    /// 收藏 / 最近访问 / 拖入冲突策略。
    prefs: Arc<Mutex<prefs::Prefs>>,
    /// 颜色标签（独立 tags.json）。
    tags: Arc<Mutex<prefs::Tags>>,
    /// 内容搜索任务：id → 共享结果。
    content_searches: Arc<Mutex<HashMap<u64, Arc<ContentSearch>>>>,
    searches: Arc<Mutex<HashMap<u64, SearchJob>>>,
    search_seq: Arc<AtomicU64>,
    thumbs: Arc<Mutex<thumbs::Cache>>,
    thumb_disk: Arc<Mutex<thumbs::DiskCache>>,
    thumb_cancels: Arc<Mutex<HashMap<u64, task::Cancel>>>,
    /// 文件夹大小缓存：小写路径 → (目录修改时间, 结果)；离开文件夹时前端取消排队请求。
    dir_sizes: Arc<Mutex<HashMap<String, (i64, ops::DirSize)>>>,
    dir_size_cancels: Arc<Mutex<HashMap<u64, Arc<std::sync::atomic::AtomicBool>>>>,
    watch: Option<Arc<watch::WatchService>>,
    indexes: Arc<Mutex<HashMap<String, Arc<IndexShared>>>>,
    /// 当前可见的文件夹行（物理像素坐标），拖入时用于定位投放目标。
    drop_zones: Arc<Mutex<Vec<DropZone>>>,
    /// 策略为“询问”且存在冲突的拖入，先挂起等 UI 决策。
    pending_drops: Arc<Mutex<Vec<PendingDrop>>>,
    drop_seq: Arc<AtomicU64>,
    /// 已注册监视的目录（小写），超过上限时回收最旧的。
    watched_dirs: Arc<Mutex<Vec<String>>>,
    /// 全盘秒搜（MFT）索引，按盘符；首次使用时从磁盘缓存懒加载。
    mft: Arc<MftState>,
    /// 当前注册的全局热键（丢弃即注销）与最近一次注册错误。
    hotkey: Mutex<(Option<shell::hotkey::HotkeyHandle>, Option<String>)>,
    /// 待前端打开的外部路径（启动参数 + 其他实例转发）。
    open_queue: Arc<Mutex<Vec<String>>>,
}


/// 把一次阻塞操作放进资源池执行，并施加超时。
async fn run_in_pool<T, F>(
    scheduler: std::sync::Arc<Scheduler>,
    class: ResourceClass,
    timeout: Duration,
    work: F,
) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    tauri::async_runtime::spawn_blocking(move || {
        let slot: std::sync::Arc<Mutex<Option<Result<T, String>>>> =
            std::sync::Arc::new(Mutex::new(None));
        let slot2 = slot.clone();

        let handle = scheduler
            .submit(class, Priority::Interactive, move |_c: &task::Cancel, _p: &task::ProgressSink| {
                let result = work();
                *slot2.lock().expect("slot poisoned") = Some(result);
                Ok(())
            })
            .map_err(|e| e.to_string())?;

        match handle.wait(timeout) {
            WaitOutcome::Done(Ok(())) => slot
                .lock()
                .expect("slot poisoned")
                .take()
                .unwrap_or_else(|| Err("任务没有返回结果".to_string())),
            WaitOutcome::Done(Err(e)) => Err(e),
            WaitOutcome::Timeout { .. } => Err("任务超时：IO 可能已卡死，已放弃等待".to_string()),
            WaitOutcome::CancelledQueued => Err("任务在开始前被取消".to_string()),
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

/// 与 `run_in_pool` 相同，但可在排队阶段被外部 `Cancel` 放弃（缩略图滚出视图）。
async fn run_in_pool_cancellable<T, F>(
    scheduler: std::sync::Arc<Scheduler>,
    class: ResourceClass,
    timeout: Duration,
    cancel: task::Cancel,
    work: F,
) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    tauri::async_runtime::spawn_blocking(move || {
        if cancel.is_cancelled() {
            return Err("cancelled".to_string());
        }
        let slot: Arc<Mutex<Option<Result<T, String>>>> = Arc::new(Mutex::new(None));
        let slot2 = slot.clone();
        let job_cancel = cancel.clone();

        let handle = scheduler
            .submit(class, Priority::Interactive, move |_c: &task::Cancel, _p: &task::ProgressSink| {
                if job_cancel.is_cancelled() {
                    *slot2.lock().expect("slot poisoned") = Some(Err("cancelled".to_string()));
                } else {
                    let result = work();
                    *slot2.lock().expect("slot poisoned") = Some(result);
                }
                Ok(())
            })
            .map_err(|e| e.to_string())?;

        match handle.wait(timeout) {
            WaitOutcome::Done(Ok(())) => slot
                .lock()
                .expect("slot poisoned")
                .take()
                .unwrap_or_else(|| Err("任务没有返回结果".to_string())),
            WaitOutcome::Done(Err(e)) => Err(e),
            WaitOutcome::Timeout { .. } => Err("任务超时：IO 可能已卡死，已放弃等待".to_string()),
            WaitOutcome::CancelledQueued => Err("任务在开始前被取消".to_string()),
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

/// 便携模式：exe 同目录存在 `portable` 或 `portable.txt` 时，所有数据放在 exe 旁的 `data\`，
/// 不写 %APPDATA% / %LOCALAPPDATA%，拷走整个文件夹即可换机使用。
fn portable_root() -> Option<PathBuf> {
    static ROOT: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    ROOT.get_or_init(|| {
        let exe = std::env::current_exe().ok()?;
        let dir = exe.parent()?;
        (dir.join("portable").exists() || dir.join("portable.txt").exists())
            .then(|| dir.join("data"))
    })
    .clone()
}

/// 配置类数据（收藏、历史、插件）。
fn roaming_dir() -> PathBuf {
    portable_root().map(|r| r.join("config")).unwrap_or_else(|| {
        std::env::var("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|_| std::env::temp_dir())
            .join("AIExplorer")
    })
}

fn plugin_root() -> PathBuf {
    roaming_dir().join("plugins")
}

fn prefs_path() -> PathBuf {
    roaming_dir().join("prefs.json")
}

fn plugin_scope() -> PathBuf {
    std::env::var("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir())
}

// 同步命令显式放到后台线程池：Tauri 2 的非 async 命令默认在主线程执行，碰 IO 会冻结界面。
#[tauri::command(async)]
fn plugins_list(state: State<'_, AppState>) -> Vec<PluginView> {
    state.plugins.lock().map(|h| h.list()).unwrap_or_default()
}

// 同步命令显式放到后台线程池：Tauri 2 的非 async 命令默认在主线程执行，碰 IO 会冻结界面。
#[tauri::command(async)]
fn plugin_set_enabled(state: State<'_, AppState>, id: String, enabled: bool) -> Result<(), String> {
    state
        .plugins
        .lock()
        .map_err(|e| e.to_string())?
        .set_enabled(&id, enabled)
        .map_err(|e| e.to_string())
}

// 同步命令显式放到后台线程池：Tauri 2 的非 async 命令默认在主线程执行，碰 IO 会冻结界面。
#[tauri::command(async)]
fn plugin_invoke(
    state: State<'_, AppState>,
    id: String,
    command: String,
    path: Option<String>,
) -> Result<serde_json::Value, String> {
    let host = state.plugins.lock().map_err(|e| e.to_string())?;
    let p = path.map(PathBuf::from);
    host.invoke(&id, &command, p.as_deref()).map_err(|e| e.to_string())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct EntryDto {
    name: String,
    kind: &'static str,
    size: Option<u64>,
    mtime_ms: Option<i64>,
    hidden: bool,
    readonly: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PageDto {
    entries: Vec<EntryDto>,
    next: Option<String>,
    total: Option<u64>,
    truncated: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PlaceDto {
    name: String,
    path: String,
    kind: &'static str,
    /// 盘符容量（仅本地固定盘/可移动盘；网络盘不查，避免阻塞）。
    free: Option<u64>,
    total: Option<u64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PreviewDto {
    text: String,
    truncated: bool,
    is_binary: bool,
    /// 若由插件提供预览，这里返回 provider 标识。
    provider: Option<String>,
}

fn kind_str(kind: Kind) -> &'static str {
    match kind {
        Kind::Dir => "dir",
        Kind::File => "file",
        Kind::Symlink => "symlink",
        Kind::Other => "other",
    }
}

/// 在阻塞线程里驱动一个立即完成的 future（LocalFs 内部是同步实现）。
fn block_on<F: std::future::Future>(mut future: F) -> F::Output {
    use std::task::{Context, Poll, RawWaker, RawWakerVTable, Waker};
    fn noop(_: *const ()) {}
    static VTABLE: RawWakerVTable =
        RawWakerVTable::new(|p| RawWaker::new(p, &VTABLE), noop, noop, noop);
    let waker = unsafe { Waker::from_raw(RawWaker::new(std::ptr::null(), &VTABLE)) };
    let mut cx = Context::from_waker(&waker);
    let mut pinned = unsafe { std::pin::Pin::new_unchecked(&mut future) };
    loop {
        match pinned.as_mut().poll(&mut cx) {
            Poll::Ready(value) => return value,
            Poll::Pending => std::thread::yield_now(),
        }
    }
}

/// 目录列举按路径分类进池：UNC / 映射网络盘 / 可移动盘进远程池，
/// 远程 IO 卡住时不会占满本地浏览的 worker。
fn pool_class_for(path: &str) -> ResourceClass {
    if platform::classify(std::path::Path::new(path)).is_remote() {
        ResourceClass::RemoteIo
    } else {
        ResourceClass::LocalIo
    }
}

#[tauri::command]
async fn list_dir(
    state: State<'_, AppState>,
    path: String,
    cursor: Option<String>,
    limit: Option<usize>,
    sort_key: Option<String>,
    sort_desc: Option<bool>,
    filter: Option<String>,
) -> Result<PageDto, String> {
    // 压缩包内：`C:\x.zip!\sub` 走 archive，一次返回整层（压缩包单层很少超过几千项）。
    if let Some((arc, inner)) = archive::split_virtual(&path) {
        let key = sort_key.clone();
        let desc = sort_desc.unwrap_or(false);
        let filter = filter.map(|f| f.to_lowercase()).filter(|f| !f.is_empty());
        return run_in_pool(state.scheduler.clone(), ResourceClass::Index, Duration::from_secs(60), move || {
            let all = archive::list(&arc)?;
            let mut rows = archive::children(&all, &inner);
            if let Some(f) = &filter {
                rows.retain(|r| r.0.to_lowercase().contains(f.as_str()));
            }
            rows.sort_by(|a, b| {
                b.1.cmp(&a.1).then_with(|| {
                    let o = match key.as_deref() {
                        Some("size") => a.2.cmp(&b.2),
                        Some("mtime") => a.3.cmp(&b.3),
                        _ => a.0.to_lowercase().cmp(&b.0.to_lowercase()),
                    };
                    if desc { o.reverse() } else { o }
                })
            });
            let total = rows.len() as u64;
            Ok(PageDto {
                entries: rows
                    .into_iter()
                    .map(|(name, is_dir, size, mtime)| EntryDto {
                        name,
                        kind: if is_dir { "dir" } else { "file" },
                        size: (!is_dir).then_some(size),
                        mtime_ms: mtime,
                        hidden: false,
                        readonly: true,
                    })
                    .collect(),
                next: None,
                total: Some(total),
                truncated: false,
            })
        })
        .await;
    }
    let sort = Sort {
        key: match sort_key.as_deref() {
            Some("size") => SortKey::Size,
            Some("mtime") => SortKey::Mtime,
            Some("ext") => SortKey::Extension,
            _ => SortKey::Name,
        },
        desc: sort_desc.unwrap_or(false),
        dirs_first: true,
    };

    let class = pool_class_for(&path);
    if let Ok(mut last) = state.last_dir.lock() {
        *last = Some(PathBuf::from(&path));
    }
    if let Ok(mut store) = state.prefs.lock() {
        if store.record_history(&path) {
            let _ = store.save();
        }
    }
    if let Some(watch) = &state.watch {
        if let Ok(mut dirs) = state.watched_dirs.lock() {
            let key = path.to_lowercase();
            if !dirs.contains(&key) {
                if dirs.len() >= 32 {
                    if let Some(old) = dirs.first().cloned() {
                        dirs.remove(0);
                        let _ = watch.unwatch(Path::new(&old));
                    }
                }
                if let Err(e) = watch.watch_dir(Path::new(&path)) {
                    eprintln!("监视目录失败（{path}）：{e}");
                } else {
                    dirs.push(key);
                }
            }
        }
    }
    let req = ListReq::new(PathBuf::from(path))
        .limit(limit.unwrap_or(500))
        .cursor(cursor)
        .sort(sort)
        .filter(filter);

    run_in_pool(state.scheduler.clone(), class, Duration::from_secs(10), move || {
        let cancel = Cancel::new();
        let page = block_on(LocalFs::new().list(req, &cancel)).map_err(|e| e.to_string())?;
        Ok(PageDto {
            entries: page
                .entries
                .into_iter()
                .map(|e| EntryDto {
                    name: e.name,
                    kind: kind_str(e.kind),
                    size: e.size,
                    mtime_ms: e.mtime_ms,
                    hidden: e.hidden,
                    readonly: e.readonly,
                })
                .collect(),
            next: page.next,
            total: page.total,
            truncated: page.truncated,
        })
    })
    .await
}

// 同步命令显式放到后台线程池：Tauri 2 的非 async 命令默认在主线程执行，碰 IO 会冻结界面。
#[tauri::command(async)]
fn places() -> Vec<PlaceDto> {
    let mut out = Vec::new();
    let mut push = |name: &str, path: String, kind: &'static str| {
        out.push(PlaceDto { name: name.to_string(), path, kind, free: None, total: None });
    };

    if let Ok(home) = std::env::var("USERPROFILE") {
        push("主目录", home.clone(), "home");
        for (label, sub) in [
            ("桌面", "Desktop"),
            ("下载", "Downloads"),
            ("文档", "Documents"),
            ("图片", "Pictures"),
        ] {
            let p = PathBuf::from(&home).join(sub);
            if p.is_dir() {
                push(label, p.to_string_lossy().into_owned(), "folder");
            }
        }
    }

    // 先用 GetDriveType 判断（瞬时），不再对每个盘做 metadata：断开的网络盘会卡好几秒。
    for letter in b'C'..=b'Z' {
        let root = format!("{}:\\", letter as char);
        let kind = platform::drive_kind(&root).unwrap_or(0);
        if kind <= 1 {
            continue; // 未知 / 不存在
        }
        let label = format!("{}:", letter as char);
        let (free, total) = if matches!(kind, 2 | 3 | 6) {
            platform::disk_space(&root).map(|(f, t)| (Some(f), Some(t))).unwrap_or((None, None))
        } else {
            (None, None)
        };
        // 可移动盘/光驱无介质时没有容量，跳过；网络盘照常列出（不探测）。
        if matches!(kind, 2 | 5) && total.is_none() {
            continue;
        }
        out.push(PlaceDto {
            name: label,
            path: root,
            kind: if kind == 4 { "network" } else { "drive" },
            free,
            total,
        });
    }

    out
}

// 同步命令显式放到后台线程池：Tauri 2 的非 async 命令默认在主线程执行，碰 IO 会冻结界面。
#[tauri::command(async)]
fn new_folder(dir: String) -> Result<String, String> {
    let base = PathBuf::from(&dir);
    if !base.is_dir() {
        return Err("目标不是文件夹".to_string());
    }

    // 与资源管理器一致：新建文件夹、新建文件夹 (2)……
    for i in 1..=999 {
        let name = if i == 1 {
            "新建文件夹".to_string()
        } else {
            format!("新建文件夹 ({i})")
        };
        let candidate = base.join(&name);
        if candidate.exists() {
            continue;
        }
        std::fs::create_dir(&candidate).map_err(|e| e.to_string())?;
        return Ok(name);
    }
    Err("同名文件夹过多".to_string())
}

fn conflict_of(kind: Option<&str>) -> Conflict {
    match kind {
        Some("skip") => Conflict::Skip,
        Some("overwrite") => Conflict::Overwrite,
        _ => Conflict::Rename,
    }
}

/// 复制到 `dst_dir` 下。返回最终路径；冲突策略为 skip 且目标已存在时返回 null。
#[tauri::command]
async fn copy_path(
    src: String,
    dst_dir: String,
    conflict: Option<String>,
) -> Result<Option<String>, String> {
    let opts = CopyOptions { conflict: conflict_of(conflict.as_deref()) };
    tauri::async_runtime::spawn_blocking(move || {
        let cancel = Cancel::new();
        let mut progress = |_done: u64, _total: Option<u64>| {};
        ops::copy_entry(
            std::path::Path::new(&src),
            std::path::Path::new(&dst_dir),
            opts,
            &cancel,
            &mut progress,
        )
        .map(|p| p.map(|p| p.to_string_lossy().into_owned()))
        .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// 移动到 `dst_dir` 下（同卷 rename，跨卷复制 + 删除）。
#[tauri::command]
async fn move_path(
    src: String,
    dst_dir: String,
    conflict: Option<String>,
) -> Result<Option<String>, String> {
    let opts = CopyOptions { conflict: conflict_of(conflict.as_deref()) };
    tauri::async_runtime::spawn_blocking(move || {
        let cancel = Cancel::new();
        let mut progress = |_done: u64, _total: Option<u64>| {};
        ops::move_entry(
            std::path::Path::new(&src),
            std::path::Path::new(&dst_dir),
            opts,
            &cancel,
            &mut progress,
        )
        .map(|p| p.map(|p| p.to_string_lossy().into_owned()))
        .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// 私有回收区根目录（不依赖系统回收站，见 crates/ops/src/quarantine.rs 的说明）。
fn quarantine() -> Quarantine {
    Quarantine::new(app_local_dir().join("quarantine"))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DeleteOutcome {
    /// recycle | quarantine | permanent
    kind: String,
    /// 私有回收区 id（kind = quarantine 时）
    id: Option<String>,
    /// 回收站不可用时附带的说明
    note: Option<String>,
}

/// 删除：默认进**系统回收站**；写不进回收站（权限/策略/受限会话）时退回私有回收区，
/// 绝不静默永久删除。`permanent = true` 才真正永久删除。
#[tauri::command]
async fn delete_path(path: String, permanent: Option<bool>) -> Result<DeleteOutcome, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let p = std::path::PathBuf::from(&path);

        if permanent.unwrap_or(false) {
            ops::remove_entry(&p, &Cancel::new()).map_err(|e| e.to_string())?;
            return Ok(DeleteOutcome {
                kind: "permanent".to_string(),
                id: None,
                note: None,
            });
        }

        #[cfg(windows)]
        {
            match winrecycle::recycle(std::slice::from_ref(&p), &std::env::temp_dir()) {
                Ok(()) => {
                    return Ok(DeleteOutcome {
                        kind: "recycle".to_string(),
                        id: None,
                        note: None,
                    })
                }
                Err(e) => {
                    let reason = e.to_string();
                    let item = quarantine().trash(&p, &Cancel::new()).map_err(|qe| {
                        format!("回收站失败：{reason}；私有回收区也失败：{qe}")
                    })?;
                    return Ok(DeleteOutcome {
                        kind: "quarantine".to_string(),
                        id: Some(item.id),
                        note: Some(reason),
                    });
                }
            }
        }

        #[cfg(not(windows))]
        {
            let item = quarantine().trash(&p, &Cancel::new()).map_err(|e| e.to_string())?;
            Ok(DeleteOutcome {
                kind: "quarantine".to_string(),
                id: Some(item.id),
                note: Some("非 Windows 平台".to_string()),
            })
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

/// 还原：`recycle` 走系统回收站，`quarantine` 走私有回收区。
#[tauri::command]
async fn restore_path(
    kind: String,
    id: Option<String>,
    path: String,
) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        match kind.as_str() {
            "recycle" => {
                #[cfg(windows)]
                {
                    winrecycle::restore(std::path::Path::new(&path))
                        .map(|p| p.to_string_lossy().into_owned())
                        .map_err(|e| e.to_string())
                }
                #[cfg(not(windows))]
                {
                    Err("非 Windows 平台不支持系统回收站".to_string())
                }
            }
            "quarantine" => {
                let id = id.ok_or_else(|| "缺少私有回收区 id".to_string())?;
                quarantine()
                    .restore(&id)
                    .map(|p| p.to_string_lossy().into_owned())
                    .map_err(|e| e.to_string())
            }
            other => Err(format!("未知的删除类型：{other}")),
        }
    })
    .await
    .map_err(|e| e.to_string())?
}

/// 清空回收区里的一项（不可撤销）。
#[tauri::command]
async fn purge_quarantine(id: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        quarantine().purge(&id).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// 就地重命名。
#[tauri::command]
async fn rename_path(path: String, new_name: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let src = std::path::Path::new(&path);
        let parent = src.parent().ok_or_else(|| "无法重命名根目录".to_string())?;
        if new_name.trim().is_empty() || new_name.contains(['\\', '/']) {
            return Err("名称不能为空，也不能包含路径分隔符".to_string());
        }
        let target = parent.join(&new_name);
        if target.exists() {
            return Err(format!("目标已存在：{}", target.display()));
        }
        std::fs::rename(src, &target).map_err(|e| e.to_string())?;
        Ok(target.to_string_lossy().into_owned())
    })
    .await
    .map_err(|e| e.to_string())?
}

fn mime_of(ext: &str) -> Option<&'static str> {
    match ext.to_ascii_lowercase().as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        "bmp" => Some("image/bmp"),
        "svg" => Some("image/svg+xml"),
        "ico" => Some("image/x-icon"),
        "avif" => Some("image/avif"),
        _ => None,
    }
}

/// 手写 base64：避免为一个编码再引一个依赖。
fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;

        out.push(TABLE[(n >> 18) as usize & 63] as char);
        out.push(TABLE[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// 读取图片并返回 data URL（超过上限或非图片返回 None）。
#[tauri::command]
async fn read_image_data_url(
    path: String,
    max_bytes: Option<usize>,
) -> Result<Option<String>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let limit = max_bytes.unwrap_or(8 * 1024 * 1024);
        let p = std::path::Path::new(&path);
        let ext = p.extension().and_then(|s| s.to_str()).unwrap_or("");
        let Some(mime) = mime_of(ext) else {
            return Ok(None);
        };
        let meta = std::fs::metadata(p).map_err(|e| e.to_string())?;
        if meta.len() as usize > limit {
            return Ok(None);
        }
        let bytes = std::fs::read(p).map_err(|e| e.to_string())?;
        Ok(Some(format!("data:{mime};base64,{}", base64_encode(&bytes))))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// 读取文本前缀用于快速预览（最多 64KB，UTF-8 边界截断）。
///
/// 内置预览只认识文本/图片；其它二进制格式交给插件：清单里 `contributes.previews`
/// 声明扩展名与命令，命令返回 `{ "text": "..." }`。
#[tauri::command]
async fn read_preview(
    state: State<'_, AppState>,
    path: String,
    max_bytes: Option<usize>,
) -> Result<PreviewDto, String> {
    let preview_path = path.clone();
    let base = tauri::async_runtime::spawn_blocking(move || {
        vfs::preview::read_text_prefix(
            std::path::Path::new(&preview_path),
            max_bytes.unwrap_or(64 * 1024),
        )
        .map(|p| PreviewDto {
            text: p.text,
            truncated: p.truncated,
            is_binary: p.is_binary,
            provider: None,
        })
        .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())??;

    if !base.is_binary {
        return Ok(base);
    }
    let extension = std::path::Path::new(&path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_string();
    if extension.is_empty() {
        return Ok(base);
    }

    let host = state.plugins.lock().map_err(|e| e.to_string())?;
    let Some((plugin, command)) = host.preview_provider(&extension) else {
        return Ok(base);
    };
    match host.invoke(&plugin, &command, Some(std::path::Path::new(&path))) {
        Ok(value) => {
            let text = value
                .get("text")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .or_else(|| {
                    value
                        .get("markdown")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string())
                })
                .unwrap_or_else(|| value.to_string());
            Ok(PreviewDto {
                text,
                truncated: false,
                is_binary: false,
                provider: Some(format!("{plugin}/{command}")),
            })
        }
        Err(e) => Ok(PreviewDto {
            text: format!("二进制文件；插件预览失败：{e}"),
            truncated: false,
            is_binary: true,
            provider: Some(format!("{plugin}/{command}")),
        }),
    }
}

/// 目录时间戳：用于低成本检测"目录内容是否变了"（新增/删除/改名会更新目录 mtime）。
// 同步命令显式放到后台线程池：Tauri 2 的非 async 命令默认在主线程执行，碰 IO 会冻结界面。
#[tauri::command(async)]
fn dir_stamp(path: String) -> Result<i64, String> {
    let meta = std::fs::metadata(&path).map_err(|e| e.to_string())?;
    let mtime = meta.modified().map_err(|e| e.to_string())?;
    vfs::entry::to_unix_ms(mtime).ok_or_else(|| "无法转换时间戳".to_string())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TransferSnapshot {
    id: u64,
    state: String,
    done: u64,
    total: Option<u64>,
    path: Option<String>,
    error: Option<String>,
    skipped: Vec<String>,
}

fn refresh(entry: &mut TransferEntry) {
    while let Ok(event) = entry.transfer.events.try_recv() {
        match event {
            Event::Started { total, .. } => {
                entry.total = total;
                entry.state = "running".into();
            }
            Event::Progress { done, total, .. } => {
                entry.done = done;
                entry.total = total;
            }
            Event::Retrying { attempt, .. } => entry.state = format!("retry-{attempt}"),
            Event::Done { path, skipped, .. } => {
                entry.state = "done".into();
                entry.path = Some(path.to_string_lossy().into_owned());
                entry.done = entry.total.unwrap_or(entry.done);
                entry.skipped = skipped;
            }
            Event::Skipped { path, .. } => {
                entry.state = "skipped".into();
                entry.path = Some(path.to_string_lossy().into_owned());
            }
            Event::Cancelled { .. } => entry.state = "cancelled".into(),
            Event::Failed { error, .. } => {
                entry.state = "failed".into();
                entry.error = Some(error);
            }
        }
    }
}

fn snapshot(id: u64, entry: &mut TransferEntry) -> TransferSnapshot {
    refresh(entry);
    TransferSnapshot {
        id,
        state: entry.state.clone(),
        done: entry.done,
        total: entry.total,
        path: entry.path.clone(),
        error: entry.error.clone(),
        skipped: entry.skipped.clone(),
    }
}

/// 把一个源路径按已确定的冲突策略提交给统一传输引擎。
///
/// 剪贴板粘贴、拖入、拖出后的落点全部走这里，不允许在命令层另写复制循环。
/// `mode` 为 `move`（剪切）或其它（复制）。返回 `None` 表示冲突策略要求跳过。
fn submit_path(
    engine: &Engine,
    transfers: &Arc<Mutex<HashMap<u64, TransferEntry>>>,
    src: PathBuf,
    dst_dir: &std::path::Path,
    mode: &str,
    conflict: XConflict,
) -> Result<Option<u64>, String> {
    let name = src
        .file_name()
        .ok_or_else(|| "源路径没有文件名".to_string())?
        .to_os_string();

    let task = if mode == "move" {
        let Some(dst) = transfer::resolve_target(dst_dir, &name, conflict)? else {
            return Ok(None);
        };
        engine
            .start_move(transfer::MoveSpec {
                src,
                dst,
                verify: false,
                force_two_phase: false,
            })
            .map_err(|e| e.to_string())?
    } else if src.is_dir() {
        // 目录复制沿用既有语义：把源目录内容合并进目标目录。
        engine
            .start_tree(TreeSpec {
                src,
                dst: dst_dir.to_path_buf(),
                conflict,
                verify: false,
                resume: true,
            })
            .map_err(|e| e.to_string())?
    } else {
        let mut spec = Spec::new(src, dst_dir.to_path_buf());
        spec.conflict = conflict;
        spec.verify = false;
        engine.start(spec).map_err(|e| e.to_string())?
    };

    let id = task.id;
    transfers
        .lock()
        .map_err(|e| e.to_string())?
        .insert(
            id,
            TransferEntry {
                transfer: task,
                state: "queued".into(),
                done: 0,
                total: None,
                path: None,
                error: None,
                skipped: Vec::new(),
            },
        );
    Ok(Some(id))
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PasteResult {
    /// true 表示存在冲突且策略是询问：本次没有启动任何任务。
    ask_required: bool,
    /// 与目标同名的源路径（供 UI 展示并让用户选择策略）。
    conflicts: Vec<String>,
    task_ids: Vec<u64>,
}

/// 粘贴/投放统一入口：四种冲突策略（ask/overwrite/skip/rename）。
///
/// `ask` 且确有冲突时不启动任务，返回冲突列表；UI 让用户选择后带具体策略重试。
// 同步命令显式放到后台线程池：Tauri 2 的非 async 命令默认在主线程执行，碰 IO 会冻结界面。
#[tauri::command(async)]
fn paste_paths(
    state: State<'_, AppState>,
    paths: Vec<String>,
    dst_dir: String,
    mode: Option<String>,
    policy: Option<String>,
) -> Result<PasteResult, String> {
    let dst = PathBuf::from(&dst_dir);
    if !dst.is_dir() {
        return Err("目标不是文件夹".into());
    }
    let mode = mode.unwrap_or_else(|| "copy".into());
    let policy = ConflictPolicy::parse(policy.as_deref().unwrap_or("ask"));

    if policy == ConflictPolicy::Ask {
        let conflicts: Vec<String> = paths
            .iter()
            .filter(|p| {
                PathBuf::from(p)
                    .file_name()
                    .map(|name| dst.join(name).exists())
                    .unwrap_or(false)
            })
            .cloned()
            .collect();
        if !conflicts.is_empty() {
            return Ok(PasteResult {
                ask_required: true,
                conflicts,
                task_ids: Vec::new(),
            });
        }
    }

    let conflict = policy.concrete().unwrap_or(XConflict::Rename);
    let mut task_ids = Vec::new();
    for path in paths {
        if let Some(id) = submit_path(
            &state.engine,
            &state.transfers,
            PathBuf::from(path),
            &dst,
            &mode,
            conflict,
        )? {
            task_ids.push(id);
        }
    }
    Ok(PasteResult {
        ask_required: false,
        conflicts: Vec::new(),
        task_ids,
    })
}

// 同步命令显式放到后台线程池：Tauri 2 的非 async 命令默认在主线程执行，碰 IO 会冻结界面。
#[tauri::command(async)]
fn open_path(path: String) -> Result<(), String> {
    shell::open_path(std::path::Path::new(&path)).map_err(|e| e.to_string())
}

// ---------------- 全盘秒搜（MFT） ----------------
//
// 三条更新路径：
// - 全量（UAC 一次）：提权子进程枚举 MFT；
// - 离线补读（UAC 一次，数秒）：提权子进程从上次记下的 USN 位置读日志，日志失效时自动退回全量；
// - 在线增量（普通权限）：监视已索引的盘根，事件 1 秒一批应用到内存索引，脏了每分钟落盘一次。

struct MftState {
    loaded: std::sync::Once,
    drives: std::sync::RwLock<Vec<mft::MftIndex>>,
    building: std::sync::atomic::AtomicBool,
    live_started: std::sync::Once,
    watch: Option<Arc<watch::WatchService>>,
    /// 在线增量累计应用的变化数（界面显示用）。
    live_applied: AtomicU64,
    /// 设置页开关：关闭时丢弃监视事件（索引只靠“同步”更新）。
    live_enabled: std::sync::atomic::AtomicBool,
}

impl MftState {
    fn new(watch: Option<Arc<watch::WatchService>>) -> Self {
        Self {
            loaded: std::sync::Once::new(),
            drives: std::sync::RwLock::new(Vec::new()),
            building: std::sync::atomic::AtomicBool::new(false),
            live_started: std::sync::Once::new(),
            watch,
            live_applied: AtomicU64::new(0),
            live_enabled: std::sync::atomic::AtomicBool::new(true),
        }
    }
}

fn mft_dir() -> PathBuf {
    app_local_dir().join("mft")
}

fn mft_file(letter: char) -> PathBuf {
    mft_dir().join(format!("{letter}.mft"))
}

/// 补读一个盘；没有旧索引或日志失效时全量重建。返回说明文字。
fn mft_sync_one(letter: char, full: bool, out: &Path) -> Result<String, String> {
    let file = out.join(format!("{letter}.mft"));
    if !full {
        if let Ok(mut idx) = mft::MftIndex::load(&file) {
            match mft::catch_up(&mut idx, letter)? {
                mft::CatchUp::Applied(n) => {
                    idx.save(&file)?;
                    return Ok(format!("{letter}: 补读 {n} 条改动"));
                }
                mft::CatchUp::NeedRebuild(why) => {
                    let idx = mft::build(letter)?;
                    idx.save(&file)?;
                    return Ok(format!("{letter}: {why}，已全量重建"));
                }
            }
        }
    }
    let idx = mft::build(letter)?;
    idx.save(&file)?;
    Ok(format!("{letter}: 全量 {} 项", idx.len()))
}

/// 提权子进程：`--mft-dump <sync|full> <盘符…> <输出目录>`。每盘结果写 `<盘>.ok` / `<盘>.err`。
fn mft_dump_main() -> Option<i32> {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) != Some("--mft-dump") || args.len() < 5 {
        return None;
    }
    let full = args[2] == "full";
    let out = PathBuf::from(&args[args.len() - 1]);
    let mut failed = 0;
    for d in &args[3..args.len() - 1] {
        let Some(letter) = d.chars().next() else { continue };
        match mft_sync_one(letter, full, &out) {
            Ok(msg) => {
                let _ = std::fs::write(out.join(format!("{letter}.ok")), msg);
            }
            Err(e) => {
                let _ = std::fs::write(out.join(format!("{letter}.err")), e);
                failed += 1;
            }
        }
    }
    Some(failed)
}

fn mft_load_dir() -> Vec<mft::MftIndex> {
    let mut list = Vec::new();
    if let Ok(rd) = std::fs::read_dir(mft_dir()) {
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().and_then(|x| x.to_str()) == Some("mft") {
                if let Ok(idx) = mft::MftIndex::load(&p) {
                    list.push(idx);
                }
            }
        }
    }
    list.sort_by(|a, b| a.root().cmp(b.root()));
    list
}

fn mft_ensure_loaded(m: &Arc<MftState>) {
    m.loaded.call_once(|| {
        let list = mft_load_dir();
        if let Ok(mut w) = m.drives.write() {
            *w = list;
        }
    });
    mft_start_live(m);
}

/// 在线增量：监视每个已索引盘根，变化 1 秒一批应用；脏索引每分钟落盘（落盘时压实）。
fn mft_start_live(m: &Arc<MftState>) {
    let Some(watch) = m.watch.clone() else { return };
    let roots: Vec<String> = m
        .drives
        .read()
        .map(|d| d.iter().map(|i| i.root().to_string()).collect())
        .unwrap_or_default();
    if roots.is_empty() {
        return;
    }
    // 盘根监视可重复注册（新建索引的盘也要加上）。
    for r in &roots {
        let _ = watch.watch_tree(Path::new(r));
    }
    let m2 = m.clone();
    m.live_started.call_once(move || {
        let rx = watch.subscribe();
        let _ = std::thread::Builder::new()
            .name("ae-mft-live".into())
            .spawn(move || mft_live_loop(m2, rx));
    });
}

fn mft_live_loop(m: Arc<MftState>, rx: std::sync::mpsc::Receiver<watch::Change>) {
    let mut changed: Vec<PathBuf> = Vec::new();
    let mut removed: Vec<PathBuf> = Vec::new();
    let mut last_flush = std::time::Instant::now();
    let mut last_save = std::time::Instant::now();
    loop {
        match rx.recv_timeout(Duration::from_millis(300)) {
            Ok(c) => {
                match c.kind {
                    watch::ChangeKind::Removed => removed.push(c.path),
                    _ => changed.push(c.path),
                }
                // 突发大量事件（解压、npm install）时限制单批规模，避免长时间持写锁。
                if changed.len() + removed.len() < 20_000 {
                    continue;
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
        }
        if !m.live_enabled.load(Ordering::Relaxed) {
            changed.clear();
            removed.clear();
        }
        if (!changed.is_empty() || !removed.is_empty())
            && last_flush.elapsed() >= Duration::from_secs(1)
        {
            changed.sort();
            changed.dedup();
            removed.sort();
            removed.dedup();
            if let Ok(mut drives) = m.drives.write() {
                let mut n = 0;
                for idx in drives.iter_mut() {
                    n += idx.apply_paths(&changed, &removed);
                }
                m.live_applied.fetch_add(n as u64, Ordering::Relaxed);
            }
            changed.clear();
            removed.clear();
            last_flush = std::time::Instant::now();
        }
        if last_save.elapsed() >= Duration::from_secs(60) {
            mft_save_dirty(&m);
            last_save = std::time::Instant::now();
        }
    }
}

fn mft_save_dirty(m: &MftState) {
    if m.building.load(Ordering::Acquire) {
        return;
    }
    let Ok(drives) = m.drives.read() else { return };
    for idx in drives.iter().filter(|i| i.is_dirty()) {
        if let Some(letter) = idx.root().chars().next() {
            let _ = idx.save(&mft_file(letter));
        }
    }
}

/// 本机本地盘符（固定盘）。非 NTFS 的会在导出时报错并跳过。
fn ntfs_drives() -> Vec<char> {
    let mut out = Vec::new();
    for c in 'A'..='Z' {
        let root = format!("{c}:\\");
        let p = std::path::Path::new(&root);
        // 先用 GetDriveType 排除网络盘/U 盘（瞬时），再探测存在（避免碰慢速介质）。
        if platform::classify(p) != platform::PathClass::Local || !p.exists() {
            continue;
        }
        out.push(c);
    }
    out
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct MftDrive {
    root: String,
    count: usize,
    built_at_ms: i64,
    synced_at_ms: i64,
    /// 能否离线补读（建索引时卷启用了 USN 日志）。
    journal: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct MftStatusDto {
    elevated: bool,
    building: bool,
    live: bool,
    live_applied: u64,
    drives: Vec<MftDrive>,
    available: Vec<String>,
}

fn mft_status_of(m: &Arc<MftState>) -> Result<MftStatusDto, String> {
    mft_ensure_loaded(m);
    let drives = m
        .drives
        .read()
        .map_err(|e| e.to_string())?
        .iter()
        .map(|i| MftDrive {
            root: i.root().to_string(),
            count: i.len(),
            built_at_ms: i.built_at_ms,
            synced_at_ms: i.synced_at_ms,
            journal: i.journal_id != 0,
        })
        .collect();
    Ok(MftStatusDto {
        elevated: mft::is_elevated(),
        building: m.building.load(Ordering::Acquire),
        live: m.watch.is_some() && m.live_enabled.load(Ordering::Relaxed),
        live_applied: m.live_applied.load(Ordering::Relaxed),
        drives,
        available: ntfs_drives().into_iter().map(|c| format!("{c}:")).collect(),
    })
}

#[tauri::command(async)]
fn mft_status(state: State<'_, AppState>) -> Result<MftStatusDto, String> {
    mft_status_of(&state.mft)
}

/// 建立 / 同步全盘索引。`mode`：`sync`（默认，补读 USN，失效时自动全量）或 `full`。
/// 未提权时弹一次 UAC，由提权子进程处理；主程序始终普通权限。
#[tauri::command]
async fn mft_build(
    state: State<'_, AppState>,
    drives: Option<Vec<String>>,
    mode: Option<String>,
) -> Result<MftStatusDto, String> {
    let m = state.mft.clone();
    if m.building.swap(true, Ordering::AcqRel) {
        return Err("全盘索引正在处理".into());
    }
    let full = mode.as_deref() == Some("full");
    let letters: Vec<char> = match drives {
        Some(d) if !d.is_empty() => d.iter().filter_map(|s| s.chars().next()).collect(),
        _ => ntfs_drives(),
    };
    let m2 = m.clone();
    let result = tauri::async_runtime::spawn_blocking(move || -> Result<String, String> {
        let dir = mft_dir();
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        // 先把在线增量落盘，子进程在最新文件上补读。
        if let Ok(drives) = m2.drives.read() {
            for idx in drives.iter().filter(|i| i.is_dirty()) {
                if let Some(l) = idx.root().chars().next() {
                    let _ = idx.save(&mft_file(l));
                }
            }
        }
        for c in &letters {
            let _ = std::fs::remove_file(dir.join(format!("{c}.err")));
            let _ = std::fs::remove_file(dir.join(format!("{c}.ok")));
        }
        if mft::is_elevated() {
            for c in &letters {
                match mft_sync_one(*c, full, &dir) {
                    Ok(msg) => {
                        let _ = std::fs::write(dir.join(format!("{c}.ok")), msg);
                    }
                    Err(e) => {
                        let _ = std::fs::write(dir.join(format!("{c}.err")), e);
                    }
                }
            }
        } else {
            let mut args = vec![
                "--mft-dump".to_string(),
                if full { "full" } else { "sync" }.to_string(),
            ];
            args.extend(letters.iter().map(|c| c.to_string()));
            args.push(dir.display().to_string());
            shell::run_self_elevated(&args, Duration::from_secs(600))
                .map_err(|e| e.to_string())?;
        }
        let read = |ext: &str| -> Vec<String> {
            letters
                .iter()
                .filter_map(|c| std::fs::read_to_string(dir.join(format!("{c}.{ext}"))).ok())
                .collect()
        };
        let (oks, errs) = (read("ok"), read("err"));
        let list = mft_load_dir();
        m2.loaded.call_once(|| {});
        *m2.drives.write().map_err(|e| e.to_string())? = list;
        if errs.is_empty() {
            Ok(oks.join("；"))
        } else {
            Err(errs.join("；"))
        }
    })
    .await
    .map_err(|e| e.to_string());
    m.building.store(false, Ordering::Release);
    let summary = result??;
    mft_start_live(&m);
    let _ = summary;
    mft_status_of(&m)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct MftHitDto {
    path: String,
    name: String,
    is_dir: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct MftSearchDto {
    hits: Vec<MftHitDto>,
    total: usize,
    elapsed_ms: u64,
    indexed: usize,
}

/// 在全部已加载的盘里查询；`scope` 给出时只返回该路径下的结果。
#[tauri::command(async)]
fn mft_search(
    state: State<'_, AppState>,
    query: String,
    include_hidden: Option<bool>,
    scope: Option<String>,
    limit: Option<usize>,
) -> Result<MftSearchDto, String> {
    mft_ensure_loaded(&state.mft);
    let t = std::time::Instant::now();
    let limit = limit.unwrap_or(500).clamp(1, 5000);
    let scope = scope.map(|s| format!("{}\\", s.to_lowercase().trim_end_matches('\\')));
    let drives = state.mft.drives.read().map_err(|e| e.to_string())?;
    let mut hits = Vec::new();
    let mut total = 0;
    let mut indexed = 0;
    for idx in drives.iter() {
        indexed += idx.len();
        if let Some(sc) = &scope {
            if !sc.starts_with(&idx.root().to_lowercase()) {
                continue;
            }
        }
        let want = if scope.is_some() { limit * 20 } else { limit };
        let (h, n) = idx.query(&query, include_hidden.unwrap_or(false), want);
        if scope.is_none() {
            total += n;
        }
        for hit in h {
            let p = hit.path.display().to_string();
            if let Some(sc) = &scope {
                if !p.to_lowercase().starts_with(sc.as_str()) {
                    continue;
                }
            }
            if hits.len() < limit {
                hits.push(MftHitDto { path: p, name: hit.name, is_dir: hit.is_dir });
            }
        }
    }
    if scope.is_some() {
        total = hits.len();
    }
    Ok(MftSearchDto {
        hits,
        total,
        elapsed_ms: t.elapsed().as_millis() as u64,
        indexed,
    })
}

// ---------------- 设置 ----------------

/// 注册（或替换）全局热键：先注销旧的，再注册新的；失败记录原因供设置页显示。
fn apply_hotkey(state: &AppState, app: &tauri::AppHandle, spec: &str) -> Option<String> {
    use tauri::Manager;
    let mut slot = match state.hotkey.lock() {
        Ok(g) => g,
        Err(e) => return Some(e.to_string()),
    };
    slot.0 = None; // 先注销，才能重新注册同一组合
    let spec = spec.trim();
    if spec.is_empty() || spec.eq_ignore_ascii_case("off") {
        slot.1 = None;
        return None;
    }
    let Some(w) = app.get_webview_window("main") else {
        slot.1 = Some("主窗口不存在".into());
        return slot.1.clone();
    };
    let summon = Box::new(move || {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    });
    match shell::hotkey::register(spec, summon) {
        Ok(h) => {
            slot.0 = Some(h);
            slot.1 = None;
        }
        Err(e) => slot.1 = Some(e.to_string()),
    }
    slot.1.clone()
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SettingsDto {
    version: String,
    hotkey: String,
    hotkey_active: bool,
    hotkey_error: Option<String>,
    mft_live: bool,
    portable: bool,
    config_dir: String,
    cache_dir: String,
    elevated: bool,
    exe: String,
    autostart: bool,
    /// 启动项存在但指向别处（程序被移动过）。
    autostart_stale: bool,
    /// 文件夹打开方式：off / menu / default。
    folder_mode: String,
}

fn settings_of(state: &AppState) -> Result<SettingsDto, String> {
    let (hotkey, mft_live) = {
        let p = state.prefs.lock().map_err(|e| e.to_string())?;
        (p.data().hotkey.clone(), p.data().mft_live)
    };
    let (active, err) = state
        .hotkey
        .lock()
        .map(|g| (g.0.is_some(), g.1.clone()))
        .unwrap_or((false, None));
    Ok(SettingsDto {
        version: env!("CARGO_PKG_VERSION").to_string(),
        hotkey,
        hotkey_active: active,
        hotkey_error: err,
        mft_live,
        portable: portable_root().is_some(),
        config_dir: roaming_dir().display().to_string(),
        cache_dir: app_local_dir().display().to_string(),
        elevated: mft::is_elevated(),
        exe: std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_default(),
        autostart: std::env::current_exe()
            .map(|e| shell::autostart::is_enabled_for(&e))
            .unwrap_or(false),
        folder_mode: shell::folder_handler::mode().to_string(),
        autostart_stale: shell::autostart::registered().is_some()
            && !std::env::current_exe()
                .map(|e| shell::autostart::is_enabled_for(&e))
                .unwrap_or(false),
    })
}

#[tauri::command(async)]
fn settings_get(state: State<'_, AppState>) -> Result<SettingsDto, String> {
    settings_of(&state)
}

/// 修改全局热键：立即重新注册；组合被占用时保留设置并返回错误说明。
#[tauri::command(async)]
fn settings_set_hotkey(
    state: State<'_, AppState>,
    app: tauri::AppHandle,
    spec: String,
) -> Result<SettingsDto, String> {
    let spec = spec.trim().to_string();
    if !spec.is_empty()
        && !spec.eq_ignore_ascii_case("off")
        && shell::hotkey::parse(&spec).is_none()
    {
        return Err(format!("无法识别的热键：{spec}（需要修饰键，如 Ctrl+Alt+E、Win+Shift+F）"));
    }
    {
        let mut p = state.prefs.lock().map_err(|e| e.to_string())?;
        if p.set_hotkey(&spec) {
            p.save()?;
        }
    }
    apply_hotkey(&state, &app, &spec);
    settings_of(&state)
}

#[tauri::command(async)]
fn settings_set_mft_live(state: State<'_, AppState>, on: bool) -> Result<SettingsDto, String> {
    {
        let mut p = state.prefs.lock().map_err(|e| e.to_string())?;
        if p.set_mft_live(on) {
            p.save()?;
        }
    }
    state.mft.live_enabled.store(on, Ordering::Relaxed);
    if on {
        mft_start_live(&state.mft);
    }
    settings_of(&state)
}

/// 开机启动开关（当前用户启动项，带 --background 后台待命）。只由用户在设置页操作。
#[tauri::command(async)]
fn settings_set_autostart(state: State<'_, AppState>, on: bool) -> Result<SettingsDto, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    shell::autostart::set(on, &exe).map_err(|e| e.to_string())?;
    settings_of(&state)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct OpenRequest {
    path: String,
    is_dir: bool,
}

/// 取走待打开的外部路径（前端每 500ms 轮询一次，空队列几乎零开销）。
#[tauri::command(async)]
fn take_open_requests(state: State<'_, AppState>) -> Vec<OpenRequest> {
    let list: Vec<String> = state
        .open_queue
        .lock()
        .map(|mut q| std::mem::take(&mut *q))
        .unwrap_or_default();
    list.into_iter()
        .map(|p| {
            let p = p.trim_matches('"').to_string();
            let is_dir = std::path::Path::new(&p).is_dir();
            OpenRequest { path: p, is_dir }
        })
        .collect()
}

/// 文件夹打开方式：off / menu / default（只写 HKCU，可完全还原）。
#[tauri::command(async)]
fn settings_set_folder_mode(state: State<'_, AppState>, mode: String) -> Result<SettingsDto, String> {
    if !matches!(mode.as_str(), "off" | "menu" | "default") {
        return Err(format!("未知选项：{mode}"));
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    shell::folder_handler::set_mode(&mode, &exe).map_err(|e| e.to_string())?;
    settings_of(&state)
}

/// 在目录中打开终端：优先 Windows Terminal（wt.exe），没有则 PowerShell。进程完全分离，不等待。
#[tauri::command(async)]
fn open_terminal(path: String) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    const DETACHED: u32 = 0x0000_0008 | 0x0000_0200; // DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP
    let dir = PathBuf::from(&path);
    if !dir.is_dir() {
        return Err("目录不存在".into());
    }
    let wt = std::process::Command::new("wt.exe")
        .args(["-d", &path])
        .creation_flags(DETACHED)
        .spawn();
    if wt.is_ok() {
        return Ok(());
    }
    std::process::Command::new("powershell.exe")
        .args(["-NoExit", "-NoLogo"])
        .current_dir(&dir)
        .creation_flags(0x0000_0010) // CREATE_NEW_CONSOLE
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("打开终端失败：{e}"))
}

/// 在资源管理器中打开数据目录（config / cache）。
#[tauri::command(async)]
fn open_data_dir(which: String) -> Result<(), String> {
    let dir = if which == "cache" { app_local_dir() } else { roaming_dir() };
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    shell::open_path(&dir).map_err(|e| e.to_string())
}

// ---------------- 压缩包 ----------------

/// 打开包内文件：解压到缓存目录（按压缩包路径分目录）后用默认程序打开。
#[tauri::command]
async fn archive_open(state: State<'_, AppState>, path: String) -> Result<String, String> {
    let (arc, inner) = archive::split_virtual(&path).ok_or("不是压缩包内路径")?;
    let dest = app_local_dir()
        .join("archive-open")
        .join(format!("{:016x}", hash_path(&arc.to_string_lossy().to_lowercase())));
    let out = run_in_pool(state.scheduler.clone(), ResourceClass::Index, Duration::from_secs(120), move || {
        archive::extract_one(&arc, &inner, &dest)
    })
    .await?;
    shell::open_path(&out).map_err(|e| e.to_string())?;
    Ok(out.display().to_string())
}

/// 整包解压：`mode` = folder（解压到同名文件夹，重名自动加序号）| here（解压到压缩包所在目录）。返回目标目录。
#[tauri::command]
async fn archive_extract(state: State<'_, AppState>, path: String, mode: String) -> Result<String, String> {
    let arc = PathBuf::from(&path);
    let parent = arc.parent().ok_or("无效路径")?.to_path_buf();
    let dest = if mode == "here" {
        parent
    } else {
        let mut stem = arc.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "解压".into());
        if stem.to_lowercase().ends_with(".tar") {
            stem.truncate(stem.len() - 4);
        }
        let mut d = parent.join(&stem);
        let mut n = 2;
        while d.exists() {
            d = parent.join(format!("{stem} ({n})"));
            n += 1;
        }
        d
    };
    let d2 = dest.clone();
    run_in_pool(state.scheduler.clone(), ResourceClass::Transfer, Duration::from_secs(3600), move || {
        archive::extract_all(&arc, &d2)
    })
    .await?;
    Ok(dest.display().to_string())
}

/// 解压包内选中项（文件或文件夹，保持相对结构）到 `dest`；`dest` 为空时放到压缩包所在目录。
#[tauri::command]
async fn archive_extract_items(
    state: State<'_, AppState>,
    paths: Vec<String>,
    dest: Option<String>,
) -> Result<String, String> {
    let first = paths.first().ok_or("没有选中项")?;
    let (arc, _) = archive::split_virtual(first).ok_or("不是压缩包内路径")?;
    let dest = dest
        .map(PathBuf::from)
        .unwrap_or_else(|| arc.parent().map(Path::to_path_buf).unwrap_or_default());
    let d2 = dest.clone();
    run_in_pool(state.scheduler.clone(), ResourceClass::Transfer, Duration::from_secs(3600), move || {
        let all = archive::list(&arc)?;
        for p in &paths {
            let (_, inner) = archive::split_virtual(p).ok_or("不是压缩包内路径")?;
            let base = inner.rsplit_once('/').map(|(b, _)| format!("{b}/")).unwrap_or_default();
            let prefix = format!("{inner}/");
            let files: Vec<&archive::ArcEntry> = all
                .iter()
                .filter(|e| !e.is_dir && (e.path == inner || e.path.starts_with(&prefix)))
                .collect();
            for e in files {
                let rel = e.path.strip_prefix(&base).unwrap_or(&e.path);
                let target_dir = match rel.rsplit_once('/') {
                    Some((d, _)) => d2.join(d.replace('/', "\\")),
                    None => d2.clone(),
                };
                archive::extract_one(&arc, &e.path, &target_dir)?;
            }
        }
        Ok(())
    })
    .await?;
    Ok(dest.display().to_string())
}

// ---------------- 内容搜索（移植自 Waydir，见 crates/search） ----------------

struct ContentSearch {
    hits: Mutex<Vec<search::Hit>>,
    done: std::sync::atomic::AtomicBool,
    scanned: AtomicU64,
    error: Mutex<Option<String>>,
    cancel: task::Cancel,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ContentSnapshot {
    hits: Vec<search::Hit>,
    next: usize,
    done: bool,
    scanned: u64,
    error: Option<String>,
}

/// 在 `root` 下按文件内容搜索（后台 Index 池，可取消，最多 2000 条）。
#[tauri::command(async)]
fn content_search_start(
    state: State<'_, AppState>,
    root: String,
    query: String,
    include_hidden: Option<bool>,
) -> Result<u64, String> {
    if query.trim().chars().count() < 2 {
        return Err("内容搜索至少输入 2 个字符".into());
    }
    let id = state.search_seq.fetch_add(1, Ordering::Relaxed);
    let job = Arc::new(ContentSearch {
        hits: Mutex::new(Vec::new()),
        done: std::sync::atomic::AtomicBool::new(false),
        scanned: AtomicU64::new(0),
        error: Mutex::new(None),
        cancel: task::Cancel::new(),
    });
    state.content_searches.lock().map_err(|e| e.to_string())?.insert(id, job.clone());
    let mut opts = search::Options::new(query);
    opts.content = true;
    opts.include_hidden = include_hidden.unwrap_or(false);
    let rootp = PathBuf::from(root);
    let j = job.clone();
    state
        .scheduler
        .submit(ResourceClass::Index, Priority::Background, move |_c: &task::Cancel, _p: &task::ProgressSink| {
            let res = search::search(&rootp, &opts, &j.cancel, |h| {
                if let Ok(mut v) = j.hits.lock() {
                    v.push(h);
                }
            });
            match res {
                Ok(stats) => j.scanned.store(stats.scanned, Ordering::Relaxed),
                Err(e) => {
                    if let Ok(mut g) = j.error.lock() {
                        *g = Some(e);
                    }
                }
            }
            j.done.store(true, Ordering::Release);
            Ok(())
        })
        .map_err(|e| e.to_string())?;
    Ok(id)
}

#[tauri::command(async)]
fn content_search_poll(state: State<'_, AppState>, id: u64, since: Option<usize>) -> Result<ContentSnapshot, String> {
    let job = state
        .content_searches
        .lock()
        .map_err(|e| e.to_string())?
        .get(&id)
        .cloned()
        .ok_or_else(|| format!("搜索任务不存在：{id}"))?;
    let since = since.unwrap_or(0);
    let (hits, next) = {
        let v = job.hits.lock().map_err(|e| e.to_string())?;
        (v.get(since..).map(|s| s.to_vec()).unwrap_or_default(), v.len())
    };
    Ok(ContentSnapshot {
        hits,
        next,
        done: job.done.load(Ordering::Acquire),
        scanned: job.scanned.load(Ordering::Relaxed),
        error: job.error.lock().ok().and_then(|g| g.clone()),
    })
}

#[tauri::command(async)]
fn content_search_cancel(state: State<'_, AppState>, id: u64) {
    if let Ok(mut m) = state.content_searches.lock() {
        if let Some(j) = m.remove(&id) {
            j.cancel.cancel();
        }
    }
}

// ---------------- 颜色标签 ----------------

#[derive(Serialize)]
struct TagDto {
    path: String,
    color: String,
}

#[tauri::command(async)]
fn tags_get(state: State<'_, AppState>) -> Result<Vec<TagDto>, String> {
    let t = state.tags.lock().map_err(|e| e.to_string())?;
    Ok(t.all().into_iter().map(|(path, color)| TagDto { path, color }).collect())
}

/// 给多个路径设置颜色（空串 = 移除）。
#[tauri::command(async)]
fn tags_set(state: State<'_, AppState>, paths: Vec<String>, color: String) -> Result<(), String> {
    let mut t = state.tags.lock().map_err(|e| e.to_string())?;
    let mut changed = false;
    for p in &paths {
        changed |= t.set(p, &color);
    }
    if changed {
        t.save()?;
    }
    Ok(())
}

/// 本程序内重命名/移动后迁移标签（目录连同子项）。
#[tauri::command(async)]
fn tags_move(state: State<'_, AppState>, from: String, to: String) -> Result<usize, String> {
    let mut t = state.tags.lock().map_err(|e| e.to_string())?;
    let n = t.move_path(&from, &to);
    if n > 0 {
        t.save()?;
    }
    Ok(n)
}

// ---------------- 文件夹大小 ----------------

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DirSizeDto {
    bytes: u64,
    files: u64,
    dirs: u64,
    partial: bool,
}

/// 计算文件夹大小（后台 Index 池，单个最多 20 秒，超时返回已统计部分）。
/// 结果按目录修改时间缓存：目录本身有增删会失效（深层改动不会，属已知取舍）。
#[tauri::command]
async fn dir_size(state: State<'_, AppState>, path: String, token: Option<u64>) -> Result<DirSizeDto, String> {
    let key = path.to_lowercase();
    let stamp = std::fs::metadata(&path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);
    if let Ok(cache) = state.dir_sizes.lock() {
        if let Some((s, v)) = cache.get(&key) {
            if *s == stamp && !v.partial {
                return Ok(DirSizeDto { bytes: v.bytes, files: v.files, dirs: v.dirs, partial: false });
            }
        }
    }
    let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    if let (Some(t), Ok(mut m)) = (token, state.dir_size_cancels.lock()) {
        m.insert(t, flag.clone());
    }
    let class = pool_class_for(&path);
    let class = if class == ResourceClass::LocalIo { ResourceClass::Index } else { class };
    let p = PathBuf::from(&path);
    let f2 = flag.clone();
    let result = run_in_pool(state.scheduler.clone(), class, Duration::from_secs(30), move || {
        Ok(ops::dir_size(&p, Duration::from_secs(20), || f2.load(Ordering::Relaxed)))
    })
    .await;
    if let (Some(t), Ok(mut m)) = (token, state.dir_size_cancels.lock()) {
        m.remove(&t);
    }
    let v = result?;
    if let Ok(mut cache) = state.dir_sizes.lock() {
        if cache.len() > 4096 {
            cache.clear();
        }
        cache.insert(key, (stamp, v));
    }
    Ok(DirSizeDto { bytes: v.bytes, files: v.files, dirs: v.dirs, partial: v.partial })
}

#[tauri::command(async)]
fn dir_size_cancel(state: State<'_, AppState>, tokens: Vec<u64>) {
    if let Ok(m) = state.dir_size_cancels.lock() {
        for t in tokens {
            if let Some(f) = m.get(&t) {
                f.store(true, Ordering::Relaxed);
            }
        }
    }
}

/// 系统右键菜单（资源管理器同款，含第三方扩展）。在隔离子进程里弹出，扩展崩溃/挂死不影响主窗口。
/// `x`/`y` 为屏幕物理像素；省略时在鼠标处弹出。返回所选命令的规范动词（取消为 null）。
#[tauri::command]
async fn shell_menu(
    paths: Vec<String>,
    x: Option<i32>,
    y: Option<i32>,
    extended: Option<bool>,
) -> Result<Option<String>, String> {
    let paths: Vec<std::path::PathBuf> = paths.into_iter().map(Into::into).collect();
    let at = x.zip(y);
    tauri::async_runtime::spawn_blocking(move || {
        shell::ctxmenu::show_context_menu(&paths, at, extended.unwrap_or(false))
    })
    .await
    .map_err(|e| e.to_string())?
    .map_err(|e| e.to_string())
}

/// 系统属性对话框（多选为合并属性页），同样在隔离子进程里打开。
#[tauri::command]
async fn shell_properties(paths: Vec<String>) -> Result<(), String> {
    let paths: Vec<std::path::PathBuf> = paths.into_iter().map(Into::into).collect();
    tauri::async_runtime::spawn_blocking(move || shell::ctxmenu::show_properties(&paths))
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())
}

// 同步命令显式放到后台线程池：Tauri 2 的非 async 命令默认在主线程执行，碰 IO 会冻结界面。
#[tauri::command(async)]
fn reveal_path(path: String) -> Result<(), String> {
    shell::reveal_in_explorer(std::path::Path::new(&path)).map_err(|e| e.to_string())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ClipboardDto {
    paths: Vec<String>,
    /// true = 系统剪贴板里的 Preferred DropEffect 为移动（剪切）。
    moving: bool,
}

// 同步命令显式放到后台线程池：Tauri 2 的非 async 命令默认在主线程执行，碰 IO 会冻结界面。
#[tauri::command(async)]
fn clipboard_read() -> Result<ClipboardDto, String> {
    let content = shell::read_clipboard().map_err(|e| e.to_string())?;
    Ok(ClipboardDto {
        paths: content
            .paths
            .into_iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect(),
        moving: content.moving,
    })
}

// 同步命令显式放到后台线程池：Tauri 2 的非 async 命令默认在主线程执行，碰 IO 会冻结界面。
#[tauri::command(async)]
fn clipboard_write_files(paths: Vec<String>, moving: Option<bool>) -> Result<(), String> {
    let paths: Vec<PathBuf> = paths.into_iter().map(PathBuf::from).collect();
    shell::write_clipboard_files_effect(&paths, moving.unwrap_or(false))
        .map_err(|e| e.to_string())
}

/// 拖入的统一入口：按策略直接提交，或把“询问 + 冲突”挂起等 UI 决策。
fn queue_drop(
    engine: &Engine,
    transfers: &Arc<Mutex<HashMap<u64, TransferEntry>>>,
    pending: &Arc<Mutex<Vec<PendingDrop>>>,
    seq: &AtomicU64,
    dir: PathBuf,
    paths: Vec<PathBuf>,
    moving: bool,
    policy: ConflictPolicy,
) {
    if policy == ConflictPolicy::Ask {
        let conflicts: Vec<String> = paths
            .iter()
            .filter(|path| {
                path.file_name()
                    .map(|name| dir.join(name).exists())
                    .unwrap_or(false)
            })
            .map(|path| path.to_string_lossy().into_owned())
            .collect();
        if !conflicts.is_empty() {
            let id = seq.fetch_add(1, Ordering::Relaxed);
            if let Ok(mut queue) = pending.lock() {
                queue.push(PendingDrop {
                    id,
                    paths,
                    dst_dir: dir,
                    moving,
                    conflicts,
                });
            }
            return;
        }
    }
    let conflict = policy.concrete().unwrap_or(XConflict::Rename);
    for path in paths {
        let _ = submit_path(
            engine,
            transfers,
            path,
            &dir,
            if moving { "move" } else { "copy" },
            conflict,
        );
    }
}

// 同步命令显式放到后台线程池：Tauri 2 的非 async 命令默认在主线程执行，碰 IO 会冻结界面。
#[tauri::command(async)]
fn set_drop_zones(state: State<'_, AppState>, zones: Vec<DropZone>) {
    if let Ok(mut guard) = state.drop_zones.lock() {
        *guard = zones;
    }
}

// 同步命令显式放到后台线程池：Tauri 2 的非 async 命令默认在主线程执行，碰 IO 会冻结界面。
#[tauri::command(async)]
fn drop_pending(state: State<'_, AppState>) -> Vec<PendingDropDto> {
    state
        .pending_drops
        .lock()
        .map(|queue| {
            queue
                .iter()
                .map(|drop| PendingDropDto {
                    id: drop.id,
                    paths: drop
                        .paths
                        .iter()
                        .map(|p| p.to_string_lossy().into_owned())
                        .collect(),
                    dst_dir: drop.dst_dir.to_string_lossy().into_owned(),
                    moving: drop.moving,
                    conflicts: drop.conflicts.clone(),
                })
                .collect()
        })
        .unwrap_or_default()
}

// 同步命令显式放到后台线程池：Tauri 2 的非 async 命令默认在主线程执行，碰 IO 会冻结界面。
#[tauri::command(async)]
fn drop_resolve(
    state: State<'_, AppState>,
    id: u64,
    policy: String,
) -> Result<Vec<u64>, String> {
    let drop = {
        let mut queue = state.pending_drops.lock().map_err(|e| e.to_string())?;
        let index = queue
            .iter()
            .position(|drop| drop.id == id)
            .ok_or_else(|| format!("拖入请求不存在：{id}"))?;
        queue.remove(index)
    };
    let conflict = ConflictPolicy::parse(&policy)
        .concrete()
        .unwrap_or(XConflict::Rename);
    let mut ids = Vec::new();
    for path in drop.paths {
        if let Some(task_id) = submit_path(
            &state.engine,
            &state.transfers,
            path,
            &drop.dst_dir,
            if drop.moving { "move" } else { "copy" },
            conflict,
        )? {
            ids.push(task_id);
        }
    }
    Ok(ids)
}

// 同步命令显式放到后台线程池：Tauri 2 的非 async 命令默认在主线程执行，碰 IO 会冻结界面。
#[tauri::command(async)]
fn drop_discard(state: State<'_, AppState>, id: u64) {
    if let Ok(mut queue) = state.pending_drops.lock() {
        queue.retain(|drop| drop.id != id);
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PrefsDto {
    favorites: Vec<prefs::Favorite>,
    history: Vec<String>,
    drop_policy: String,
}

// 同步命令显式放到后台线程池：Tauri 2 的非 async 命令默认在主线程执行，碰 IO 会冻结界面。
#[tauri::command(async)]
fn prefs_get(state: State<'_, AppState>) -> Result<PrefsDto, String> {
    let store = state.prefs.lock().map_err(|e| e.to_string())?;
    let data = store.data();
    Ok(PrefsDto {
        favorites: data.favorites.clone(),
        history: data.history.clone(),
        drop_policy: data.drop_policy.clone(),
    })
}

// 同步命令显式放到后台线程池：Tauri 2 的非 async 命令默认在主线程执行，碰 IO 会冻结界面。
#[tauri::command(async)]
fn favorite_toggle(
    state: State<'_, AppState>,
    path: String,
    name: String,
    kind: String,
    group: Option<String>,
) -> Result<bool, String> {
    let mut store = state.prefs.lock().map_err(|e| e.to_string())?;
    let added = store.toggle_favorite(prefs::Favorite {
        name,
        path,
        kind,
        group: group.unwrap_or_default(),
    });
    store.save()?;
    Ok(added)
}

// 同步命令显式放到后台线程池：Tauri 2 的非 async 命令默认在主线程执行，碰 IO 会冻结界面。
#[tauri::command(async)]
fn favorite_set_group(
    state: State<'_, AppState>,
    path: String,
    group: String,
) -> Result<bool, String> {
    let mut store = state.prefs.lock().map_err(|e| e.to_string())?;
    let changed = store.set_favorite_group(&path, &group);
    if changed {
        store.save()?;
    }
    Ok(changed)
}

// 同步命令显式放到后台线程池：Tauri 2 的非 async 命令默认在主线程执行，碰 IO 会冻结界面。
#[tauri::command(async)]
fn history_clear(state: State<'_, AppState>) -> Result<(), String> {
    let mut store = state.prefs.lock().map_err(|e| e.to_string())?;
    if store.clear_history() {
        store.save()?;
    }
    Ok(())
}

// 同步命令显式放到后台线程池：Tauri 2 的非 async 命令默认在主线程执行，碰 IO 会冻结界面。
#[tauri::command(async)]
fn set_drop_policy(state: State<'_, AppState>, policy: String) -> Result<(), String> {
    let mut store = state.prefs.lock().map_err(|e| e.to_string())?;
    if store.set_drop_policy(&policy) {
        store.save()?;
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RenameRuleDto {
    template: String,
    start: Option<u64>,
    step: Option<u64>,
    width: Option<usize>,
    find: Option<String>,
    replace: Option<String>,
    case: Option<String>,
    keep_ext: Option<bool>,
}

impl From<RenameRuleDto> for rename::Rule {
    fn from(dto: RenameRuleDto) -> Self {
        rename::Rule {
            template: dto.template,
            start: dto.start.unwrap_or(1),
            step: dto.step.unwrap_or(1).max(1),
            width: dto.width.unwrap_or(3).min(12),
            find: dto.find.filter(|s| !s.is_empty()),
            replace: dto.replace.unwrap_or_default(),
            case: match dto.case.as_deref() {
                Some("lower") => rename::CaseMode::Lower,
                Some("upper") => rename::CaseMode::Upper,
                _ => rename::CaseMode::Keep,
            },
            keep_ext: dto.keep_ext.unwrap_or(true),
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct RenamePreviewDto {
    from: String,
    to: String,
    old_name: String,
    new_name: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RenamePairDto {
    from: String,
    to: String,
}

fn rename_items(paths: &[String]) -> Result<Vec<rename::Item>, String> {
    let mut seen = std::collections::HashSet::new();
    let mut items = Vec::with_capacity(paths.len());
    for raw in paths {
        let path = PathBuf::from(raw);
        let key = raw.to_lowercase();
        if !seen.insert(key) {
            return Err(format!("重复的路径：{raw}"));
        }
        let name = path
            .file_name()
            .ok_or_else(|| format!("路径没有文件名：{raw}"))?
            .to_string_lossy()
            .into_owned();
        items.push(rename::Item { path, name });
    }
    Ok(items)
}

fn previews(plan: &rename::Plan) -> Vec<RenamePreviewDto> {
    plan.ops
        .iter()
        .map(|op| RenamePreviewDto {
            from: op.from.to_string_lossy().into_owned(),
            to: op.to.to_string_lossy().into_owned(),
            old_name: op.old_name.clone(),
            new_name: op.new_name.clone(),
        })
        .collect()
}

// 同步命令显式放到后台线程池：Tauri 2 的非 async 命令默认在主线程执行，碰 IO 会冻结界面。
#[tauri::command(async)]
fn batch_rename_preview(
    paths: Vec<String>,
    rule: RenameRuleDto,
) -> Result<Vec<RenamePreviewDto>, String> {
    let items = rename_items(&paths)?;
    let plan = rename::plan(&items, &rule.into())?;
    Ok(previews(&plan))
}

// 同步命令显式放到后台线程池：Tauri 2 的非 async 命令默认在主线程执行，碰 IO 会冻结界面。
#[tauri::command(async)]
fn batch_rename_apply(
    paths: Vec<String>,
    rule: RenameRuleDto,
) -> Result<Vec<RenamePreviewDto>, String> {
    let items = rename_items(&paths)?;
    let plan = rename::plan(&items, &rule.into())?;
    rename::apply(&plan, &task::Cancel::new(), |_, _| {})?;
    Ok(previews(&plan))
}

/// 撤销批量重命名：把新名字改回旧名字（两阶段，支持交换）。
// 同步命令显式放到后台线程池：Tauri 2 的非 async 命令默认在主线程执行，碰 IO 会冻结界面。
#[tauri::command(async)]
fn batch_rename_reverse(pairs: Vec<RenamePairDto>) -> Result<(), String> {
    if pairs.is_empty() {
        return Ok(());
    }
    let plan = rename::Plan {
        ops: pairs
            .iter()
            .map(|pair| rename::Op {
                from: PathBuf::from(&pair.to),
                to: PathBuf::from(&pair.from),
                old_name: PathBuf::from(&pair.to)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                new_name: PathBuf::from(&pair.from)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
            })
            .collect(),
    };
    rename::apply(&plan, &task::Cancel::new(), |_, _| {})
}

/// 缓存类数据（缩略图、索引、私有回收区）。
fn app_local_dir() -> PathBuf {
    portable_root().map(|r| r.join("cache")).unwrap_or_else(|| {
        std::env::var("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|_| std::env::temp_dir())
            .join("AIExplorer")
    })
}

fn hash_path(text: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for byte in text.as_bytes() {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

fn index_key(root: &Path) -> String {
    root.to_string_lossy().to_lowercase()
}

fn index_cache_path(root: &Path) -> PathBuf {
    app_local_dir()
        .join("index")
        .join(format!("{:016x}.json", hash_path(&index_key(root))))
}

fn is_under(path: &Path, root: &Path) -> bool {
    let path = index_key(path);
    let root = index_key(root);
    let root = root.trim_end_matches(['\\', '/']);
    path == root
        || path.starts_with(&format!("{root}\\"))
        || path.starts_with(&format!("{root}/"))
}

/// 取得根目录索引；没有就加载缓存，缓存也没有就在 Index 池后台全量扫描。
fn ensure_index(state: &State<'_, AppState>, root: &Path) -> Result<Arc<IndexShared>, String> {
    let key = index_key(root);
    if let Some(existing) = state
        .indexes
        .lock()
        .map_err(|e| e.to_string())?
        .get(&key)
        .cloned()
    {
        return Ok(existing);
    }

    let cache_path = index_cache_path(root);
    let shared = Arc::new(IndexShared::new(root.to_path_buf(), cache_path.clone()));
    if let Some(loaded) = index::Index::load(root, &cache_path) {
        let len = loaded.len();
        if let Ok(mut guard) = shared.index.lock() {
            *guard = loaded;
        }
        shared.entries.store(len as u64, Ordering::Relaxed);
        shared.ready.store(true, Ordering::Relaxed);
    }
    if let Some(watch) = &state.watch {
        let _ = watch.watch_tree(root);
    }

    {
        let mut map = state.indexes.lock().map_err(|e| e.to_string())?;
        map.insert(key.clone(), shared.clone());
        if map.len() > 4 {
            if let Some(stale) = map.keys().find(|k| **k != key).cloned() {
                map.remove(&stale);
            }
        }
    }

    if !shared.ready.load(Ordering::Relaxed) {
        shared.building.store(true, Ordering::Relaxed);
        let job = shared.clone();
        let root_path = root.to_path_buf();
        let cache = cache_path.clone();
        state
            .scheduler
            .submit(ResourceClass::Index, Priority::Background, move |_c, _p| {
                let mut built = index::Index::new(root_path);
                let result = built.build(&job.cancel, |count| {
                    job.entries.store(count as u64, Ordering::Relaxed);
                });
                match result {
                    Ok(()) => {
                        let len = built.len();
                        let _ = built.save(&cache);
                        if let Ok(mut guard) = job.index.lock() {
                            *guard = built;
                        }
                        job.entries.store(len as u64, Ordering::Relaxed);
                        job.ready.store(true, Ordering::Relaxed);
                    }
                    Err(e) => {
                        if let Ok(mut guard) = job.error.lock() {
                            *guard = Some(e);
                        }
                    }
                }
                job.building.store(false, Ordering::Relaxed);
                Ok(())
            })
            .map_err(|e| {
                shared.building.store(false, Ordering::Relaxed);
                e.to_string()
            })?;
    }

    Ok(shared)
}

// 同步命令显式放到后台线程池：Tauri 2 的非 async 命令默认在主线程执行，碰 IO 会冻结界面。
#[tauri::command(async)]
fn search_start(
    state: State<'_, AppState>,
    root: String,
    query: String,
    include_hidden: Option<bool>,
) -> Result<u64, String> {
    if query.trim().is_empty() {
        return Err("搜索词不能为空".into());
    }
    let root_path = PathBuf::from(root);
    if !root_path.is_dir() {
        return Err("搜索根目录不存在".into());
    }
    let index = ensure_index(&state, &root_path)?;
    let id = state.search_seq.fetch_add(1, Ordering::Relaxed);
    let shared = Arc::new(SearchShared {
        index,
        query,
        include_hidden: include_hidden.unwrap_or(false),
        seen: Mutex::new(HashSet::new()),
    });
    state
        .searches
        .lock()
        .map_err(|e| e.to_string())?
        .insert(id, SearchJob { shared });
    Ok(id)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SearchSnapshot {
    hits: Vec<search::Hit>,
    next: usize,
    done: bool,
    building: bool,
    indexed: u64,
    scanned: u64,
    matched: u64,
    truncated: bool,
    cancelled: bool,
    error: Option<String>,
}

// 同步命令显式放到后台线程池：Tauri 2 的非 async 命令默认在主线程执行，碰 IO 会冻结界面。
#[tauri::command(async)]
fn search_poll(
    state: State<'_, AppState>,
    id: u64,
    _since: Option<usize>,
) -> Result<SearchSnapshot, String> {
    let shared = {
        let guard = state.searches.lock().map_err(|e| e.to_string())?;
        guard
            .get(&id)
            .ok_or_else(|| format!("搜索任务不存在：{id}"))?
            .shared
            .clone()
    };

    let index = shared.index.clone();
    let indexed = index.entries.load(Ordering::Relaxed);
    let building = index.building.load(Ordering::Relaxed);
    let ready = index.ready.load(Ordering::Relaxed);
    let index_error = index.error.lock().map_err(|e| e.to_string())?.clone();
    if let Some(error) = index_error {
        return Ok(SearchSnapshot {
            hits: Vec::new(),
            next: 0,
            done: true,
            building: false,
            indexed,
            scanned: indexed,
            matched: 0,
            truncated: false,
            cancelled: false,
            error: Some(error),
        });
    }
    if !ready {
        return Ok(SearchSnapshot {
            hits: Vec::new(),
            next: 0,
            done: !building,
            building,
            indexed,
            scanned: indexed,
            matched: 0,
            truncated: false,
            cancelled: false,
            error: None,
        });
    }

    let results = {
        let guard = index.index.lock().map_err(|e| e.to_string())?;
        guard.query(&shared.query, shared.include_hidden, 2_000)
    };
    let truncated = results.len() >= 2_000;
    let mut seen = shared.seen.lock().map_err(|e| e.to_string())?;
    let mut hits = Vec::new();
    for entry in results {
        let key = entry.path.to_string_lossy().to_lowercase();
        if !seen.insert(key) {
            continue;
        }
        hits.push(search::Hit {
            path: entry.path,
            name: entry.name,
            is_dir: entry.is_dir,
            size: entry.size,
            mtime_ms: entry.mtime_ms,
        });
    }
    let matched = seen.len() as u64;
    drop(seen);

    Ok(SearchSnapshot {
        hits,
        next: matched as usize,
        done: true,
        building: false,
        indexed,
        scanned: indexed,
        matched,
        truncated,
        cancelled: false,
        error: None,
    })
}

// 同步命令显式放到后台线程池：Tauri 2 的非 async 命令默认在主线程执行，碰 IO 会冻结界面。
#[tauri::command(async)]
fn search_cancel(_state: State<'_, AppState>, _id: u64) -> Result<(), String> {
    // 索引构建可能被其它搜索复用；取消只停止当前 UI 的结果流，由 search_close 释放任务。
    Ok(())
}

// 同步命令显式放到后台线程池：Tauri 2 的非 async 命令默认在主线程执行，碰 IO 会冻结界面。
#[tauri::command(async)]
fn search_close(state: State<'_, AppState>, id: u64) -> Result<(), String> {
    let mut guard = state.searches.lock().map_err(|e| e.to_string())?;
    guard.remove(&id);
    Ok(())
}

/// 目录修订号：文件监视命中时变化，前端据此自动刷新当前目录。
// 同步命令显式放到后台线程池：Tauri 2 的非 async 命令默认在主线程执行，碰 IO 会冻结界面。
#[tauri::command(async)]
fn dir_revision(state: State<'_, AppState>, path: String) -> Option<u64> {
    state
        .watch
        .as_ref()
        .map(|watch| watch.revision(Path::new(&path)))
}

/// 索引更新线程：消费文件监视事件，增量维护已建立的索引，并定期落盘。
fn spawn_index_updater(
    watch: Arc<watch::WatchService>,
    indexes: Arc<Mutex<HashMap<String, Arc<IndexShared>>>>,
) {
    let rx = watch.subscribe();
    let _ = std::thread::Builder::new()
        .name("ae-index-updater".into())
        .spawn(move || {
            let mut dirty: HashSet<String> = HashSet::new();
            let mut last_save = std::time::Instant::now();
            loop {
                match rx.recv_timeout(Duration::from_millis(500)) {
                    Ok(change) => {
                        let snapshot: Vec<(String, Arc<IndexShared>)> = indexes
                            .lock()
                            .map(|map| {
                                map.iter()
                                    .map(|(key, index)| (key.clone(), index.clone()))
                                    .collect()
                            })
                            .unwrap_or_default();
                        for (key, index) in snapshot {
                            if index.building.load(Ordering::Relaxed)
                                || !is_under(&change.path, &index.root)
                            {
                                continue;
                            }
                            let Ok(mut guard) = index.index.lock() else {
                                continue;
                            };
                            match std::fs::symlink_metadata(&change.path) {
                                Ok(meta) if meta.is_dir() => {
                                    let _ = guard.scan_tree(&change.path);
                                }
                                Ok(_) => guard.upsert(&change.path),
                                Err(_) => guard.remove(&change.path),
                            }
                            index
                                .entries
                                .store(guard.len() as u64, Ordering::Relaxed);
                            dirty.insert(key);
                        }
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                        if last_save.elapsed() < Duration::from_secs(5) {
                            continue;
                        }
                        let snapshot: Vec<(String, Arc<IndexShared>)> = indexes
                            .lock()
                            .map(|map| {
                                map.iter()
                                    .map(|(key, index)| (key.clone(), index.clone()))
                                    .collect()
                            })
                            .unwrap_or_default();
                        for (key, index) in snapshot {
                            if !dirty.remove(&key) || !index.ready.load(Ordering::Relaxed) {
                                continue;
                            }
                            if let Ok(guard) = index.index.lock() {
                                let _ = guard.save(&index.cache_path);
                            }
                        }
                        dirty.clear();
                        last_save = std::time::Instant::now();
                    }
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        });
}


/// 生成缩略图 PNG 并返回 data URL；内存 + 磁盘两级缓存，可用 token 取消排队中的请求。
#[tauri::command]
async fn thumbnail(
    state: State<'_, AppState>,
    path: String,
    size: Option<u32>,
    token: Option<u64>,
) -> Result<String, String> {
    let edge = size.unwrap_or(96).clamp(16, 512);
    let source = PathBuf::from(&path);
    let meta = std::fs::metadata(&source).map_err(|e| e.to_string())?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0);

    let memory = state.thumbs.clone();
    let disk = state.thumb_disk.clone();
    if let Ok(mut guard) = memory.lock() {
        if let Some(bytes) = guard.get(&source, mtime) {
            return Ok(png_data_url(&bytes));
        }
    }
    if let Ok(guard) = disk.lock() {
        if let Some(bytes) = guard.get(&source, mtime) {
            if let Ok(mut mem) = memory.lock() {
                mem.insert(&source, mtime, bytes.clone());
            }
            return Ok(png_data_url(&bytes));
        }
    }

    let scheduler = state.scheduler.clone();
    let cancels = state.thumb_cancels.clone();
    let cancel = task::Cancel::new();
    if let Some(t) = token {
        if let Ok(mut guard) = cancels.lock() {
            guard.insert(t, cancel.clone());
        }
    }

    let source_job = source.clone();
    let result = run_in_pool_cancellable(
        scheduler,
        ResourceClass::Preview,
        Duration::from_secs(10),
        cancel,
        move || thumbs::thumbnail_png(&source_job, edge).map_err(|e| e.to_string()),
    )
    .await;

    if let Some(t) = token {
        if let Ok(mut guard) = cancels.lock() {
            guard.remove(&t);
        }
    }
    let bytes = result?;
    if let Ok(mut guard) = memory.lock() {
        guard.insert(&source, mtime, bytes.clone());
    }
    if let Ok(mut guard) = disk.lock() {
        let _ = guard.put(&source, mtime, &bytes);
    }
    Ok(png_data_url(&bytes))
}

/// 缩略图滚出可视区时取消排队请求；已经开始的解码无法中断，但结果会被前端丢弃。
// 同步命令显式放到后台线程池：Tauri 2 的非 async 命令默认在主线程执行，碰 IO 会冻结界面。
#[tauri::command(async)]
fn thumbnail_cancel(state: State<'_, AppState>, token: u64) {
    if let Ok(guard) = state.thumb_cancels.lock() {
        if let Some(cancel) = guard.get(&token) {
            cancel.cancel();
        }
    }
}

fn png_data_url(bytes: &[u8]) -> String {
    format!("data:image/png;base64,{}", base64_encode(bytes))
}

/// 从列表项发起系统拖拽（DoDragDrop 会阻塞主线程直到用户松手）。
// 同步命令显式放到后台线程池：Tauri 2 的非 async 命令默认在主线程执行，碰 IO 会冻结界面。
#[tauri::command(async)]
fn drag_start(
    app: tauri::AppHandle,
    paths: Vec<String>,
    moving: Option<bool>,
) -> Result<(), String> {
    #[cfg(windows)]
    {
        use tauri::Manager;
        let window = app
            .get_webview_window("main")
            .ok_or_else(|| "主窗口不存在".to_string())?;
        let hwnd = window.hwnd().map_err(|e| e.to_string())?.0 as isize;
        let paths: Vec<PathBuf> = paths.into_iter().map(PathBuf::from).collect();
        let moving = moving.unwrap_or(false);
        window
            .run_on_main_thread(move || {
                let _ = shell::drag::do_drag(hwnd, &paths, true, moving);
            })
            .map_err(|e| e.to_string())?;
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = (app, paths, moving);
        Err("仅 Windows 支持系统拖拽".into())
    }
}

// 同步命令显式放到后台线程池：Tauri 2 的非 async 命令默认在主线程执行，碰 IO 会冻结界面。
#[tauri::command(async)]
fn transfer_start(
    state: State<'_, AppState>,
    src: String,
    dst_dir: String,
    conflict: Option<String>,
    verify: Option<bool>,
    priority: Option<String>,
) -> Result<u64, String> {
    let mut spec = Spec::new(PathBuf::from(src.clone()), PathBuf::from(dst_dir.clone()));
    spec.conflict = match conflict.as_deref() {
        Some("skip") => XConflict::Skip,
        Some("overwrite") => XConflict::Overwrite,
        _ => XConflict::Rename,
    };
    // 完整性校验是可配置策略：普通复制默认不做 SHA-256 复读。
    spec.verify = verify.unwrap_or(false);
    spec.priority = match priority.as_deref() {
        Some("background") => Priority::Background,
        _ => Priority::Interactive,
    };

    let transfer = if std::path::Path::new(&src).is_dir() {
        let tree = TreeSpec {
            src: PathBuf::from(&src),
            dst: PathBuf::from(&dst_dir),
            conflict: spec.conflict,
            verify: spec.verify,
            resume: true,
        };
        state.engine.start_tree(tree).map_err(|e| e.to_string())?
    } else {
        state.engine.start(spec).map_err(|e| e.to_string())?
    };
    let id = transfer.id;
    state
        .transfers
        .lock()
        .map_err(|e| e.to_string())?
        .insert(
            id,
            TransferEntry {
                transfer,
                state: "queued".into(),
                done: 0,
                total: None,
                path: None,
                error: None,
                skipped: Vec::new(),
            },
        );
    Ok(id)
}

// 同步命令显式放到后台线程池：Tauri 2 的非 async 命令默认在主线程执行，碰 IO 会冻结界面。
#[tauri::command(async)]
fn transfer_move(
    state: State<'_, AppState>,
    src: String,
    dst_dir: String,
    verify: Option<bool>,
) -> Result<u64, String> {
    let src_path = PathBuf::from(&src);
    let name = src_path
        .file_name()
        .ok_or_else(|| "源路径没有文件名".to_string())?;
    let mut dst = PathBuf::from(&dst_dir).join(&name);
    // 目标重名：与资源管理器一致，生成 name (2).ext，不覆盖。
    if dst.exists() {
        let text = name.to_string_lossy().into_owned();
        let (stem, ext) = match text.rfind('.') {
            Some(i) if i > 0 => (&text[..i], &text[i..]),
            _ => (text.as_str(), ""),
        };
        for n in 2..10_000 {
            let candidate = PathBuf::from(&dst_dir).join(format!("{stem} ({n}){ext}"));
            if !candidate.exists() {
                dst = candidate;
                break;
            }
        }
    }
    let dst = dst;

    let spec = transfer::MoveSpec {
        src: src_path,
        dst,
        verify: verify.unwrap_or(false),
        force_two_phase: false,
    };

    let transfer = state.engine.start_move(spec).map_err(|e| e.to_string())?;
    let id = transfer.id;
    state
        .transfers
        .lock()
        .map_err(|e| e.to_string())?
        .insert(id, TransferEntry {
            transfer,
            state: "queued".into(),
            done: 0,
            total: None,
            path: None,
            error: None,
            skipped: Vec::new(),
        });
    Ok(id)
}

// 同步命令显式放到后台线程池：Tauri 2 的非 async 命令默认在主线程执行，碰 IO 会冻结界面。
#[tauri::command(async)]
fn transfer_status(state: State<'_, AppState>, id: u64) -> Result<TransferSnapshot, String> {
    let mut guard = state.transfers.lock().map_err(|e| e.to_string())?;
    let entry = guard.get_mut(&id).ok_or_else(|| format!("传输任务不存在：{id}"))?;
    Ok(snapshot(id, entry))
}

// 同步命令显式放到后台线程池：Tauri 2 的非 async 命令默认在主线程执行，碰 IO 会冻结界面。
#[tauri::command(async)]
fn transfer_list(state: State<'_, AppState>) -> Vec<TransferSnapshot> {
    let mut out = Vec::new();
    if let Ok(mut guard) = state.transfers.lock() {
        for (id, entry) in guard.iter_mut() {
            out.push(snapshot(*id, entry));
        }
    }
    out.sort_by_key(|s| s.id);
    out
}

// 同步命令显式放到后台线程池：Tauri 2 的非 async 命令默认在主线程执行，碰 IO 会冻结界面。
#[tauri::command(async)]
fn transfer_pause(state: State<'_, AppState>, id: u64) -> Result<(), String> {
    let guard = state.transfers.lock().map_err(|e| e.to_string())?;
    let entry = guard.get(&id).ok_or_else(|| format!("传输任务不存在：{id}"))?;
    entry.transfer.control.pause();
    Ok(())
}

// 同步命令显式放到后台线程池：Tauri 2 的非 async 命令默认在主线程执行，碰 IO 会冻结界面。
#[tauri::command(async)]
fn transfer_resume(state: State<'_, AppState>, id: u64) -> Result<(), String> {
    let guard = state.transfers.lock().map_err(|e| e.to_string())?;
    let entry = guard.get(&id).ok_or_else(|| format!("传输任务不存在：{id}"))?;
    entry.transfer.control.resume();
    Ok(())
}

// 同步命令显式放到后台线程池：Tauri 2 的非 async 命令默认在主线程执行，碰 IO 会冻结界面。
#[tauri::command(async)]
fn transfer_cancel(state: State<'_, AppState>, id: u64) -> Result<(), String> {
    let guard = state.transfers.lock().map_err(|e| e.to_string())?;
    let entry = guard.get(&id).ok_or_else(|| format!("传输任务不存在：{id}"))?;
    entry.transfer.cancel();
    Ok(())
}

fn main() {
    // 系统右键菜单子进程模式：在任何 Tauri/插件初始化之前分流，进程极轻、用完即退。
    if let Some(code) = shell::ctxmenu::helper_main() {
        std::process::exit(code);
    }
    // 便携模式：WebView2 的浏览器数据也放到 exe 旁边。
    if let Some(root) = portable_root() {
        std::env::set_var("WEBVIEW2_USER_DATA_FOLDER", root.join("webview"));
    }
    // 卸载清理：`AIExplorer.exe --cleanup` 撤销本程序写过的全部系统设置
    // （开机启动项、文件夹打开方式），之后直接删除程序文件夹即完成卸载。
    if std::env::args().any(|a| a == "--cleanup") {
        let mut failed = 0;
        if let Ok(exe) = std::env::current_exe() {
            if shell::autostart::registered().is_some() {
                failed += shell::autostart::set(false, &exe).is_err() as i32;
            }
            if shell::folder_handler::mode() != "off" {
                failed += shell::folder_handler::set_mode("off", &exe).is_err() as i32;
            }
        }
        std::process::exit(failed);
    }
    // 全盘索引提权子进程：`--mft-dump <盘符…> <输出目录>`，导出完即退出。
    if let Some(code) = mft_dump_main() {
        std::process::exit(code);
    }
    // 命令行里的路径（“打开方式”、资源管理器右键、拖到 exe 上）。
    let open_args: Vec<String> = std::env::args()
        .skip(1)
        .filter(|a| !a.starts_with("--"))
        .collect();
    // 单实例：已在运行就唤出已有窗口、把路径交给它，然后退出。
    if !shell::autostart::claim_single_instance("AI Explorer") {
        shell::folder_handler::forward_open(&open_args);
        return;
    }
    // 开机自启以 --background 启动：只在后台待命（热键唤出），不弹窗口。
    let start_hidden = std::env::args().any(|a| a == shell::autostart::BACKGROUND_FLAG);

    // 插件目录不可用（权限被拒、杀软拦截、只读介质）时降级为“无插件”，不能让整个程序起不来。
    let host = PluginHost::discover(plugin_root(), plugin_scope()).unwrap_or_else(|e| {
        eprintln!("插件宿主不可用，已禁用插件：{e}");
        let fallback =
            std::env::temp_dir().join(format!("AIExplorer-noplugins-{}", std::process::id()));
        PluginHost::discover(fallback, plugin_scope())
            .unwrap_or_else(|_| PluginHost::discover(std::env::temp_dir(), plugin_scope()).expect("临时目录不可用"))
    });

    let scheduler = std::sync::Arc::new(Scheduler::new(task::Config::default()));
    let engine = std::sync::Arc::new(Engine::new(scheduler.clone()));
    let transfers = std::sync::Arc::new(Mutex::new(HashMap::new()));
    let store = std::sync::Arc::new(Mutex::new(prefs::Prefs::load(prefs_path())));
    let watch_service = match watch::WatchService::new() {
        Ok(service) => Some(std::sync::Arc::new(service)),
        Err(e) => {
            eprintln!("文件监视不可用，自动刷新退回轮询：{e}");
            None
        }
    };
    let indexes = std::sync::Arc::new(Mutex::new(HashMap::new()));
    if let Some(watch) = &watch_service {
        spawn_index_updater(watch.clone(), indexes.clone());
    }

    tauri::Builder::default()
        .manage(AppState {
            plugins: Mutex::new(host),
            scheduler,
            transfers: transfers.clone(),
            engine: engine.clone(),
            last_dir: std::sync::Arc::new(Mutex::new(None)),
            prefs: store,
            searches: std::sync::Arc::new(Mutex::new(HashMap::new())),
            search_seq: std::sync::Arc::new(AtomicU64::new(1)),
            thumbs: std::sync::Arc::new(Mutex::new(thumbs::Cache::new(256))),
            thumb_disk: std::sync::Arc::new(Mutex::new(thumbs::DiskCache::new(
                app_local_dir().join("thumbs"),
                256 * 1024 * 1024,
            ))),
            thumb_cancels: std::sync::Arc::new(Mutex::new(HashMap::new())),
            dir_sizes: Arc::new(Mutex::new(HashMap::new())),
            tags: Arc::new(Mutex::new(prefs::Tags::load(roaming_dir().join("tags.json")))),
            content_searches: Arc::new(Mutex::new(HashMap::new())),
            dir_size_cancels: Arc::new(Mutex::new(HashMap::new())),
            watch: watch_service.clone(),
            indexes,
            drop_zones: std::sync::Arc::new(Mutex::new(Vec::new())),
            pending_drops: std::sync::Arc::new(Mutex::new(Vec::new())),
            drop_seq: std::sync::Arc::new(AtomicU64::new(1)),
            mft: Arc::new(MftState::new(watch_service.clone())),
            hotkey: Mutex::new((None, None)),
            open_queue: Arc::new(Mutex::new(open_args.clone())),
            watched_dirs: std::sync::Arc::new(Mutex::new(Vec::new())),
        })
        .setup(move |app| {
            use tauri::Manager;
            // 主窗口由代码创建（tauri.conf 里 create=false）：便携模式下 WebView2 数据目录
            // 必须显式指定，否则 Tauri 会写到 %LOCALAPPDATA%\<identifier>。
            {
                let cfg = app
                    .config()
                    .app
                    .windows
                    .iter()
                    .find(|w| w.label == "main")
                    .cloned()
                    .ok_or_else(|| "缺少主窗口配置".to_string())?;
                let mut builder = tauri::WebviewWindowBuilder::from_config(app.handle(), &cfg)?;
                if let Some(root) = portable_root() {
                    builder = builder.data_directory(root.join("webview"));
                }
                if start_hidden {
                    builder = builder.visible(false);
                }
                // 窗口层的拖放也要关掉：tao 默认对顶层窗口 RegisterDragDrop，会让我们自己的
                // IDropTarget（资源管理器拖入、按行投放）注册失败（DRAGDROP_E_ALREADYREGISTERED）。
                #[cfg(windows)]
                {
                    builder = builder.drag_and_drop(false);
                }
                let main_window = builder.build()?;
                // 其他实例转发来的路径：入队并唤出窗口，前端轮询取走。
                let queue = app.state::<AppState>().open_queue.clone();
                shell::folder_handler::serve_open(Box::new(move |paths| {
                    if let Ok(mut q) = queue.lock() {
                        q.extend(paths);
                    }
                    let _ = main_window.unminimize();
                    let _ = main_window.show();
                    let _ = main_window.set_focus();
                }));
            }
            #[cfg(windows)]
            {
                use tauri::Manager;
                eprintln!("setup: begin");

                let window = app
                    .get_webview_window("main")
                    .ok_or_else(|| "主窗口不存在".to_string())?;
                eprintln!("setup: window found");
                let hwnd = window.hwnd().map_err(|e| e.to_string())?.0 as isize;
                eprintln!("setup: hwnd={hwnd}");

                // 全局热键唤出窗口：读设置（默认 Ctrl+Alt+E），环境变量 AIE_HOTKEY 可临时覆盖。
                {
                    let st = app.state::<AppState>();
                    let pref = st.prefs.lock().map(|p| p.data().hotkey.clone()).unwrap_or_default();
                    let spec = std::env::var("AIE_HOTKEY").unwrap_or(pref);
                    if let Some(e) = apply_hotkey(&st, app.handle(), &spec) {
                        eprintln!("全局热键不可用：{e}");
                    }
                    let live = st.prefs.lock().map(|p| p.data().mft_live).unwrap_or(true);
                    st.mft.live_enabled.store(live, Ordering::Relaxed);
                }

                let state = app.state::<AppState>();
                let engine = state.engine.clone();
                let transfers = state.transfers.clone();
                let last_dir = state.last_dir.clone();
                let store = state.prefs.clone();
                let zones = state.drop_zones.clone();
                let pending = state.pending_drops.clone();
                let drop_seq = state.drop_seq.clone();

                // 拖入是增强功能：OLE 初始化或注册失败时只禁用拖入，不让应用起不来。
                if let Err(e) = shell::drag::init_ole() {
                    eprintln!("OLE 初始化失败，拖入功能禁用：{e}");
                } else {
                    let handler = std::sync::Arc::new(
                        move |paths: Vec<PathBuf>, moving: bool, x: i32, y: i32| {
                            // 优先命中文件夹行；否则落到最近列出的目录。
                            let from_zone = zones.lock().ok().and_then(|list| {
                                list.iter()
                                    .find(|zone| {
                                        x as f64 >= zone.left
                                            && x as f64 <= zone.right
                                            && y as f64 >= zone.top
                                            && y as f64 <= zone.bottom
                                    })
                                    .map(|zone| PathBuf::from(&zone.path))
                            });
                            let Some(dir) =
                                from_zone.or_else(|| last_dir.lock().ok().and_then(|g| g.clone()))
                            else {
                                return;
                            };
                            let policy = store
                                .lock()
                                .ok()
                                .map(|s| ConflictPolicy::parse(&s.data().drop_policy))
                                .unwrap_or(ConflictPolicy::Rename);
                            queue_drop(
                                &engine,
                                &transfers,
                                &pending,
                                &drop_seq,
                                dir,
                                paths,
                                moving,
                                policy,
                            );
                        },
                    );
                    match shell::drag::register_drop_target(hwnd, handler) {
                        Ok(registration) => {
                            // 注册对象与窗口同生命周期；进程退出时由系统回收。
                            std::mem::forget(registration);
                        }
                        Err(e) => eprintln!("注册拖入目标失败，拖入功能禁用：{e}"),
                    }
                }
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            settings_get,
            settings_set_hotkey,
            settings_set_mft_live,
            settings_set_autostart,
            settings_set_folder_mode,
            take_open_requests,
            dir_size,
            dir_size_cancel,
            tags_get,
            content_search_start,
            content_search_poll,
            content_search_cancel,
            archive_open,
            archive_extract,
            archive_extract_items,
            tags_set,
            tags_move,
            open_terminal,
            open_data_dir,
            mft_status,
            mft_build,
            mft_search,
            shell_menu,
            shell_properties,
            list_dir,
            places,
            new_folder,
            copy_path,
            move_path,
            delete_path,
            rename_path,
            read_preview,
            read_image_data_url,
            dir_stamp,
            restore_path,
            purge_quarantine,
            plugins_list,
            plugin_set_enabled,
            plugin_invoke,
            transfer_start,
            transfer_status,
            transfer_list,
            transfer_pause,
            transfer_resume,
            transfer_cancel,
            transfer_move,
            paste_paths,
            open_path,
            reveal_path,
            clipboard_read,
            clipboard_write_files,
            set_drop_policy,
            set_drop_zones,
            drop_pending,
            drop_resolve,
            drop_discard,
            drag_start,
            prefs_get,
            favorite_toggle,
            favorite_set_group,
            history_clear,
            batch_rename_preview,
            batch_rename_apply,
            batch_rename_reverse,
            search_start,
            search_poll,
            search_cancel,
            search_close,
            dir_revision,
            thumbnail,
            thumbnail_cancel
        ])
        .run(tauri::generate_context!())
        .expect("failed to run AI Explorer");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_rfc4648_vectors() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"M"), "TQ==");
        assert_eq!(base64_encode(b"Ma"), "TWE=");
        assert_eq!(base64_encode(b"Man"), "TWFu");
        assert_eq!(base64_encode(b"hello world"), "aGVsbG8gd29ybGQ=");
    }

    #[test]
    fn mime_lookup_is_case_insensitive() {
        assert_eq!(mime_of("PNG"), Some("image/png"));
        assert_eq!(mime_of("jpeg"), Some("image/jpeg"));
        assert_eq!(mime_of("exr"), None, "EXR 暂不支持浏览器内解码");
    }

    #[test]
    fn dir_stamp_returns_mtime() {
        let dir = std::env::temp_dir().join(format!("ae-stamp-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let stamp = dir_stamp(dir.to_string_lossy().into_owned()).unwrap();
        assert!(stamp > 0, "mtime 应为正数，实际 {stamp}");
        let _ = std::fs::remove_dir(dir);
    }

    #[test]
    fn path_classification_selects_pool() {
        // UNC 与网络盘/可移动盘进远程池，固定盘与相对路径进本地池。
        assert_eq!(pool_class_for(r"\\nas\share\dir"), ResourceClass::RemoteIo);
        assert_eq!(pool_class_for("//nas/share"), ResourceClass::RemoteIo);
        let system_root = format!(
            "{}\\",
            std::env::var("SystemDrive").unwrap_or_else(|_| "C:".to_string())
        );
        assert_eq!(pool_class_for(&system_root), ResourceClass::LocalIo);
        assert_eq!(pool_class_for(r"relative\dir"), ResourceClass::LocalIo);
    }
}
