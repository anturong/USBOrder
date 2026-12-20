#Requires -Version 5.1
<#
.SYNOPSIS
    以管理员身份验证 Rust 改盘符写路径与 0.2.7 C# WmiVolumeAssigner 行为一致。

.DESCRIPTION
    依次运行 C# oracle（真实 WMI Put）与 Rust assign-diff（SetVolumeMountPointW），
    两个程序都会把 Z: 卷临时改到 Y: 再改回 Z:，并做一次移除再恢复；
    结束后校验卷必须回到 Z:。非管理员运行会直接拒绝。

.USAGE
    右键 PowerShell「以管理员身份运行」，然后：
        powershell -ExecutionPolicy Bypass -File verify-assign.ps1
    目标卷默认取当前挂在 Z: 的卷；可用 -VolumeId 指定其它卷（会真的改它的盘符，慎用）。
#>
param([string]$VolumeId = "")

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $MyInvocation.MyCommand.Path

# PowerShell 5.1 在 ErrorActionPreference=Stop 下会把原生命令写到 stderr 的普通日志
# （例如 cargo 的 "Finished"）当成终止错误，这里统一捕获后按退出码判断。
function Invoke-Tool {
    param([string]$Exe, [string[]]$ToolArgs)
    $ErrorActionPreference = "Continue"
    $lines = & $Exe @ToolArgs 2>&1
    $code = $LASTEXITCODE
    $lines | ForEach-Object { Write-Host $_.ToString() }
    return $code
}

$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$principal = New-Object Security.Principal.WindowsPrincipal($identity)
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    Write-Host "需要管理员权限：请用「以管理员身份运行」打开 PowerShell 后再执行本脚本。" -ForegroundColor Yellow
    exit 2
}

if (-not $VolumeId) {
    $vol = Get-CimInstance Win32_Volume -Filter "DriveLetter='Z:'" | Select-Object -First 1
    if ($null -eq $vol) {
        Write-Host "找不到挂在 Z: 的卷，且未指定 -VolumeId。" -ForegroundColor Yellow
        exit 2
    }
    $VolumeId = $vol.DeviceID
}

Write-Host "目标卷: $VolumeId"
$env:USBORDER_VOLUME_ID = $VolumeId
$env:Path = "$env:USERPROFILE\.cargo\bin;$env:Path"

Write-Host "`n[1/3] 编译 Rust 差分工具..."
Push-Location $root
$code = Invoke-Tool "cargo" @("build")
Pop-Location
if ($code -ne 0) { Write-Host "cargo build 失败（退出码 $code）" -ForegroundColor Red; exit 1 }

Write-Host "`n[2/3] 运行 C# 0.2.7 oracle..."
$oracleDir = Join-Path $root "oracle\AssignOracle"
$code = Invoke-Tool "dotnet" @("build", $oracleDir, "-c", "Release", "-v", "q")
if ($code -ne 0) { Write-Host "oracle 编译失败（退出码 $code）" -ForegroundColor Red; exit 1 }

$oracle = Join-Path $oracleDir "bin\Release\net8.0-windows\AssignOracle.exe"
$json = Join-Path $root "oracle\assign-oracle-admin.json"
$code = Invoke-Tool $oracle @($json)
if ($code -ne 0) { Write-Host "oracle 退出码 $code（卷可能未恢复，请检查 Z:）" -ForegroundColor Red; exit $code }

Write-Host "`n[3/3] 运行 Rust assign-diff 比对..."
$diff = Join-Path $root "target\debug\assign-diff.exe"
$code = Invoke-Tool $diff @($json)

if ($code -eq 0) {
    Write-Host "`n验证通过：写路径与 0.2.7 一致，卷已回到 Z:。" -ForegroundColor Green
} else {
    Write-Host "`n验证未通过（退出码 $code），请把上面的输出发回排查。" -ForegroundColor Red
}
exit $code
