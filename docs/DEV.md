# 开发环境与本机特殊情况

本文记录这台机器上的实际约束。换机器时先读这一页，能省半天排错。

## 1. 工具链装在项目内

```powershell
powershell -File scripts/setup-toolchain.ps1   # 下载 rustup-init → .toolchain/{cargo,rustup}
powershell -File scripts/run.ps1               # 设置环境变量并 cargo run
```

> **执行策略**：本机对未签名 `.ps1` 会报 “not digitally signed”（实际策略比
> `Get-ExecutionPolicy` 显示的 `RemoteSigned` 更严）。不要改机器策略，
> 用 `run-app.cmd` 启动，或：
> `powershell -NoProfile -ExecutionPolicy Bypass -File scripts\run.ps1`。
> `-ExecutionPolicy Bypass` 只作用于该次进程。

- Rust 1.100.1（stable，minimal profile，`x86_64-pc-windows-msvc`），装在 `.toolchain/`，**不写系统目录、不改 PATH、不需要管理员**。
- MSVC 14.44 + Windows SDK（10.0.22621 / 10.0.26100）本机已有，链接正常。
- 本机没有 PowerShell 7（`pwsh` 不存在），脚本用 Windows PowerShell 5.1 验证。`.ps1` 文件必须带 **UTF-8 BOM**，否则 5.1 会按系统 ANSI 代码页解析，中文注释直接导致语法错误（本仓库脚本已统一加 BOM）。

## 2. crates.io 走本地明文镜像

本机 Schannel 无法取得凭据，`curl`、`Invoke-WebRequest`、cargo 的 libcurl 全部报：

```
schannel: AcquireCredentialsHandle failed: SEC_E_NO_CREDENTIALS
```

node 自带的 TLS 正常，所以：

```powershell
powershell -File scripts/mirror.ps1     # node tools/cargo-mirror.js → 127.0.0.1:7788
```

`.cargo/config.toml` 把 `crates-io` 指向 `sparse+http://127.0.0.1:7788/index/`。镜像只转发、不改内容，校验和仍由 cargo 按索引里的 `cksum` 验证。该文件是机器相关的，已 gitignore。

`rustup` 自己走 rustls，不受影响；`npm` 走 node TLS，也不受影响。

## 3. 前端暂时没有打包步骤

沙箱禁止子进程管道（`spawn EPERM`），esbuild 起不来，`vite build` / `vite dev` 均失败。因此第一版前端是**原生 ES + DOM**，直接放在 `apps/desktop/web/`，由 Tauri 在编译期嵌入：

```
apps/desktop/web/
├── index.html
├── app.js      # 状态、虚拟列表、标签、双栏、快捷键
└── styles.css
```

取舍：没有 React/TS 的类型检查，但换来"一条命令就能跑"和零构建故障点。等环境允许（或换机器）再引入 Vite，IPC 契约不变。

浏览器里单独看 UI（用假数据）：

```powershell
node tools/serve-web.js          # http://127.0.0.1:1420/
# 加 #split 直接进双栏：http://127.0.0.1:1420/#split
```

## 4. 已知限制：本会话无法启动 GUI

在这个运行环境里连 `notepad` 都拿不到窗口句柄（`MainWindowHandle` 为空），Tauri 在 `Builder::build` 创建 WebView2 时直接返回 `os error 5 (拒绝访问)`。**这是环境限制，不是应用缺陷**：编译、单元测试、前端渲染都正常。

验证方式因此分两层：

| 层 | 怎么验证 | 状态 |
|---|---|---|
| vfs 契约 | `cargo test -p vfs`（12 个用例） | ✅ 通过 |
| 界面渲染 | 无头 Chrome 加载 `web/`，截图 `mockups/app-v1-split.png` | ✅ 通过 |
| Tauri 窗口 + 真实目录 | 在正常交互式登录会话里 `scripts/run.ps1` | ⚠️ 本会话未验证 |

## 5. 常用命令

```powershell
# 编译与测试
$env:CARGO_HOME = "$PWD\.toolchain\cargo"; $env:PATH = "$env:CARGO_HOME\bin;$env:PATH"
$env:TEMP = "$PWD\tmp"; $env:TMP = $env:TEMP   # 否则 doctest 会因 %LOCALAPPDATA%\Temp 拒绝访问而失败
cargo test
cargo build -p ai-explorer-desktop

# 跑应用（正常桌面会话里）
powershell -File scripts/run.ps1

# 生成占位图标
node tools/make-icon.js
```

当前测试规模：142 个（vfs 19、ops 17、plugin 11、task 12、transfer 37、platform 8、shell 2、prefs 5、rename 6、search 6、index 6、watch 3、thumbs 4、winrecycle 2、桌面壳 4），另有 4 个 ignored（1 基准 + 3 回收站端到端）。

## 9. 回收站验证（必须在你自己的终端里跑）

本会话的限制：由会话启动的 **Rust 子进程被限制为只能写工作区**——`Desktop`、`C:\Windows\Temp`、`C:\$Recycle.Bin` 全部返回 `ACCESS_DENIED`，而同一次命令里的 PowerShell 本身却能写。所以"删除进回收站"在这里无法验证，只能单元测试 `$I` 格式。

普通终端里：

```powershell
cd C:\Users\USER\Downloads\esp32\ai-explorer
$env:CARGO_HOME = "$PWD\.toolchain\cargo"; $env:PATH = "$env:CARGO_HOME\bin;$env:PATH"
cargo run -p winrecycle --bin recycle_probe
```

探针会：在 `%USERPROFILE%` 下建临时文件 → 删除到回收站 → 检查回收站里出现该原路径记录 → 还原 → 校验内容 → 打开资源管理器回收站供肉眼确认。

## 10. 目录

```
ai-explorer/
├── apps/desktop/
│   ├── web/                前端（无构建）
│   └── src-tauri/          Tauri 外壳 + 命令（list/places/newfolder/copy/move/delete/restore/rename/preview/stamp）
├── crates/vfs/             统一文件系统抽象 + 本地 provider + 19 个测试
├── crates/ops/             复制 / 移动 / 删除 / 私有回收区 + 17 个测试
├── crates/task/            资源类调度池（空闲回收 / 补建 / 全局预算 / 队列上限）+ 12 个测试
├── crates/transfer/        传输引擎（两阶段移动 / 断点续传 / 句柄保护 / 故障注入探针）+ 37 个测试
├── crates/shell/           Windows 剪贴板 CF_HDROP + OLE 拖拽（IDropTarget / DoDragDrop）+ 2 个格式测试
├── crates/prefs/           收藏 / 分组 / 最近访问 / 拖入策略持久化 + 5 个测试
├── crates/rename/          批量重命名（模板 / 编号 / 两阶段交换 / 反向撤销）+ 6 个测试
├── crates/search/          文件名匹配（通配符 / 隐藏项 / 上限 / 取消）+ 6 个测试
├── crates/index/           后台文件索引（walkdir 扫描 / 增量更新 / JSON 持久化）+ 6 个测试
├── crates/watch/           文件监视（notify：修订号 + 事件订阅）+ 3 个测试
├── crates/thumbs/          系统缩略图 → PNG、内存/磁盘缓存、mtime 失效 + 4 个测试
├── crates/plugin/          外部插件宿主（清单 / 权限 / 超时 / 崩溃隔离）+ 10 个测试
├── crates/platform/        平台适配（UNC / 网络盘 / 可移动盘路径分类）+ 8 个测试
├── crates/winrecycle/      Windows 系统回收站（$I/$R 写入、按原路径还原）+ 探针
├── docs/                   需求、架构、插件、验收、ADR、Yazi 评估、基准
├── mockups/                界面截图
├── scripts/                setup-toolchain / mirror / run / allow-defender
└── tools/                  cargo-mirror / serve-web / make-icon / check-tokens / cdp-eval
```

## 8. 无头渲染的坑（2026-11-29 记录，重要）

本机 `chrome --headless=new --screenshot` **有概率不退出**，会把调用方一起挂住；连续启动、并保留 `--remote-debugging-port` 实例会进一步拖慢系统。曾因此让开发会话卡死一次。

规矩：

- 一次只起一个实例，`--user-data-dir` 放 `tmp/`，截完立即删除；
- 不并发多个 CDP 实例，用完就杀；
- 验证顺序：`node --check` → `cargo test` → 单次 CDP `Runtime.evaluate` → **最后**才截图；
- 需要 DOM 断言时：`node tools/serve-web.js` 起预览，另起**一个**带调试端口的 Chrome，用 `node tools/cdp-eval.js <port> "<expr>"` 只发一次请求。

## 11. 关于 Low IL / 沙箱的复核（2026-11-29）

在 DeskScope 项目确认过 Low Integrity 问题后，重新核对本项目的表现：

| 写入目标 | pwsh（签名） | node（签名） | 本项目未签名 exe |
|---|---|---|---|
| `C:\Users\USER\Desktop` | OK | OK | ACCESS_DENIED |
| `C:\Windows\Temp` | OK | OK | ACCESS_DENIED |
| `C:\$Recycle.Bin\<SID>` | OK | 未测 | ACCESS_DENIED |
| 工作区 `ai-explorer\tmp` | OK | OK | OK |

**实测事实**：同一会话里，pwsh（签名）与 node（签名）可以写 Desktop / Windows\Temp / $Recycle.Bin；本项目编译出的未签名 exe 对同一路径得到 ACCESS_DENIED，只能写工作区。`Get-Process` 读不出子进程完整性级别，因此尚未取得“该 exe 为 Low IL”的直接证据。

**原因推断（未证实）**：可能是应用控制/签名策略，或宿主对未知可执行文件施加的受限令牌；与 DeskScope 的 Low IL 现象同类，但未必同因。要证实需管理员侧工具（Process Explorer，或在子进程内跑 `whoami /groups`）或 ETW 审计。

由此确定两条硬规则：

1. **GUI、系统回收站、系统集成只能在正常用户会话里验证正式构建产物**（`run-app.cmd` / `scripts/run.ps1` 由用户双击或带 Bypass 启动），不能用本会话启动的进程代替；
2. **不得为了"能测"而绕过或关闭沙箱**。测试环境限制属于已知条件，写进验收清单，而不是绕过它。

自动化测试（cargo test / node 测试）不受此限制，仍应尽可能覆盖底层逻辑。
