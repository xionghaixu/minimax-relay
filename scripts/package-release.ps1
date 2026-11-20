# package-release.ps1 - 生成便携发布包（zip + SHA256）
#
# 用法：
#   .\scripts\package-release.ps1              # 构建并打包
#   .\scripts\package-release.ps1 -SkipBuild   # 跳过构建，仅打包现有 exe
#   .\scripts\package-release.ps1 -Version 0.1.1
param(
    [string]$Version = "",
    [switch]$SkipBuild
)

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

if (-not $Version) {
    $m = Select-String -Path "Cargo.toml" -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1
    if (-not $m) { throw "无法从 Cargo.toml 读取版本号" }
    $Version = $m.Matches[0].Groups[1].Value
}

if (-not $SkipBuild) {
    Write-Host "==> cargo build --release"
    cargo build --release
    if ($LASTEXITCODE -ne 0) {
        throw "构建失败。若提示拒绝访问，请先退出正在运行的 minimax-relay.exe"
    }
}

$exe = "target\release\minimax-relay.exe"
if (-not (Test-Path $exe)) { throw "未找到 $exe，请先构建" }

$name = "minimax-relay-v$Version-windows-x64"
$dist = "dist"
$stage = Join-Path $dist $name
$zip = Join-Path $dist "$name.zip"

if (Test-Path $stage) { Remove-Item $stage -Recurse -Force }
New-Item -ItemType Directory -Force $stage | Out-Null
New-Item -ItemType Directory -Force $dist | Out-Null

# 只拷贝发布所需文件；config.json / logs / usage 等运行时数据绝不打包
Copy-Item $exe $stage
Copy-Item "README.md", "LICENSE", "RELEASE_NOTES.md" $stage
Copy-Item "docs" $stage -Recurse

if (Test-Path $zip) { Remove-Item $zip -Force }
Compress-Archive -Path (Join-Path $stage "*") -DestinationPath $zip

$zipHash = (Get-FileHash $zip -Algorithm SHA256).Hash
$exeHash = (Get-FileHash $exe -Algorithm SHA256).Hash
$sums = @(
    "$zipHash  $name.zip",
    "$exeHash  minimax-relay.exe"
)
$sums | Set-Content (Join-Path $dist "SHA256SUMS.txt") -Encoding ascii

Write-Host ""
Write-Host "发布包 : $zip"
Write-Host "目录   : $stage"
Write-Host "SHA256 : $zipHash"
Write-Host "校验   : $dist\SHA256SUMS.txt"
