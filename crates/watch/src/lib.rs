//! 文件系统变化监视。
//!
//! 基于 `notify`（Windows 上使用 `ReadDirectoryChangesW`，Linux 用 inotify），
//! 对外只暴露两件事：
//! - 目录修订号：UI 轮询一个数字即可知道"当前目录变没变"，不需要每 2 秒读 mtime；
//! - 事件订阅：后台索引消费创建/修改/删除/改名事件做增量更新。
//!
//! 监视是显式注册、可注销的：只有用户正在看的目录、正在搜索的根目录才会被监视。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    Created,
    Modified,
    Removed,
    Renamed,
    Other,
}

#[derive(Debug, Clone)]
pub struct Change {
    pub path: PathBuf,
    pub kind: ChangeKind,
}

#[derive(Default)]
struct Shared {
    /// key: 小写路径；value: 修订号。
    revisions: HashMap<String, u64>,
    /// key: 小写路径；value: 是否递归监视。递归监视不会被后来的单层监视降级。
    recursive: HashMap<String, bool>,
    listeners: Vec<Sender<Change>>,
}

pub struct WatchService {
    watcher: Mutex<RecommendedWatcher>,
    shared: Arc<Mutex<Shared>>,
}

impl WatchService {
    pub fn new() -> Result<Self, String> {
        let shared = Arc::new(Mutex::new(Shared::default()));
        let callback_shared = shared.clone();
        let watcher = notify::recommended_watcher(move |result: notify::Result<Event>| {
            let Ok(event) = result else { return };
            let kind = kind_of(&event.kind);
            let Ok(mut shared) = callback_shared.lock() else {
                return;
            };
            for path in &event.paths {
                let key = lower(path);
                for (root, revision) in shared.revisions.iter_mut() {
                    let root = root.trim_end_matches(['\\', '/']);
                    if key == root
                        || key.starts_with(&format!("{root}\\"))
                        || key.starts_with(&format!("{root}/"))
                    {
                        *revision = revision.wrapping_add(1);
                    }
                }
                for listener in &shared.listeners {
                    let _ = listener.send(Change {
                        path: path.clone(),
                        kind,
                    });
                }
            }
        })
        .map_err(|e| format!("初始化文件监视失败：{e}"))?;

        Ok(Self {
            watcher: Mutex::new(watcher),
            shared,
        })
    }

    /// 开始监视目录（只看这一层，用于当前视图自动刷新）。
    pub fn watch_dir(&self, path: &Path) -> Result<(), String> {
        self.register(path, RecursiveMode::NonRecursive)
    }

    /// 递归监视（用于搜索索引的增量更新）。
    pub fn watch_tree(&self, path: &Path) -> Result<(), String> {
        self.register(path, RecursiveMode::Recursive)
    }

    pub fn unwatch(&self, path: &Path) -> Result<(), String> {
        if let Ok(mut watcher) = self.watcher.lock() {
            let _ = watcher.unwatch(path);
        }
        if let Ok(mut shared) = self.shared.lock() {
            shared.revisions.remove(&lower(path));
            shared.recursive.remove(&lower(path));
        }
        Ok(())
    }

    fn register(&self, path: &Path, mode: RecursiveMode) -> Result<(), String> {
        if !path.is_dir() {
            return Err(format!("不是目录：{}", path.display()));
        }
        let key = lower(path);
        let want_recursive = matches!(mode, RecursiveMode::Recursive);
        {
            let shared = self.shared.lock().map_err(|e| e.to_string())?;
            if *shared.recursive.get(&key).unwrap_or(&false) && !want_recursive {
                return Ok(());
            }
        }
        self.watcher
            .lock()
            .map_err(|e| e.to_string())?
            .watch(path, mode)
            .map_err(|e| format!("监视目录失败：{e}"))?;
        let mut shared = self.shared.lock().map_err(|e| e.to_string())?;
        shared.revisions.entry(key.clone()).or_insert(0);
        if want_recursive {
            shared.recursive.insert(key, true);
        }
        Ok(())
    }

    /// 目录修订号；没有监视时返回 0。事件越密集数字变化越快，UI 只需比较是否变化。
    pub fn revision(&self, path: &Path) -> u64 {
        self.shared
            .lock()
            .ok()
            .and_then(|s| s.revisions.get(&lower(path)).copied())
            .unwrap_or(0)
    }

    /// 订阅所有已监视目录的变化事件。
    pub fn subscribe(&self) -> Receiver<Change> {
        let (tx, rx) = channel();
        if let Ok(mut shared) = self.shared.lock() {
            shared.listeners.push(tx);
        }
        rx
    }
}

fn lower(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

fn kind_of(kind: &EventKind) -> ChangeKind {
    match kind {
        EventKind::Create(_) => ChangeKind::Created,
        EventKind::Modify(notify::event::ModifyKind::Name(_)) => ChangeKind::Renamed,
        EventKind::Modify(_) => ChangeKind::Modified,
        EventKind::Remove(_) => ChangeKind::Removed,
        _ => ChangeKind::Other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    fn scratch(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "ae-watch-{tag}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn wait_for(deadline: Duration, mut cond: impl FnMut() -> bool) -> bool {
        let end = Instant::now() + deadline;
        while Instant::now() < end {
            if cond() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        cond()
    }

    #[test]
    fn directory_revision_changes_on_create() {
        let dir = scratch("create");
        let service = WatchService::new().expect("watch service");
        service.watch_dir(&dir).unwrap();
        let base = service.revision(&dir);

        std::fs::write(dir.join("a.txt"), b"x").unwrap();
        assert!(
            wait_for(Duration::from_secs(5), || service.revision(&dir) > base),
            "创建文件后修订号应变化"
        );
        service.unwatch(&dir).unwrap();
        assert_eq!(service.revision(&dir), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn events_are_delivered_with_kind() {
        let dir = scratch("events");
        let service = WatchService::new().expect("watch service");
        service.watch_dir(&dir).unwrap();
        let rx = service.subscribe();

        std::fs::write(dir.join("new.txt"), b"x").unwrap();
        let mut seen = false;
        let end = Instant::now() + Duration::from_secs(5);
        while Instant::now() < end {
            if let Ok(change) = rx.recv_timeout(Duration::from_millis(200)) {
                if change.path.ends_with("new.txt") {
                    seen = true;
                    break;
                }
            }
        }
        assert!(seen, "应收到新文件事件");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn recursive_revision_sees_nested_changes() {
        let dir = scratch("recursive");
        let nested = dir.join("sub");
        std::fs::create_dir_all(&nested).unwrap();
        let service = WatchService::new().expect("watch service");
        service.watch_tree(&dir).unwrap();
        let base = service.revision(&dir);

        std::fs::write(nested.join("deep.txt"), b"x").unwrap();
        assert!(
            wait_for(Duration::from_secs(5), || service.revision(&dir) > base),
            "递归监视应看到子目录变化"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
