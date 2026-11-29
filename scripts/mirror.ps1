# 启动本地 crates.io 稀疏镜像（明文 HTTP）
#
# 为什么需要：本机 Schannel 无法取得凭据，cargo 的 libcurl 因此连不上 crates.io；
# node 自带的 TLS 正常，于是用 node 代理。镜像只转发、不改内容，校验和由 cargo 验证。
#
# 用法：pwsh -File scripts/mirror.ps1
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root
node tools/cargo-mirror.js
