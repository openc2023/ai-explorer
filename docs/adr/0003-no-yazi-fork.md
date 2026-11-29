# ADR-0003：不依赖、不 fork Yazi；只借鉴其调度与预载设计

- 状态：已接受
- 日期：2026-11-29
- 相关：[`RESEARCH-yazi.md`](../RESEARCH-yazi.md)

## 背景

有建议提出：Yazi 与我们的目标接近（Rust 核心、多列、标签、异步 IO、VFS、SFTP、插件、跨实例通信），可以"提取其底层模块，重做 GUI"，并称这是"优先研究"的方案。

我们核对了主分支（`26.9.1`）的仓库结构与依赖图，发现该方案的前提不成立：

1. `yazi-fs` 依赖 `mlua` 与自有 FFI/binding crate；
2. `yazi-vfs` 依赖 `yazi-widgets`（终端 UI 组件）与全局配置；
3. `yazi-scheduler` 依赖 `yazi-config`、`yazi-dds`、`yazi-term`、`yazi-runner`；
4. VFS engine 只有本地、SFTP、Lua 自定义 provider —— **没有 SMB**，而我们 P0 正是 SMB；
5. 预览产物是终端转义序列，GUI 用不上；
6. 插件是进程内 Lua，与 ADR-0002 的安全模型直接冲突；
7. 项目为 public beta、日历版本号、月更、明确"会有破坏性变更"。

## 决策

**不把 Yazi 作为依赖，也不 fork 其核心。** 独立实现，按时间盒研读其设计。

1. **3 天时间盒**（M0 内）：读 `yazi-fs` / `yazi-scheduler` / `yazi-vfs` / `yazi-sftp`，产出"借用清单 + 拒绝清单"。
2. **只借设计**：分块加载、页码级预载、micro/macro 双池 + 三档优先级、可丢弃任务、增量刷新、渲染合并、2 遍图片管线、DDS 跨实例、自然排序。
3. **不借执行模型**：不采用进程内 Lua 插件；不采用终端预览管线；不引入全局配置单例。
4. **零依赖**：`Cargo.toml` 里不出现任何 `yazi-*`。若将来复用某个相对独立的件（如 `yazi-sftp`），需单独立项评估并在 `NOTICE` 保留 MIT 声明与版本。
5. **重评估触发条件**（任一成立才重开此决策）：上游发布稳定 SDK 并承诺语义化版本；上游支持 SMB 或 provider ABI；我们自研远程层明显超预算。

## 后果

- 正面：不承担月更 fork 的长期 rebase 税；不必先花两周剥耦合才写出第一行 GUI；可以自由采用更适合 Windows 优先的取舍（SMB 优先、Explorer 集成、3D 预览）。
- 负面：调度器、VFS、SFTP、预览都要自己写；Yazi 已经踩过的坑我们要再踩一遍（比如 SMB 失联时不可取消的 `read`）。
- 负面：需要自律——"借鉴"很容易滑向"复制粘贴"，那是一份没有 fork 名义的 fork，更糟。

## 反例

- 直接把 `yazi-fs` 加进 `Cargo.toml`，然后为了绕开 mlua 打一堆 patch。
- 抄了 Lua 插件执行模型，却发现和进程隔离 ADR 冲突，再改回去。
- 借"研读"之名，把上游代码逐段搬进我们的 crate 且不保留声明。
- 以"Yazi 也没做 SMB"为由，把 SMB 优先级降低（不成立：我们的用户是 Windows+NAS）。
