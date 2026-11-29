use std::future::Future;
use std::path::Path;
use std::pin::Pin;

use crate::cancel::Cancel;
use crate::caps::Caps;
use crate::entry::Entry;
use crate::error::VfsResult;
use crate::page::{ListPage, ListReq};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// 统一文件系统接口。本地与远程 provider 实现同一份契约，UI 不感知协议差异。
///
/// 用 `BoxFuture` 而不是 `async fn in trait`：需要 `dyn Vfs` 才能做 provider 注册表，
/// 且不想为此引入第三方宏 crate。
pub trait Vfs: Send + Sync {
    /// 能力声明。UI 据此禁用操作。
    fn caps(&self) -> Caps;

    /// 给用户看的名字，例如 "本地磁盘" / "NAS (smb)"。
    fn label(&self) -> &str;

    /// 分页列举目录。必须支持 `cancel`，且必须在有限时间内返回。
    fn list<'a>(&'a self, req: ListReq, cancel: &'a Cancel) -> BoxFuture<'a, VfsResult<ListPage>>;

    /// 单条元数据。
    fn stat<'a>(&'a self, path: &'a Path, cancel: &'a Cancel) -> BoxFuture<'a, VfsResult<Entry>>;
}
