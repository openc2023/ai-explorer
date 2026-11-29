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
