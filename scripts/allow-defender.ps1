# 把 AI Explorer 的安装目录与数据目录加入 Windows Defender 排除项。
#
# 设计原则：
#   - 默认只「预演」，打印将要执行的操作，不改任何东西；
#   - 必须显式 -Apply 才生效，且需要管理员；
#   - 只排除两个目录，不排除整个磁盘、不排除进程、不关闭实时保护；
#   - 支持 -Remove 完全撤销；
#   - 不静默执行——软件自动给自己加白是最典型的恶意行为。
#
# 用法：
#   powershell -File scripts/allow-defender.ps1 -Status
#   powershell -File scripts/allow-defender.ps1            # 预演
#   powershell -File scripts/allow-defender.ps1 -Apply     # 应用（管理员）
#   powershell -File scripts/allow-defender.ps1 -Remove    # 撤销（管理员）

[CmdletBinding()]
param(
    [switch]$Apply,
    [switch]$Remove,
    [switch]$Status
)

$ErrorActionPreference = "Continue"

$installDir = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$dataDir = Join-Path $env:LOCALAPPDATA "AIExplorer"
$targets = @($installDir, $dataDir) | Select-Object -Unique

function Test-Admin {
    $id = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = New-Object Security.Principal.WindowsPrincipal($id)
    return $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}

function Get-Pref {
    try {
        return Get-MpPreference -ErrorAction Stop
    } catch {
        return $null
    }
}

function Get-CfaState {
    $key = "HKLM:\SOFTWARE\Microsoft\Windows Defender\Windows Defender Exploit Guard\Controlled Folder Access"
    try {
        $v = (Get-ItemProperty -Path $key -Name EnableControlledFolderAccess -ErrorAction Stop).EnableControlledFolderAccess
        switch ($v) {
            1 { return "开启（会阻止写入受保护目录）" }
            2 { return "仅审计" }
            0 { return "关闭" }
            default { return "未知值 $v" }
        }
    } catch {
        return "未配置"
    }
}

$pref = Get-Pref
if ($null -eq $pref) {
    Write-Host "无法读取 Defender 配置（0x800106ba：Defender 服务不可用）。" -ForegroundColor Yellow
    Write-Host "可能已被第三方杀软接管或被策略关闭。请按 docs/ANTIVIRUS.md 第 5.2 节手动添加信任。" -ForegroundColor Yellow
    exit 1
}

$paths = @()
if ($pref.ExclusionPath) { $paths = @($pref.ExclusionPath) }

if ($Status) {
    $rt = "未知"
    try { $rt = (Get-MpComputerStatus -ErrorAction Stop).RealTimeProtectionEnabled } catch { }
    Write-Host "Defender 实时保护 : $rt"
    Write-Host "受控文件夹访问    : $(Get-CfaState)"
    Write-Host ""
    Write-Host "当前排除目录："
    if ($paths.Count -gt 0) {
        $paths | ForEach-Object { Write-Host "  - $_" }
    } else {
        Write-Host "  （无）"
    }
    Write-Host ""
    Write-Host "本程序涉及的目录："
    $targets | ForEach-Object { Write-Host "  - $_" }
    exit 0
}

if (-not (Test-Admin)) {
    Write-Host "需要管理员权限才能修改 Defender 设置。" -ForegroundColor Yellow
    Write-Host "请用「以管理员身份运行」打开终端后重试：" -ForegroundColor Yellow
    Write-Host "  powershell -File scripts/allow-defender.ps1 -Apply" -ForegroundColor Yellow
    exit 2
}

if ($Remove) {
    foreach ($t in $targets) {
        if ($paths -contains $t) {
            try {
                Remove-MpPreference -ExclusionPath $t -ErrorAction Stop
                Write-Host "已移除排除项：$t"
            } catch {
                Write-Host "移除失败：$t（$($_.Exception.Message)）" -ForegroundColor Red
            }
        } else {
            Write-Host "未在列表中：$t"
        }
    }
    $after = Get-Pref
    Write-Host ""
    Write-Host "当前排除目录："
    if ($after -and $after.ExclusionPath) {
        $after.ExclusionPath | ForEach-Object { Write-Host "  - $_" }
    } else {
        Write-Host "  （无）"
    }
    exit 0
}

if ($Apply) {
    foreach ($t in $targets) {
        if ($paths -contains $t) {
            Write-Host "已存在：$t"
        } else {
            try {
                Add-MpPreference -ExclusionPath $t -ErrorAction Stop
                Write-Host "已添加：$t"
            } catch {
                Write-Host "添加失败：$t（$($_.Exception.Message)）" -ForegroundColor Red
            }
        }
    }
    Write-Host ""
    Write-Host "完成。撤销：powershell -File scripts/allow-defender.ps1 -Remove"
    exit 0
}

# 默认：预演
Write-Host "预演模式（不会修改任何设置）。将要排除："
foreach ($t in $targets) {
    $state = if ($paths -contains $t) { "已存在" } else { "将添加" }
    Write-Host ("  [{0}] {1}" -f $state, $t)
}
Write-Host ""
Write-Host "确认执行：powershell -File scripts/allow-defender.ps1 -Apply"
Write-Host "注意：排除目录会降低该目录的实时保护。仅在确认误报时使用，"
Write-Host "      并优先按 docs/ANTIVIRUS.md 第 5.3 节提交误报。"
