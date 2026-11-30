# 参考项目与许可证结论

> 结论先行：**可复用的只有 MIT / Apache-2.0 的部分，而且优先"借鉴设计"而不是"链接代码"；
> GPL 与闭源项目只读原理，不碰代码。** 许可证是会变的东西，真正采用前要按当期 LICENSE 复核。

| 项目 | 许可证 | 对我们意味着什么 | 决定 |
|---|---|---|---|
| [Yazi](https://github.com/sxyazi/yazi) | MIT | 可复用代码，但 crate 与终端 UI/Lua 耦合（见 [RESEARCH-yazi.md](RESEARCH-yazi.md)） | **只借鉴**：micro/macro 调度、可丢弃任务、分块加载、2 遍图片管线 |
| [Everything](https://www.voidtools.com/) | 闭源（专有） | 无源码可复用；但它依赖的 MFT/USN 是 Windows 公开 API | **独立实现**：`USN_JOURNAL` + MFT 枚举，后续做索引 |
| [PowerToys Run](https://github.com/microsoft/PowerToys) | MIT | 搜索评分、启动器交互可参考，代码可复用 | **借鉴为主**，必要时可摘代码（保留版权声明） |
| OneCommander | 闭源 | 只有交互可参考 | **借鉴交互**：Miller 列、双栏语义 |
| [Rclone](https://github.com/rclone/rclone) | MIT | 可作为外部进程/RC API 提供云盘能力，避免自己实现几十种后端 | **外部集成优先**（子进程 + RC），不链接其内部包 |
| [OpenDAL](https://github.com/apache/opendal) | Apache-2.0 | 适合作为 S3/WebDAV/对象存储的 provider 依赖 | **候选依赖**，需保留 NOTICE |
| [sha2](https://github.com/RustCrypto/hashes) | MIT / Apache-2.0 | 传输完整性校验的 SHA-256 实现 | **已在用**（crates/transfer），保留双许可证声明 |
| [Double Commander](https://github.com/doublecmd/doublecmd) | **GPL-2.0** | 链接/摘代码会把整个项目拖进 GPL | **只读设计**：插件 ABI 思路、操作队列，不复制代码 |

## 2026-11-29 参考项目核查（源码在 `ref/`，不入库）

逐个 `git clone --depth 1` 后核对 LICENSE 文件与 Cargo.toml 的 license 字段。

| 项目 | 核查提交 | 许可证 | 看了什么 | 结论 / 实际采用 |
|---|---|---|---|---|
| [tyler-builds/fx](https://github.com/tyler-builds/fx) | 502e0a5 | MIT OR Apache-2.0 | `fx-platform/src/shell.rs` 右键菜单、缩略图 | 与 Keel 实现同源思路；右键菜单采用 Keel 版（更完整的子菜单与过滤） |
| [MTTamurex/MTT-File-Manager-RUST](https://github.com/MTTamurex/MTT-File-Manager-RUST) | 0c2e981 | Apache-2.0（以 THIRD_PARTY_NOTICES 为准） | `shell_menu_worker`、提权搜索服务 | **借思路**：右键菜单放隔离工作单元、搜索由提权进程负责；我们用“一次性提权子进程”而非常驻服务，更轻 |
| [arghya2801/kestrel-explorer](https://github.com/arghya2801/kestrel-explorer) | 6bcec9f | **无许可证文件** | `shellmenu.rs`、防卡死与后台任务设计 | **只读设计，不复制代码**：外壳扩展隔离 → 我们的子进程 + C++ 护栏 |
| [Runitupshawty/keel](https://github.com/Runitupshawty/keel) | 83d4b92 | MIT OR Apache-2.0 | `keel-vfs/src/shell/context_menu.rs` | **移植**到 `crates/shell/src/ctxmenu.rs`（按 MIT，见 NOTICE），改为宿主无关 + 子进程隔离 |
| [CodingDiego/rexplorer](https://github.com/CodingDiego/rexplorer) | 9771736 | MIT | `core/src/menu.rs` | 参考，未采用代码 |
| [sxyazi/yazi](https://github.com/sxyazi/yazi) | af68506 | MIT | 调度/VFS/插件 | 见 RESEARCH-yazi.md，只借设计 |
| [wangfu91/usn-journal-rs](https://github.com/wangfu91/usn-journal-rs) | 27987c6 / crate 0.5 | MIT | MFT 枚举、USN 读取、提权检测 | **直接依赖**（`crates/mft`），与本项目同用 windows 0.62，不增加重复依赖 |
| [notify-rs/notify](https://github.com/notify-rs/notify) | ba202f0 | CC0-1.0 | 监视 | **已是依赖**（`crates/watch`） |
| [QL-Win/QuickLook](https://github.com/QL-Win/QuickLook) | 48f37a3 | **GPL-3.0** | 空格预览交互 | **只借交互**（空格开/关、方向键切换），不读进编译单元，不链接 |
| [microsoft/PowerToys](https://github.com/microsoft/PowerToys) | abe9f4e | MIT | Run 的评分、全局热键、PowerRename | 借设计：全局热键用 `RegisterHotKey`（不装键盘钩子），批量重命名早已自研 |

| [zip-rs/zip2](https://github.com/zip-rs/zip2)（`zip` crate 9.9） | MIT | zip 读取 | **直接依赖**（`crates/archive`），只开 `deflate-flate2` + flate2 `rust_backend`；7z/rar/tar 等交给 Windows 自带 `tar.exe`（libarchive，系统组件，不分发） |

| [efww/grids](https://github.com/efww/grids) | 68cf176 | MIT | 多栏体验：分隔条、活动栏描边、无路可退按钮变淡、比较两栏、加载细进度条、文件夹失踪退上级 | **只借交互**，自行实现 |
| [gelenmedya/rustyfiles](https://github.com/gelenmedya/rustyfiles) | eaa4faf | MIT | 双栏键位（Shift+F5/F6 跨栏复制/移动、Ctrl+Shift+T 重开标签）、网格视图 | **只借交互**，自行实现 |
| [navigato-rs/fileman](https://github.com/navigato-rs/fileman) | ef968ff | MIT | 每栏独立导航与历史 | 参考 |
| [doublecmd/doublecmd](https://github.com/doublecmd/doublecmd) | — | **GPL-2.0** | 经典双栏操作逻辑 | **只读文档与行为**，不看不用源码 |
| [Waydir/Waydir](https://github.com/Waydir/Waydir) | — | MIT（已归档） | 双栏各自标签 | 仅参考设计 |

**刻意不引入**：Keel/fx 的 anyhow、winit 依赖；MTT 的常驻服务；任何项目的整套依赖树。
新增依赖只有 `usn-journal-rs`（其依赖 bitflags/log/lru/thiserror 均很小）。
`cc` 原本就在依赖树中，只用于编译 30 行的 `native/guard.cpp`。

## 具体做法

1. **Yazi**：已按 ADR-0003 独立实现调度与缓存；不引入任何 `yazi-*` 依赖。
2. **Everything 式索引**：属于 M5。计划用 `DeviceIoControl(FSCTL_ENUM_USN_DATA)` 做全盘枚举、
   `FSCTL_READ_USN_JOURNAL` 做增量，不调用 Everything 的任何组件。
3. **PowerToys Run 式搜索**：M5 做全局搜索/启动时参考其"前缀触发 + 评分排序"，
   若复用代码则在 `NOTICE` 标注 MIT 来源。
4. **Rclone**：M2 之后作为**可选外部 provider**：用户本机装了 rclone，就用它的 RC API 列目录/传输，
   我们只做适配层。这样既避免 GPL/维护负担，又能立刻支持几十种云盘。
5. **OpenDAL**：M2 评估把 S3/WebDAV 直接做成内置 provider 时引入（Apache-2.0，可商用）。
6. **Double Commander**：只记录它的"操作队列 + 插件分类"经验，**不读其源码进我们的编译单元**。

## 复核方式

```powershell
# 抓取当期许可证文本（示例）
curl.exe -sL https://raw.githubusercontent.com/sxyazi/yazi/main/LICENSE
```

引入任何第三方代码前，必须在本文件新增一行，写清：项目、许可证、引入方式（依赖/摘录）、
是否需要 NOTICE、复核日期。
