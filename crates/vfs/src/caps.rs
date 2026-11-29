/// provider 能力声明。
///
/// UI 依据它禁用操作，而不是先报错再提示（见 `docs/REQUIREMENTS.md` 第 8 节）。
/// 每个新增 provider 必须显式给出全部字段，避免"默认能写"这种危险默认值。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Caps {
    /// 可读目录与文件。
    pub read: bool,
    /// 可写（覆盖/新建）。
    pub write: bool,
    /// 支持随机读（断点续传依赖）。
    pub random_read: bool,
    /// 可订阅变更；不支持时 UI 只能手动刷新或轮询。
    pub watch: bool,
    /// mtime 可信；不可信时"按时间排序"要给出提示。
    pub reliable_mtime: bool,
    /// 大小写敏感（SMB 取决于服务器配置，不能假设）。
    pub case_sensitive: bool,
    /// 删除可进回收站。
    pub recycle_bin: bool,
    /// 支持符号链接。
    pub symlinks: bool,
}

impl Caps {
    pub fn local() -> Self {
        Self {
            read: true,
            write: true,
            random_read: true,
            watch: true,
            reliable_mtime: true,
            case_sensitive: cfg!(not(windows)),
            recycle_bin: true,
            symlinks: true,
        }
    }
}
