# KikuCaption 项目需求与实施规范

> 文档状态：已确认的项目基线  
> 目标平台：Windows 11  
> 主技术栈：Rust（Tauri 2）、Svelte 5、sherpa-onnx、FFmpeg  
> 目标硬件：Intel Core i5-1335 系列、16 GB RAM、无独立显卡  
> 核心约束：应用及其运行依赖的总硬盘占用目标小于 10 GB

## 1. 项目概述

KikuCaption 是一个主要面向 Microsoft Teams 会议的个人 Windows 桌面工具。名称中的“Kiku”取自日语“聞く（听）”，表达听取会议内容并生成字幕的核心用途。它在本机录制屏幕和系统声音。实时字幕默认使用本机 Parakeet CTC（sherpa-onnx）做日语识别，以渐进方式显示并持续保存；也可以改为把语音片段发给多模态 LLM API。

当识别语言为日语时，程序只把已经确认的 final 字幕文本发送给公司内部提供的 Azure OpenAI 兼容 API，翻译成中文。原始会议音频不因翻译功能上传到该 API。

## 2. 项目目标

### 2.1 核心功能

1. 在 Windows 11 上录制整个屏幕或指定窗口，主要目标是 Teams 会议画面。
2. 捕获 Windows 系统输出声音，主要目标是用户实际听到的 Teams 会议声音。
3. 将录制结果保存为带声音的 MP4 文件，并保持可接受的音画同步。
4. 在无独立显卡的设备上，以 CPU 运行 Parakeet CTC 0.6B int8（日语）。API 模式不在本机跑识别模型。
5. 支持用户在会前明确选择日语 `ja` 或中文 `zh`；Auto 仅作为后续实验选项。
6. 以 partial 和 final 两种状态显示渐进式实时字幕。
7. 实时、增量地保存字幕，避免程序异常退出时丢失整场会议内容。
8. 保存结构化 JSON、纯文本 TXT、原文 SRT，以及存在翻译时的中文 SRT。
9. 当日语字幕成为 final 后，将文本异步发送给公司内部 Azure OpenAI 兼容 API，并显示、保存中文翻译。
10. 提供主控制窗口和可置顶的字幕浮窗。
11. 模块化设计，使录屏、音频、识别、字幕稳定化、翻译和存储可独立替换或测试。

### 2.2 资源目标

- 安装包、运行依赖、FFmpeg、sherpa-onnx 运行库与模型、程序文件等静态内容合计目标：小于 10 GB。
- “小于 10 GB”指应用及依赖的硬盘占用，不包括用户长期积累的会议 MP4、字幕、日志和导出文件。
- 首选运行内存目标：小于 5 GB；硬限制：小于 10 GB。
- 实时字幕端到端目标延迟：通常 1～3 秒。
- 识别 Real-Time Factor（RTF）目标：小于 1.0。
- 会议录制默认 15 FPS，避免为会议场景消耗不必要的 CPU 和磁盘。

## 3. 非目标（V1 不做）

- 把说话人识别成真实姓名或角色。中性标签（S1、S2…）由本机声纹聚类产生，可以关闭。
- 同一语句内复杂的中日自动切换识别。
- 云端账户、登录、多用户、权限系统或后台服务。
- Teams 插件或 Teams Tenant 集成。
- 云端同步、知识库、全文搜索和字幕时间轴跳转。
- 自动会议总结、待办事项提取、决定事项提取。
- 移动端或 macOS/Linux 客户端。
- 60 FPS、高码率或游戏级录屏。
- 将 partial 字幕发送到翻译 API。
- 为了规避公司政策而隐藏录音、录屏或转录行为。

## 4. 关键设计原则

1. **本地优先：** 音频采集、录制和语音识别均在本机完成。
2. **最少外发：** 只有日语 final 字幕文本可发送给公司内部翻译 API；音频和 partial 字幕不发送。
3. **管线解耦：** 使用有界通道和明确接口连接各模块，UI 不直接承担音频处理或识别算法。
4. **故障隔离：** 翻译、录屏或识别的单点失败不得导致已识别原文丢失。
5. **实时落盘：** final 字幕产生后立即持久化，不等会议结束再一次性保存。
6. **可替换性：** 识别和翻译均通过接口抽象，未来可加入其他实现。
7. **需求受控：** 实现者可提出优化建议，但未经用户确认不得修改本文件中的既定需求。

## 5. 技术栈与类库

具体实现、目录结构与构建方法以 [`docs/Rust.md`](docs/Rust.md) 为准。

### 5.1 主程序

- Rust（Cargo workspace，目标 `x86_64-pc-windows-gnu`）
- Tauri 2：窗口、托盘、前后端命令与事件；界面使用系统自带的 WebView2
- Svelte 5 + TypeScript（Vite 构建，编译时嵌入 exe）：主窗口、字幕浮窗、回放窗口
- `tokio`：异步运行时与有界通道
- `serde` / `serde_json`：配置与 JSON 导出
- `tracing`：日志（按天滚动文件）
- `reqwest`：翻译与会议要点 HTTP 客户端

### 5.2 音频

- `wasapi`：系统输出回环捕获与麦克风捕获
- 自研混音器与重采样：统一转换为 16 kHz、单声道、PCM signed 16-bit little-endian
- `hound`：WAV 读写（音频测试工具、会后校正）

识别端统一音频格式：

```text
Sample rate: 16000 Hz
Channels: 1 (mono)
Sample format: signed PCM int16 little-endian
```

### 5.3 录屏与封装

- FFmpeg 可执行文件，由主程序作为子进程管理（精简静态构建，见 [`docs/FFmpeg.md`](docs/FFmpeg.md)）。
- 直接调用 FFmpeg 完成屏幕/窗口画面捕获与 H.264 编码，不在主程序内自行实现视频编码器。
- 默认优先尝试 Intel Quick Sync `h264_qsv`；能力检测失败时自动回退 `libx264`。
- 使用 FFmpeg 的 `gdigrab` 实现桌面或指定窗口录制。
- 会议音频（系统声音 + 可选麦克风）经混音后，同一份 PCM 同时用于识别和录制。
- 通过仅当前用户可访问的命名管道把 PCM 送入 FFmpeg，与视频实时复用为 MP4；实时字幕不受录屏影响。

### 5.4 语音识别

- 进程内 sherpa-onnx 2.0.4（`kiku-sherpa`，运行时加载 `tools/sherpa-onnx`），不是独立子进程
- 本地模式：Parakeet TDT-CTC 0.6B 日语 int8（`nemo_ctc`，greedy）。模型在会议开始时加载一次，会议期间常驻
- API 模式：本机 Silero VAD 切段，每段一次 OpenAI 兼容 Chat Completions（`input_audio`），按段顺序出字幕
- 说话人：本机 CAM++ 声纹，余弦相似度聚类为 S1、S2…；嵌入只在内存中，不落盘、不外发
- 设备：CPU。模型按需下载，固定 SHA-256 校验
- 会后校正与 WAV 识别走同一套引擎，不再使用单独的更大模型

### 5.5 数据存储

- `rusqlite`（内置 SQLite）
- JSON、TXT、SRT 文件导出使用 `serde_json` 与标准文件 IO
- SQLite 作为可靠的会话与字幕主索引，文件格式作为用户可读、可迁移的输出

### 5.6 密钥存储

- API Key 不得长期明文存储在 `appsettings.json` 或提交到版本控制。
- 使用 Windows DPAPI（当前用户范围）加密本地密钥。
- 日志、异常消息和 UI 不得回显完整密钥。

## 6. 总体数据流

```text
Windows / Teams 系统输出声音        麦克风（可选）
        │                              │
        ▼                              ▼
   WASAPI 回环捕获                WASAPI 捕获
        └──────────────┬───────────────┘
                       ▼
          混音器（16 kHz / mono / int16，按时钟出帧）
                       │
        ┌──────────────┴──────────────────────────────┐
        ▼                                             ▼
   识别管线（有界）                           PCM 命名管道
        │                                             │
        ▼                                             │
   字幕管线（本地 CTC 或分段 LLM API）              │
        │                                             │
        ▼                                             │
   partial / final（可带 S1、S2…）                     │
        │                                             │
        ▼                                             │
   稳定前缀 / Finalizer                                │
        │                                             │
        ├──► 主窗口时间线 / 字幕浮窗                     │
        ├──► SQLite + JSON/TXT/SRT 实时保存             │
        └──► final 翻译队列                             │
                  │                                   │
                  ▼                                   │
        公司 OpenAI 兼容 API                           │
                  │                                   │
                  ▼                                   │
        译文显示与保存                                  │
                                                      │
屏幕或指定窗口 ─► FFmpeg 视频捕获 ──────────────────────┴──► meeting.mp4
                                  H.264 编码与 A/V 复用
```

背压策略必须明确：音频通道使用有界容量，不允许无限增长。若识别速度短时跟不上，可合并相邻块或记录丢帧/延迟指标；不得悄悄耗尽内存。录音/录屏原始数据路径与识别路径应隔离，识别变慢不应主动破坏录制文件。

## 7. 工程结构

```text
KikuCaption/
├─ PROJECT.md / README.md / THIRD_PARTY_NOTICES.md
├─ rust/
│  ├─ Cargo.toml              # workspace
│  ├─ crates/
│  │  ├─ kiku-core            # 领域模型、会话状态机、时间格式（不依赖 UI、音频、FFmpeg、SQLite、HTTP）
│  │  ├─ kiku-config          # appsettings.json、settings.json、词典、DPAPI 密钥
│  │  ├─ kiku-audio           # WASAPI 捕获、混音、电平、WAV
│  │  ├─ kiku-recording       # FFmpeg 录屏与音画复用
│  │  ├─ kiku-speech          # 两种字幕模式、字幕稳定化、说话人聚类、文件转写、会后校正
│  │  ├─ kiku-sherpa          # sherpa-onnx：CTC、Silero VAD、说话人嵌入
│  │  ├─ kiku-ai              # 翻译队列、会议要点、分段转写
│  │  ├─ kiku-storage         # SQLite、导出、恢复、删除
│  │  ├─ kiku-components      # 环境检查、模型下载
│  │  ├─ kiku-cli             # 命令行：转写、测试 ASR API、翻译
│  │  └─ kiku-app             # Tauri 桌面程序（组合根）
│  └─ ui/                     # Svelte 前端
├─ scripts/                   # 构建、发布、fetch-sherpa-onnx.sh
├─ tools/                     # ffmpeg、sherpa-onnx（构建/下载产物，不入库）
├─ licenses/
└─ docs/
```

依赖方向：`kiku-core` 不依赖 UI、音频、FFmpeg、SQLite 或 HTTP 实现；其他功能 crate 依赖 `kiku-core`，`kiku-app` 负责组合。避免 crate 间循环依赖。

## 8. 核心数据模型与接口设计

涉及数据流、隐私或功能范围的变化必须先获得用户确认。

### 8.1 数据模型

- 音频块：16 kHz / mono / int16 PCM，附时间戳与时长。
- 字幕状态：`Partial`、`Final`、`Translated`、`TranslationFailed`（以文本形式存储）。
- 字幕段（`kiku-core` 的 `TranscriptSegment`）：ID、会话 ID、开始/结束时间、语言、原文、译文、状态、置信度、创建时间。
- 会议（`MeetingSession`）：ID、开始/结束时间、识别语言、输出目录、录屏路径、翻译设置。

### 8.2 音频与录屏

录屏选项至少包含捕获类型（屏幕/窗口）、目标标识、输出路径、帧率、编码器偏好和是否包含会议音频。开始前必须探测 FFmpeg、编码器和目标窗口是否可用。

### 8.3 语音识别

本地模式对当前一句做周期性整段重识别，稳定前缀与 final 判定在 `kiku-speech` 内完成，不经过外部进程。API 模式由 VAD 切段，每段一次请求，失败的段记为错误而不丢掉已经落盘的字幕。识别异常时保留已经写入 SQLite 的 final。诊断信息写入日志，不占用字幕输出。

### 8.4 存储与导出

存储接口提供创建会话、按 ID 幂等写入字幕段、完成会话；导出接口按会话把 SQLite 内容写成文件。

SQLite 至少包含 `MeetingSession`、`TranscriptSegment` 和 `TranslationJob`。final 字幕必须立即提交事务。文件采用安全的临时文件加原子替换（[`docs/Storage.md`](docs/Storage.md)）。

### 8.5 翻译

翻译接口：给定文本、来源语言、目标语言，返回译文；翻译队列接收 final 字幕段。

翻译必须在独立有界后台队列中执行，不阻塞识别、UI 或原文持久化。仅满足以下条件时入队：字幕状态为 final、语言等于会议来源语言、翻译功能已启用、文本非空且未翻译（[`docs/Translation.md`](docs/Translation.md)）。

翻译指令要求：不总结、不解释、不扩写；保留人名、产品名和技术术语；只输出翻译结果。

公司 API 可能不是微软官方 Azure OpenAI Endpoint，因此 Endpoint、认证头形式、API Key、模型名、API 版本应可配置并封装在适配层中，不得硬编码官方端点假设。

## 9. 渐进字幕设计

本地 CTC 对当前一句做周期性整段重识别，比较连续结果的稳定前缀，再决定 partial 与 final。CTC 足够快（4 线程时 RTF 约 0.05），不需要滑动窗口重叠。

- partial 刷新间隔由 `appsettings.json` 的 `PartialIntervalMs` 控制（默认 2000 ms）。
- 单句最长 `MaxSentenceSeconds`（默认 12 秒）。Parakeet CTC 导出在约 25 秒以上会变差，不要把更长的缓冲整段送入模型。
- UI 中 final 使用正常亮色，partial 使用较淡颜色。
- partial 只存在内存/UI 中，不写入 SQLite。

一句在静音、稳定前缀重复、达到最大句长或用户停止时结束。算法在 `kiku-speech`，不写入界面代码。

API 模式不产生逐字 partial：VAD 检测到有人在说话时给出占位提示，该段请求返回后按时间顺序写入 final。

## 10. UI 范围

### 10.1 主窗口

- 开始/停止会话
- 选择整个屏幕或目标窗口
- 选择识别语言：日本語 / 中文；Auto 标记为实验功能且 V1 可不实现
- 开关日译中翻译
- 选择输出目录
- 展示录制时长、录屏/音频/识别/翻译状态
- 展示明确但不泄密的错误提示

### 10.2 字幕浮窗

- Always On Top
- 可拖动
- 可调字体大小和不透明度
- 可切换鼠标穿透
- 显示最近 2～5 行
- 原文与中文翻译双行显示
- partial 与 final 视觉区分
- 翻译延迟或失败不得遮盖原始字幕

## 11. 配置

示例 `appsettings.json`：

```json
{
  "Speech": {
    "Language": "ja",
    "PartialIntervalMs": 2000,
    "SilenceFinalMs": 700,
    "StableRepeatCount": 2,
    "MaxSentenceSeconds": 12,
    "MaxWaitSeconds": 20,
    "ModelDirectory": "",
    "VadThreshold": 0.5,
    "VadMinSilenceMs": 500,
    "VadMinSpeechMs": 250,
    "VadMaxSpeechSeconds": 15,
    "SpeakerThreshold": 0.6,
    "MaxSpeakers": 8,
    "NumThreads": 4
  },
  "Translation": {
    "Enabled": false,
    "Endpoint": "",
    "Model": "",
    "ApiVersion": "",
    "AuthenticationMode": "ApiKey",
    "TimeoutSeconds": 30,
    "MaxRetries": 3,
    "MaxQueueLength": 100
  },
  "Recording": {
    "FrameRate": 15,
    "PreferredEncoder": "h264_qsv",
    "FallbackEncoder": "libx264",
    "AudioSampleRate": 48000
  },
  "Subtitle": {
    "FontSize": 26,
    "Opacity": 0.85,
    "MaxLines": 4,
    "ClickThrough": false
  },
  "Storage": {
    "OutputDirectory": "Meetings",
    "MinimumFreeSpaceGb": 2,
    "LogRetentionDays": 14
  }
}
```

配置启动时必须验证。敏感值只在安全存储中保存，示例配置和版本库中只能出现空值或占位符。环境变量可用于开发环境，但不得打印其值。

## 12. 会话输出

```text
Meetings/
└─ 2026-08-08_130000_<session-id>/
   ├─ meeting.mp4
   ├─ transcript.json
   ├─ transcript.txt
   ├─ transcript.srt
   ├─ translation.srt
   └─ session.json
```

`transcript.json` 中每个 segment 至少包含：`id`、`sessionId`、`start`、`end`、`language`、`text`、`translation`、`status`、`confidence`、`createdAt`。

会议文件属于用户数据，不计入应用静态占用的 10 GB 目标，但程序必须在开始录制前检查可用磁盘空间，录制期间定期复查；达到阈值时安全停止录制、flush 字幕并明确通知用户。程序不得自行删除用户会议。

## 13. 安全、隐私与合规

- 用户应遵守公司政策和适用法律，在需要时取得参会者同意。
- 本工具不得设计为绕过 Teams 或公司的录制、转录通知与政策。
- 原始会议音频、视频和字幕默认只保存在用户选择的本地目录。
- 翻译只发送日语 final 文本，并在设置页清楚提示发送范围。
- partial、音频、视频、API Key 不得写入普通日志。
- HTTP 只允许 HTTPS；不得关闭 TLS 证书验证。
- 翻译请求超时、重试和错误响应不得泄露凭据。
- API 模式发出的音频片段视为会离开本机的数据；本地模式与声纹不外发。
- FFmpeg 子进程参数必须使用结构化参数列表，避免字符串拼接造成命令注入。
- 输出文件名和窗口标题不得未经清理直接成为路径。
- 依赖版本应固定或锁定，并记录来源和许可证。

## 14. 性能与磁盘预算

### 14.1 静态硬盘占用目标

以下为设计预算，最终以构建产物实测为准：

| 项目 | 目标预算 |
|---|---:|
| 主程序及运行依赖 | ≤ 0.5 GB |
| sherpa-onnx 运行库（`tools/sherpa-onnx`） | ≤ 0.1 GB |
| Parakeet CTC int8 + VAD + 说话人模型 | ≤ 1.5 GB |
| FFmpeg 与辅助工具 | ≤ 0.3 GB |
| 日志、缓存、升级余量 | ≤ 1.2 GB |
| 预留空间 | ≥ 4.0 GB |
| 合计上限 | < 10 GB |

不得随安装包捆绑大型识别模型。模型按需下载并显示占用，下载必须校验 SHA-256 与文件大小。

### 14.2 运行性能目标

- i5-1335、16 GB RAM、无独显环境下，Parakeet CTC int8（4 线程）的持续 RTF 应小于 1.0。
- 如实测无法稳定实时，应先报告数据，再建议用户改用 API 模式或调整线程数；不得擅自更换默认模型。
- UI 主线程保持响应；不得同步等待识别、FFmpeg 或翻译。
- CPU 不应因无限重试、忙轮询或无界队列长期满载。
- 录屏默认 15 FPS；Quick Sync 可用则优先使用，但必须有软件编码回退路径。
- 性能相关的修改都应记录可复现的 CPU、内存、磁盘和延迟测量方法。

## 15. 日志与诊断

日志默认写入 `logs/app-yyyyMMdd.log`，按天滚动并按保留天数清理。记录：

- 应用版本、操作系统版本和非敏感配置摘要
- FFmpeg 启动/停止、退出码；sherpa-onnx 运行库加载结果
- 本地模型加载时间
- 音频设备状态和格式变化
- 单次推理耗时、RTF、队列深度
- 翻译耗时、状态码类别、重试次数（不记录请求正文与密钥）
- 编码器选择、录制状态、音画同步诊断
- CPU、进程内存、剩余磁盘空间的周期性摘要
- 已脱敏异常及关联 ID

默认不得记录完整会议字幕、翻译文本、原始 PCM 或 HTTP Authorization Header。可另设显式、临时、带警告的诊断模式，但不属于 V1 必须功能。

## 16. 异常处理

必须至少覆盖以下情况：

1. 目标 Teams 窗口关闭或被最小化导致捕获失败。
2. 默认输出设备切换、设备断开或音频格式改变。
3. FFmpeg 不存在、版本不兼容、编码器不可用或异常退出。
4. sherpa-onnx 运行库缺失、版本不符或模型不存在。
5. 本地模型加载失败，或 API 模式请求超时、认证失败、返回无法使用的内容。
6. 识别速度落后、通道满、内存持续升高。
7. 翻译 API 超时、401/403、429、5xx、网络断开或返回空结果。
8. SQLite 被锁、文件写入失败或输出目录失去访问权限。
9. 磁盘空间不足。
10. 用户主动停止、应用关闭或系统关机。

处理原则：

- 原始 final 字幕优先保存，翻译失败不能回滚原文。
- 识别失败不得无限重试到占满 CPU；API 模式的重试次数有上限。
- FFmpeg 异常退出后保留现有文件并报告是否可修复。
- 停止流程按顺序取消新输入、flush 音频/字幕、完成持久化、停止子进程并关闭会话。
- 任何降级行为都必须在 UI 和日志中明确显示。

## 17. 变更的完成定义

一项功能或修改只有同时满足以下条件才算完成：

1. 只实现当前需求所需范围及其必要的最小支撑代码。
2. 代码能够编译，相关自动化测试通过。
3. 在可用环境中执行了实际验证；无法执行的验证必须明确标注，不能声称已通过。
4. 不以大量伪代码、空实现或始终成功的 mock 代替核心行为。
5. 更新相关文档，但未经用户确认不得修改本 `PROJECT.md` 的既定需求。
6. 报告修改文件、设计决定、已知限制、运行步骤和验证结果。
