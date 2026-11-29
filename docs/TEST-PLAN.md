# 测试计划

原则：**编译通过 ≠ 功能正常。** 能在自动化里验证的绝不推给人；只有真实桌面交互集中成一份清单，由你一次跑完。

## 一、自动化（已经能跑）

```powershell
cd C:\Users\USER\Downloads\esp32\ai-explorer
$env:CARGO_HOME = "$PWD\.toolchain\cargo"; $env:PATH = "$env:CARGO_HOME\bin;$env:PATH"
$env:TEMP = "$PWD\tmp"; $env:TMP = $env:TEMP
cargo test            # 111 passed / 0 failed / 4 ignored
```

| 关注点 | 覆盖 | 位置 |
|---|---|---|
| 十万文件大目录 | 首屏 143 ms、翻页 0.13 ms/页、排序翻页 0.08 ms/页 | `vfs/tests/bench_large.rs`（ignored，手动跑） |
| 分页不重不漏、跨页全局有序 | 120 项分页、60 项按大小降序分页 | `vfs/tests/local_list.rs` |
| 无权限/不存在 | `NotFound`、`PermissionDenied` 映射 | `vfs/tests/local_list.rs` |
| 损坏/二进制预览 | 前 8KB NUL 判定、UTF-8 边界截断 | `vfs/tests/preview.rs` |
| 大文件复制与取消 | 8MB 文件首块后取消，目标不留半成品 | `ops/tests/basic.rs` |
| 重名与冲突 | Skip / Overwrite / Rename 三策略 | 同上 |
| 回收站与恢复 | `$I`/`$R` 格式往返、按原路径还原、目标冲突拒绝 | `winrecycle` 单元 + ignored 端到端 |
| 插件无限等待 | 250ms 超时 → 杀进程，3s 内返回 | `plugin/tests/host.rs` |
| 插件异常退出 | 退出码 3 → `Crashed`，其它插件仍可调用 | 同上 |
| 插件权限 | 未声明权限、越出作用域均拒绝 | 同上 |
| 插件禁用/启用持久化 | `disabled.json` 重载后仍生效 | 同上 |
| 任务调度 | 资源类隔离、按类队列上限、交互优先、worker 空闲回收与 submit 补建、全局并发预算、排队取消、超时不强杀只记账、远程饱和不影响本地 | `task/tests/scheduler.rs`（12 例） |
| 路径分类 | UNC / `\\?\UNC` / 映射网络盘 / 可移动盘 → 远程池；固定盘、光驱、设备路径、相对路径 → 本地池 | `platform` 单元 8 例 + 桌面壳 1 例 |
| 传输引擎 | 进度、取消无残留、冲突改名、覆盖失败保留原目标、SHA-256 校验、先校验临时文件再原子替换 | `transfer/tests/transfer.rs`（7 例） |
| 源句柄保护 | `FILE_SHARE_READ` 持有期间禁止写入/按路径删除；同一句柄校验 + 删除；独占源失败时源与旧目标均保留 | `transfer/src/source.rs` 单元 2 例 + `transfer/tests/*` 2 例 |
| 磁盘/写入故障 | 注入中途写满、`sync_all` 失败、临时文件创建失败：均保留源与旧目标、清理临时文件 | `transfer/src/lib.rs` 单元 3 例 |
| 暂停/恢复 | 暂停期间不提交目标；恢复后完整复制并通过校验 | `transfer/src/lib.rs` 单元 1 例 |
| 目录树传输 | 嵌套目录、拒绝目标在源内、冲突改名、链接/联接点跳过 | `transfer/tests/tree.rs`（4 例） |
| 断点续传 | 源 size/mtime 不变则跳过；变化则重传 | 同上（续传用例） |
| 目录移动两阶段 | 复制校验后删源；复制失败保留源；崩溃后按记录恢复；目标被篡改阻断删源；目标缺失阻断；源已删时恢复幂等 | `transfer/tests/move.rs`（18 例） |
| 强杀恢复 | 子进程 `TerminateProcess` 后，日志可能停在复制途中或删源前；恢复重新扫描源目录补齐剩余文件并完成删源 | `move_probe` 二进制 + `transfer/tests/move.rs`（强杀、中断续复制各 1 例） |
| 日志损坏 | 非法 JSON、真实日志截断均拒绝恢复，源与已复制目标不破坏 | `transfer/tests/move.rs`（2 例） |
| 系统剪贴板 | CF_HDROP 头偏移/宽字符/多文件/双 NUL 编码；真实剪贴板读写需桌面实机 | `shell` 单元 2 例 |
| 四种冲突策略 | ask/overwrite/skip/rename 解析与具体策略映射；ask 不自动执行、由 UI 选择后重提 | `transfer` 单元 2 例 + `paste_paths` |
| OLE 拖拽 | `IDropTarget` 注册、`DoDragDrop` + `IDataObject`/`IDropSource` 编译通过；与 Explorer/桌面互拖未自动化 | 需桌面实机 |
| 回收站官方接口 | 探针门控：探针失败返回 Unavailable，由调用方回退 | `winrecycle` 2 单元 + 3 ignored 端到端 |
| 内存增长 | 目录缓存 LRU 12、单目录上限 20 万 | `vfs` 常量 + 代码审查（**未实测 RSS**） |

**尚未自动化**：远程断开（SMB/SFTP 还没实现）、多窗口（GUI）、真实系统回收站写入（受限会话无法写 `$Recycle.Bin`）。路径分类的真实映射网络盘/U 盘需在用户桌面环境挂载后验证；分类逻辑本身用注入的驱动器类型覆盖了 `DRIVE_REMOTE`/`DRIVE_REMOVABLE`。磁盘满用注入写入器模拟，未在真实满盘卷上跑；断电/蓝屏恢复未覆盖（只覆盖进程被 `TerminateProcess` 强杀）。系统剪贴板/拖拽的跨进程互通（Explorer 粘贴、Explorer ↔ 本程序拖拽）必须桌面实机验证；本会话不启动 GUI。

## 二、人工清单（一次跑完，不必每个功能都找我）

启动：

```powershell
cd C:\Users\USER\Downloads\esp32\ai-explorer
powershell -File scripts\run.ps1
# 或双击 run-app.bat（release 版）
```

| # | 操作 | 期望 |
|---|---|---|
| M1 | 打开窗口 | 能启动，显示主目录，无白屏 |
| M2 | 调整窗口大小 | 列表跟着变，不重叠、不横向滚动 |
| M3 | `Ctrl+T` 开 3 个标签，`Ctrl+W` 关 1 个 | 标签数量正确，关闭后焦点合理 |
| M4 | `Ctrl+\` 开双栏，`Tab` 切换焦点 | 两侧独立浏览，焦点可辨 |
| M5 | `Ctrl+M` 切多列，点两层目录 | 列逐步展开，横向滚动到最新列 |
| M6 | 选中文本文件按空格 | 预览面板出现内容；`Esc` 关闭 |
| M7 | 选中图片按空格 | 显示图片；超过 8MB 时提示而不是卡住 |
| M8 | `Delete` 删除一个临时文件 | 文件消失；**资源管理器回收站里能看到它** |
| M9 | `Ctrl+Z` | 文件回到原位置（或从私有回收区恢复） |
| M10 | `F2` 改名，再 `Ctrl+Z` | 名字改回 |
| M11 | `Ctrl+C` / `Ctrl+V` | 目录里出现副本，状态栏显示剪贴板 |
| M12 | 进入 10 万文件目录，快速滚到底 | 持续加载、不白屏、不卡死；底部提示载入进度 |
| M13 | 在 10 万项目录按名称/大小排序 | 首屏 < 1s，滚动仍流畅 |
| M14 | `F5` 刷新 | 选中项和滚动位置保持 |
| M15 | `Ctrl+,` 改字号/行高/侧栏宽度 | 立即生效，重启后保持 |
| M16 | 切换 4 套主题 | 文本、选中行、类型徽标都清晰 |
| M17 | `Ctrl+H` | 隐藏文件出现/消失 |
| M18 | `Ctrl+L` 输入一个不存在的路径 | 明确报错，不崩溃 |
| M19 | 打开一个无权限目录（如 `C:\System Volume Information`） | 显示权限错误，界面仍可用 |
| M20 | 连续使用 30 分钟，开 8 个标签、逛 20 个目录 | 任务管理器里内存不持续上涨 |

故障注入（可选，但很有价值）：

| # | 操作 | 期望 |
|---|---|---|
| F1 | 复制 2GB 文件，中途取消 | 无半成品，界面不卡 |
| F2 | 插件目录放一个死循环插件，调用它 | 2 秒内返回错误，界面仍可操作 |
| F3 | 删除正在被占用的文件 | 明确报错，不崩溃 |

## 三、报告方式

失败项请只发三样：**编号（M8）、现象一句话、截图/报错文本**。
不需要为每个小功能单独发消息——攒够一批或全部跑完后一次性给我。
