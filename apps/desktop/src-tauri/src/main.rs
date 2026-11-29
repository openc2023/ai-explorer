#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! AI Explorer 桌面外壳。
//!
//! 这一层只做两件事：把 UI 的请求转给 `vfs`，把结果转成可序列化的 DTO。
//! 不在这里写文件操作逻辑，也不在这里做任何阻塞式等待（后续会改为 spawn_blocking）。

use std::path::PathBuf;

use ops::{Conflict, CopyOptions};
use serde::Serialize;
use vfs::{Cancel, Kind, ListReq, LocalFs, Sort, SortKey, Vfs};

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

#[tauri::command]
async fn list_dir(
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

    let req = ListReq::new(PathBuf::from(&path))
        .limit(limit.unwrap_or(500))
        .cursor(cursor)
        .sort(sort);

    // 每次请求独立取消源；后续接 UI 取消时会换成由前端持有的 token。
    let cancel = Cancel::new();
    let page = LocalFs::new().list(req, &cancel).await.map_err(|e| e.to_string())?;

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
    })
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

/// 永久删除（不进回收站；回收站集成属于平台层，后续补）。
#[tauri::command]
async fn delete_path(path: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let cancel = Cancel::new();
        ops::remove_entry(std::path::Path::new(&path), &cancel).map_err(|e| e.to_string())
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

fn main() {
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![
            list_dir,
            places,
            new_folder,
            copy_path,
            move_path,
            delete_path,
            rename_path,
            read_preview
        ])
        .run(tauri::generate_context!())
        .expect("failed to run AI Explorer");
}
