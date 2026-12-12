<#
.SYNOPSIS
  Builds a portable KikuCaption release from the Rust/Tauri app.
  Produces a folder, a zip and a SHA-256. Whisper models are never bundled.

.PARAMETER Edition
  Full          — speech recognition defaults ON at first launch.
  RecordingOnly — first launch is recording only. The package is otherwise the same
                  and adds ENABLE-SPEECH.md.

.NOTES
  Run from KikuCaption. Cargo goes through scripts/cargo-ucrt.sh (MSYS2 UCRT64,
  x86_64-pc-windows-gnu). Build the UI first if rust/ui/dist is stale:
  npm run build in rust/ui.
#>
param(
  [ValidateSet("Full", "RecordingOnly")]
  [string]$Edition = "Full",
  [string]$OutputRoot = "$PSScriptRoot/../publish"
)

$ErrorActionPreference = "Stop"
$repo = Resolve-Path "$PSScriptRoot/.."
$version = "0.1.0"
$target = "x86_64-pc-windows-gnu"
$recordingOnly = $Edition -eq "RecordingOnly"
$editionTag = if ($recordingOnly) { "recordingonly" } else { "full" }
# Runs a native tool. Its stderr (cargo/npm progress) must not trip $ErrorActionPreference = Stop,
# which Windows PowerShell 5.1 does whenever the caller redirects the script's output.
function Invoke-Native([scriptblock]$Command, [string]$What) {
  $saved = $ErrorActionPreference
  $ErrorActionPreference = "Continue"
  try { & $Command 2>&1 | ForEach-Object { "$_" } } finally { $ErrorActionPreference = $saved }
  if ($LASTEXITCODE -ne 0) { throw "$What failed ($LASTEXITCODE)" }
}

$stage = Join-Path $OutputRoot "KikuCaption-$version-$editionTag-rust-$target"

Write-Host "Building the UI ..."
Push-Location (Join-Path $repo "rust/ui")
Invoke-Native { npm run build } "UI build"
Pop-Location

Write-Host "Building KikuCaption ($Edition) for $target ..."
$bash = if ($env:MSYS2_ROOT) { Join-Path $env:MSYS2_ROOT "usr/bin/bash.exe" } else { Join-Path $env:LOCALAPPDATA "msys64/usr/bin/bash.exe" }
$cargo = "cd '$($repo -replace '\\','/')' && ./scripts/cargo-ucrt.sh build -p kiku-app --release --target $target"
Invoke-Native { & $bash -lc $cargo } "cargo build"

if (Test-Path $stage) { Remove-Item $stage -Recurse -Force }
New-Item -ItemType Directory -Force -Path $stage | Out-Null

$exe = Join-Path $repo "rust/target/$target/release/KikuCaption.exe"
if (-not (Test-Path $exe)) { throw "Missing $exe" }
Copy-Item $exe $stage
# The gnu-target Tauri exe loads WebView2 through this DLL; without it the app cannot start.
$loader = Join-Path (Split-Path $exe) "WebView2Loader.dll"
if (-not (Test-Path $loader)) { throw "Missing $loader" }
Copy-Item $loader $stage

Set-Content -Path (Join-Path $stage "edition.txt") -Value $Edition -Encoding ascii

$ffmpeg = Join-Path $repo "tools/ffmpeg"
if (Test-Path (Join-Path $ffmpeg "ffmpeg.exe")) {
  New-Item -ItemType Directory -Force -Path (Join-Path $stage "tools/ffmpeg") | Out-Null
  Copy-Item (Join-Path $ffmpeg "ffmpeg.exe") (Join-Path $stage "tools/ffmpeg") -Force
  Copy-Item (Join-Path $ffmpeg "ffprobe.exe") (Join-Path $stage "tools/ffmpeg") -Force -ErrorAction SilentlyContinue
  Write-Host "Bundled FFmpeg (GPL v3)."
} else {
  Write-Host "FFmpeg not found under tools/ffmpeg — set FFmpegPath in settings."
}

$worker = Join-Path $repo "tools/kiku-worker"
if (Test-Path (Join-Path $worker "kiku-worker.exe")) {
  Copy-Item $worker (Join-Path $stage "tools/kiku-worker") -Recurse -Force
} else {
  Write-Warning "tools/kiku-worker not bundled — run scripts/build-kiku-worker.sh first."
}

Copy-Item (Join-Path $repo "README.md") $stage -Force -ErrorAction SilentlyContinue
Copy-Item (Join-Path $repo "THIRD_PARTY_NOTICES.md") $stage -Force -ErrorAction SilentlyContinue
if (Test-Path (Join-Path $repo "docs")) {
  New-Item -ItemType Directory -Force -Path (Join-Path $stage "docs") | Out-Null
  Copy-Item (Join-Path $repo "docs/UserGuide.md") (Join-Path $stage "docs") -Force -ErrorAction SilentlyContinue
  Copy-Item (Join-Path $repo "docs/Delivery.md") (Join-Path $stage "docs") -Force -ErrorAction SilentlyContinue
}
if (Test-Path (Join-Path $repo "licenses")) { Copy-Item (Join-Path $repo "licenses") $stage -Recurse -Force }

if ($recordingOnly) {
  $note = @"
# 启用本地语音识别 / Enable local speech recognition / ローカル音声認識を有効にする

本安装包默认只录屏录音（语音识别程序已内置，但不含 Whisper 模型）。要启用实时字幕：
1. 打开“环境”页，下载 Whisper small（约 264 MB；会后校正再下载 medium）。
2. 在“设置”中勾选“启用本地语音识别”。

This RecordingOnly build ships recording only. Download Whisper small on the Environment page,
then enable local speech recognition in Settings.
"@
  Set-Content -Path (Join-Path $stage "ENABLE-SPEECH.md") -Value $note -Encoding utf8
}

$excludeGlobs = @("*.pdb", "secrets", "settings.json", "Meetings", "logs", "models", "*.key")
foreach ($g in $excludeGlobs) {
  Get-ChildItem $stage -Recurse -Force -Filter $g -ErrorAction SilentlyContinue | Remove-Item -Recurse -Force -ErrorAction SilentlyContinue
}

$zip = "$stage.zip"
if (Test-Path $zip) { Remove-Item $zip -Force }
Compress-Archive -Path "$stage/*" -DestinationPath $zip
$sha = (Get-FileHash $zip -Algorithm SHA256).Hash
Set-Content -Path "$zip.sha256" -Value "$sha  $(Split-Path $zip -Leaf)" -Encoding ascii

function Measure-DirMb([string]$path) {
  if (-not (Test-Path $path)) { return 0.0 }
  [math]::Round(((Get-ChildItem $path -Recurse -File -Force -ErrorAction SilentlyContinue | Measure-Object Length -Sum).Sum / 1MB), 1)
}
$publishMb = Measure-DirMb $stage
$zipMb = [math]::Round(((Get-Item $zip).Length / 1MB), 2)
$modelMb = Measure-DirMb (Join-Path $stage "models")
Write-Host ""
Write-Host "==== $Edition edition — measured sizes ===="
Write-Host "Publish folder : $stage ($publishMb MB)"
Write-Host "Zip            : $zip ($zipMb MB)"
Write-Host "Zip SHA-256    : $sha"
Write-Host "Whisper models : $modelMb MB (must be 0)"
Write-Host "kiku-worker    : $(if (Test-Path (Join-Path $stage 'tools/kiku-worker/kiku-worker.exe')) { 'present' } else { 'MISSING' })"
Write-Host "ffmpeg.exe     : $(if (Test-Path (Join-Path $stage 'tools/ffmpeg/ffmpeg.exe')) { 'present' } else { 'MISSING' })"
