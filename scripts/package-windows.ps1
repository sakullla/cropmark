# 构建 Cropmark 原生 Windows 安装包（NSIS）。
# 旧 Tauri 构建仍可用 scripts/build-windows.ps1，cutover 删除前端后再移除。
param(
    [switch]$Debug
)

$ErrorActionPreference = "Stop"

$Root = Split-Path -Parent $PSScriptRoot
Set-Location $Root

if ($env:OS -ne "Windows_NT") {
    throw "scripts/package-windows.ps1 must run on Windows."
}

if (-not (Get-Command makensis -ErrorAction SilentlyContinue)) {
    throw "makensis is required. Install NSIS (choco install nsis), then retry."
}

$xtaskArgs = @(
    "run", "--locked", "--manifest-path", "src-tauri/Cargo.toml",
    "-p", "xtask", "--", "bundle", "--format", "nsis"
)
if ($Debug) { $xtaskArgs += "--debug" }

$installer = & cargo @xtaskArgs | Select-Object -Last 1
if ($LASTEXITCODE -ne 0 -or -not (Test-Path -LiteralPath $installer -PathType Leaf)) {
    throw "Cropmark NSIS installer missing: $installer"
}

Write-Host "Cropmark NSIS installer: $installer"
