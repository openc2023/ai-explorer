//! 统一文件系统抽象。
//!
//! 设计约束（见 `docs/REQUIREMENTS.md` 第 8 节、`docs/ARCHITECTURE.md` 第 2 节）：
//! - 分页列举，不一次读完整个目录；
//! - 每个调用都接受 [`Cancel`]，并保证在检查点返回 [`VfsError::Cancelled`]；
//! - provider 通过 [`Caps`] 声明能力，UI 据此禁用操作，而不是靠报错试错；
//! - 本 crate 不依赖终端、不依赖 UI、不依赖 AI 层。

pub mod cancel;
pub mod caps;
pub mod entry;
pub mod error;
pub mod local;
pub mod page;
pub mod preview;
pub mod traits;

pub use cancel::Cancel;
pub use caps::Caps;
pub use entry::{Entry, Kind};
pub use error::{VfsError, VfsResult};
pub use local::LocalFs;
pub use page::{ListPage, ListReq, Sort, SortKey};
pub use traits::{BoxFuture, Vfs};
