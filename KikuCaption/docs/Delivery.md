# 交付与发布

## 发布包

- 脚本：[`scripts/publish-rust.ps1`](../scripts/publish-rust.ps1)（`-Edition Full|RecordingOnly`）。依次构建前端、`kiku-app`
  （`x86_64-pc-windows-gnu`），组装目录、zip 与 SHA-256。详见 [Rust.md](Rust.md)。
- 2026-12-12 实测（Full）：

| 组成 | 实测 |
|---|---:|
| `KikuCaption.exe`（Tauri 2，前端已嵌入） | 10.86 MB |
| `WebView2Loader.dll`（必需，与 exe 同目录） | 0.15 MB |
| `tools/sherpa-onnx`（`sherpa-onnx-c-api.dll` 5.0 MB + `onnxruntime.dll` 17.0 MB，2026-12-14 实测） | 22.0 MB |
| `tools/ffmpeg`（仅 ffmpeg.exe，GPL；2026-12-12 实测含已不再随包的校验工具时为 19.20 MB） | 约 9.70 MB |
| **发布目录合计** | 2026-12-12 的 35.6 MB 是换成 sherpa-onnx 运行库之前的数字。加上表中 22.0 MB 运行库后的合计，待重新打包填写 |
| **zip** | 2026-12-12 为 14.08 MB（同样是更换运行库之前）。待重新打包填写 |

- 包含：`KikuCaption.exe`、`WebView2Loader.dll`、`edition.txt`、`tools/`、`README.md`、`docs/UserGuide.md`、`docs/Delivery.md`、
  `THIRD_PARTY_NOTICES.md`、`licenses/`。
- 不含：模型、`appsettings.json`（缺省使用内置默认值；需要时由管理员放到 exe 旁。样例只保留程序会读的 `Speech` / `Translation` / `Storage` / `ModelDownload`。旧文件里的 `Recording`、`Subtitle`、`RemoteResources`、`Updates` 以及已删的识别、翻译键会被忽略，文件仍能加载）、`settings.json`、`secrets/`、`Meetings/`、`logs/`、`*.pdb`。
- 运行时依赖 Windows 11 自带的 WebView2 Runtime，无需另装运行时。
- 识别运行库是 `tools/sherpa-onnx`（sherpa-onnx 2.0.4，进程内加载）。模型不随包发布。

## 发布方案：模型按需下载

| 方案 | 说明 | 取舍 |
|---|---|---|
| **A（采用）** | 随包发布 sherpa-onnx 运行库（`tools/sherpa-onnx`，约 22 MB），模型在「环境」页按需下载 | 包体小；下载模型后可离线做本地字幕 |
| B | 同时随包发布 Parakeet / VAD / 说话人模型 | 完全离线开箱即用；包体增加约 653 MB |

**采用 A 的理由**：模型较大且只有启用字幕的用户才需要，因此按需下载。

## 静态硬盘占用（含本地模型）

| 组成 | 实测 | PROJECT.md §14.1 预算 |
|---|---:|---:|
| 主程序（`KikuCaption.exe` + `WebView2Loader.dll`） | 11.0 MB（2026-12-12） | ≤ 0.5 GB |
| sherpa-onnx 运行库 `tools/sherpa-onnx` | 22.0 MB（2026-12-14） | ≤ 0.1 GB |
| FFmpeg（精简静态构建，GPL） | 约 9.7 MB | ≤ 0.3 GB |
| Parakeet CTC int8（`model.int8.onnx` + `tokens.txt`，按需下载） | 625 MB | ≤ 1.5 GB |
| Silero VAD `silero_vad.onnx`（按需下载） | 0.6 MB | 同上 |
| 说话人模型 CAM++（按需下载） | 27.0 MB | 同上 |
| **合计（主程序按上次发布估算 + 上述三项）** | **约 705 MB** | **< 10 GB ✓** |

会议 MP4/字幕/日志属**用户数据**，不计入静态占用（PROJECT.md §12）。

## 依赖版本清单

- 主程序与 `kiku-cli`：见 [`rust/Cargo.lock`](../rust/Cargo.lock)（Tauri 2 等）与 [`rust/ui/package-lock.json`](../rust/ui/package-lock.json)。
  sherpa-onnx 2.0.4 与 ONNX Runtime 以 DLL 随包发布，不进 Cargo 依赖。许可证见 [`THIRD_PARTY_NOTICES.md`](../THIRD_PARTY_NOTICES.md)。
- FFmpeg：精简静态构建（GPL），版本/SHA/来源见 [FFmpeg.md](FFmpeg.md)。

## 离线运行

- **模型不随包发布**（A）：在「环境」页下载 Parakeet（约 625 MB）、需要时再下载 Silero VAD 与说话人模型。有进度显示，并按固定 SHA-256 + 文件大小校验；之后**可离线使用、不重复下载**。也可按目录结构手动放入 `models/sherpa`。
- 本地字幕模式且翻译**关闭**时完全本地，不进行任何联网。API 字幕模式会把语音片段发给已配置的接口。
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
