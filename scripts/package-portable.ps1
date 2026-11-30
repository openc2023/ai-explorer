# 打包便携版：release 编译 → dist\AIExplorer-<版本>-portable\（含 portable 标记）→ zip + SHA256
# 本机：powershell -ExecutionPolicy Bypass -File scripts\package-portable.ps1
# CI  ：... -SkipBuild -ExePath <已签名的 exe> [-Signed]（GitHub Actions 签名后复用同一份打包逻辑）
param(
    [switch]$SkipBuild,
    [string]$ExePath = "",
    [switch]$Signed
)
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

if (-not $SkipBuild) {
    $env:CARGO_HOME = Join-Path $root ".toolchain\cargo"
    $env:RUSTUP_HOME = Join-Path $root ".toolchain\rustup"
    $env:PATH = "$env:CARGO_HOME\bin;$env:PATH"
    # 系统临时目录在部分环境下不可写（链接器 LNK1104），统一用项目内 tmp
    $env:TMP = Join-Path $root "tmp"; $env:TEMP = $env:TMP
    New-Item -ItemType Directory -Force $env:TMP | Out-Null
    cargo build --release -p ai-explorer-desktop
    if ($LASTEXITCODE -ne 0) { throw "release 编译失败" }
}

$ver = (Select-String -Path Cargo.toml -Pattern '^version\s*=\s*"(.+)"' | Select-Object -First 1).Matches[0].Groups[1].Value
$name = "AIExplorer-$ver-portable"
$out = Join-Path $root "dist\$name"
if (Test-Path $out) { Remove-Item -Recurse -Force $out }
New-Item -ItemType Directory -Force $out | Out-Null

if ($ExePath) {
    $exe = Get-Item $ExePath
} else {
    $exe = Get-ChildItem target\release -Filter ai-explorer-desktop.exe -Recurse | Sort-Object LastWriteTime -Descending | Select-Object -First 1
}
if (-not $exe) { throw "找不到 release 产物 ai-explorer-desktop.exe" }
Copy-Item $exe.FullName (Join-Path $out "AIExplorer.exe")
Copy-Item NOTICE (Join-Path $out "NOTICE.txt")
Copy-Item LICENSE (Join-Path $out "LICENSE.txt")
Set-Content -Path (Join-Path $out "portable") -Value "" -Encoding ascii

if ($Signed) {
    $signNote = "  - 已代码签名：Free code signing provided by SignPath.io, certificate by SignPath Foundation."
} else {
    $signNote = "  - 本版未做代码签名：首次运行如被 SmartScreen 拦截，点「更多信息 → 仍要运行」。"
}

@"
AI Explorer $ver 便携版

使用
  双击 AIExplorer.exe 即可。不需要安装；Windows 10/11 自带 WebView2 运行时。
  所有数据（收藏、历史、标签、缩略图缓存、全盘索引、WebView2 数据）都在本文件夹的 data\ 里，
  整个文件夹可以拷到别的电脑或 U 盘继续用。

便携模式开关
  本文件夹里名为 portable 的空文件就是开关：删掉它，数据改存到
  %APPDATA%\AIExplorer 与 %LOCALAPPDATA%\AIExplorer（安装模式）。

会改动系统的功能（全部默认关闭，只在你于「设置 → 系统集成」里打开时才写入，只写当前用户）
  - 开机启动：HKCU\Software\Microsoft\Windows\CurrentVersion\Run 下的 AIExplorer 值
  - 文件夹打开方式：HKCU\Software\Classes\Directory 与 Drive 下的 shell\AIExplorer
  - 全盘秒搜：建立/同步索引时弹一次 UAC，由临时子进程读取 NTFS 文件表后退出，不安装服务

卸载
  1. 运行一次（撤销上面所有系统设置）：  AIExplorer.exe --cleanup
  2. 关闭程序后删除整个文件夹即可。

常用快捷键
  Ctrl+Alt+E      全局唤出（设置里可改）
  Ctrl+K          命令面板
  直接打字        快速过滤当前文件夹（Esc 清除）
  Ctrl+F          在当前目录搜索
  Ctrl+Shift+F    全盘秒搜
  Ctrl+`          在当前文件夹打开终端
  Shift+右键      系统右键菜单（含第三方扩展）
  Space           快速预览
  F1              全部快捷键
  Ctrl+,          设置

说明
  - 程序本身以普通权限运行。
$signNote
  - 开源许可见 LICENSE.txt（MIT），第三方许可见 NOTICE.txt。
"@ | Set-Content -Path (Join-Path $out "README.txt") -Encoding utf8

$zip = Join-Path $root "dist\$name.zip"
if (Test-Path $zip) { Remove-Item -Force $zip }
Compress-Archive -Path $out -DestinationPath $zip

$exeHash = (Get-FileHash (Join-Path $out "AIExplorer.exe") -Algorithm SHA256).Hash
$zipHash = (Get-FileHash $zip -Algorithm SHA256).Hash
"AIExplorer.exe  $exeHash`n$name.zip  $zipHash" | Set-Content -Path (Join-Path $root "dist\$name.sha256.txt") -Encoding ascii

$size = [math]::Round((Get-Item (Join-Path $out "AIExplorer.exe")).Length / 1MB, 2)
Write-Host "完成：$out"
Write-Host "exe $size MB  SHA256 $exeHash"
Write-Host "zip $zip  SHA256 $zipHash"
