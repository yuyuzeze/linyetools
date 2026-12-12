# 交付与发布

## Rust 版发布（当前）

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
- 运行时依赖 Windows 11 自带的 WebView2 Runtime；不需要 .NET 或 Python。
- 未打包 `speech.exe`（speech.cpp 引擎）；默认引擎为 Whisper（kiku-worker）。

以下为 C# 版（Milestone 7）的交付记录，保留作对照。

---

## C# 版交付（Milestone 7）

### 发布方案：A vs B

| 方案 | 说明 | 取舍 |
|---|---|---|
| **A（本项目采用）** | 自包含 .NET 应用 + 内置 Rust 语音识别程序（`tools/kiku-worker`，约 6 MB），模型在「环境」页按需下载 | 包体小、开箱即用，无需安装 Python |
| B | 同时随包发布 Whisper 模型 | 完全离线开箱即用；包体增加 264 MB（small）/ 823 MB（medium） |

**采用 A 的理由**：语音识别程序只有约 6 MB，可直接随包发布；模型较大且只有启用字幕的用户才需要，因此按需下载。
（早期版本需要用户安装 Python 并运行 `setup-python.ps1` 创建 303 MB 的 venv，已由 Rust 版取代。）

### 静态硬盘占用（实测，approach A）

| 组成 | 实测 | PROJECT.md §14.1 预算 |
|---|---:|---:|
| .NET 自包含应用（win-x64，Release，无 pdb） | **≈ 177 MB** | ≤ 0.5 GB |
| 语音识别程序 `tools/kiku-worker`（exe + 3 个 MinGW 运行库 DLL） | **5.5 MB** | — |
| Whisper `small` 模型 `ggml-small-q8_0.bin`（按需下载） | **252 MB** | ≤ 1.5 GB |
| FFmpeg + ffprobe（精简静态构建，GPL） | **19.2 MB** | ≤ 0.3 GB |
| **合计（含 small 模型）** | **≈ 455 MB** | **< 10 GB ✓** |

会议 MP4/字幕/日志属**用户数据**，不计入静态占用（PROJECT.md §12）。

### 发布包（可复现）

- 脚本：[`scripts/publish.ps1`](../scripts/publish.ps1)（自包含 win-x64 + 排除规则 + zip + SHA-256）。
- 便携目录：`KikuCaption-0.1.0-win-x64/`（**177 MB**）。
- 压缩包：`KikuCaption-0.1.0-win-x64.zip`（**72.3 MB**）。
- **SHA-256**：`0982B3874D8F24C9B32CBD80B20F593A96BDE380ACE5EBBB3045486C0D4A1FC5`（随包附 `.sha256`）。

### 发布包**排除**（实测确认不含）

`*.pdb`、`secrets/`、`settings.json`、`Meetings/`、`logs/`、`models/`、`*.key`、`*.corrupt-*.bak`。发布包机扫无明文密钥、无 `ApiKey`、无用户数据（见 [Verification.md](Verification.md)）。

### 发布包**包含/可定位**

自包含 .NET 应用与必需程序集、`appsettings.json` 默认配置、`tools/ffmpeg`（若本机存在则打包，否则文档指引配置
`Recording:FFmpegPath`）、`tools/kiku-worker`（语音识别程序）、模型**按需下载**说明、
`README.md` + `docs/` + `THIRD_PARTY_NOTICES.md` + `licenses/`、版本信息。

### 依赖版本清单

- .NET/NuGet：见 [`Directory.Packages.props`](../Directory.Packages.props) 与 [`THIRD_PARTY_NOTICES.md`](../THIRD_PARTY_NOTICES.md)。
- 语音识别程序（Rust）：见 [`rust/Cargo.lock`](../rust/Cargo.lock)（whisper-rs 0.16.0 / whisper.cpp 1.8.3 等）。
- FFmpeg：精简静态构建（GPL），版本/SHA/来源见 [`docs/FFmpeg.md`](FFmpeg.md)。

### 离线运行

- **模型不随包发布**（A）：在「环境」页点击下载 `small` 模型（约 264 MB），有进度显示，并按固定 SHA-256 + 文件大小校验、
  由 whisper.cpp 试加载一次；之后**可离线使用、不重复下载**。也可手动把 `ggml-*.bin` 放入 `models/whisper-cpp`。
- 翻译**关闭**时完全本地，不进行任何联网。
- 若未来改为随包发布模型（方案 B），需在**断网/隔离**环境执行真正的离线验证（启动→加载模型→识别本地
  中文 WAV→保存 SQLite/JSON/TXT/SRT→录制本地桌面与测试音→MP4→正常停止→无孤儿）。本环境**未执行**该断网验证 →
  标记**未验证**，步骤见 [Verification.md](Verification.md)。

### 输出目录（保留运行目录默认 + 风险警告）

经用户确认，**保留**「输出目录默认位于应用运行目录」的既定行为（`Storage:OutputDirectory` 相对 `Meetings`）。

> ⚠ **风险**：若把应用装在**普通用户不可写**的目录（如 `C:\Program Files\...`），默认输出将无法写入。

缓解：
- **便携版请放在用户可写目录运行**（如 `%USERPROFILE%\Desktop\KikuCaption\` 或文档目录），此时默认输出可写。
- 或在设置中把 `Storage:OutputDirectory` 指向绝对的用户可写路径（如 `%USERPROFILE%\Documents\KikuCaption\Meetings`）。
- **预检**会检查输出目录可写性：不可写时报**阻断**并提示改用用户可写目录，绝不静默失败。

### 安装 / 运行 / 卸载

见 [UserGuide.md](UserGuide.md)。卸载默认**不删除** `Meetings/`、SQLite 数据库、DPAPI 密钥与用户设置；如需删除，
文档列出精确路径由用户主动操作。
