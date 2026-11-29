# AI Explorer

轻量、防卡死、系统级集成、本地与远程统一管理的文件管理器。AI 是额外能力，不是运行前提。

当前状态：**M0 —— 规格已固化，代码未开始。** 本仓库暂时只有文档，没有可执行程序。任何"已支持"的说法，都必须先在 [`docs/ACCEPTANCE.md`](docs/ACCEPTANCE.md) 里跑过对应验收项再说。

## 三条铁律

1. **关掉 AI、拔掉网线，它仍然是完整好用的文件管理器。** 普通文件操作（浏览、复制、移动、删除、重命名、预览）不得依赖任何模型或云端服务。
2. **它崩溃不能带走 Windows 桌面、任务栏和 Explorer。** 只做系统级*入口*（热键、右键菜单、默认打开方式），不替换 `explorer.exe`，不向 Explorer 注入核心功能，保持完全独立进程。
3. **单点故障只损失那一个任务。** 失联的网络盘、损坏的模型文件、卡死的插件、生成失败的缩略图，只让对应工作项失败并给出可恢复提示，不让整个界面失去响应。

## 文档

| 文件 | 内容 |
|---|---|
| [`docs/REQUIREMENTS.md`](docs/REQUIREMENTS.md) | 完整需求：系统集成边界、远程协议、性能规范、特色功能、跨平台抽象、明确不做 |
| [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) | 进程模型、文件系统抽象、IPC 契约、超时/取消/离线状态机、崩溃恢复 |
| [`docs/ACCEPTANCE.md`](docs/ACCEPTANCE.md) | 可实测的验收门槛与故障注入测试（性能数字、断网、损坏文件、插件崩溃、kill -9） |
| [`docs/ROADMAP.md`](docs/ROADMAP.md) | M0–M7 分阶段计划，Windows 优先，Linux 后置 |
| [`docs/adr/0001-ai-is-optional.md`](docs/adr/0001-ai-is-optional.md) | 决策记录：AI 为可选增强层（R1–R6 规则、边界清单、反例、CI 验证） |

## 目录结构（规划）

```
ai-explorer/
├── docs/          需求、架构、验收、路线图
├── apps/
│   └── desktop/   Tauri 外壳 + 前端（UI 主进程，只做界面与输入）
├── crates/
│   ├── core/      Rust 文件管理核心：任务调度、缓存、超时、取消
│   ├── vfs/       统一文件系统抽象：local / smb / sftp / webdav / ftp / nfs / s3 / rclone
│   ├── preview/   缩略图、3D（GLB/OBJ/STL/FBX）、PBR、视频信息
│   ├── transfer/  流式传输、断点续传、后台队列
│   ├── index/     搜索与体积分析索引
│   └── mcp/       MCP 服务端（可选启用）
├── plugins/       第三方插件宿主（独立进程）
└── tools/         验收脚本、故障注入、基准测试
```

## 设计取向

- **UI 主进程不碰磁盘。** 前端通过异步 IPC 调核心；核心再把重活丢给独立 worker。UI 线程里没有阻塞式文件操作。
- **Tauri 不等于天然省内存。** 系统 WebView 只省下打包体积，前端资源、缓存、DOM 规模仍要严格约束（上限见验收文档）。
- **先做成没有 AI 也足够好的文件管理器。** AI、MCP、命令行是叠加层：默认关、编译期可裁剪、UI 懒加载，**整体删掉两个 crate 也能编译运行**（删除测试）。AI 只能调用 core 的公开 API，不能直连文件系统内部实现，也不能绕过超时与权限。

## 环境准备（尚未安装）

本机现状：`node` 有、`git` 有、`npm` 有；**`rustc` / `cargo` / `pnpm` 缺失**。M1 动工前需装 Rust 工具链（MSVC 目标）与 pnpm，细节见 [`docs/ROADMAP.md`](docs/ROADMAP.md) 的 M0 准入条件。
