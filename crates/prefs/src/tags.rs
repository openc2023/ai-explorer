//! 颜色标签：路径 → 颜色，独立文件 `tags.json`，原子写入。
//!
//! 按路径记录（读取零额外 IO，列目录时不必逐个读文件属性）；代价是在本程序之外改名/移动会丢标签。
//! 本程序内的重命名通过 [`Tags::move_path`] 迁移（目录连同子项一起）。

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

pub const COLORS: [&str; 6] = ["red", "orange", "yellow", "green", "blue", "purple"];

pub struct Tags {
    path: PathBuf,
    /// 小写路径 → (原始路径, 颜色)
    map: BTreeMap<String, (String, String)>,
}

fn key(p: &str) -> String {
    p.trim_end_matches(['\\', '/']).to_lowercase()
}

impl Tags {
    pub fn load(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let mut map = BTreeMap::new();
        if let Ok(text) = fs::read_to_string(&path) {
            if let Ok(list) = serde_json::from_str::<Vec<(String, String)>>(&text) {
                for (p, c) in list {
                    if COLORS.contains(&c.as_str()) {
                        map.insert(key(&p), (p, c));
                    }
                }
            }
        }
        Self { path, map }
    }

    pub fn save(&self) -> Result<(), String> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("创建配置目录：{e}"))?;
        }
        let list: Vec<&(String, String)> = self.map.values().collect();
        let tmp = self.path.with_extension("json.tmp");
        fs::write(&tmp, serde_json::to_string(&list).map_err(|e| e.to_string())?)
            .map_err(|e| format!("写标签：{e}"))?;
        fs::rename(&tmp, &self.path).map_err(|e| format!("提交标签：{e}"))
    }

    /// 全部标签：(原始路径, 颜色)。
    pub fn all(&self) -> Vec<(String, String)> {
        self.map.values().cloned().collect()
    }

    /// 设置颜色；空串或未知颜色表示移除。返回是否有变化。
    pub fn set(&mut self, path: &str, color: &str) -> bool {
        let k = key(path);
        if COLORS.contains(&color) {
            if self.map.get(&k).is_some_and(|old| old.1 == color) {
                return false;
            }
            let v = (path.trim_end_matches(['\\', '/']).to_string(), color.to_string());
            self.map.insert(k, v);
            true
        } else {
            self.map.remove(&k).is_some()
        }
    }

    /// 重命名/移动后迁移标签：自身与（目录时）所有子项。返回迁移条数。
    pub fn move_path(&mut self, from: &str, to: &str) -> usize {
        let (fk, to) = (key(from), to.trim_end_matches(['\\', '/']).to_string());
        let prefix = format!("{fk}\\");
        let hits: Vec<String> = self
            .map
            .keys()
            .filter(|k| **k == fk || k.starts_with(&prefix))
            .cloned()
            .collect();
        for k in &hits {
            let (orig, color) = self.map.remove(k).unwrap();
            let rest = &orig[from.trim_end_matches(['\\', '/']).len().min(orig.len())..];
            let new_path = format!("{to}{rest}");
            self.map.insert(key(&new_path), (new_path, color));
        }
        hits.len()
    }

    pub fn file_path(&self) -> &Path {
        &self.path
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_move_persist() {
        let dir = std::env::temp_dir().join(format!("aie-tags-{}", std::process::id()));
        let f = dir.join("tags.json");
        let _ = fs::remove_dir_all(&dir);
        let mut t = Tags::load(&f);
        assert!(t.set(r"C:\Work\a.txt", "red"));
        assert!(!t.set(r"c:\work\A.TXT", "red"), "大小写不敏感、无变化");
        assert!(t.set(r"C:\Work\Sub", "blue"));
        assert!(t.set(r"C:\Work\Sub\deep.md", "green"));
        assert!(!t.set(r"C:\x", "pink"), "未知颜色视为移除，原本没有则无变化");
        assert_eq!(t.move_path(r"C:\Work\Sub", r"C:\Work\Renamed"), 2);
        t.save().unwrap();
        let back = Tags::load(&f);
        let all = back.all();
        assert!(all.contains(&(r"C:\Work\Renamed".into(), "blue".into())));
        assert!(all.contains(&(r"C:\Work\Renamed\deep.md".into(), "green".into())));
        assert!(all.contains(&(r"C:\Work\a.txt".into(), "red".into())));
        assert_eq!(all.len(), 3);
        let mut t = back;
        assert!(t.set(r"C:\Work\a.txt", ""));
        assert_eq!(t.all().len(), 2);
        let _ = fs::remove_dir_all(&dir);
    }
}
