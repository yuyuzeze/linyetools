# 按键同传（Push-to-talk speech translation）— 设计与分工约定

状态：两条分支已在 `feat/ptt-translate` 合并集成（见文末「集成状态」）；自动测试通过，真实百炼调用与 VB-CABLE 端到端**尚未人工验证**。本文件仍是接口约定，改动约定前先改这里。

## 功能

按住全局快捷键 → 采集麦克风 → 云端 API 把语音翻译成目标语言并合成语音 → 播放到 VB-CABLE「CABLE Input」，
会议软件（Zoom/Teams/Meet）把麦克风选成「CABLE Output」即可听到译后语音。只用 API，不用本地模型，复用统一 API 设置。

## 已定决策

| 项 | 决定 |
|---|---|
| 默认引擎 | 百炼 `qwen3.5-livetranslate-flash-realtime` 手动模式（`turn_detection:null` + `input_audio_buffer.commit`），同时支持 `qwen3.8-livetranslate-flash-realtime`（每句新连接，松键 `session.finish`） |
| 备用 | 无同传模型的服务商：ASR → 翻译 → TTS（复用 kiku-ai 现有接口），WAV 用 hound 解码 |
| Azure 引擎（2026-12-16，用户决定） | **Azure 原生语音翻译**：Speech SDK 的 `TranslationRecognizer`（C API，libloading 运行时加载 `tools/azure-speech/Microsoft.CognitiveServices.Speech.core.dll`），一个连接完成识别 + 翻译 + 译文合成（`TranslationVoice`）。**Azure 不走 ASR → 翻译 → TTS 流水线，也没有回退**：缺少 SDK 时环境页显示 `azure-component`，引擎拒绝启动 |
| Azure SDK 分发 | 随发布包附带（与 `tools/ffmpeg`、`tools/sherpa-onnx` 一样，只有模型才下载）：`scripts/fetch-azure-speech.sh` 从官方 NuGet 包 `Microsoft.CognitiveServices.Speech` 1.53.1 取 core DLL（包和 DLL 都固定 SHA-256），`publish-rust.ps1` 打包。该 DLL 在 SDK 的 REDIST 清单里，许可见 THIRD_PARTY_NOTICES.md。约 2.0 MB，压缩后约 0.85 MB |
| 监听 | 默认关闭；会议字幕运行中自动静音监听 |
| 写入字幕 | 会议进行中，每句同传的原文 + 译文直接写进字幕，说话人标签「我（同传）」（i18n），不经过音频识别 |
| 连续按键 | 排队播放，最多 2 句在途。没有单独的「取消队列」按钮或取消热键；关闭同传或退出程序时，进行中的句子会被取消 |
| 代理 | MVP 不支持系统代理（WebSocket 直连）；文档注明 |
| 原声直通 | 进 MVP：未按键时真实麦克风直通到 CABLE Input；按键/播放译音时切换为译音；回声保护 |
| 功能分离 | 代码内置、默认不运行。环境设置里「安装」= 检测 VB-CABLE（未装则从官网下载并启动安装程序）+ 检测服务商；安装后才能打开开关；开关关闭时不注册热键、不开麦克风、不联网、不显示同传 UI |
| 热键 | `tauri-plugin-global-shortcut` 2.x（锁定 2.4.1，Pressed/Released），Rust 侧注册，不改 capabilities；MVP 只支持组合键 |

## 架构

```
全局热键 Pressed/Released ─mpsc─► kiku-voice::Session（tokio 任务，状态机）
  麦克风 Capture(16k i16) ─► PreRoll 环形缓冲(300ms) ─► VoiceEngine::push_pcm
     ├ LiveTranslate（百炼 WS，3.5 manual / 3.8 finish 两种方言）
     ├ Pipeline（ASR → translate → TTS；百炼 / Azure 以外的服务商）
     └ AzureTranslate（Speech SDK TranslationRecognizer：push stream 16 kHz → 原文/译文 + 译文语音）
  ─► 译音 PCM + 文字事件 ─► PlaybackQueue ─► render 线程 ─► CABLE Input (+ 监听设备)
  未按键且直通开启：麦克风 PCM ─► CABLE Input（播放译音时切换/闪避，回声保护）
  VoiceEvent ─► kiku-app emit("voice") / 托盘 / 会议字幕写入
状态：disabled → idle → recording → translating → playing → idle；错误回到 idle 并带 error
```

## 文件归属（避免冲突）

**opus（难点、后端核心）**
- 新 crate `rust/crates/kiku-voice/*`（session、preroll、engine、livetranslate、pipeline、passthrough、wav）
- `rust/crates/kiku-audio/src/render.rs`（WASAPI 共享模式输出，按 endpoint id，autoconvert）
- `rust/crates/kiku-ai/src/providers.rs`（`Endpoint::DashScopeRealtime` URL 拼接）、`chat.rs`（允许 wss）
- `rust/crates/kiku-app/src/voice.rs`（运行时命令、热键、事件、写入字幕）、`tray.rs`（状态）、`state.rs`/`main.rs` 中的 voice 会话部分
- workspace `rust/Cargo.toml` 依赖：`tauri-plugin-global-shortcut`、`tokio-tungstenite`(native-tls)、`futures-util`

**grok（配置、安装流程、UI、文档）**
- `rust/crates/kiku-config/src/api.rs`、`user.rs`（下面的配置字段）
- `rust/crates/kiku-audio/src/devices.rs`（输出设备枚举、VB-CABLE 识别）
- `rust/crates/kiku-app/src/voice_setup.rs`（安装/检测命令）、`api_settings.rs`（新功能测试分支）
- `rust/crates/kiku-cli/src/config.rs`（认识新 Feature）
- `rust/ui/**`（环境页卡片、设置区块、Home 卡片、ApiSettings 行、api.ts、store、strings 三语）
- `docs/UserGuide.md`、`docs/Rust.md`、`THIRD_PARTY_NOTICES.md`、`docs/Verification.md`

`main.rs` 命令注册、`kiku-audio/src/lib.rs` mod 行、`Cargo.lock` 可能两边都动，合并时由集成者解决。

## 配置约定（kiku-config，grok 实现）

`api.rs`
- `Feature::SpeechTranslation`，序列化 `"speech-translation"`，加入 `Feature::ALL`
- `ApiFeatures.speech_translation: FeatureSettings`（复用 provider_id / model / protocol / voice）
- 协议字符串：`"qwen-livetranslate"` | `"pipeline"`（`VoiceProtocol` 枚举，含 `as_str`/`parse`）
- 预设：百炼 → protocol `qwen-livetranslate`，model `qwen3.5-livetranslate-flash-realtime`，候选 [3.5, `qwen3.8-livetranslate-flash-realtime`]，voice `Tina`；OpenAI / 自定义 → `pipeline`
- 空 provider_id 回落主服务商（沿用现有 normalize/fill_empty_features），不提升 `API_SETTINGS_VERSION`

`user.rs`（`UserSettings`，JSON PascalCase，全部 serde default）

| Rust 字段 | 类型 | 默认 |
|---|---|---|
| voice_installed | bool | false |
| voice_enabled | bool | false |
| voice_hotkey | String | `"Ctrl+Alt+Space"` |
| voice_source_language | String | `"auto"` |
| voice_target_language | String | `"auto"`（新安装；已保存的 `en` / `ja` / `zh` 保持不变。`auto` 在每一句开始时解析成对方正在说的语言） |
| voice_microphone_device_id | String | `""`（空 = 跟随 MicrophoneDeviceId / 默认） |
| voice_output_device_id | String | `""`（空 = 自动找 CABLE Input） |
| voice_monitor_device_id | String | `""`（空 = 不监听） |
| voice_monitor_volume | f32 | 0.6 |
| voice_passthrough | bool | true |
| voice_write_to_captions | bool | true |
| voice_pre_roll_ms | u32 | 300 |
| voice_min_hold_ms | u32 | 300 |
| voice_max_hold_seconds | u32 | 60 |

validate/normalize：音量 0..=1，pre_roll 0..=1000，min_hold 0..=2000，max_hold 5..=300。

`voice_target_language = "auto"` 时，每一句按键开始才解析目标，不把 `"auto"` 交给百炼、Azure 或流水线。会议进行中用该会议的识别语言；否则 API 模式用 `RecognitionLanguage`，本地模式用 `LocalRecognitionLanguage`。解析结果是 `auto`，或不在 `en` / `ja` / `zh` 里，就用英语。解析出的目标和源语言相同（源语言不是 auto）时仍然送这个代码，不另做替换。旧文件里的 `VoiceCancelHotkey`、`LoadRecentOnStartup` 能读入，保存时不再写回。

## kiku-audio 设备约定（grok 实现 devices.rs）

```rust
pub struct RenderDevice { pub id: String, pub name: String, pub is_default: bool, pub is_vb_cable: bool }
pub fn render_devices() -> Result<Vec<RenderDevice>, AudioError>;   // 已启用的输出端点
pub fn find_vb_cable_input() -> Option<RenderDevice>;                // 名称含 "CABLE Input"
pub fn vb_cable_output_present() -> bool;                            // 采集端点含 "CABLE Output"
```
（错误类型沿用 crate 现有的。）opus 的 render.rs 只依赖 `id`。

## Tauri 命令与事件约定

**grok：`voice_setup.rs`**
- `voice_setup_status() -> VoiceSetupStatus { installed: bool, enabled: bool, vbCableInstalled: bool, vbCableDeviceName: Option<String>, cableOutputPresent: bool, providerReady: bool, providerMessage: Option<String> }`
- `voice_install_vbcable() -> ()`：从 VB-Audio 官网下载安装包 zip 到临时目录、解压、以管理员身份（ShellExecute runas）启动 `VBCABLE_Setup_x64.exe`；不打包驱动。下载地址写成常量并在文档注明来源
- `voice_set_installed(installed: bool) -> ()`：写 `voice_installed`；为 false 时同时 `voice_enabled=false` 并调用 `crate::voice::shutdown(&app)`（opus 提供，签名 `pub fn shutdown(app: &tauri::AppHandle)`；集成前可先写一个空的同名函数占位，合并时以 opus 版本为准）
- `render_devices() -> Vec<RenderDevice>`（camelCase）

**opus：`voice.rs`**
- `voice_enable() -> VoiceStatus`（要求 installed；写 `voice_enabled=true`，注册热键，启动会话）
- `voice_disable() -> VoiceStatus`（停掉会话，进行中的句子一并取消）
- `voice_reload() -> VoiceStatus`（设置保存后重新应用；UI 用现有的保存设置命令写配置，再调这个）
- `voice_status() -> VoiceStatus`
- `voice_test(text: Option<String>) -> ()`（合成一句并只放到监听/默认扬声器，用于试听）
- 事件 `"voice"`，payload = `VoiceStatus`：
  ```ts
  { state: "disabled"|"idle"|"recording"|"translating"|"playing",
    queueLen: number, hotkeyOk: boolean, hotkeyError?: string,
    outputDevice?: string, passthrough: boolean,
    last?: { sourceText: string, translatedText: string, latencyMs: number },
    error?: string }
  ```
- 启动时 installed && enabled → 自动启动会话；退出时停止

## UI 约定（grok）

- 环境页：「按键同传」卡片 —— VB-CABLE 状态、CABLE Output 状态、服务商状态、「安装」按钮（调 `voice_install_vbcable`，完成后刷新并 `voice_set_installed(true)`）、开关（未安装禁用；调 `voice_enable`/`voice_disable`）、「卸载」（`voice_set_installed(false)`，提示 VB-CABLE 驱动需在系统中自行卸载）
- 设置页：仅 installed 时显示「按键同传」区块：热键录制、源/目标语言（目标语言含「自动」）、麦克风/输出/监听设备、监听音量、原声直通、写入字幕；保存后调 `voice_reload`
- Home：仅 enabled 时显示卡片：状态、当前生效的目标语言（自动时写成「译为：日本語（自动）」这种形式）、最近一句原文/译文、延迟；订阅 `voice` 事件
- 设置 → API 设置：多一行「语音同传」，按协议显示模型/音色
- 安装指引：会议软件麦克风选「CABLE Output」，扬声器**不要**选 CABLE

## 集成状态（2026-12-16）

- `voice.rs` 直接读写 `UserSettings.voice_*`（`AppState::settings()` / `store_settings()`），不再另读 settings.json。
  `voice_enable` 要求 `voice_installed` 并持久化 `voice_enabled=true`；`voice_disable` 持久化 `false`；
  `voice_set_installed(false)` 置 `enabled=false` 并调用 `voice::shutdown`。一般的「保存设置」（`save_settings`）保留
  当前的 `VoiceInstalled` / `VoiceEnabled`，这两个只由上述命令修改；UI 保存后调 `voice_reload`。
- 引擎由 `Feature::SpeechTranslation` 解析：服务商（空则主服务商）、协议 `qwen-livetranslate` | `pipeline` | `azure-speech-translation`、模型、音色
  （空则预设）；密钥 `feature_keys(SpeechTranslation)`。`qwen-livetranslate` 未填模型时报错（与环境页 `no-model` 一致）。
  `pipeline` 使用 ASR / 翻译 / TTS 三项功能的设置与密钥。`AppState.speech` 是该功能唯一的 live settings。
- Azure（`kiku_voice::azure`）：为什么用 SDK——Azure 的一步式语音翻译只通过 Speech SDK 提供（其 WebSocket 协议没有公开文档，不宜自行实现），
  用户要求一步、低延迟、不做流水线。每句一个 `TranslationRecognizer`，连续识别模式：按键期间把 16 kHz PCM 边录边写进 push stream，
  松键关闭流，等会话结束（`session_stopped` / `canceled(EndOfStream)`，空闲超时 20 秒）。源语言 auto 时用连续语种识别
  （`LanguageIdMode=Continuous`，候选 ja-JP、en-US、zh-CN、ko-KR、zh-TW、fr-FR、de-DE、es-ES），地址为
  `wss://{region}.stt.speech.microsoft.com/speech/universal/v2`（或资源终结点的 `/stt/speech/universal/v2`）。译文语音来自
  `Synthesizing` 事件（WAV 或裸 16 kHz PCM，重采样到 24 kHz），原文/译文的中间与最终结果照常发 `SourceText` / `TranslatedText`。
  取消码映射为 `VoiceError`（认证 401/403、限流、网络、超时、服务不可用、请求无效）。服务商代理（`http://host:port`）传给 SDK 的
  `ProxyHostName` / `ProxyPort`。DLL 第一次使用时加载并保留；加载失败不缓存（装好 VC++ 运行库后重试即可）。
  **本机没有 Azure 密钥，真实调用未验证**；单元测试覆盖配置、语言/音色选择、取消码映射、音频块解码，以及 SDK 的全部符号能从附带的 DLL 解析。
- 设备：输出用 kiku-audio `render_devices()` / `find_vb_cable_input()`；render.rs 中重复的 `active_render_endpoints` 已删除。
- 写入字幕的说话人存稳定 id `voice-me`（与 `S1` 一样存标识），界面 `speaker.ts` 本地化为「我（同传）」/ Me (interpreted) /
  自分（通訳）；导出文件里写作 `voice-me`。
- 设置页「按键同传」区块增加「试听」（`voice_test`，只播到监听设备或默认扬声器）。
