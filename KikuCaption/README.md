# KikuCaption

KikuCaption 是一款面向 Windows 11 的本地会议录制与实时字幕工具，主要用于 Microsoft Teams、线上培训、技术说明会和本地媒体回放。

它可以同时录制屏幕、系统声音和麦克风。实时字幕有两种模式：本机 Parakeet CTC（sherpa-onnx，默认，面向日语），或把语音片段发给公司提供的多模态 LLM API。翻译和会议要点仍走 OpenAI 兼容 API。

> 程序使用 Rust（Tauri 2 + Svelte）实现，源码位于 `rust/`，主程序约 11 MB、发布包 zip 约 14 MB。
> 旧版本留下的设置、API Key、词典、会议数据库与会议文件可直接沿用。开发说明见 [`docs/Rust.md`](docs/Rust.md)。

## 主要功能

- 录制整个屏幕或指定窗口，保存为 MP4。
- 同时采集系统声音和麦克风；自己的发言也可进入录音与实时字幕。
- 本地模式用 Parakeet CTC 在本机做日语实时识别，音频不会离开这台电脑。API 模式先在本机切分语音，再把每一段发给已配置的多模态模型。
- 显示渐进式字幕、置顶字幕浮窗和从第一条到最后一条的完整会议时间线。
- 将最终字幕实时保存到 SQLite，并导出 JSON、TXT 和 SRT；程序异常退出后可恢复。
- 可选调用公司 OpenAI 兼容 API，将最终字幕翻译为中文、日文或英文。
- 支持专业术语词典，为不同识别语言保存和切换 Initial Prompt 与 Hotwords。
- 可为每条字幕标上说话人（S1、S2…）。声纹只在内存里计算，不保存、不上传。
- 会议结束后用与实时字幕相同的引擎生成校正版字幕。
- 可根据最终原文字幕生成会议要点 Markdown。本地模式不发送录音或视频；API 模式只发送切好的语音片段。
- 内置会议回放，点击字幕可跳转到对应时间，并可调整字幕时间偏移。
- 支持字幕搜索、历史会议浏览及删除整个会议记录。
- 最小化到系统托盘，可从托盘开始/停止会议、显示浮窗或打开设置。
- 界面支持简体中文、English 和日本語。

## 运行环境

- Windows 11 x64
- 建议 16 GB 内存
- 使用系统自带的 Microsoft Edge WebView2 Runtime（Windows 11 已内置），无需另装运行时
- 不需要安装 Python。sherpa-onnx 运行库在 `tools\sherpa-onnx`（`sherpa-onnx-c-api.dll` 与 `onnxruntime.dll`，约 22 MB）
- 无独立显卡也可以运行；识别使用 CPU
- 本地模型：Parakeet CTC 0.6B 日语 int8（约 625 MB），在「环境」页下载
- API 模式另需 Silero VAD（约 0.6 MB）。说话人标签另需 3D-Speaker CAM++（约 27 MB）。这两项也可在「环境」页下载

本地模型在开始识别时加载，加载后会多占用内存；退出会议后释放。没有单独的后台预热开关。

## 安装发布版

1. 将 `KikuCaption-<版本>-full-rust-x86_64-pc-windows-gnu.zip` 解压到桌面、文档等当前用户可写目录
   （`KikuCaption.exe` 旁必须有 `WebView2Loader.dll`）。
2. 启动 `KikuCaption.exe`，等待自动环境检查完成。
3. 打开“环境”页，下载 Parakeet CTC（本地字幕必需）。若使用 API 模式，再下载 Silero VAD；若要说话人标签，再下载声纹模型。下载后会校验 SHA-256。

FFmpeg 随正式发布包放在 `tools\ffmpeg`；若使用自行构建的包，则需要在设置中指定 FFmpeg。

## 模型目录

默认模型目录为：

```text
models\sherpa\
├─ parakeet-tdt_ctc-0.6b-ja-int8\model.int8.onnx
├─ parakeet-tdt_ctc-0.6b-ja-int8\tokens.txt
├─ silero_vad.onnx
└─ speaker\3dspeaker_speech_campplus_sv_zh-cn_16k-common.onnx
```

本地模式需要 Parakeet 的 `model.int8.onnx` 与 `tokens.txt`。API 模式需要 `silero_vad.onnx`。说话人标签需要 CAM++ 模型；缺少时字幕仍可用，只是没有 S1、S2。

无法访问下载源时，可在 `appsettings.json` 的 `ModelDownload:BaseUrl` 指向内部镜像（文件仍需通过固定的 SHA-256 校验），或按「环境」页给出的文件名手动放入上述目录。运行库不在这个目录，而在 `tools\sherpa-onnx`。

## 第一次使用

1. 打开右上角的环境状态，确认以下关键项目正常：
   - sherpa-onnx 运行库
   - 当前字幕模式需要的模型（本地模式要 Parakeet；API 模式要 Silero VAD 和语音识别 API）
   - 音频输出设备
   - FFmpeg / FFprobe
   - 输出目录和可用磁盘空间
2. 在“设置 → 常用”选择界面语言、默认识别语言、字幕模式和会议输出目录。需要说话人标签时保持“显示说话人”打开。
3. 在“设置 → 字幕”调整浮窗字号、字体、透明度和行数。
4. 如需提高专业术语命中率，在“词典”复制内置词典，加入业务术语并设为当前词典。
5. 如需翻译或会议要点，在“设置 → 翻译”填写公司 API 的 Endpoint、Model、认证方式并安全保存 API Key，然后测试连接。
6. 如使用 API 字幕模式，在“设置 → 语音识别”另行填写 ASR 的 Endpoint、Model 与密钥（与翻译不是同一套），然后测试连接。

## 录制会议

1. 在首页选择识别语言。
2. 按需启用翻译。来源语言跟随识别语言，目标语言在设置中指定。
3. 点击“开始会议”。
4. 选择录制整个屏幕或指定窗口，并选择是否采集系统声音和麦克风。
5. 开始后，右侧显示完整会议字幕；字幕浮窗可以独立显示、置顶或鼠标穿透。
6. 点击“停止”安全结束录屏、完成字幕写入并导出文件。

会议运行时可最小化到任务栏通知区域，识别、录制、翻译和字幕保存不会停止。

## 历史、搜索与回放

- 首页左侧显示历史会议，选择后可加载其完整字幕。
- 点击“回放”在回放窗口中打开 MP4；点击字幕可跳到对应时间，可调整播放速度。
- 使用“搜索”查找原文或译文，并跳转到相应字幕和回放位置。
- 若字幕与视频存在固定偏移，可在回放窗口调整字幕时间偏移。
- 删除会议前会显示确认框；确认后会删除数据库记录以及该会议的整个输出文件夹，此操作不可撤销。

## 校正版字幕

实时字幕优先保证及时显示。对于语速较快或连续讲话的会议，可在停止后用同一套引擎对完整录音重新识别，生成校正版字幕。

- 可在设置中选择是否停止后自动校正；也可在首页对已结束的会议手动生成。
- 校正进行时首页显示“校正中… ✕”，点击可取消；开始新会议或退出程序时也会取消正在进行的校正。
- 本地模式的校正在本机运行。API 模式会把切好的语音片段发给已配置的 ASR API。
- 校正失败不会删除实时字幕或录屏。
- 使用前请确认当前模式需要的模型（以及 API 模式的密钥）已经就绪。

## 翻译与会议要点

翻译功能只发送最终确认的原文字幕，不发送音频、视频或 partial 字幕。取消首页的翻译勾选后，后续字幕将停止创建新的翻译任务。

会议停止后或打开历史会议时，可以生成会议要点：

- 单人讲解：整理内容概要、主要主题、关键知识点、流程、结论和注意事项。
- 多人讨论：整理会议概述、讨论主题、主要观点、决定事项、待办事项、未解决问题和风险。
- 若字幕带有 S1、S2 这类标签，要点可以用来区分发言；标签来自本机声纹聚类，不是真实姓名，也不会推断主持人等角色。
- 输入仅使用最终原文字幕，不包含翻译文本、录音或视频。
- 结果以 `meeting-summary.md` 保存到对应会议目录。

API Key 使用 Windows DPAPI 按当前用户加密保存，不写入 `appsettings.json`、SQLite、会议文件或日志。

## 会议输出

每场会议使用独立目录，通常包含：

```text
Meetings\<日期时间_会话ID>\
├─ meeting.mp4
├─ transcript.json
├─ transcript.txt
├─ transcript.srt
├─ translation.srt
├─ corrected-transcript.json / .txt / .srt   # 启用校正且成功时
├─ meeting-summary.md                         # 生成会议要点后
└─ session.json
```

数据库默认位于输出根目录的 `kikucaption.db`。会议文件属于用户数据，不会因为卸载应用而自动删除。

## 常见问题

### 程序无法启动

确认 `KikuCaption.exe` 与 `WebView2Loader.dll` 在同一目录。若上次异常退出后无法再次启动，在任务管理器中结束残留的
`msedgewebview2.exe`（命令行含 `com.linye.kikucaption`）后重试；极少数精简系统需要安装 Microsoft Edge WebView2 Runtime。

### 环境检查提示 sherpa-onnx 运行库缺失

`tools\sherpa-onnx` 里需要 `sherpa-onnx-c-api.dll` 和 `onnxruntime.dll`。请重新解压完整的发布包，或在源码目录运行 `scripts/fetch-sherpa-onnx.sh`。

### 首次开始识别较慢

本地模式要先加载 Parakeet 模型（大约数秒）。加载完成后，实时识别远快于播放速度。

### 校正版字幕生成失败

确认“环境”页中当前模式需要的模型显示为已安装。本地模式不会为了校正联网。API 模式需要语音识别 API 可用。

### 翻译或会议要点失败

先在翻译设置中执行“测试连接”。检查 Endpoint、Model/Deployment、API Version、认证模式和 API Key。HTTP 200 但仍失败通常代表公司 API 返回内容不符合预期 JSON 格式。

### 录屏不可用但字幕正常

检查 FFmpeg、FFprobe 和录制目标。录屏模块故障会与字幕隔离，原文字幕仍会继续保存。

## 隐私说明

- 本地字幕模式和专业术语词典均在本机运行；只有点击“下载”时才会联网下载模型。声纹只在内存中计算。
- API 字幕模式会把切好的语音片段发给语音识别 API。翻译和会议要点只发送最终文字，不发送录音。
- 普通日志不记录完整字幕、翻译正文、原始 PCM 或 API Key。
- 请遵守所在公司的会议录制、转录和数据处理政策。

## 从源码构建

需要 Windows 11、Node.js 和 MSYS2 UCRT64（`mingw-w64-ucrt-x86_64-rust`、`gcc`、`cmake`、`ninja`、`clang`）。Cargo 通过
`scripts/cargo-ucrt.sh` 调用，可在 Git Bash 或 PowerShell 中运行：

```bash
cd rust/ui && npm install && npm run build && cd ../..
scripts/fetch-sherpa-onnx.sh                            # tools/sherpa-onnx（不参与编译）
scripts/cargo-ucrt.sh build --release -p kiku-app       # KikuCaption.exe
scripts/cargo-ucrt.sh build --release -p kiku-cli       # kiku-cli.exe
scripts/cargo-ucrt.sh test --workspace
```

精简版 FFmpeg 在 MSYS2 UCRT64 终端中单独构建：

```bash
./scripts/build-ffmpeg-min.sh    # 输出到 tools/ffmpeg
```

生成发布包：

```powershell
.\scripts\publish-rust.ps1          # 发布目录、zip 与 SHA-256
```

发布目录和 ZIP 会包含 `tools\sherpa-onnx` 与 `tools\ffmpeg`，但不会包含模型、会议数据、日志或密钥。
测试方法、目录结构与 `kiku-cli` 用法见 [`docs/Rust.md`](docs/Rust.md)。

## 文档

- [`docs/UserGuide.md`](docs/UserGuide.md)：详细用户操作说明
- [`docs/Rust.md`](docs/Rust.md)：程序结构（Tauri 2 + Svelte）、构建、测试与发布
- [`docs/Delivery.md`](docs/Delivery.md)：发布与交付说明
- [`docs/Storage.md`](docs/Storage.md)、[`docs/Recording.md`](docs/Recording.md)、[`docs/Translation.md`](docs/Translation.md)、[`docs/Recovery.md`](docs/Recovery.md)、[`docs/FFmpeg.md`](docs/FFmpeg.md)、[`docs/Security.md`](docs/Security.md)：各模块说明
- [`docs/Verification.md`](docs/Verification.md)：测试和人工验证记录
- [`PROJECT.md`](PROJECT.md)：项目启动阶段的原始需求和里程碑基线，并非当前成品功能清单

## 许可证与第三方组件

第三方依赖及分发义务见 [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md)。随包 FFmpeg 为 GPL 构建；对外分发时请遵守相应许可证要求。

KikuCaption — Designed & built by Yu. Contributor: Claude.
