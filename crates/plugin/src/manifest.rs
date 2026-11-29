use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// 宿主实现的插件 API 主版本。插件必须声明同一个主版本。
pub const API_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Manifest {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub version: String,
    #[serde(default)]
    pub description: String,
    pub api_version: u32,
    /// 目前只支持 external-process。
    #[serde(default)]
    pub runtime: String,
    #[serde(default = "default_activation")]
    pub activation: String,
    /// 入口文件（相对插件目录），仅用于展示/校验。
    #[serde(default)]
    pub entry: String,
    /// 启动命令，默认 node。
    #[serde(default = "default_command")]
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub permissions: Vec<String>,
    #[serde(default)]
    pub contributes: Contributes,
}

fn default_command() -> String {
    "node".to_string()
}

fn default_activation() -> String {
    "on-demand".to_string()
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Contributes {
    #[serde(default)]
    pub commands: Vec<CommandContribution>,
    /// 专业格式预览扩展：声明扩展名 + 插件内命令。
    #[serde(default)]
    pub previews: Vec<PreviewContribution>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PreviewContribution {
    /// 例如 ["glb", "gltf"]，可带点。
    pub extensions: Vec<String>,
    /// 插件命令名，返回 { "text": "..." }。
    pub command: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CommandContribution {
    pub id: String,
    #[serde(default)]
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ManifestError {
    Missing(String),
    Io(String),
    Json(String),
    Invalid(String),
}

impl std::fmt::Display for ManifestError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing(m) => write!(f, "缺少清单：{m}"),
            Self::Io(m) => write!(f, "读取失败：{m}"),
            Self::Json(m) => write!(f, "清单不是合法 JSON：{m}"),
            Self::Invalid(m) => write!(f, "清单无效：{m}"),
        }
    }
}

impl std::error::Error for ManifestError {}

impl Manifest {
    pub fn load(dir: &Path) -> Result<Self, ManifestError> {
        let path = dir.join("manifest.json");
        let text = std::fs::read_to_string(&path)
            .map_err(|e| ManifestError::Missing(format!("{}：{e}", path.display())))?;
        let manifest: Manifest = serde_json::from_str(&text)
            .map_err(|e| ManifestError::Json(format!("{}：{e}", path.display())))?;
        manifest.validate(dir)?;
        Ok(manifest)
    }

    pub fn validate(&self, dir: &Path) -> Result<(), ManifestError> {
        if self.id.is_empty() || self.id.len() > 64 {
            return Err(ManifestError::Invalid("id 为空或过长".into()));
        }
        if !self
            .id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        {
            return Err(ManifestError::Invalid("id 只能包含字母数字和 - _ .".into()));
        }
        if self.runtime != "external-process" {
            return Err(ManifestError::Invalid(format!(
                "runtime 必须是 external-process，实际 {}",
                self.runtime
            )));
        }
        if self.entry.is_empty() {
            return Err(ManifestError::Invalid("entry 不能为空".into()));
        }
        for preview in &self.contributes.previews {
            if preview.extensions.is_empty() {
                return Err(ManifestError::Invalid(
                    "preview 至少声明一个扩展名".into(),
                ));
            }
            if preview.command.is_empty() {
                return Err(ManifestError::Invalid("preview.command 不能为空".into()));
            }
        }

        // 防目录穿越：入口必须落在插件目录内。
        let entry_path: PathBuf = dir.join(&self.entry);
        let canon_dir = dir
            .canonicalize()
            .map_err(|e| ManifestError::Io(format!("{}：{e}", dir.display())))?;
        let canon_entry = entry_path
            .canonicalize()
            .map_err(|e| ManifestError::Missing(format!("{}：{e}", entry_path.display())))?;
        if !canon_entry.starts_with(&canon_dir) {
            return Err(ManifestError::Invalid("entry 越出插件目录".into()));
        }

        Ok(())
    }
}
