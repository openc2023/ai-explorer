#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! AI Explorer 桌面外壳。
//!
//! 这一层只做两件事：把 UI 的请求转给 `vfs`，把结果转成可序列化的 DTO。
//! 不在这里写文件操作逻辑，也不在这里做任何阻塞式等待（后续会改为 spawn_blocking）。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use ops::{Conflict, CopyOptions, Quarantine};
use plugin::{PluginHost, PluginView};
use serde::Serialize;
use tauri::State;
use task::{Priority, ResourceClass, Scheduler, WaitOutcome};
use transfer::{Conflict as XConflict, Engine, Event, Spec, Transfer, TreeSpec};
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

struct AppState {
    plugins: Mutex<PluginHost>,
    scheduler: std::sync::Arc<Scheduler>,
    transfers: Mutex<HashMap<u64, TransferEntry>>,
    engine: Engine,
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

fn plugin_root() -> PathBuf {
    std::env::var("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir())
        .join("AIExplorer")
        .join("plugins")
}

fn plugin_scope() -> PathBuf {
    std::env::var("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir())
}

#[tauri::command]
fn plugins_list(state: State<'_, AppState>) -> Vec<PluginView> {
    state.plugins.lock().map(|h| h.list()).unwrap_or_default()
}

#[tauri::command]
fn plugin_set_enabled(state: State<'_, AppState>, id: String, enabled: bool) -> Result<(), String> {
    state
        .plugins
        .lock()
        .map_err(|e| e.to_string())?
        .set_enabled(&id, enabled)
        .map_err(|e| e.to_string())
}

#[tauri::command]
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
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct PreviewDto {
    text: String,
    truncated: bool,
    is_binary: bool,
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
) -> Result<PageDto, String> {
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
    let req = ListReq::new(PathBuf::from(path))
        .limit(limit.unwrap_or(500))
        .cursor(cursor)
        .sort(sort);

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

#[tauri::command]
fn places() -> Vec<PlaceDto> {
    let mut out = Vec::new();
    let mut push = |name: &str, path: String, kind: &'static str| {
        out.push(PlaceDto { name: name.to_string(), path, kind });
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

    for letter in b'C'..=b'Z' {
        let root = format!("{}:\\", letter as char);
        if std::fs::metadata(&root).is_ok() {
            push(&format!("{}:", letter as char), root, "drive");
        }
    }

    out
}

#[tauri::command]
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
    let base = std::env::var("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir());
    Quarantine::new(base.join("AIExplorer").join("quarantine"))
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
#[tauri::command]
async fn read_preview(path: String, max_bytes: Option<usize>) -> Result<PreviewDto, String> {
    tauri::async_runtime::spawn_blocking(move || {
        vfs::preview::read_text_prefix(
            std::path::Path::new(&path),
            max_bytes.unwrap_or(64 * 1024),
        )
        .map(|p| PreviewDto {
            text: p.text,
            truncated: p.truncated,
            is_binary: p.is_binary,
        })
        .map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| e.to_string())?
}

/// 目录时间戳：用于低成本检测"目录内容是否变了"（新增/删除/改名会更新目录 mtime）。
#[tauri::command]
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

#[tauri::command]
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

#[tauri::command]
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

#[tauri::command]
fn transfer_status(state: State<'_, AppState>, id: u64) -> Result<TransferSnapshot, String> {
    let mut guard = state.transfers.lock().map_err(|e| e.to_string())?;
    let entry = guard.get_mut(&id).ok_or_else(|| format!("传输任务不存在：{id}"))?;
    Ok(snapshot(id, entry))
}

#[tauri::command]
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

#[tauri::command]
fn transfer_pause(state: State<'_, AppState>, id: u64) -> Result<(), String> {
    let guard = state.transfers.lock().map_err(|e| e.to_string())?;
    let entry = guard.get(&id).ok_or_else(|| format!("传输任务不存在：{id}"))?;
    entry.transfer.control.pause();
    Ok(())
}

#[tauri::command]
fn transfer_resume(state: State<'_, AppState>, id: u64) -> Result<(), String> {
    let guard = state.transfers.lock().map_err(|e| e.to_string())?;
    let entry = guard.get(&id).ok_or_else(|| format!("传输任务不存在：{id}"))?;
    entry.transfer.control.resume();
    Ok(())
}

#[tauri::command]
fn transfer_cancel(state: State<'_, AppState>, id: u64) -> Result<(), String> {
    let guard = state.transfers.lock().map_err(|e| e.to_string())?;
    let entry = guard.get(&id).ok_or_else(|| format!("传输任务不存在：{id}"))?;
    entry.transfer.cancel();
    Ok(())
}

fn main() {
    let host = PluginHost::discover(plugin_root(), plugin_scope())
        .expect("初始化插件宿主失败（检查 %APPDATA%\\AIExplorer\\plugins）");

    let scheduler = std::sync::Arc::new(Scheduler::new(task::Config::default()));
    let engine = Engine::new(scheduler.clone());

    tauri::Builder::default()
        .manage(AppState {
            plugins: Mutex::new(host),
            scheduler,
            transfers: Mutex::new(HashMap::new()),
            engine,
        })
        .invoke_handler(tauri::generate_handler![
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
            transfer_move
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
