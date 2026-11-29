# 把 Rust 工具链装进项目内的 .toolchain/（不写系统目录、不改 PATH、不需要管理员）
# 用法：pwsh -File scripts/setup-toolchain.ps1
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

$cargoHome = Join-Path $root ".toolchain\cargo"
$rustupHome = Join-Path $root ".toolchain\rustup"
$env:CARGO_HOME = $cargoHome
$env:RUSTUP_HOME = $rustupHome
$env:PATH = "$cargoHome\bin;$env:PATH"

if (Test-Path (Join-Path $cargoHome "bin\cargo.exe")) {
    Write-Host "Rust 已就绪：$(& (Join-Path $cargoHome 'bin\cargo.exe') -V)"
    exit 0
}

New-Item -ItemType Directory -Force .toolchain | Out-Null
$init = Join-Path $root ".toolchain\rustup-init.exe"

if (-not (Test-Path $init)) {
    Write-Host "下载 rustup-init.exe ..."
    node -e "const fs=require('fs');const u='https://static.rust-lang.org/rustup/dist/x86_64-pc-windows-msvc/rustup-init.exe';fetch(u).then(r=>{if(!r.ok)throw new Error('HTTP '+r.status);return r.arrayBuffer()}).then(b=>{fs.writeFileSync(process.argv[1],Buffer.from(b));console.log('ok',b.byteLength)}).catch(e=>{console.error(e.message);process.exit(1)})" $init
}

Write-Host "安装 stable（minimal profile，MSVC target）..."
& $init -y --profile minimal --default-toolchain stable --no-modify-path
if ($LASTEXITCODE -ne 0) { throw "rustup 安装失败" }

& (Join-Path $cargoHome "bin\cargo.exe") -V
Write-Host "完成。启动开发版：pwsh -File scripts/run.ps1"
