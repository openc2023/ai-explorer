//! 用户偏好持久化：收藏夹、最近访问目录、拖入冲突策略。
//!
//! - JSON 文件原子写入（临时文件 + rename），损坏文件不阻断启动；
//! - 收藏与历史都按路径大小写不敏感去重；
//! - 只存字符串与简单结构，不依赖 UI/文件系统实现，便于测试。

pub mod tags;
pub use tags::Tags;

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

pub const HISTORY_CAP: usize = 50;
pub const FAVORITES_CAP: usize = 100;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Favorite {
    pub name: String,
    pub path: String,
    /// dir | file
    pub kind: String,
    /// 收藏分组；空字符串表示默认分组。
    #[serde(default)]
    pub group: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrefsData {
    #[serde(default)]
    pub favorites: Vec<Favorite>,
    /// 最近访问的目录，最新在前。
    #[serde(default)]
    pub history: Vec<String>,
    /// ask | overwrite | skip | rename
    #[serde(default = "default_drop_policy")]
    pub drop_policy: String,
    /// 全局唤出热键，如 `Ctrl+Alt+E`；空串表示关闭。
    #[serde(default = "default_hotkey")]
    pub hotkey: String,
    /// 全盘索引是否实时跟踪文件变化。
    #[serde(default = "default_true")]
    pub mft_live: bool,
}

fn default_hotkey() -> String {
    "Ctrl+Alt+E".to_string()
}

fn default_true() -> bool {
    true
}

fn default_drop_policy() -> String {
    "rename".to_string()
}

impl Default for PrefsData {
    fn default() -> Self {
        Self {
            favorites: Vec::new(),
            history: Vec::new(),
            drop_policy: default_drop_policy(),
            hotkey: default_hotkey(),
            mft_live: true,
        }
    }
}

pub struct Prefs {
    path: PathBuf,
    data: PrefsData,
}

impl Prefs {
    /// 读取偏好；文件不存在或损坏时返回默认值（损坏文件改名保留，便于排查）。
    pub fn load(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let mut data = PrefsData::default();
        if let Ok(text) = fs::read_to_string(&path) {
            match serde_json::from_str::<PrefsData>(&text) {
                Ok(parsed) => data = parsed,
                Err(_) => {
                    let backup = path.with_extension("json.corrupt");
                    let _ = fs::rename(&path, backup);
                }
            }
        }
        data.normalize();
        Self { path, data }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn data(&self) -> &PrefsData {
        &self.data
    }

    pub fn save(&self) -> Result<(), String> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("创建配置目录：{e}"))?;
        }
        let tmp = self.path.with_extension("json.tmp");
        let text = serde_json::to_string_pretty(&self.data).map_err(|e| e.to_string())?;
        fs::write(&tmp, text).map_err(|e| format!("写配置：{e}"))?;
        fs::rename(&tmp, &self.path).map_err(|e| format!("提交配置：{e}"))
    }

    pub fn is_favorite(&self, path: &str) -> bool {
        self.data
            .favorites
            .iter()
            .any(|f| same_path(&f.path, path))
    }

    /// 已收藏则移除并返回 false；否则加到最前并返回 true。
    pub fn toggle_favorite(&mut self, favorite: Favorite) -> bool {
        if let Some(index) = self
            .data
            .favorites
            .iter()
            .position(|f| same_path(&f.path, &favorite.path))
        {
            self.data.favorites.remove(index);
            false
        } else {
            self.data.favorites.insert(0, favorite);
            self.data.favorites.truncate(FAVORITES_CAP);
            true
        }
    }

    pub fn remove_favorite(&mut self, path: &str) -> bool {
        let before = self.data.favorites.len();
        self.data.favorites.retain(|f| !same_path(&f.path, path));
        self.data.favorites.len() != before
    }

    /// 修改已收藏项的分组；路径不存在时返回 false。
    pub fn set_favorite_group(&mut self, path: &str, group: &str) -> bool {
        let Some(favorite) = self
            .data
            .favorites
            .iter_mut()
            .find(|f| same_path(&f.path, path))
        else {
            return false;
        };
        let group = group.trim().to_string();
        if favorite.group == group {
            return false;
        }
        favorite.group = group;
        true
    }

    /// 记录一次目录访问；已是最新则返回 false（调用方据此避免重复写盘）。
    pub fn record_history(&mut self, path: &str) -> bool {
        if path.is_empty() {
            return false;
        }
        if self
            .data
            .history
            .first()
            .map(|p| same_path(p, path))
            .unwrap_or(false)
        {
            return false;
        }
        self.data.history.retain(|p| !same_path(p, path));
        self.data.history.insert(0, path.to_string());
        self.data.history.truncate(HISTORY_CAP);
        true
    }

    pub fn clear_history(&mut self) -> bool {
        if self.data.history.is_empty() {
            return false;
        }
        self.data.history.clear();
        true
    }

    pub fn set_drop_policy(&mut self, policy: &str) -> bool {
        let policy = match policy {
            "ask" | "overwrite" | "skip" | "rename" => policy,
            _ => "rename",
        };
        if self.data.drop_policy == policy {
            return false;
        }
        self.data.drop_policy = policy.to_string();
        true
    }

    /// 设置全局热键文本（不校验组合是否可用，由宿主注册时报告）。返回是否有变化。
    pub fn set_hotkey(&mut self, spec: &str) -> bool {
        let spec = spec.trim();
        if self.data.hotkey == spec {
            return false;
        }
        self.data.hotkey = spec.to_string();
        true
    }

    pub fn set_mft_live(&mut self, on: bool) -> bool {
        if self.data.mft_live == on {
            return false;
        }
        self.data.mft_live = on;
        true
    }
}

impl PrefsData {
    fn normalize(&mut self) {
        self.favorites.truncate(FAVORITES_CAP);
        self.history.truncate(HISTORY_CAP);
        if !matches!(
            self.drop_policy.as_str(),
            "ask" | "overwrite" | "skip" | "rename"
        ) {
            self.drop_policy = default_drop_policy();
        }
    }
}

/// Windows 路径大小写不敏感；这里用忽略大小写比较，跨平台也无害。
fn same_path(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b) || a.to_lowercase() == b.to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn scratch(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "ae-prefs-{tag}-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn favorite(path: &str) -> Favorite {
        Favorite {
            name: path.rsplit('\\').next().unwrap_or(path).to_string(),
            path: path.to_string(),
            kind: "dir".to_string(),
            group: String::new(),
        }
    }

    #[test]
    fn groups_are_persisted_and_editable() {
        let dir = scratch("group");
        let path = dir.join("prefs.json");
        let mut prefs = Prefs::load(&path);
        let mut fav = favorite(r"C:\work\project");
        fav.group = "工作".to_string();
        prefs.toggle_favorite(fav);
        assert_eq!(prefs.data().favorites[0].group, "工作");
        assert!(prefs.set_favorite_group(r"C:\work\project", "归档"));
        assert!(!prefs.set_favorite_group(r"C:\work\project", "归档"));
        prefs.save().unwrap();
        assert_eq!(Prefs::load(&path).data().favorites[0].group, "归档");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn favorites_toggle_and_persist() {
        let dir = scratch("fav");
        let path = dir.join("prefs.json");
        let mut prefs = Prefs::load(&path);
        assert!(prefs.toggle_favorite(favorite(r"C:\Users\me\Downloads")));
        assert!(prefs.is_favorite(r"c:\users\me\downloads"));
        prefs.save().unwrap();

        let mut reloaded = Prefs::load(&path);
        assert!(reloaded.is_favorite(r"C:\Users\me\Downloads"));
        assert!(!reloaded.toggle_favorite(favorite(r"C:\Users\me\Downloads")));
        assert!(!reloaded.is_favorite(r"C:\Users\me\Downloads"));
        reloaded.save().unwrap();
        assert!(Prefs::load(&path).data().favorites.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn history_dedupes_moves_to_front_and_caps() {
        let dir = scratch("hist");
        let mut prefs = Prefs::load(dir.join("prefs.json"));
        assert!(prefs.record_history(r"C:\a"));
        assert!(prefs.record_history(r"C:\b"));
        assert!(!prefs.record_history(r"c:\B"), "已是最新不应重复写");
        assert_eq!(prefs.data().history, vec![r"C:\b", r"C:\a"]);

        for i in 0..(HISTORY_CAP + 10) {
            prefs.record_history(&format!(r"C:\dir{i}"));
        }
        assert_eq!(prefs.data().history.len(), HISTORY_CAP);
        assert_eq!(
            prefs.data().history.first().unwrap(),
            &format!(r"C:\dir{}", HISTORY_CAP + 9)
        );
        assert!(prefs.clear_history());
        assert!(!prefs.clear_history());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_file_falls_back_to_defaults() {
        let dir = scratch("corrupt");
        let path = dir.join("prefs.json");
        fs::write(&path, b"not json").unwrap();
        let prefs = Prefs::load(&path);
        assert!(prefs.data().favorites.is_empty());
        assert_eq!(prefs.data().drop_policy, "rename");
        assert!(
            path.with_extension("json.corrupt").exists(),
            "损坏文件应保留备份"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn hotkey_and_mft_live_default_and_persist() {
        let dir = std::env::temp_dir().join(format!("aie_prefs_hk_{}", std::process::id()));
        let path = dir.join("prefs.json");
        let _ = std::fs::remove_dir_all(&dir);
        let mut prefs = Prefs::load(&path);
        assert_eq!(prefs.data().hotkey, "Ctrl+Alt+E");
        assert!(prefs.data().mft_live);
        assert!(prefs.set_hotkey(" Win+Shift+E "));
        assert!(!prefs.set_hotkey("Win+Shift+E"));
        assert!(prefs.set_mft_live(false));
        prefs.save().unwrap();
        let back = Prefs::load(&path);
        assert_eq!(back.data().hotkey, "Win+Shift+E");
        assert!(!back.data().mft_live);
        // 旧版文件没有新字段时取默认值
        std::fs::write(&path, r#"{"favorites":[],"history":[]}"#).unwrap();
        let old = Prefs::load(&path);
        assert_eq!(old.data().hotkey, "Ctrl+Alt+E");
        assert!(old.data().mft_live);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn drop_policy_validates_and_persists() {
        let dir = scratch("policy");
        let path = dir.join("prefs.json");
        let mut prefs = Prefs::load(&path);
        assert!(prefs.set_drop_policy("ask"));
        assert!(!prefs.set_drop_policy("ask"));
        assert!(prefs.set_drop_policy("bogus"));
        assert_eq!(prefs.data().drop_policy, "rename", "非法值应回落到改名");
        prefs.save().unwrap();
        assert_eq!(Prefs::load(&path).data().drop_policy, "rename");
        let _ = fs::remove_dir_all(&dir);
    }
}
