#Requires -Version 5.1
<#
.SYNOPSIS
    一键产出发布目录 dist\：编辑器（Rust + 内嵌前端）+ service 子目录（Rust 服务）。

.DESCRIPTION
    产物结构：
        dist\
        ├── UsbConfigEditor.exe      编辑器（含 wwwroot、WebView2 宿主、提权清单与图标）
        └── service\
            └── UsbDriveService.exe  服务（编辑器安装服务时复制到 Program Files）

    编辑器启动时会按内嵌清单 requireAdministrator 自动请求提权（与 0.2.7 一致）。

.EXAMPLE
    powershell -ExecutionPolicy Bypass -File deploy/publish.ps1
#>
[CmdletBinding()]
param(
    [string]$Configuration = 'Release',

    [string]$Output = '',

    # 只重新发布后端时加 -SkipFrontend。
    [switch]$SkipFrontend
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$root = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
if ([string]::IsNullOrWhiteSpace($Output)) {
    $Output = Join-Path $root 'dist'
}

function Write-Step([string]$Text) {
    Write-Host "==> $Text" -ForegroundColor Cyan
}

$cargoCommand = Get-Command cargo.exe -ErrorAction SilentlyContinue
$cargoExe = ''
if ($cargoCommand) {
    $cargoExe = $cargoCommand.Source
}
else {
    $candidate = Join-Path $env:USERPROFILE '.cargo\bin\cargo.exe'
    if (Test-Path $candidate) {
        $cargoExe = $candidate
    }
    else {
        throw '找不到 cargo.exe，请先安装 Rust 工具链。'
    }
}

if (-not $SkipFrontend) {
    Write-Step '构建前端（npm）'
    $webDir = Join-Path $root 'usbui\web'
    Push-Location $webDir
    try {
        $previousPreference = $ErrorActionPreference
        $ErrorActionPreference = 'Continue'
        if (-not (Test-Path (Join-Path $webDir 'node_modules'))) {
            & npm.cmd install --no-audit --no-fund
            if ($LASTEXITCODE -ne 0) { $ErrorActionPreference = $previousPreference; throw 'npm install 失败' }
        }
        & npm.cmd run build
        $npmExit = $LASTEXITCODE
        $ErrorActionPreference = $previousPreference
        if ($npmExit -ne 0) { throw 'npm run build 失败' }
    }
    finally {
        Pop-Location
    }
}

Write-Step '编译 Rust 编辑器与服务（release）'
Push-Location $root
try {
    # PS 5.1 下原生命令写 stderr（cargo 的进度）会被当成终止错误，这里临时放宽并检查退出码。
    $previousPreference = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    & $cargoExe build --release -p usbui -p usbsvc --bin usbconfigeditor --bin usbservice
    $cargoExit = $LASTEXITCODE
    $ErrorActionPreference = $previousPreference
    if ($cargoExit -ne 0) { throw 'cargo build --release 失败' }
}
finally {
    Pop-Location
}

$targetDir = Join-Path $root 'target\release'
$editorExe = Join-Path $targetDir 'usbconfigeditor.exe'
$serviceExe = Join-Path $targetDir 'usbservice.exe'
foreach ($path in @($editorExe, $serviceExe)) {
    if (-not (Test-Path $path)) { throw "没有找到编译产物：$path" }
}

Write-Step "组装发布目录：$Output"
$serviceDir = Join-Path $Output 'service'
New-Item -ItemType Directory -Force -Path $serviceDir | Out-Null

Copy-Item $editorExe (Join-Path $Output 'UsbConfigEditor.exe') -Force
Copy-Item $serviceExe (Join-Path $serviceDir 'UsbDriveService.exe') -Force

Write-Host ''
Write-Host '编辑器: ' (Join-Path $Output 'UsbConfigEditor.exe')
Write-Host '服务:   ' (Join-Path $serviceDir 'UsbDriveService.exe')
