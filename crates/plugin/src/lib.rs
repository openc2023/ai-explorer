//! 插件宿主（MVP）。
//!
//! 已实现：插件发现、清单解析、API 版本校验、独立进程、权限校验（宿主代读文件 +
//! 作用域限制）、超时终止、崩溃隔离、启用/禁用持久化。
//! 未实现（见 docs/PLUGINS.md）：常驻进程池、共享内存大载荷、清单签名。

mod host;
mod manifest;

pub use host::{PluginError, PluginHost, PluginStatus, PluginView, DEFAULT_TIMEOUT};
pub use manifest::{Manifest, ManifestError, API_VERSION};
