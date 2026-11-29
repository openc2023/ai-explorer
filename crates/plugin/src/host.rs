use std::collections::{BTreeMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use serde::Serialize;
use serde_json::{json, Value};

use crate::manifest::{Manifest, ManifestError, API_VERSION};

/// 单次调用默认超时。超时即杀进程，绝不让插件拖住界面。
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(2);

/// 传给插件的正文上限（宿主代读，插件拿不到原始路径句柄）。
const MAX_CONTENT: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", content = "detail", rename_all = "camelCase")]
pub enum PluginStatus {
    Enabled,
    Disabled,
    Incompatible(u32),
    Invalid(String),
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PluginView {
    pub id: String,
    pub name: String,
    pub version: String,
    pub status: PluginStatus,
    pub commands: Vec<String>,
    pub permissions: Vec<String>,
    /// 该插件声明可预览的扩展名（不含点）。
    pub previews: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PluginError {
    NotFound(String),
    Disabled(String),
    Incompatible { id: String, api: u32 },
    /// 未声明权限，或目标路径超出宿主授予的作用域。
    PermissionDenied(String),
    UnknownCommand(String),
    Timeout { id: String, ms: u64 },
    Crashed {
        id: String,
        code: Option<i32>,
        stderr: String,
    },
    BadResponse(String),
    Spawn(String),
    Io(String),
    Manifest(String),
}

impl std::fmt::Display for PluginError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound(id) => write!(f, "插件不存在：{id}"),
            Self::Disabled(id) => write!(f, "插件已禁用：{id}"),
            Self::Incompatible { id, api } => {
                write!(f, "插件 {id} 的 api_version={api}，宿主只支持 {API_VERSION}")
            }
            Self::PermissionDenied(why) => write!(f, "权限拒绝：{why}"),
            Self::UnknownCommand(cmd) => write!(f, "插件没有声明该命令：{cmd}"),
            Self::Timeout { id, ms } => write!(f, "插件 {id} 超时（{ms} ms），已终止"),
            Self::Crashed { id, code, stderr } => {
                write!(f, "插件 {id} 异常退出（code={code:?}）：{stderr}")
            }
            Self::BadResponse(why) => write!(f, "插件响应不合法：{why}"),
            Self::Spawn(why) => write!(f, "启动插件失败：{why}"),
            Self::Io(why) => write!(f, "IO 失败：{why}"),
            Self::Manifest(why) => write!(f, "清单错误：{why}"),
        }
    }
}

impl std::error::Error for PluginError {}

struct Entry {
    manifest: Manifest,
    dir: PathBuf,
    status: PluginStatus,
}

/// 插件宿主。
///
/// MVP 策略：**每次调用启动一个进程，拿到一个响应就杀掉**。
/// 好处是天然"不常驻、按需启动、崩溃不传染"；代价是每次约几十毫秒的进程启动开销。
/// 常驻进程池留到有性能需求时再加，协议不变。
pub struct PluginHost {
    root: PathBuf,
    scope: PathBuf,
    entries: BTreeMap<String, Entry>,
    disabled: HashSet<String>,
}

impl PluginHost {
    /// 扫描插件目录。清单无效的目录会被跳过（不影响其它插件）。
    pub fn discover(root: impl Into<PathBuf>, scope: impl Into<PathBuf>) -> Result<Self, PluginError> {
        let root = root.into();
        let scope = scope.into();
        std::fs::create_dir_all(&root)
            .map_err(|e| PluginError::Io(format!("{}：{e}", root.display())))?;

        let disabled = load_disabled(&root.join("disabled.json"));
        let mut entries = BTreeMap::new();

        let rd = std::fs::read_dir(&root)
            .map_err(|e| PluginError::Io(format!("{}：{e}", root.display())))?;

        for item in rd.flatten() {
            if !item.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                continue;
            }
            let dir = item.path();
            let Ok(manifest) = Manifest::load(&dir) else {
                continue;
            };

            let status = if manifest.api_version != API_VERSION {
                PluginStatus::Incompatible(manifest.api_version)
            } else if disabled.contains(&manifest.id) {
                PluginStatus::Disabled
            } else {
                PluginStatus::Enabled
            };

            entries.insert(
                manifest.id.clone(),
                Entry {
                    manifest,
                    dir,
                    status,
                },
            );
        }

        Ok(Self {
            root,
            scope,
            entries,
            disabled,
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn list(&self) -> Vec<PluginView> {
        self.entries
            .values()
            .map(|e| PluginView {
                id: e.manifest.id.clone(),
                name: e.manifest.name.clone(),
                version: e.manifest.version.clone(),
                status: e.status.clone(),
                commands: e
                    .manifest
                    .contributes
                    .commands
                    .iter()
                    .map(|c| c.id.clone())
                    .collect(),
                permissions: e.manifest.permissions.clone(),
                previews: e
                    .manifest
                    .contributes
                    .previews
                    .iter()
                    .flat_map(|p| p.extensions.iter())
                    .map(|ext| ext.trim_start_matches('.').to_lowercase())
                    .collect(),
            })
            .collect()
    }

    /// 找到能预览该扩展名的已启用插件及其命令。
    pub fn preview_provider(&self, extension: &str) -> Option<(String, String)> {
        let extension = extension.trim_start_matches('.').to_lowercase();
        let mut enabled: Vec<&Entry> = self
            .entries
            .values()
            .filter(|entry| matches!(&entry.status, PluginStatus::Enabled))
            .collect();
        enabled.sort_by(|a, b| a.manifest.id.cmp(&b.manifest.id));
        for entry in enabled {
            for preview in &entry.manifest.contributes.previews {
                if preview
                    .extensions
                    .iter()
                    .any(|ext| ext.trim_start_matches('.').eq_ignore_ascii_case(&extension))
                {
                    return Some((entry.manifest.id.clone(), preview.command.clone()));
                }
            }
        }
        None
    }

    /// 启用/禁用并持久化到 `disabled.json`。
    pub fn set_enabled(&mut self, id: &str, enabled: bool) -> Result<(), PluginError> {
        let entry = self
            .entries
            .get_mut(id)
            .ok_or_else(|| PluginError::NotFound(id.to_string()))?;

        if let PluginStatus::Incompatible(api) = entry.status {
            if enabled {
                return Err(PluginError::Incompatible {
                    id: id.to_string(),
                    api,
                });
            }
        }

        entry.status = if enabled {
            PluginStatus::Enabled
        } else {
            PluginStatus::Disabled
        };

        if enabled {
            self.disabled.remove(id);
        } else {
            self.disabled.insert(id.to_string());
        }

        save_disabled(&self.root.join("disabled.json"), &self.disabled);
        Ok(())
    }

    /// 调用插件命令。
    ///
    /// `path` 存在时：要求插件声明 `filesystem.read`，且路径必须落在宿主作用域内；
    /// 文件由**宿主读取**后以 `content` 传给插件，插件不接触原始路径。
    pub fn invoke(
        &self,
        id: &str,
        command: &str,
        path: Option<&Path>,
    ) -> Result<Value, PluginError> {
        self.invoke_with_timeout(id, command, path, DEFAULT_TIMEOUT)
    }

    pub fn invoke_with_timeout(
        &self,
        id: &str,
        command: &str,
        path: Option<&Path>,
        timeout: Duration,
    ) -> Result<Value, PluginError> {
        let entry = self
            .entries
            .get(id)
            .ok_or_else(|| PluginError::NotFound(id.to_string()))?;

        match &entry.status {
            PluginStatus::Enabled => {}
            PluginStatus::Disabled => return Err(PluginError::Disabled(id.to_string())),
            PluginStatus::Incompatible(api) => {
                return Err(PluginError::Incompatible {
                    id: id.to_string(),
                    api: *api,
                })
            }
            PluginStatus::Invalid(why) => return Err(PluginError::Manifest(why.clone())),
        }

        if !entry
            .manifest
            .contributes
            .commands
            .iter()
            .any(|c| c.id == command)
        {
            return Err(PluginError::UnknownCommand(command.to_string()));
        }

        let mut params = serde_json::Map::new();
        if let Some(p) = path {
            if !entry.manifest.permissions.iter().any(|x| x == "filesystem.read") {
                return Err(PluginError::PermissionDenied(
                    "插件未声明 filesystem.read".to_string(),
                ));
            }

            let canon = p
                .canonicalize()
                .map_err(|e| PluginError::Io(format!("{}：{e}", p.display())))?;
            let scope = self
                .scope
                .canonicalize()
                .unwrap_or_else(|_| self.scope.clone());
            if !canon.starts_with(&scope) {
                return Err(PluginError::PermissionDenied(format!(
                    "{} 不在授权作用域 {} 内",
                    canon.display(),
                    scope.display()
                )));
            }

            let bytes =
                std::fs::read(&canon).map_err(|e| PluginError::Io(format!("{}：{e}", canon.display())))?;
            let head = &bytes[..bytes.len().min(MAX_CONTENT)];
            params.insert("path".into(), json!(canon.to_string_lossy()));
            params.insert("content".into(), json!(String::from_utf8_lossy(head)));
            params.insert("truncated".into(), json!(bytes.len() > MAX_CONTENT));
        }

        let request = json!({
            "id": 1,
            "api_version": API_VERSION,
            "command": command,
            "permissions": entry.manifest.permissions,
            "params": params,
        });

        let line = serde_json::to_string(&request)
            .map_err(|e| PluginError::BadResponse(e.to_string()))?;

        let mut command_line = Command::new(&entry.manifest.command);
        command_line
            .args(&entry.manifest.args)
            .current_dir(&entry.dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());

        let mut child = command_line
            .spawn()
            .map_err(|e| PluginError::Spawn(format!("{}：{e}", entry.manifest.command)))?;

        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(line.as_bytes());
            let _ = stdin.write_all(b"\n");
        }

        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| PluginError::Spawn("拿不到 stdout".to_string()))?;

        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut buf = String::new();
            let _ = reader.read_line(&mut buf);
            let _ = tx.send(buf);
        });

        let timeout_ms = timeout.as_millis() as u64;

        let response = match rx.recv_timeout(timeout) {
            Ok(line) => line,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(PluginError::Timeout {
                    id: id.to_string(),
                    ms: timeout_ms,
                });
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => String::new(),
        };

        // 一次性调用：拿到响应就结束进程，避免残留。
        let _ = child.kill();
        let output = child.wait_with_output().ok();
        let stderr = output
            .as_ref()
            .map(|o| String::from_utf8_lossy(&o.stderr).trim().to_string())
            .unwrap_or_default();

        if response.trim().is_empty() {
            return Err(PluginError::Crashed {
                id: id.to_string(),
                code: output.as_ref().and_then(|o| o.status.code()),
                stderr,
            });
        }

        let value: Value = serde_json::from_str(response.trim())
            .map_err(|e| PluginError::BadResponse(format!("{e}：{}", response.trim())))?;

        let ok = value.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
        if !ok {
            let err = value
                .get("error")
                .and_then(|v| v.as_str())
                .unwrap_or("插件返回失败但未给出原因");
            return Err(PluginError::BadResponse(err.to_string()));
        }

        Ok(value.get("result").cloned().unwrap_or(Value::Null))
    }
}

fn load_disabled(path: &Path) -> HashSet<String> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return HashSet::new();
    };
    serde_json::from_str::<Vec<String>>(&text)
        .map(|v| v.into_iter().collect())
        .unwrap_or_default()
}

fn save_disabled(path: &Path, disabled: &HashSet<String>) {
    let mut list: Vec<&String> = disabled.iter().collect();
    list.sort();
    if let Ok(text) = serde_json::to_string_pretty(&list) {
        let _ = std::fs::write(path, text);
    }
}

impl From<ManifestError> for PluginError {
    fn from(e: ManifestError) -> Self {
        PluginError::Manifest(e.to_string())
    }
}
