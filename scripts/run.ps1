# 启动 AI Explorer（开发版）
# 用法：pwsh -File scripts/run.ps1
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

$env:CARGO_HOME = Join-Path $root ".toolchain\cargo"
$env:RUSTUP_HOME = Join-Path $root ".toolchain\rustup"
$env:PATH = "$env:CARGO_HOME\bin;$env:PATH"

if (-not (Test-Path (Join-Path $env:CARGO_HOME "bin\cargo.exe"))) {
    throw "未找到本地 Rust 工具链，请先运行 scripts/setup-toolchain.ps1"
}

cargo run -p ai-explorer-desktop
