# 架构

## 1. 进程模型

```
┌──────────────────────────────┐
│ UI 主进程 (Tauri + WebView2) │  输入 · 渲染 · 布局 · 本地状态
└──────────────┬───────────────┘
               │ 异步 IPC（命令 + 事件，双向可取消）
┌──────────────▼───────────────┐
│ core：任务调度 / 会话 / 缓存 │  无阻塞等待；每个任务带 deadline 与 cancel token
└───┬───────┬───────┬───────┬──┘
    │       │       │       │
 ┌──▼──┐ ┌──▼──┐ ┌──▼──┐ ┌──▼────┐
 │ I/O │ │缩略图│ │索引 │ │传输   │   线程池，按能力分区，独立队列与并发上限
 └─────┘ └─────┘ └─────┘ └───────┘
    │
 ┌──▼────────────┐  ┌──────────────┐
 │ provider 连接 │  │ 插件宿主进程 │  崩溃隔离，RPC 超时即杀
 │ SMB/SFTP/...  │  │ (不可信代码) │
 └───────────────┘  └──────────────┘
```

原则：

- UI 进程不做任何同步文件 IO，也不 import 任何网络库。
- 每条 IPC 请求都有 `request_id`、`deadline`、`cancel`；UI 侧超时后立即放弃等待并展示可重试状态。
- 重活（缩略图解码、3D 解析、压缩、索引、传输）在 worker；不可信代码（插件、外部 AI 生成脚本）在独立进程。
- 单一职责的隔离级别：本地 IO 用线程池即可（失败=错误码），网络与插件用独立进程/独立监控（失败=进程级隔离）。

## 1.1 分层与依赖方向

```
        ┌──────────────┐
        │ UI (前端)    │  只通过 IPC 命令/事件与 core 交互
        └──────┬───────┘
               │  IPC
        ┌──────▼───────┐
        │ core         │  任务调度 · 会话 · 缓存 · 状态机
        └──┬────┬───┬──┘
      ┌────▼┐ ┌─▼──┐ ┌▼────┐ ┌─────────┐
      │ vfs │ │prev│ │ xfer│ │ index   │   主体能力
      └─────┘ └────┘ └─────┘ └─────────┘
               ▲
               │ 只读调用，反向不存在
        ┌──────┴───────┐   ┌──────────────┐
        │ ai (可选)    │   │ mcp (可选)   │   叶子模块：可整体删除
        └──────────────┘   └──────────────┘
```

- **主体 crate 不知道 AI 存在**：`core`/`vfs`/`preview`/`transfer`/`index` 不引用 `ai`/`mcp` 的任何类型。
- **AI 只能作为调用方**：需要文件能力时走与 UI 相同的 core API，不直连 `vfs` 内部实现，不绕过权限与超时。
- **编译期可裁剪**：`ai`/`mcp` 是 Cargo feature（默认关）。关闭后不编译、不链接、不初始化。
- **运行期可卸载**：UI 侧 AI 面板为懒加载独立 chunk，关闭时既不请求也不挂载。
- 判定"分层没破"的方法就是删除测试：删掉 AI 两 crate + 对应 UI 目录仍能编译，见 [`adr/0001-ai-is-optional.md`](adr/0001-ai-is-optional.md)。

### 1.2 任务调度（借鉴 Yazi 的公开设计）

```
micro 池（默认 5 worker）  列目录 / mime 探测 / 缩略图 / 预载
macro 池（默认 10 worker） 复制 / 移动 / 压缩 / 传输 / 索引
优先级 low < normal < high，高优先级可抢占排队中的低优先级
```

- **micro 帮 macro**：macro 空闲时协助小任务，避免"大任务堵住小任务"。
- **可丢弃**：IO 用 abort，CPU 用 `Atomic` ticket 逐行检查，插件按 deadline 中断。语义统一为 `Cancel`。
- **页码级预载**：只预载可见页 ±1 页，不预取整目录。
- **增量刷新**：文件变更只更新受影响条目，不重读目录。
- **渲染合并**：多事件合并为一帧，进度类事件 ≥100ms 节流。

出处与偏离理由见 [`RESEARCH-yazi.md`](RESEARCH-yazi.md)。偏离之处：我们按"网络/插件/预览/索引"分区隔离，而非统一线程池，因为失败域不同（网络要能放弃线程，插件要能杀进程）。

## 2. 统一文件系统抽象

```rust
// 概念草案，不是最终签名
pub struct Entry {
    pub name: String,
    pub kind: Kind,            // Dir | File | Symlink | Other
    pub size: Option<u64>,     // 远程可能未知
    pub mtime: Option<i64>,
    pub attrs: Attrs,          // hidden / readonly / exec
    pub icon_hint: Option<IconRef>,
}

pub struct Caps {
    pub read: bool,
    pub write: bool,
    pub random_read: bool,     // 断点续传依赖
    pub watch: bool,           // 是否可订阅变更
    pub reliable_mtime: bool,
    pub case_sensitive: bool,
    pub perms: bool,
    pub recycle_bin: bool,     // 删除是否可回收
    pub symlinks: bool,
}

#[async_trait]
pub trait Vfs: Send + Sync {
    fn caps(&self) -> Caps;
    async fn list(&self, dir: &Path, page: Page, cancel: Cancel) -> Result<ListPage>;
    async fn stat(&self, p: &Path, cancel: Cancel) -> Result<Entry>;
    async fn read_range(&self, p: &Path, off: u64, len: u32, cancel: Cancel) -> Result<Bytes>;
    async fn write_stream(&self, p: &Path, src: ByteStream, cancel: Cancel) -> Result<()>;
    async fn rename(&self, from: &Path, to: &Path, cancel: Cancel) -> Result<()>;
    async fn remove(&self, p: &Path, mode: RemoveMode, cancel: Cancel) -> Result<()>;
    async fn watch(&self, dir: &Path) -> Result<WatchHandle>;   // 不支持则返回 Unsupported
}
```

要点：

- `list` 必须支持**分页/增量**（首批快排 + 后续流式补齐），不能用"读完整个目录再返回"。
- `Caps` 决定 UI 能力，而不是靠错误码试错。例如 S3 无目录语义 → 用前缀模拟；FTP 无 watch → 禁用自动刷新，改手动/轮询。
- 路径抽象：`Uri { provider, host, path }`，不要用裸 `String` 拼接；Windows 长路径、UNC、非 UTF-8 文件名各自有明确处理策略。

## 3. 连接状态机

```
        connect ok
  ┌──────────────────► online ──┬── slow/responsive
  │                             ▼
offline ◄── timeout/fail ── degraded ── ok ──► online
  │  ▲
  │  └── reconnect (指数退避, 上限, 手动立即重试)
  └── cached snapshot shown, 操作禁用 + 原因提示
```

- 断开后 UI 立刻显示缓存快照 + `离线` 徽标，不弹模态、不锁界面。
- 后台重连失败不刷屏：只在状态变化时提示一次。
- 已发起的任务按策略处理：可安全重试的（读、列目录）自动重试一次；写/删除不自动重放（避免重复副作用）。

## 4. IPC 契约

| 方向 | 形式 | 例子 |
|---|---|---|
| UI → core | 命令，带 `id`/`deadline`/`cancel` | `list_dir { uri, cursor, limit }`、`cancel { id }` |
| core → UI | 事件流 | `dir_page`、`thumb_ready`、`progress`、`conn_state`、`task_failed`、`stall_warning` |

- 所有事件可丢弃（UI 用最新状态覆盖），进度类事件做节流（≥100ms 合并）。
- 命令失败返回结构化错误：`{ kind, retriable, message, cause? }`，UI 据此决定"重试/跳过/改设置"。

## 5. 缓存与索引

| 缓存 | 键 | 上限策略 |
|---|---|---|
| 目录条目 | `(uri, cursor)` | 按内存预算 LRU，超时失效 |
| 缩略图 | `(uri, size, mtime)` | 磁盘 LRU（默认上限可配），启动时清理 |
| 图标 | `(exe 或 ext, dpi)` | 磁盘，长期 |
| 搜索索引 | 路径 + 元数据 | 可全关；低优先级；增量更新 |

缩略图不做"目录预取风暴"：只对可视区 + 一屏余量生成，滚动离开即取消。

## 6. 崩溃恢复

- 会话状态（窗口、标签、双栏布局、每个标签的路径与排序、未完成传输条目）定期落盘为 journal（原子写：临时文件 + rename）。
- 启动时读 journal，恢复布局；传输任务标记为"中断"，由用户选择续传或丢弃，不静默继续。
- 硬崩溃（kill -9 / 断电）后不得出现"打不开"：journal 损坏时回退到上次良好快照并提示。

## 7. 插件宿主

完整规格见 [`PLUGINS.md`](PLUGINS.md)，这里只记进程与数据流。

### 7.1 数据流

```
UI 面板/菜单 ──► core.plugin_call{id, args, deadline}
                      │
              ┌───────▼────────┐
              │ 权限闸门         │  清单声明 + 运行时授予的作用域 token
              └───────┬────────┘
              ┌───────▼────────┐       stdio JSON-RPC（控制）
              │ plugin host 进程│ ◄───► 共享内存（>256KB 载荷：缩略图/预览帧）
              │  Job Object 限额│
              └───────┬────────┘
                   watchdog / 心跳 / 通话超时 → 杀进程
```

- 宿主进程由 core 拉起，**不继承**主程序环境变量与凭证；只注入该插件专属配置目录。
- 调用一律带 deadline 与 cancel；超时即杀，不做"等它自己退出"。
- 插件不接收原始路径，只接收作用域 token；路径规范化、符号链接/junction 解析、UNC 与长路径处理都在宿主侧完成。

### 7.2 生命周期

`未加载 → 激活（用户操作/事件）→ 运行 → 空闲 5 分钟 → 终止`。不预热、不常驻、不随应用启动。首启用 UI 骨架吸收延迟（"正在加载插件…"），文件操作全程可用。

崩溃退避 1s/4s/16s；5 分钟内 3 次崩溃 → 隔离停用，保留日志与"重试一次"。

### 7.3 内置 provider 与外部插件

- 共用 `crates/sdk` 的数据结构与能力声明，避免两套类型漂移。
- 内置 provider（本地 IO、SMB、SFTP、缩略图）在进程内直接调用，**只跳过 IPC，不跳过权限语义与超时**。
- 外部插件 v1 只支持 `external-process`；`wasm` 留到 P2 评估（重负载与 GPU 场景不适用）。

### 7.4 UI 扩展

声明式优先：菜单项、面板容器由清单 `contributes` 描述，宿主懒加载。需要自定义界面时开独立 WebView（独立 profile、无 node 集成、收紧 CSP），只走类型化消息。禁止向主界面注入任意 DOM。

## 8. 平台适配边界

| 能力 | Windows | Linux | macOS |
|---|---|---|---|
| 文件 IO | std / win32 长路径 | std | std |
| 图标提取 | Shell API | 主题图标 | NSWorkspace |
| 回收站 | Shell API | freedesktop Trash | NSFileManager |
| 拖拽/剪贴板 | OLE | X11/Wayland | NSPasteboard |
| 热键 | RegisterHotKey | X11/portal | Carbon/EventTap |

`Platform Adapter` 只暴露上述语义接口；`Vfs` 层与平台无关，Linux 移植时不改 UI 与 core 逻辑。

## 9. 待验证的技术风险

1. Win+E 拦截在不同 Windows 版本上的可行性与回滚可靠性。
2. 默认文件夹管理器注册（`HKCU\...\Folder\shell`）对"资源管理器打开位置"语义的影响。
3. WebView2 在 100k 项虚拟列表下的内存与滚动帧率。
4. SMB 失联时内核级挂起（不可取消的 `read`）——需要评估"每次 IO 走独立线程 + 超时后放弃线程"的代价。
5. 大目录 `list` 在 SMB 上的增量能力（部分服务器不返回分页）。
