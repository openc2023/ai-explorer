# AI Explorer

轻量、防卡死、系统级集成、本地与远程统一管理的文件管理器。AI 是额外能力，不是运行前提。

当前状态：**M1 进行中。** 已有可编译、可测试的第一版：统一文件系统抽象（分页、取消、能力声明）+ 文件操作核心（复制/移动/删除/重命名，流式、冲突策略、取消清理）+ 删除进系统回收站（写 $I/$R，资源管理器可还原）+ 私有回收区兜底 + 文本/图片预览 + Tauri 外壳 + 统一任务调度（双优先级池/取消/超时记账）+ 传输引擎（进度/暂停/校验）+ 大目录分批加载与排序索引缓存 + 列表/多列双视图、双栏、标签页、4 套主题、13 类文件类型徽标。Rust 侧 75 个测试通过（含 10 个真实插件子进程测试、7 个调度器测试、5 个传输引擎测试）；GUI 窗口在本次开发环境里无法启动（见 [`docs/DEV.md`](docs/DEV.md)），界面通过无头浏览器渲染验证。

![界面](mockups/dev-ui.png)

多列视图（Miller Columns，`Ctrl+M` 切换）：点击目录向下展开一列，每列独立虚拟滚动：

![多列视图](mockups/view-miller.png)

四套主题（夜航 / 暖石 / 纸白 / 北境）+ 13 类文件类型徽标，颜色全部走令牌：[`夜航`](mockups/theme-night.png) · [`纸白`](mockups/theme-paper.png) · [`北境`](mockups/theme-nord.png)，规则见 [`docs/THEMING.md`](docs/THEMING.md)。

任何"已支持"的说法，都必须先在 [`docs/ACCEPTANCE.md`](docs/ACCEPTANCE.md) 里有对应条目并实测过。

## 下载与卸载

- 便携版在 GitHub Release 页面：解压后双击 `AIExplorer.exe`，数据全在程序旁的 `data\`。
- **会改动系统的功能**（默认全部关闭，只在「设置 → 系统集成」里由用户打开，只写当前用户注册表）：
  开机启动（`HKCU\...\CurrentVersion\Run`）、文件夹打开方式（`HKCU\Software\Classes\Directory|Drive\shell\AIExplorer`）；
  全盘秒搜建立/同步索引时弹一次 UAC，由临时子进程读取 NTFS 文件表后退出，不安装服务。
- **卸载**：运行 `AIExplorer.exe --cleanup` 撤销以上全部系统设置，然后删除程序文件夹。

## 代码签名策略

Windows 发布版计划使用 SignPath Foundation 的开源项目免费签名（申请流程见 [`docs/SIGNING.md`](docs/SIGNING.md)）。
**获批前发布的版本未签名**；获批后的发布版签名并在下载页注明：

> Free code signing provided by [SignPath.io](https://signpath.io), certificate by [SignPath Foundation](https://signpath.org)

- 提交者与审阅者（Committers and reviewers）：[仓库成员](../../graphs/contributors)
- 批准人（Approvers）：[openc2023](https://github.com/openc2023)
- 只签名本仓库源码经 GitHub Actions 自动构建出的产物，每次发布由批准人人工批准。

隐私：除非用户明确要求（例如打开网络路径、调用用户自行安装的插件），本程序不会向任何网络系统传输信息。

## 三条铁律

1. **关掉 AI、拔掉网线，它仍然是完整好用的文件管理器。** 普通文件操作（浏览、复制、移动、删除、重命名、预览）不得依赖任何模型或云端服务。
2. **它崩溃不能带走 Windows 桌面、任务栏和 Explorer。** 只做系统级*入口*（热键、右键菜单、默认打开方式），不替换 `explorer.exe`，不向 Explorer 注入核心功能，保持完全独立进程。
3. **单点故障只损失那一个任务。** 失联的网络盘、损坏的模型文件、卡死的插件、生成失败的缩略图，只让对应工作项失败并给出可恢复提示，不让整个界面失去响应。

## 快捷键

| 键 | 作用 |
|---|---|
| `Ctrl+T` / `Ctrl+W` | 新建 / 关闭标签页 |
| `Ctrl+\` | 双栏 |
| `Ctrl+M` | 列表 / 多列（Miller）视图 |
| `Ctrl+Shift+1..4` | 切换主题 |
| `Ctrl+L` / 双击面包屑 | 编辑地址栏 |
| `Ctrl+H` | 显示隐藏文件 |
| 空格 / `Esc` | 快速预览 / 关闭预览 |
| `Ctrl+C` / `Ctrl+V` | 复制 / 粘贴（内部剪贴板） |
| `F2` / `Delete` / `Shift+Delete` | 重命名 / 移入回收区 / 永久删除 |
| `Ctrl+Z` | 撤销（删除、重命名、移动、复制、新建） |
| `F7` / `F5` | 新建文件夹 / 刷新 |
| `Backspace` / `Enter` | 上一级 / 打开 |

## 文档

| 文件 | 内容 |
|---|---|
| [`docs/REQUIREMENTS.md`](docs/REQUIREMENTS.md) | 完整需求：系统集成边界、远程协议、性能规范、特色功能、跨平台抽象、明确不做 |
| [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) | 进程模型、文件系统抽象、IPC 契约、超时/取消/离线状态机、崩溃恢复 |
| [`docs/ACCEPTANCE.md`](docs/ACCEPTANCE.md) | 可实测的验收门槛与故障注入测试（性能数字、断网、损坏文件、插件崩溃、kill -9） |
| [`docs/ROADMAP.md`](docs/ROADMAP.md) | M0–M7 分阶段计划，Windows 优先，Linux 后置 |
| [`docs/DEV.md`](docs/DEV.md) | 本机开发环境：项目内工具链、crates.io 镜像、无打包步骤的原因、GUI 限制 |
| [`docs/ANTIVIRUS.md`](docs/ANTIVIRUS.md) | 杀毒/SmartScreen 误报治理：行为约束 A1–A10、签名方案、白名单脚本、申诉流程 |
| [`docs/THEMING.md`](docs/THEMING.md) | 主题与文件类型：令牌层、新增主题三步、13 类类型映射 |
| [`docs/adr/0004-antivirus-false-positives.md`](docs/adr/0004-antivirus-false-positives.md) | 决策记录：误报治理优先，白名单只做显式可撤销的辅助 |
| [`docs/adr/0001-ai-is-optional.md`](docs/adr/0001-ai-is-optional.md) | 决策记录：AI 为可选增强层（R1–R6 规则、边界清单、反例、CI 验证） |
| [`docs/PLUGINS.md`](docs/PLUGINS.md) | 插件规格：清单字段、权限作用域、生命周期、进程限额、共享内存、版本策略、冻结范围、自证计划 |
| [`docs/adr/0002-plugins-from-v1.md`](docs/adr/0002-plugins-from-v1.md) | 决策记录：插件从第一版预留，但只冻结自证过的接口 |
| [`docs/RESEARCH-yazi.md`](docs/RESEARCH-yazi.md) | Yazi 评估：逐条核对、"crate 不可当库"的依赖证据、该抄与不该抄、3 天研读计划 |
| [`docs/adr/0003-no-yazi-fork.md`](docs/adr/0003-no-yazi-fork.md) | 决策记录：不依赖、不 fork Yazi，只借鉴调度与预载设计 |

## 目录结构（规划）

```
ai-explorer/
├── docs/          需求、架构、验收、路线图
├── apps/
│   └── desktop/   Tauri 外壳 + 前端（UI 主进程，只做界面与输入）
├── crates/
│   ├── core/        Rust 文件管理核心：任务调度、缓存、超时、取消
│   ├── vfs/         统一文件系统抽象：local / smb / sftp / webdav / ftp / nfs / s3 / rclone
│   ├── preview/     内置预览：缩略图、视频信息、文本/代码
│   ├── transfer/    流式传输、断点续传、后台队列
│   ├── index/       搜索与体积分析索引
│   ├── sdk/         插件契约：清单、类型、能力声明（内置 provider 与外部插件共用）
│   ├── plugin-host/ 外部插件宿主：进程拉起、Job Object 限额、JSON-RPC、共享内存、看门狗
│   └── mcp/         MCP 服务端（可选，属 AI 层，可删）
├── plugins/         插件包与样例（外部进程型）
└── tools/           验收脚本、故障注入、基准测试
```

## 设计取向

- **UI 主进程不碰磁盘。** 前端通过异步 IPC 调核心；核心再把重活丢给独立 worker。UI 线程里没有阻塞式文件操作。
- **Tauri 不等于天然省内存。** 系统 WebView 只省下打包体积，前端资源、缓存、DOM 规模仍要严格约束（上限见验收文档）。
- **先做成没有 AI 也足够好的文件管理器。** AI、MCP、命令行是叠加层：默认关、编译期可裁剪、UI 懒加载，**整体删掉两个 crate 也能编译运行**（删除测试）。AI 只能调用 core 的公开 API，不能直连文件系统内部实现，也不能绕过超时与权限。
- **功能靠插件长出来，核心不膨胀。** 第三方插件独立进程、按需激活、默认只读、可用作用域 token 而非原始路径；但热路径（本地列举、缩略图、SMB/SFTP）保持内置——不为"纯洁"把 100ms 首屏换成 300ms。接口只冻结能自证的 5 类，其余标 experimental。

## 环境准备（尚未安装）

本机现状：`node` 有、`git` 有、`npm` 有；**`rustc` / `cargo` / `pnpm` 缺失**。M1 动工前需装 Rust 工具链（MSVC 目标）与 pnpm，细节见 [`docs/ROADMAP.md`](docs/ROADMAP.md) 的 M0 准入条件。
