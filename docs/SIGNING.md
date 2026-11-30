# 免费代码签名（SignPath Foundation）

目标：发布的 `AIExplorer.exe` 带正式 Authenticode 签名，减少 SmartScreen「未知发布者」与杀软误报。
方案：**SignPath Foundation 开源项目免费签名**——证书颁发给 SignPath Foundation（发布者显示为它），
签名在 SignPath 云端完成，私钥不经过我们。

> 条件与流程以 SignPath 官方为准（2026-11-30 核对）：
> [signpath.org/terms](https://signpath.org/terms) · [GitHub 集成文档](https://docs.signpath.io/trusted-build-systems/github) ·
> [submit-signing-request Action](https://github.com/signpath/github-action-submit-signing-request)
> 政策会变，申请前请再看一遍原文。

## 1. 资格（本项目逐条对照）

| 要求 | 本项目 |
|---|---|
| OSI 认可的开源许可证，所有组件无商业双许可 | ✅ 根目录 `LICENSE`（MIT）；依赖均为 MIT / Apache-2.0 / CC0（见 `NOTICE`、`docs/REFERENCES.md`） |
| 不含闭源组件 | ✅ 只调用 Windows 系统组件（tar.exe、Shell API），不分发 |
| 无恶意软件、非黑客/安全扫描工具，尊重隐私 | ✅ 文件管理器；不联网上报任何数据 |
| 持续维护，且**已经以要签名的形式公开发布过** | ⚠️ 需先发一版未签名 Release（见第 3 步） |
| 功能写在下载页 | ⚠️ GitHub Release 说明 + README |
| 系统改动要公开说明、提供卸载 | ✅ README「会改动系统的功能」与 `AIExplorer.exe --cleanup` |
| 全部成员 GitHub 与 SignPath 开启两步验证（MFA） | ⚠️ 你的账号需开启 |
| 定义作者 / 审阅 / 批准角色；项目主页有「代码签名策略」段落与署名 | ✅ README 已写；批准人填你的账号 |
| 构建必须在 GitHub 托管构建机上自动完成 | ✅ `.github/workflows/release.yml`（windows-latest） |
| 每次签名人工批准 | ✅ 工作流等待最长 1 小时 |

## 2. 准备 GitHub 仓库（需要你操作）

1. GitHub 账号开启两步验证。
2. 新建**公开**仓库（例如 `ai-explorer`），把本地仓库推上去：
   ```powershell
   cd C:\Users\USER\Downloads\esp32\ai-explorer
   git remote add origin https://github.com/<你的用户名>/ai-explorer.git
   git push -u origin main
   ```
   `ref/`、`.toolchain/`、`target/`、`dist/`、`.cargo/config.toml` 已在 `.gitignore`，不会上传。
3. README「代码签名策略」里把 `<你的 GitHub 用户名>` 换成实际用户名。

## 3. 先发一版未签名 Release

```powershell
git tag v0.1.0
git push origin v0.1.0
```

工作流会测试、构建、打包并创建 Release（此时没配置 SignPath，自动产出未签名包）。
这一步满足「已经以要签名的形式公开发布过」。

## 4. 申请 SignPath Foundation（需要你操作）

到 [signpath.org](https://signpath.org) 提交开源项目申请，填写仓库地址、Release 页面、许可证（MIT）。
审核通过后 SignPath 会建好组织与项目，然后在 SignPath 网页上：

1. 组织里添加 **GitHub.com** 可信构建系统，并关联到项目。
2. 安装 SignPath GitHub App 到该仓库（审计日志校验需要）。
3. 项目的 **Artifact Configuration**（产物配置）设为：GitHub 上传的 artifact 是一个 zip，里面是 exe：
   ```xml
   <artifact-configuration xmlns="http://signpath.io/artifact-configuration/v1">
     <zip-file>
       <pe-file path="ai-explorer-desktop.exe">
         <authenticode-sign />
       </pe-file>
     </zip-file>
   </artifact-configuration>
   ```
4. 建一个签名策略（signing policy，开源项目一般叫 `release-signing`），批准人设为你。
5. 在 SignPath 里给一个 CI 用户生成 API Token。

## 5. 在 GitHub 仓库里配置（需要你操作）

仓库 → Settings → Secrets and variables → Actions：

| 类型 | 名称 | 值 |
|---|---|---|
| Secret | `SIGNPATH_API_TOKEN` | 第 4.5 步的 API Token |
| Variable | `SIGNPATH_ORGANIZATION_ID` | SignPath 组织 ID |
| Variable | `SIGNPATH_PROJECT_SLUG` | 项目 slug（例如 `ai-explorer`） |
| Variable | `SIGNPATH_POLICY_SLUG` | 签名策略 slug（例如 `release-signing`） |

配置好后，再推一个标签（如 `v0.1.1`）：工作流在「SignPath 签名」一步提交请求并等待；
你在 SignPath 网页上批准后，签好名的 exe 被打进便携包，README.txt 自动写入署名。

## 6. 验证签名

```powershell
Get-AuthenticodeSignature .\AIExplorer.exe | Format-List Status, SignerCertificate
```

`Status` 为 `Valid`、证书主体为 SignPath Foundation 即成功。

## 已知情况

- 新证书在 SmartScreen 里需要积累下载量才能建立信誉，刚开始可能仍会提示，属正常现象。
- 签名只覆盖本项目自己构建的 exe；Windows 自带的 tar.exe 等系统组件本身已有微软签名。
- 本地 `scripts/package-portable.ps1` 打出的包不签名，仅供自测。
