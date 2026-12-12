# 第三方依赖与许可证（Third-Party Notices）

KikuCaption 使用以下第三方组件。各组件版权归其作者所有，按其各自许可证提供。本文件为发布随附声明
（Milestone 7 §11）。⚠ **重要许可证提示见文末「FFmpeg 与分发义务」。**

## C# 版 .NET / NuGet 依赖

| 组件 | 版本 | 许可证 |
|---|---|---|
| .NET 10 运行时（自包含发布） | 10.0.x | MIT（.NET Runtime / Libraries） |
| CommunityToolkit.Mvvm | 8.4.0 | MIT |
| NAudio | 2.2.1 | MIT |
| Microsoft.Data.Sqlite | 10.0.10 | MIT |
| SQLitePCLRaw.lib.e_sqlite3 | 3.50.3 | Apache-2.0（SQLite 本体属公有领域 Public Domain） |
| Microsoft.Extensions.*（Hosting/DI/Config/Options/Logging/Http） | 10.0.0 | MIT |
| Serilog / Serilog.Sinks.File / Console / Extensions.Hosting | 4.2.0 / 6.0.0 / 6.0.0 / 9.0.0 | Apache-2.0 |
| System.Security.Cryptography.ProtectedData | 10.0.0 | MIT |
| xUnit / xunit.runner.visualstudio / Microsoft.NET.Test.Sdk | 2.9.2 / 2.8.2 / 17.12.0 | Apache-2.0 / MIT（仅测试，不随用户包发布） |

## Rust 版主程序（`KikuCaption.exe`，Tauri 2）

| 组件 | 版本 | 许可证 |
|---|---|---|
| Tauri / tao / wry | 2.13.0 / 0.38.0 / 0.58.2 | MIT OR Apache-2.0 |
| webview2-com、windows | 0.39.1 / 0.62.2 | MIT OR Apache-2.0 |
| `WebView2Loader.dll`（Microsoft Edge WebView2 SDK，随包发布） | 随 webview2-com-sys | BSD-3-Clause（Microsoft WebView2 SDK 许可） |
| tokio / tokio-util | 1.54.1 / 0.7.20 | MIT |
| reqwest（native-tls，Windows SChannel） | 0.12.28 | MIT OR Apache-2.0 |
| rusqlite（bundled SQLite） | 0.37.0 | MIT（SQLite 本体属公有领域） |
| wasapi / hound | 0.28.0 / 3.5.1 | MIT / Apache-2.0 |
| serde / serde_json / chrono / uuid / tracing / sha2 | 见 Cargo.lock | MIT OR Apache-2.0 |
| Svelte（前端，编译后嵌入 exe） | 5.60.2 | MIT |
| @tauri-apps/api | 2.13.0 | MIT OR Apache-2.0 |

完整依赖见 [`rust/Cargo.lock`](rust/Cargo.lock) 与 [`rust/ui/package-lock.json`](rust/ui/package-lock.json)。

## 语音识别程序（`tools/kiku-worker`，Rust + whisper.cpp，随包发布）

| 组件 | 版本 | 许可证 |
|---|---|---|
| whisper.cpp / ggml（静态链接进 `kiku-worker.exe`） | 1.8.3（随 whisper-rs-sys 0.15.0） | MIT |
| whisper-rs / whisper-rs-sys | 0.16.0 / 0.15.0 | Unlicense |
| serde / serde_json | 1.0.230 / 1.0.157 | MIT OR Apache-2.0 |
| base64 | 0.22.1 | MIT OR Apache-2.0 |
| thiserror | 2.0.21 | MIT OR Apache-2.0 |
| `libstdc++-6.dll`、`libgcc_s_seh-1.dll`（MSYS2 UCRT64 GCC 运行库） | 随构建环境 | GPL v3 + **GCC Runtime Library Exception**（允许随任意许可证的程序分发） |
| `libwinpthread-1.dll`（mingw-w64 winpthreads） | 随构建环境 | MIT / BSD-3-Clause |

完整依赖与版本见 [`rust/Cargo.lock`](rust/Cargo.lock)；构建方式见 `scripts/build-kiku-worker.sh`。

## 录屏用 FFmpeg（独立可执行文件）

| 组件 | 来源 | 许可证 |
|---|---|---|
| FFmpeg / ffprobe 8.1.4（精简静态构建，`scripts/build-ffmpeg-min.sh`） | https://ffmpeg.org/releases/ | **GPL**（静态链接 libx264） |
| libvpl（Intel Quick Sync 调度器，静态链接进 FFmpeg） | https://github.com/intel/libvpl | MIT |
| libx264（经 FFmpeg 调用） | — | **GPL v2+** |

版本、SHA 与来源见 [`docs/FFmpeg.md`](docs/FFmpeg.md)。二进制不提交 Git；由发布脚本从 `tools/ffmpeg` 打包或由用户配置路径。

## Whisper 模型

| 组件 | 许可证 |
|---|---|
| Whisper `small` / `medium` GGML 权重（`ggml-*-q8_0.bin`，源自 OpenAI Whisper，来自 huggingface.co/ggerganov/whisper.cpp） | MIT（OpenAI Whisper 模型权重与代码） |

模型不随包发布，用户在「环境」页按需下载；下载后按固定的 SHA-256 与文件大小校验（见 [`docs/UserGuide.md`](docs/UserGuide.md)）。

## FFmpeg 与分发义务（务必阅读）

- 本项目随附/使用的 **FFmpeg 为 GPL v3 构建**（含 libx264）。**个人本机使用**通常不产生对外分发义务。
- **对外分发**（把包含该 FFmpeg 构建的发布包给他人）时，你必须履行 **GPL v3** 义务：随附相应源码或书面提供源码的
  offer、保留版权与许可证声明、以相同许可证条款分发相应部分。
- **不得**声称 KikuCaption「整体」以与 GPL 冲突的许可证发布：一旦捆绑 GPL 的 FFmpeg 并对外分发，该组合分发受
  GPL 约束。若需避免 GPL，请改用 LGPL 构建的 FFmpeg 或不捆绑 FFmpeg（由用户自备）。
- 如仅分发应用本体（Rust 或 .NET）、而 FFmpeg 由用户自行获取，则应用部分按其 MIT/Apache 许可证分发，FFmpeg 的义务由
  用户获取时承担。

各许可证全文与获取方式见 [`licenses/`](licenses/README.md)。
