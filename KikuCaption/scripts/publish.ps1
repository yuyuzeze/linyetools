<#
.SYNOPSIS
  Builds a KikuCaption portable release (self-contained .NET + the bundled Rust speech worker).
  Produces a portable folder + zip + SHA-256, excluding all user/secret/dev data.

.PARAMETER Edition
  Full          — the complete app. Speech recognition defaults ON at first launch.
  RecordingOnly — first-launch default is recording only (screen + system audio + optional mic).
                  The package is otherwise identical (kiku-worker is ~6 MB, so both editions ship it);
                  it adds ENABLE-SPEECH.md. A user downloads the model on the Environment page and
                  turns recognition on in Settings.

.NOTES
  Neither edition bundles the Whisper GGML models (264 MB / 823 MB): the Environment page downloads
  them on demand (pinned SHA-256). Neither edition ships secrets, user settings, meetings, logs,
  caches, models, or DPAPI ciphertext. The only packaged difference is the first-launch speech
  default (edition.txt).
#>
param(
  [ValidateSet("Full", "RecordingOnly")]
  [string]$Edition = "Full",
  [string]$Configuration = "Release",
  [string]$Runtime = "win-x64",
  [string]$OutputRoot = "$PSScriptRoot/../publish"
)

$ErrorActionPreference = "Stop"
$repo = Resolve-Path "$PSScriptRoot/.."
$version = "0.1.0"
$recordingOnly = $Edition -eq "RecordingOnly"
$editionTag = if ($recordingOnly) { "recordingonly" } else { "full" }
$stage = Join-Path $OutputRoot "KikuCaption-$version-$editionTag-$Runtime"

Write-Host "Publishing $Edition edition, self-contained $Runtime ($Configuration) ..."
if (Test-Path $stage) { Remove-Item $stage -Recurse -Force }
New-Item -ItemType Directory -Force -Path $stage | Out-Null

# Self-contained .NET app (no trimming: WPF + reflection). PDBs excluded from the user package.
dotnet publish "$repo/src/KikuCaption.App/KikuCaption.App.csproj" `
  -c $Configuration -r $Runtime --self-contained true `
  -p:DebugType=None -p:DebugSymbols=false `
  -o $stage

# Edition marker: read on first launch to pick the speech-recognition default (RecordingOnly = off).
Set-Content -Path (Join-Path $stage "edition.txt") -Value $Edition -Encoding ascii

# Bundle FFmpeg (both editions record). GPL v3 — see THIRD_PARTY_NOTICES.md.
$ffmpeg = Join-Path $repo "tools/ffmpeg"
if (Test-Path (Join-Path $ffmpeg "ffmpeg.exe")) {
  New-Item -ItemType Directory -Force -Path (Join-Path $stage "tools/ffmpeg") | Out-Null
  Copy-Item (Join-Path $ffmpeg "ffmpeg.exe")  (Join-Path $stage "tools/ffmpeg") -Force
  Copy-Item (Join-Path $ffmpeg "ffprobe.exe") (Join-Path $stage "tools/ffmpeg") -Force -ErrorAction SilentlyContinue
  Write-Host "Bundled FFmpeg (GPL v3)."
} else {
  Write-Host "FFmpeg not found under tools/ffmpeg — user must configure Recording:FFmpegPath."
}

# Rust speech worker (kiku-worker.exe + MinGW runtime DLLs) is copied by the App csproj; warn if the
# build output was missing, because captions cannot run without it.
if (-not (Test-Path (Join-Path $stage "tools/kiku-worker/kiku-worker.exe"))) {
  Write-Warning "tools/kiku-worker not bundled — run scripts/build-kiku-worker.sh (MSYS2 UCRT64) first."
}

# Docs + notices (both editions).
Copy-Item (Join-Path $repo "README.md") $stage -Force
Copy-Item (Join-Path $repo "THIRD_PARTY_NOTICES.md") $stage -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force -Path (Join-Path $stage "docs") | Out-Null
Copy-Item (Join-Path $repo "docs/UserGuide.md") (Join-Path $stage "docs") -Force -ErrorAction SilentlyContinue
Copy-Item (Join-Path $repo "docs/Delivery.md")  (Join-Path $stage "docs") -Force -ErrorAction SilentlyContinue
if (Test-Path (Join-Path $repo "licenses")) { Copy-Item (Join-Path $repo "licenses") $stage -Recurse -Force }

if ($recordingOnly) {
  # A short, packaged note so a RecordingOnly user knows how to turn on speech recognition later.
  $note = @"
# 启用本地语音识别 / Enable local speech recognition / ローカル音声認識を有効にする

本安装包默认只录屏录音（语音识别程序已内置，但不含 Whisper 模型）。要启用实时字幕：
1. 打开“环境”页，在“语音识别模型”中下载 Whisper small（约 264 MB；如需会后校正再下载 medium）。
2. 在“设置 → 常规”中勾选“启用本地语音识别”。依赖不完整时字幕会议不会启动，环境页会指出缺少的组件。

This RecordingOnly build ships recording only (the speech worker is included, the Whisper model is
not). Download Whisper small on the Environment page, then enable local speech recognition in
Settings → General. The Environment page shows exactly what is missing.
"@
  Set-Content -Path (Join-Path $stage "ENABLE-SPEECH.md") -Value $note -Encoding utf8
  Write-Host "RecordingOnly: added ENABLE-SPEECH.md."
}

# Hard exclusions: never ship secrets, user data, logs, caches, models, symbols.
$excludeGlobs = @("*.pdb","secrets","settings.json","Meetings","logs","models","*.key","*.corrupt-*.bak")
foreach ($g in $excludeGlobs) {
  Get-ChildItem $stage -Recurse -Force -Filter $g -ErrorAction SilentlyContinue | Remove-Item -Recurse -Force -ErrorAction SilentlyContinue
}

# Zip + SHA-256.
$zip = "$stage.zip"
if (Test-Path $zip) { Remove-Item $zip -Force }
Compress-Archive -Path "$stage/*" -DestinationPath $zip
$sha = (Get-FileHash $zip -Algorithm SHA256).Hash
Set-Content -Path "$zip.sha256" -Value "$sha  $(Split-Path $zip -Leaf)" -Encoding ascii

# --- Actual size report (measured, never estimated) --------------------------------------------
function Measure-DirMb([string]$path) {
  if (-not (Test-Path $path)) { return 0.0 }
  [math]::Round(((Get-ChildItem $path -Recurse -File -Force -ErrorAction SilentlyContinue |
    Measure-Object Length -Sum).Sum / 1MB), 1)
}
function Measure-FileMb([string]$path) {
  if (-not (Test-Path $path)) { return 0.0 }
  [math]::Round(((Get-Item $path).Length / 1MB), 2)
}

$publishMb = Measure-DirMb $stage
$zipMb     = Measure-FileMb $zip
$ffmpegMb  = Measure-FileMb (Join-Path $stage "tools/ffmpeg/ffmpeg.exe")
$ffprobeMb = Measure-FileMb (Join-Path $stage "tools/ffmpeg/ffprobe.exe")
# .NET self-contained runtime footprint: coreclr + the host/framework/WPF native+managed set. Report
# the aggregate of every DLL (this is dominated by the .NET + WPF runtime) plus coreclr on its own.
$coreclrMb = Measure-FileMb (Join-Path $stage "coreclr.dll")
$dllCount  = (Get-ChildItem $stage -Recurse -File -Filter *.dll -ErrorAction SilentlyContinue | Measure-Object).Count
$dllTotMb  = [math]::Round(((Get-ChildItem $stage -Recurse -File -Filter *.dll -ErrorAction SilentlyContinue |
  Measure-Object Length -Sum).Sum / 1MB), 1)
$rustMb    = Measure-DirMb (Join-Path $stage "tools/kiku-worker")
$modelMb   = Measure-DirMb (Join-Path $stage "models")

Write-Host ""
Write-Host "==== $Edition edition — measured sizes ===="
Write-Host ("Publish folder    : {0} ({1} MB)" -f $stage, $publishMb)
Write-Host ("Zip               : {0} ({1} MB)" -f $zip, $zipMb)
Write-Host ("Zip SHA-256       : {0}" -f $sha)
Write-Host ("coreclr.dll       : {0} MB" -f $coreclrMb)
Write-Host ("All DLLs (.NET+WPF+deps runtime): {0} files, {1} MB" -f $dllCount, $dllTotMb)
Write-Host ("ffmpeg.exe        : {0} MB" -f $ffmpegMb)
Write-Host ("ffprobe.exe       : {0} MB" -f $ffprobeMb)
Write-Host ("Rust worker       : {0} MB" -f $rustMb)
Write-Host ("Whisper models    : {0} MB (must be 0)" -f $modelMb)
if ($publishMb -gt 10240) {
  Write-Warning "Publish folder exceeds 10 GB — investigate before distributing."
} else {
  Write-Host ("Under 10 GB       : yes ({0} MB)" -f $publishMb)
}

# --- Content scan: prove the package's inclusions/exclusions (never estimated) ------------------
function HasAny([string]$pattern) {
  [bool](Get-ChildItem $stage -Recurse -File -Force -Filter $pattern -ErrorAction SilentlyContinue | Select-Object -First 1)
}
$hasLogs    = (Test-Path (Join-Path $stage "logs")) -or (HasAny "*.log")
$hasMeetings= (Test-Path (Join-Path $stage "Meetings"))
$hasKeys    = (HasAny "*.key") -or (HasAny "secrets*") -or (HasAny "settings.json")
$hasFfmpeg  = Test-Path (Join-Path $stage "tools/ffmpeg/ffmpeg.exe")
$hasFfprobe = Test-Path (Join-Path $stage "tools/ffmpeg/ffprobe.exe")
$hasRust    = Test-Path (Join-Path $stage "tools/kiku-worker/kiku-worker.exe")
$hasGgml    = HasAny "ggml-*.bin"

Write-Host ""
Write-Host "==== $Edition edition — content scan ===="
Write-Host ("EXCLUDED  logs           : {0}" -f (@{$true='PRESENT (FAIL)';$false='absent OK'}[$hasLogs]))
Write-Host ("EXCLUDED  meetings       : {0}" -f (@{$true='PRESENT (FAIL)';$false='absent OK'}[$hasMeetings]))
Write-Host ("EXCLUDED  keys/DPAPI     : {0}" -f (@{$true='PRESENT (FAIL)';$false='absent OK'}[$hasKeys]))
Write-Host ("EXCLUDED  ggml models    : {0}" -f (@{$true='PRESENT (FAIL)';$false='absent OK'}[$hasGgml]))
Write-Host ("INCLUDED  kiku-worker    : {0}" -f (@{$true='present OK';$false='MISSING (FAIL)'}[$hasRust]))
Write-Host ("INCLUDED  ffmpeg.exe     : {0}" -f (@{$true='present OK';$false='MISSING (FAIL)'}[$hasFfmpeg]))
Write-Host ("INCLUDED  ffprobe.exe    : {0}" -f (@{$true='present OK';$false='MISSING (FAIL)'}[$hasFfprobe]))
