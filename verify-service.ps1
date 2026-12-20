#Requires -Version 5.1
<#
.SYNOPSIS
    以管理员身份对 Rust 服务层做真机端到端验证：自动改盘符 + 恢复。

.DESCRIPTION
    1. 停止正在运行的 0.2.7 服务 UsbDriveService（结束后恢复启动）；
    2. 用 usbinfo.exe 读取当前 USB 磁盘指纹与盘符；
    3. 在临时数据目录写一条只属于本次验证的规则，启动 usbservice.exe --console，
       等它把源盘符自动改成目标盘符，再换回原盘符配置重启一次恢复原状；
    4. 校验卷最终回到原盘符，且服务日志中有两次「盘符已设为」记录。
    非管理员运行会直接拒绝；不会修改 ProgramData 下的正式配置。

.USAGE
    右键 PowerShell「以管理员身份运行」，然后：
        powershell -ExecutionPolicy Bypass -File verify-service.ps1
#>
param(
    [string]$SourceLetter = "Z",
    [string]$TargetLetter = ""
)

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

$env:Path = "$env:USERPROFILE\.cargo\bin;$env:Path"

Write-Host "[1/5] 编译 Rust 服务与工具..."
Push-Location $root
$code = Invoke-Tool "cargo" @("build")
Pop-Location
if ($code -ne 0) {
    Write-Host "cargo build 失败（退出码 $code）" -ForegroundColor Red
    exit 1
}

$serviceExe = Join-Path $root "target\debug\usbservice.exe"
$infoExe = Join-Path $root "target\debug\usbinfo.exe"

$src = "$SourceLetter`:"
$jsonText = & $infoExe
if ($LASTEXITCODE -ne 0) {
    Write-Host "usbinfo 执行失败（退出码 $LASTEXITCODE）" -ForegroundColor Red
    exit 1
}
$disks = $jsonText | ConvertFrom-Json
$disk = $disks | Where-Object { $_.letters -contains $src } | Select-Object -First 1
if ($null -eq $disk) {
    Write-Host "当前没有挂在 $src 的 USB 磁盘。usbinfo 输出：" -ForegroundColor Yellow
    Write-Host $jsonText
    exit 2
}

if (-not $TargetLetter) {
    # 注意：PowerShell 的 foreach 遍历字符串时只看成一个整体，必须显式转 char 数组
    foreach ($c in "YXWVUTSRQPON".ToCharArray()) {
        if ($c -ne $SourceLetter -and -not (Test-Path "$c`:\")) {
            $TargetLetter = [string]$c
            break
        }
    }
}
if (-not $TargetLetter) {
    Write-Host "找不到空闲的目标盘符。" -ForegroundColor Yellow
    exit 2
}
if ($TargetLetter -eq $SourceLetter) {
    Write-Host "目标盘符不能与源盘符相同。" -ForegroundColor Yellow
    exit 2
}
if ($TargetLetter -notmatch '^[A-Za-z]$') {
    Write-Host "目标盘符必须是单个字母（当前为 '$TargetLetter'）。" -ForegroundColor Yellow
    exit 2
}

$volume = Get-CimInstance Win32_Volume | Where-Object { $_.DriveLetter -eq $src } | Select-Object -First 1
if ($null -eq $volume) {
    Write-Host "找不到挂在 $src 的卷。" -ForegroundColor Yellow
    exit 2
}
$volumeId = $volume.DeviceID

Write-Host "目标磁盘: $($disk.model) [$($disk.vid):$($disk.pid) SN=$($disk.serial)]"
Write-Host "盘符计划: $src -> $($TargetLetter): -> $src"
Write-Host "卷标识: $volumeId"

$svc = Get-Service -Name UsbDriveService -ErrorAction SilentlyContinue
$wasRunning = $false
if ($null -ne $svc -and $svc.Status -eq 'Running') {
    Write-Host "`n临时停止 0.2.7 服务 UsbDriveService..."
    $wasRunning = $true
    Stop-Service -Name UsbDriveService -Force
    $svc.WaitForStatus('Stopped', [TimeSpan]::FromSeconds(20))
}

$workDir = Join-Path $env:TEMP ("usbsvc-verify-" + [Guid]::NewGuid().ToString("N").Substring(0, 8))
New-Item -ItemType Directory -Path $workDir | Out-Null

function New-Config {
    param([string]$Target)
    $cfg = [ordered]@{
        version                 = 1
        rules                   = @([ordered]@{
                id            = [Guid]::NewGuid().ToString()
                name          = "verify-service"
                vid           = $disk.vid
                pid           = $disk.pid
                serial        = $disk.serial
                targetLetter  = $Target
                enabled       = $true
            })
        hideEfiPartitions       = $true
        hideUnrecognizedPartitions = $true
    }
    $json = $cfg | ConvertTo-Json -Depth 5
    [System.IO.File]::WriteAllText((Join-Path $workDir "config.json"), $json, (New-Object System.Text.UTF8Encoding($false)))
}

function Get-CurrentLetter {
    $v = Get-CimInstance Win32_Volume | Where-Object { $_.DeviceID -eq $volumeId } | Select-Object -First 1
    if ($null -eq $v) { return "" }
    return $v.DriveLetter
}

function Wait-Letter {
    param([string]$Expected, [int]$TimeoutSec = 20)
    $want = "$Expected`:"
    $deadline = (Get-Date).AddSeconds($TimeoutSec)
    while ((Get-Date) -lt $deadline) {
        if ((Get-CurrentLetter) -eq $want) { return $true }
        Start-Sleep -Milliseconds 400
    }
    return $false
}

function Start-RustService {
    param([string]$Tag)
    $env:USBDRIVEMANAGER_DATA = $workDir
    $outLog = Join-Path $workDir "$Tag-stdout.txt"
    return Start-Process -FilePath $serviceExe -ArgumentList @("--console") -PassThru -RedirectStandardOutput $outLog
}

function Stop-RustService {
    param($Proc)
    if ($null -ne $Proc -and -not $Proc.HasExited) {
        Stop-Process -Id $Proc.Id -Force -ErrorAction SilentlyContinue
        try { $Proc.WaitForExit(5000) | Out-Null } catch { }
    }
}

$logFile = Join-Path $workDir ("logs\service-" + (Get-Date).ToString("yyyyMMdd") + ".log")
$ok = $false
$failed = $false

try {
    Write-Host "`n[2/5] 启动 Rust 服务，等待自动改为 $($TargetLetter): ..."
    New-Config $TargetLetter
    $proc = Start-RustService "move"
    if (-not (Wait-Letter $TargetLetter 20)) {
        Write-Host "未在 20 秒内看到盘符变为 $($TargetLetter):（当前 $(Get-CurrentLetter)）" -ForegroundColor Red
        $failed = $true
    } else {
        Write-Host "已自动改为 $($TargetLetter):"
    }
    Stop-RustService $proc

    if (-not $failed) {
        Write-Host "`n[3/5] 换回原盘符配置，等待恢复 $src ..."
        New-Config $SourceLetter.TrimEnd(':')
        $proc = Start-RustService "restore"
        if (-not (Wait-Letter $SourceLetter 20)) {
            Write-Host "未在 20 秒内恢复 $src（当前 $(Get-CurrentLetter)）" -ForegroundColor Red
            $failed = $true
        } else {
            Write-Host "已恢复 $src"
        }
        Stop-RustService $proc
    }

    Write-Host "`n[4/5] 服务日志："
    if (Test-Path $logFile) {
        Get-Content $logFile -Encoding UTF8 | ForEach-Object { Write-Host "  $_" }
    } else {
        Write-Host "  未找到日志文件 $logFile" -ForegroundColor Yellow
    }

    if (-not $failed) {
        $text = ""
        if (Test-Path $logFile) { $text = [System.IO.File]::ReadAllText($logFile, [System.Text.Encoding]::UTF8) }
        $m1 = $text.Contains("盘符已设为 $($TargetLetter):")
        $m2 = $text.Contains("盘符已设为 $($SourceLetter):")
        if ($m1 -and $m2) {
            $ok = $true
        } else {
            Write-Host "日志中缺少预期记录：改为目标=$m1 恢复原盘符=$m2" -ForegroundColor Red
        }
    }
} finally {
    # 任何情况下都尽量保证卷回到原盘符
    if ((Get-CurrentLetter) -ne $src) {
        Write-Host "`n收尾：卷当前在 $(Get-CurrentLetter)，尝试恢复到 $src ..." -ForegroundColor Yellow
        New-Config $SourceLetter.TrimEnd(':')
        $p2 = Start-RustService "finally"
        if (-not (Wait-Letter $SourceLetter 20)) {
            Write-Host "收尾恢复失败，请手动把卷改回 $src" -ForegroundColor Red
        }
        Stop-RustService $p2
    }
    if ($wasRunning) {
        Start-Service -Name UsbDriveService -ErrorAction SilentlyContinue
        Write-Host "已重新启动 0.2.7 服务 UsbDriveService。"
    }
    Remove-Item -Recurse -Force $workDir -ErrorAction SilentlyContinue
}

if ($ok) {
    Write-Host "`n[5/5] 服务层验证通过：Rust 服务自动分配并恢复盘符成功。" -ForegroundColor Green
    exit 0
}

Write-Host "`n[5/5] 服务层验证未通过，请把上面的输出发回排查。" -ForegroundColor Red
exit 1
