# 交付与发布

## 发布包

- 脚本：[`scripts/publish-rust.ps1`](../scripts/publish-rust.ps1)（`-Edition Full|RecordingOnly`）。依次构建前端、`kiku-app`
  （`x86_64-pc-windows-gnu`），组装目录、zip 与 SHA-256。详见 [Rust.md](Rust.md)。
- 2026-12-12 实测（Full）：

| 组成 | 实测 |
|---|---:|
| `KikuCaption.exe`（Tauri 2，前端已嵌入） | 10.86 MB |
| `WebView2Loader.dll`（必需，与 exe 同目录） | 0.15 MB |
| `tools/kiku-worker`（exe + 3 个 MinGW 运行库 DLL） | 5.41 MB |
| `tools/ffmpeg`（ffmpeg + ffprobe，GPL） | 19.20 MB |
| **发布目录合计** | **35.6 MB** |
| **zip** | **14.08 MB** |

- 包含：`KikuCaption.exe`、`WebView2Loader.dll`、`edition.txt`、`tools/`、`README.md`、`docs/UserGuide.md`、`docs/Delivery.md`、
  `THIRD_PARTY_NOTICES.md`、`licenses/`。
- 不含：模型、`appsettings.json`（缺省使用内置默认值；需要时由管理员放到 exe 旁）、`settings.json`、`secrets/`、`Meetings/`、`logs/`、`*.pdb`。
- 运行时依赖 Windows 11 自带的 WebView2 Runtime，无需另装运行时。
- 未打包 `speech.exe`（speech.cpp 引擎）；默认引擎为 Whisper（kiku-worker）。

## 发布方案：模型按需下载

| 方案 | 说明 | 取舍 |
|---|---|---|
| **A（采用）** | 随包发布语音识别程序（`tools/kiku-worker`，约 5.4 MB），模型在「环境」页按需下载 | 包体小、开箱即用 |
| B | 同时随包发布 Whisper 模型 | 完全离线开箱即用；包体增加 264 MB（small）/ 823 MB（medium） |

**采用 A 的理由**：模型较大且只有启用字幕的用户才需要，因此按需下载。

## 静态硬盘占用（含 small 模型）

| 组成 | 实测 | PROJECT.md §14.1 预算 |
|---|---:|---:|
| 主程序（`KikuCaption.exe` + `WebView2Loader.dll`） | 11.0 MB | ≤ 0.5 GB |
| 语音识别程序 `tools/kiku-worker` | 5.4 MB | — |
| FFmpeg + ffprobe（精简静态构建，GPL） | 19.2 MB | ≤ 0.3 GB |
| Whisper `small` 模型 `ggml-small-q8_0.bin`（按需下载） | 252 MB | ≤ 1.5 GB |
| **合计** | **≈ 288 MB** | **< 10 GB ✓** |

会议 MP4/字幕/日志属**用户数据**，不计入静态占用（PROJECT.md §12）。

## 依赖版本清单

- 主程序与语音识别程序：见 [`rust/Cargo.lock`](../rust/Cargo.lock)（Tauri 2、whisper-rs 0.16.0 / whisper.cpp 1.8.3 等）
  与 [`rust/ui/package-lock.json`](../rust/ui/package-lock.json)；许可证见 [`THIRD_PARTY_NOTICES.md`](../THIRD_PARTY_NOTICES.md)。
- FFmpeg：精简静态构建（GPL），版本/SHA/来源见 [FFmpeg.md](FFmpeg.md)。

## 离线运行

- **模型不随包发布**（A）：在「环境」页点击下载 `small` 模型（约 264 MB），有进度显示，并按固定 SHA-256 + 文件大小校验、
  由 whisper.cpp 试加载一次；之后**可离线使用、不重复下载**。也可手动把 `ggml-*.bin` 放入 `models/whisper-cpp`。
- 翻译**关闭**时完全本地，不进行任何联网。
- 若未来改为随包发布模型（方案 B），需在**断网/隔离**环境执行真正的离线验证（启动→加载模型→识别本地
  中文 WAV→保存 SQLite/JSON/TXT/SRT→录制本地桌面与测试音→MP4→正常停止→无孤儿）。本环境**未执行**该断网验证 →
  标记**未验证**，步骤见 [Verification.md](Verification.md)。

## 输出目录

输出目录默认位于程序目录下的 `Meetings`（`Storage:OutputDirectory`，相对路径基于程序目录）。

> ⚠ **风险**：若把应用装在**普通用户不可写**的目录（如 `C:\Program Files\...`），默认输出将无法写入。

缓解：
- **便携版请放在用户可写目录运行**（如 `%USERPROFILE%\Desktop\KikuCaption\` 或文档目录），此时默认输出可写。
- 或在设置中把 `Storage:OutputDirectory` 指向绝对的用户可写路径（如 `%USERPROFILE%\Documents\KikuCaption\Meetings`）。
- **预检**会检查输出目录可写性：不可写时报**阻断**并提示改用用户可写目录，绝不静默失败。

## 安装 / 运行 / 卸载

见 [UserGuide.md](UserGuide.md)。卸载默认**不删除** `Meetings/`、SQLite 数据库、DPAPI 密钥与用户设置；如需删除，
文档列出精确路径由用户主动操作。
