# 开发说明（Rust + Tauri 2 + Svelte）

KikuCaption 由 Rust（Tauri 2）后端与 Svelte 5 前端组成，源码位于 `rust/`。数据格式与旧版本保持一致，
已有用户数据可直接沿用。识别在进程内完成：sherpa-onnx 提供本地识别（日语 Parakeet CTC、英语 Parakeet v3、
中文 X-ASR）、Silero VAD 与说话人嵌入；不再有独立的识别子进程。

| 项目 | 实测 |
|---|---|
| 主程序 | `KikuCaption.exe` 约 11 MB + `WebView2Loader.dll` |
| sherpa-onnx 运行库 `tools/sherpa-onnx` | 22.0 MB（`sherpa-onnx-c-api.dll` 5.0 MB + `onnxruntime.dll` 17.0 MB，2026-12-14） |
| 发布包 | 2026-12-12 的目录 35.6 MB / zip 14.1 MB 是换成 sherpa-onnx 运行库之前的数字。当前包含 `tools/sherpa-onnx`（22.0 MB），重新打包后的合计待填写 |
| 主进程内存（空闲、未加载模型） | 约 30–40 MB（另有系统共享的 WebView2 进程） |

## 1. 功能范围

已实现：

- 会议：预检、开始/停止、屏幕或窗口录制（FFmpeg）、系统声音 + 麦克风混音、实时字幕、SQLite 实时保存、
  JSON/TXT/SRT 导出、崩溃恢复、退出时先安全停止会议。
- 两种字幕模式：本地模型（默认；识别语言可选日语、英语、中文，每种语言一个模型），或按 VAD 切段后调用云端语音识别 API（四种协议，见第 11 节）。两种模式都可以标说话人（S1、S2…）。
- 云端 API 统一设置（第 11 节）：服务商档案（地址、密钥、代理、超时只填一次）+ 每个功能（语音识别、翻译、会议要点、语音合成）各自选服务商和模型；预设：阿里云百炼、OpenAI、自定义 OpenAI 兼容。
- 翻译：持久化翻译队列（并发 2）、会议中开关翻译、译文实时补到时间线与浮窗。
- 会议要点（摘要）生成。会后校正版字幕已移除。
- 历史会议、删除（隔离后删除）、回放窗口（点击字幕跳转、倍速、字幕偏移、搜索）。
- 字幕浮窗（透明、置顶、可拖动、边缘缩放、鼠标穿透默认关闭）。创建和关闭窗口的命令是异步的，避免在 Windows 上卡住主线程。拖动和缩放走前端的 `startDragging` / `startResizeDragging`。托盘可显示/隐藏浮窗、开关鼠标穿透，并随会议状态启用开始或停止。
- 页面：首页、音频（设备、麦克风电平、系统声音录 WAV、WAV 识别）、词典、设置（常用/字幕/API 设置/关于）、
  环境（依赖检查、模型下载）。
- 命令行 `kiku-cli`：转写 WAV、测试 ASR API、翻译一句文本、语音合成到文件（见第 10 节）。
- 界面三语（简中/English/日本語），文案在 `rust/ui/src/strings.ts`。

已知限制见第 9 节。

## 2. 用户数据

文件格式与位置沿用旧版本（字段名、时间格式、数据库结构都保持兼容；schema 从 v4 迁到 v5 时为字幕段补上 `Speaker`，v6 增加全文搜索索引，
相关测试见 `kiku-storage/tests/fixtures/dotnet-v4`）：

| 数据 | 位置 |
|---|---|
| 用户设置 | `%LOCALAPPDATA%\KikuCaption\settings.json`（PascalCase 字段） |
| 服务商地址与 API Key（DPAPI，当前用户，每个服务商自己的 entropy） | `%LOCALAPPDATA%\KikuCaption\secrets\provider-<id>.url`、`provider-<id>.key` |
| 旧版翻译 / ASR 的地址与 Key（迁移后保留不动，旧版本仍可读取） | 同目录 `translation.key`、`translation.endpoint`、`asr.key`、`asr.endpoint` |
| 迁移前的设置备份（第一次迁移时生成一次） | `%LOCALAPPDATA%\KikuCaption\settings.json.pre-api-providers.bak` |
| 专业术语词典 | `%LOCALAPPDATA%\KikuCaption\dictionaries.json` |
| 管理员默认配置（可选） | 程序目录 `appsettings.json`（缺省时使用内置默认值；参考样例 `rust/crates/kiku-config/appsettings.json`） |
| 会议输出与数据库 | 默认 `<程序目录>\Meetings\`，数据库 `kikucaption.db` |
| 模型 | `<程序目录>\models\sherpa\`（日语 `parakeet-tdt_ctc-0.6b-ja-int8\`、英语 `parakeet-tdt-0.6b-v3-int8\`、中文 `x-asr-zh-en-punct-int8\`、`silero_vad.onnx`、说话人模型） |
| sherpa-onnx 运行库 | `<程序目录>\tools\sherpa-onnx\` |
| 日志 | `<程序目录>\logs\app-YYYYMMDD.log`（按 `appsettings.json` 的 `Storage.LogRetentionDays` 清理，不是用户设置） |

另外产生：WebView2 用户数据目录 `%LOCALAPPDATA%\com.linye.kikucaption\`（界面缓存，可删除）。

## 3. 目录结构

```text
rust/
├─ Cargo.toml              # workspace
├─ crates/
│  ├─ kiku-core            # 领域模型：会话、字幕段、翻译任务、状态机、时间
│  ├─ kiku-config          # appsettings.json、settings.json、词典、DPAPI 密钥
│  ├─ kiku-storage         # SQLite、导出（txt/srt/json）、崩溃恢复、安全删除、会话记录器
│  ├─ kiku-audio           # WASAPI 采集（回环/麦克风）、按端点播放（render）、输出设备枚举、混音分发、电平表、WAV 读写
│  ├─ kiku-recording       # FFmpeg 录屏，音频经私有命名管道送入
│  ├─ kiku-speech          # 两种字幕模式（本地 VAD+CTC、分段 API）、说话人聚类、文件转写
│  ├─ kiku-sherpa          # sherpa-onnx C API（运行时加载）：CTC、transducer（可带热词）、Silero VAD、说话人嵌入
│  ├─ kiku-ctc             # 本地热词识别：ort + fbank + CTC 前缀束搜索 + 热词图（Aho-Corasick）；本地识别器的统一构建（build_local_recognizer）
│  ├─ kiku-ai              # 云端 API：翻译队列、会议要点、分段转写（4 种协议）、语音合成、按服务商拼 URL
│  ├─ kiku-voice           # 按键同传会话：预录、百炼实时同传 WebSocket / 识别→翻译→合成、播放队列、原声直通
│  ├─ kiku-components      # 环境检查、sherpa 模型目录与下载
│  ├─ kiku-cli             # 命令行 kiku-cli（转写 / 测试 ASR API / 翻译 / 语音合成）
│  └─ kiku-app             # Tauri 2 桌面程序 KikuCaption.exe
└─ ui/                     # Svelte 5 前端（Vite 构建到 ui/dist，编译时嵌入 exe）
```

### kiku-app 模块

| 文件 | 职责 |
|---|---|
| `main.rs` | Tauri 启动、窗口事件（关闭/最小化到托盘、浮窗关闭时同步可见状态）、退出前停止会议 |
| `tray.rs` | 托盘菜单：主窗口、浮窗、鼠标穿透、开始/停止（随状态启用） |
| `state.rs` | `AppState`：设置（启动时迁移旧 API 设置）、存储、翻译队列、识别管线与工厂、五个功能的实时 API 设置（含语音同传）与按功能取密钥、启动恢复 |
| `host.rs` | 会议生命周期：开始（预检、建会话、启动采集/录屏/识别）、停止、实时翻译开关 |
| `commands.rs` | 前端可调用的命令（API 设置页之外） |
| `api_settings.rs` | API 设置页：服务商增删改、清除密钥、功能选择、预设、服务商与功能的测试（语音同传：百炼实时同传只校验配置、密钥和可达性；流水线复用识别 / 翻译 / 合成测试） |
| `voice_setup.rs` | 按键同传的安装与检测：`voice_setup_status`、`voice_install_vbcable`、`voice_set_installed`、`render_devices`。不包含热键和会话 |
| `voice.rs` | 按键同传运行时：`voice_enable` / `voice_disable` / `voice_reload` / `voice_status` / `voice_test`、全局热键、`voice` 事件、托盘提示、会议中写入字幕（说话人 `voice-me`）、退出时 `shutdown` |
| `views.rs` | 发给前端的数据形状（camelCase JSON） |
| `audio_tools.rs` | 音频页工具：系统声音录 WAV、WAV 识别 |
| `i18n.rs` / `logging.rs` | 托盘菜单文案、日志 |

## 4. 运行时结构

```text
KikuCaption.exe ─┬─ WebView2（主窗口；浮窗与回放窗口按需创建、关闭即释放）
                 ├─ sherpa-onnx（进程内，tools/sherpa-onnx 的 DLL：本地识别、Silero VAD、说话人嵌入）
                 └─ ffmpeg.exe（录屏）
```

FFmpeg 以无控制台窗口方式启动（`CREATE_NO_WINDOW`）。sherpa-onnx 不是子进程，由 `kiku-sherpa` 在运行时加载。

会议数据流：

```text
WASAPI 回环 + 麦克风 ─► 混音器（16 kHz mono i16，按时钟出帧）─┬─► FFmpeg 命名管道 ─► meeting.mp4
                                                             └─► 字幕管线
                                                                   ├─ 本地模型：Silero VAD 切段 → 段未结束时约每 1 秒重识别一次（partial）
                                                                   │            → 段关闭后整段再识别一次（final，按段顺序）
                                                                   ├─ 云端 API·分段：同一套 VAD 切段 → 每段一次请求 → 按段顺序出 final
                                                                   │            （空 partial 只表示“正在识别”，没有文本）
                                                                   └─ 云端 API·流式：VAD 只做闸门 → 说话时把音频推给实时 WebSocket
                                                                                → 已确认文本按标点/长度/停顿切句出 final，其余作 partial
                                                                 可选：本机声纹聚类 → S1、S2…（只在内存中）
final 字幕 ─► SQLite + 导出（防抖）─► 事件 caption ─► 前端
          └─► 翻译队列（开启时）─► 事件 translation ─► 前端时间线 / 浮窗
```

本地模式的 final 只来自已经闭合的 VAD 段，每段解码一次，按段顺序送出。段还开着时，大约每 `PartialIntervalMs`（默认 1 秒）用这段开头到当前的最新音频重解码一次作为 partial；上一次 partial 还在跑就跳过，下一次用更新后的音频。段已经闭合之后，针对它的 partial 不再送出。停止时先把 VAD 里尚未闭合的语音刷成一段，再在有限时间内等已经开始的 final。

**流式云端识别**（`kiku-speech::stream`，`StreamingApiPipeline`；`ApiFeatures.Asr.Protocol` 是流式协议时 `AppState::caption_engine` 选它，目前只有百炼 `qwen-asr-realtime`）：

- **接口**：`StreamingRecognizer::connect(&TranscribeContext) -> StreamConnection`，连接是一对通道：`StreamCommand::{Audio(Vec<i16>), Commit, Finish}` 发往服务端，`StreamEvent::{Partial{text, stash}, Completed{transcript}, ItemFailed{code}, Finished}` 或错误（`SpeechError.code`）回来。`text` 是服务端已确认、只会追加的部分，`stash` 是还会变的尾巴。管线不认识任何具体协议；百炼的实现是 `kiku-ai::RealtimeAsr`（`realtime_asr.rs`）。
- **百炼协议**：`wss://{host}/api-ws/v1/realtime?model=qwen3-asr-flash-realtime`，`Authorization: Bearer`；`session.update` 设 `input_audio_format: pcm`、16 kHz、`input_audio_transcription.language`（auto 时省略）、**`turn_detection: null`（手动提交）**；音频按 100 ms 一条 `input_audio_buffer.append`（base64 PCM16），`input_audio_buffer.commit` 结束一段，`session.finish` → `session.finished` 收尾。事件 `conversation.item.input_audio_transcription.text`（`text` + `stash`）/ `.completed`（`transcript`）/ `.failed`，`error`。实测服务端 VAD 模式下再发 commit 会卡住、而且日语几乎不断句（5 分钟只出 2 段），所以用手动模式、由客户端决定何时提交。服务端不接受上下文/热词（只有 `language`），词典只进纪要和翻译的术语表。
- **闸门**：本地 Silero VAD（不经过「长句自动断句」的切分，`split` 恒为关）判定开始说话时打开，先补发 800 ms 预滚；连续 800 ms 无语音就提交当前段并停止推流（静音不计费）。一段持续说话时，在 VAD 停顿处、段内音频已超过 `commit_min_item`（默认 6 s）时提交；没有停顿的段 45 s 强制提交。
- **切句**（`kiku-speech::sentence`）：只切**已确认**的文本：遇到 。！？!? 等强句末（ASCII `.` 后面要有空格）且已有 ≥4 个单位（CJK 一字 1 个单位、ASCII 半个）出一句 final（`PunctuationStable`）；超过 50 个单位（约 50 个汉字/假名，英文约 100 个字符）时在 、，,；: 后切（至少保留 1/3），否则在空格处，否则硬切（`MaxSentenceLength`）。`completed` 到达时剩余文本按同样规则全部出完，最后一句以 VAD 语音结束点为结束时间（`Silence`）。partial 的 `stable_text` 是已确认未出句的部分，`partial_text` 是 `stash`。
- **时间戳**：服务端不给时间。每个字第一次出现时记下当时已发送的音频位置，减去约 400 ms 服务端延迟，再换算回输入时间轴（发送的音频段与输入音频的对应表 `runs`），1 秒内有 VAD 语音结束点时吸附过去。说话人标签用这个时间范围从本地环形缓冲取音频交给 `SpeakerLabeler`。
- **可靠性**：连接断开、限流、服务端错误、或服务端沉默（提交后 15 s 无结果、推流 60 s 无任何事件）都按“连接丢失”处理：已出的 final 不动；还没完成的段从段首重发（≤30 s 时，已出的句子带到新连接上从结果里扣掉，不会重复），太长则从最后一句的结尾重发最多 30 s，放弃的部分报 `SegmentFailed`。重连退避 0.5/1/2/4/8 s，鉴权、配置、404 这类永久错误 30 s 才再试并报错。连接满 25 分钟在下一次停顿时换新连接（28 分钟强制），旧连接在后台收完最后结果，字幕按旧→新顺序输出。停止时提交并 `session.finish`，最多等 10 s，之后把已知文本（确认 + stash）作为最后的 final。
- **只用于实时字幕**：文件转写和按键同传的识别用同一服务商的分段协议（`ResolvedFeature::segmented_asr()`，`AppState::asr_segments`），`transcription.rs` 拒绝把流式协议当分段请求。
- **接入其他服务商**（未做）：Azure Speech SDK 的 `ConversationTranscriber`/`SpeechRecognizer` 连续识别、OpenAI Realtime 的 transcription session 都能实现 `StreamingRecognizer`：把各自的“中间结果/最终结果”映射成 `Partial{text: 已定稿部分, stash: 中间结果}` 和 `Completed`，在 `AsrProtocol` 里加一个 `is_streaming()` 的协议、在预设的 `asr_streaming` 里登记，`caption_engine` 按协议选实现即可；切句、时间戳、重连、说话人都在管线里，不用改。

会议结束：先把会话标成停止中（界面和托盘一起更新）→ 停止识别 → 在阻塞线程上停止混音 → 结束录屏 → 完成会话与导出。

本地模式按「本地识别语言」（`LocalRecognitionLanguage`：`ja` 默认 / `en` / `zh`）选模型，组件目录里每种语言正好一个（`ModelCatalog::local_model_for`），只加载所选语言的那一个（两个同时加载内存基本相加，见 `asr-bench/multilang/REPORT.md`）。旧设置文件没有这个字段，读入时为 `ja`；`LocalAsrModel` 仍然写入（旧版本靠它选日语模型），新版本不再用它选模型。

| 语言 | 模型（catalog id） | sherpa-onnx 类型 | 词典为空 | 词典有热词 |
|---|---|---|---|---|
| 日语 | Parakeet TDT-CTC 0.6B ja（`parakeet-tdt_ctc-0.6b-ja`） | `nemo_ctc` | sherpa 贪心 | `kiku-ctc` 前缀束搜索（见下） |
| 英语 | Parakeet TDT 0.6B v3（`parakeet-tdt-0.6b-v3`） | `nemo_transducer` | sherpa 贪心 | sherpa `modified_beam_search`，热词由 sherpa 用模型的 `bpe.vocab` 编码 |
| 中文 | X-ASR zh-en，带标点（`x-asr-zh-en`） | `transducer` | sherpa 贪心 | sherpa `modified_beam_search`，热词在应用里切成 `tokens.txt` 的片段（中文逐字 `▁自 ▁制 ▁力`） |

本地识别器统一由 `kiku_ctc::build_local_recognizer` 构建（`kiku-app` 的 `local_loader` 与 `kiku-cli` 的 `local_transcriber` 都调用它，按 catalog 的 `LocalModelType` 选择）；非 CTC 的模型由 `kiku_sherpa::OfflineRecognizer` 加载。transducer 的热词随每个识别流传入（`SherpaOnnxCreateOfflineStreamWithHotwords`，`/` 分隔，每行 `词 :分数`），默认分 1.5。英语必须用 `bpe.vocab` 编码：按 `tokens.txt` 自己切的写法可能和模型实际输出的切法不同，长短语尾巴对不上时会把后半句吞掉（bench 实测 WER 4.45% → 6.21%；改用 `bpe.vocab` 后 3.86%）。sherpa 只要有一个词编码成 `<unk>` 就会丢掉整份热词表，所以含有词表外字符的词在交给 sherpa 前被跳过（日志里有计数）。sherpa 对 X-ASR 输出的全角标点后会多一个空格，`OfflineRecognizer` 会去掉紧挨全角标点的空格。本地字幕段的语言就是本地识别语言，所以翻译目标（界面语言）相同的段不翻译。

日语热词（`kiku-ctc`）：开始会议（或文件转写）时，如果当前日语词典里有热词，本地识别改用 `kiku-ctc`，不再创建 sherpa 的 `CtcRecognizer`；词典为空时仍是 sherpa 贪心解码。词典在会话开始时取一次快照。`kiku-ctc` 用 `ort`（`load-dynamic`）打开**与 sherpa 同一个** `onnxruntime.dll`（`SherpaRuntime::onnxruntime_path()` 给出完整路径，必须在 sherpa 之后加载；一个进程只能初始化一次）。前端与 sherpa 一致（80 维 fbank、per-feature 归一化，与 knf 最大差 6e-5），解码只取前 `T/8` 帧。束搜索默认 beam 32、每帧候选 60、热词分 3.0（每个词可写 `词 :2.5` 单独设分）。未完成的热词前缀超过 3 个输出帧没有进展会退回奖励，另保留 8 条「退回后」排序的备用路径（同 sherpa-onnx PR #4193），避免半个热词吞掉后面的句子。LLM API 模式不做热词解码，词典只进提示词。

词典条目只有术语一列（`dictionaries.json` 里 `hotwords` 仍是字符串数组，可带 ` :分数`）。**没有任何替换规则**：字幕永远按识别结果原样送出、入库、翻译和导出；术语只加权识别，并作为权威写法进入纪要和翻译的提示词。旧文件里的 `replacements: [{hotword, replacement}]` 在读取时迁移：替换一栏的写法成为术语，规则里的热词（如片假名写法）不再作为术语，改存为 `misheard: [{heard, name}]`（已知误听，只用于纪要和翻译的提示）；热词与替换折叠后相同（`chatgpt` → `ChatGPT`、`EKS` → `EKS`）的规则只是写法修正：文件里已有的那个术语原地换成替换一栏的写法（分数后缀保留），不留提示；文件里没有这个术语时按普通规则补上；按折叠键去重，超过 64 条 / 40 字 / 1000 字上限的条目跳过而不是让文件读不进来；`replacements` 键不再写回，文件在下次保存词典时按新格式重写。Parakeet-ja 的词表没有大写字母，也没有多字母的拉丁 token，所以 Gemini、ChatGPT 这类词在日语本地模型的字幕里只会被写成片假名或小写字母；翻译和纪要会按术语表写成正确的写法。界面的「批量粘贴」和 `kiku-cli --hotwords` 文件每行一个术语；旧的两栏格式（`热词 = 替换`，也可以用 Tab 分隔）仍然能导入，导入的是替换一栏的写法：

```text
Gemini
Claude Code
Claude
ChatGPT
chatgpt
施策 :2.5
```

本地模式的识别语言是上面的 `LocalRecognitionLanguage`（首页、开始会议、设置页和音频页都可以选；本地模式不做自动语种识别）。API 模式默认为 `auto`（不向模型指定语言，按实际说话的语言转写）；已保存的 `RecognitionLanguage` 保持原值。每条 API 字幕带检测到的语言（假名→日语，谚文→韩语，无假名的汉字→中文，拉丁字母→英语）。翻译的目标语言是当前界面语言；与该句语言相同时不翻译。界面语言改变后，新的字幕使用新的目标语言。

## 5. 前端（`rust/ui/src`）

| 路径 | 内容 |
|---|---|
| `App.svelte` | 按 `?view=overlay|playback` 选择窗口内容；默认是主窗口 `views/Shell.svelte` |
| `views/` | `Shell`（左侧导航 + 页面）、`Overlay`（字幕浮窗）、`Playback`（回放窗口） |
| `pages/` | `Home`、`Audio`、`Dictionary`、`Settings`、`Environment` |
| `components/` | `Timeline`、`StartDialog`、`SummaryDialog`、`Modal` |
| `api.ts` | 所有命令的类型化封装、事件订阅 `on()`、格式化工具 |
| `store.svelte.ts` | 全局状态（设置、会话状态、时间线、历史）与事件监听 |
| `i18n.svelte.ts` | `t(key, ...args)`，`{0}` 占位符；查找顺序：当前语言 → 中文 → key |
| `strings.ts` | 三种语言的全部界面文案；新增文案时三种语言都要加同一个 key |

### 事件（后端 → 前端）

`caption`、`translation`、`session`、`meeting`、`meeting-deleted`、`session-fault`、`preflight`、`settings-changed`、
`overlay-visible`、`model-progress`、`summary-progress`、`playback-open`。类型定义见 `api.ts` 的 `Events`。
`caption` 与历史/时间线字幕可以带 `speaker`（`"S1"` 等；按键同传写入的句子用 `"voice-me"`，界面显示「我（同传）」/ “Me (interpreted)” / 「自分（通訳）」）。
另有 `voice`：按键同传状态（`state`、`queueLen`、`hotkeyOk`、`last`、`error` 等），见 `api.ts` 的 `VoiceStatus`。

## 6. 构建与运行

需要：Windows 11、Node.js、MSYS2 UCRT64（`mingw-w64-ucrt-x86_64-rust`、`gcc`）。
Cargo 统一通过 `scripts/cargo-ucrt.sh` 调用（可在 Git Bash 或 PowerShell 中运行，内部切换到 UCRT64，
目标为 `x86_64-pc-windows-gnu`）。sherpa-onnx 不参与链接，运行库用脚本下载：

```bash
scripts/fetch-sherpa-onnx.sh          # 当前平台；也可 linux-x64 / osx-arm64 / osx-x64
cd rust/ui && npm install && npm run build && cd ../..   # 前端（修改 UI 后都要重新构建）
scripts/cargo-ucrt.sh build --release -p kiku-app          # -> rust/target/x86_64-pc-windows-gnu/release/KikuCaption.exe
scripts/cargo-ucrt.sh build --release -p kiku-cli          # -> 同目录的 kiku-cli.exe
```

`fetch-sherpa-onnx.sh` 下载 sherpa-onnx 2.0.4 的预编译 C API（与 `kiku_sherpa::SHERPA_ONNX_VERSION` 一致），
校验 SHA-256 后只保留运行库，并删除压缩包。Windows 用静态 CRT 的 “MT” 构建，不需要 Visual C++ 运行库。

`KikuCaption.exe` 运行时需要同目录的 `WebView2Loader.dll`（构建时自动放到输出目录）。开发时直接运行
构建产物；程序目录即 exe 所在目录，所以 `models/`、`tools/`、`Meetings/` 也在那里查找。

> 若启动失败且日志/标准错误中出现 WebView2 `0x800700AA`，说明上次异常退出留下了占用用户数据目录的
> `msedgewebview2.exe`，结束命令行含 `com.linye.kikucaption` 的这些进程后重试。

## 7. 测试

```bash
scripts/cargo-ucrt.sh test --workspace
scripts/cargo-ucrt.sh clippy --no-deps --workspace --tests -- -D warnings
scripts/cargo-ucrt.sh test -p kiku-cli
scripts/cargo-ucrt.sh clippy --no-deps -p kiku-cli --tests -- -D warnings
cd rust/ui && npm run check      # svelte-check（TypeScript + Svelte）
```

需要真实设备、FFmpeg 或 sherpa 模型的测试默认跳过，用环境变量打开：`KIKU_REAL_AUDIO=1`（WASAPI）、
`KIKU_REAL_FFMPEG=1`、`KIKU_SHERPA_REAL=1`（需要 `tools/sherpa-onnx` 与 `asr-bench` 里的模型；
`kiku-cli` 会转写 `136_5min.wav` 的前 30 秒）。`kiku-sherpa` 的英语、中文模型测试另需 `KIKU_MODEL_DIR`
（按 catalog 布局放好模型的目录，即 `<程序目录>\models\sherpa`），以及 `asr-bench/data/en_5min.wav`、
`zh_meeting_5min.wav`（制作方法见 `asr-bench/multilang/README.md`）；没有设置时这两项跳过。

更早的工作区测试记录（识别实现已换成进程内 sherpa-onnx）见 [Verification.md](Verification.md)。
`KIKU_SHERPA_REAL=1` 时，`kiku-app` 会把整段 `136_5min.wav`（100 ms 一块）送进本地 VAD 管线，写出带 `model` 与 `hypothesis` 的 JSON，再用 `asr-bench/common/score.py` 对 `reference_5min.txt` 打 CER。
2026-12-15 实测：CER **15.58%**（CER-kana 13.05%，23 段 final，S1/S2），墙钟 16.1 s / 音频 300 s（RTF ≈ 0.054）。快于实时送入时，段在 1 秒 partial 间隔之前就关闭，partial 可以为 0。数字见 [Verification.md](Verification.md)。

## 8. 发布

```powershell
.\scripts\publish-rust.ps1                  # Full 版
.\scripts\publish-rust.ps1 -Edition RecordingOnly
```

脚本依次构建前端和 `kiku-app`（`--target x86_64-pc-windows-gnu`），组装
`publish\KikuCaption-<版本>-<edition>-rust-x86_64-pc-windows-gnu\` 与 zip、SHA-256。包内含 `KikuCaption.exe`、
`WebView2Loader.dll`、`tools/ffmpeg`、`tools/sherpa-onnx`、`tools/azure-speech`（Azure 语音 SDK 的 `Microsoft.CognitiveServices.Speech.core.dll`，由 `scripts/fetch-azure-speech.sh` 从官方 NuGet 包取出，约 2.0 MB，压缩后约 0.85 MB）、README、用户文档与许可证；不含模型、`appsettings.json`、
会议、日志、设置和密钥。模型在「环境」页下载到 `models/sherpa`。WebView2 Runtime 由 Windows 11 自带。

## 9. 已知限制与待办

- **本地模式每次只识别一种语言**（日语、英语或中文，需事先选择），不做自动语种识别；其他语言或多语混说请用云端 API 模式。中文模型 X-ASR 能识别句中夹杂的英语。
- **Parakeet CTC 导出在约 25 秒以上的缓冲区上会变差**。实时与文件转写都按 Silero VAD 切段（`VadMaxSpeechSeconds` 默认 15 秒），不会把整段会议一次送进模型。本地模式预检因此也要求 VAD 模型。`Speech.PartialIntervalMs`（默认 1000）是未结束语音段的重识别间隔。旧文件里的 `Language`、`SilenceFinalMs`、`StableRepeatCount`、`MaxSentenceSeconds`、`MaxWaitSeconds`、`Contexts` 会被忽略，不再进入配置结构。
- **WAV 识别没有文件选择对话框**：音频页可输入路径、把文件拖进窗口或使用刚录的 WAV（未引入 dialog 插件以控制体积）。
- **流式云端识别**：不能用词典提示（服务端只收 `language`）；句子时间戳是按文字出现时刻估算的，误差约 ±0.5 s；每场会议的每次说话都按推流时长计费（含 VAD 前后各不到 1 s 的余量）；百炼官方文档建议手动模式单次会话累计音频不超过 60 s，实测一个连接持续 5 分钟以上没有问题，长会议靠 25 分钟换连接；代理设置（`Proxy`）目前不用于 WebSocket。只有百炼实现了流式，Azure / OpenAI 仍是分段。
- **窗口位置和时间线宽度都不保存**。`TimelineWidth` 已从 `settings.json` 删除；旧文件里的这个键会被忽略。

## 10. 命令行 kiku-cli

`kiku-cli` 与桌面版共用 `kiku-speech` / `kiku-sherpa` / `kiku-ai`，不启动界面。进度写到标准错误，转写结果写到标准输出或 `--out`。密钥不会打印；API Key 优先用环境变量，避免出现在进程命令行里。

```bash
# 本机识别，--language 选模型（ja / en / zh）。WAV 必须是 16 kHz、单声道、s16。其他格式先转换：
#   ffmpeg -i INPUT -ar 16000 -ac 1 -c:a pcm_s16le clip.wav
kiku-cli transcribe clip.wav --mode local --language ja --format txt --out transcript.txt
kiku-cli transcribe clip.wav --mode local --language en --format txt
kiku-cli realtime meeting.wav --language zh --seconds 300 --out rt.json
# 流式云端识别按真实时间跑一遍（需要 --use-app-settings 和 Silero VAD；JSON 里有连接数、推流秒数、句长分布）
kiku-cli --use-app-settings realtime meeting.wav --engine api --language ja --seconds 300 --out rt.json

# 不标说话人；srt / json 的说话人写法与桌面版导出相同
kiku-cli transcribe clip.wav --mode local --no-speakers --format srt

# ASR API（按 VAD 切段）。--use-app-settings 用桌面版为每个功能选的服务商、模型和 DPAPI 密钥
kiku-cli transcribe clip.wav --mode api --language ja --use-app-settings
kiku-cli test-api --use-app-settings --provider openai       # 所有功能临时改用某个服务商（ID、名称或预设 id）
kiku-cli transcribe clip.wav --mode api --use-app-settings --provider azure   # Azure 语音（只有识别和合成；翻译报“不提供这个功能”）

# 不读桌面版设置时，环境变量就是一个临时服务商：ENDPOINT 是该协议的完整请求 URL
KIKU_ASR_ENDPOINT=https://example/v1/chat/completions \
KIKU_ASR_MODEL=asr-model \
KIKU_ASR_API_KEY=... \
KIKU_ASR_AUTH_MODE=Bearer \
  kiku-cli transcribe clip.wav --mode api --language ja      # 协议默认 chat-audio（与旧版相同）
KIKU_ASR_ENDPOINT=https://api.openai.com/v1/audio/transcriptions KIKU_ASR_PROTOCOL=openai-transcriptions \
KIKU_ASR_MODEL=gpt-transcribe KIKU_ASR_API_KEY=... kiku-cli test-api --language auto

kiku-cli translate "本日の会議を始めます。" --from ja --to zh
# 带术语表和已知误识别（调 Prompt 用；省略时没有术语表，Prompt 与没有词典的桌面版一致）
kiku-cli --use-app-settings translate "来週からキリンプロジェクトでミルバスを導入します。" --from ja --to zh \
  --glossary "Kirin,Milvus" --hint "ミルバス=Milvus"

# 会前资料：本地读取 .txt / .md / .docx / .pptx，再让会议要点（纪要）API 按与桌面版相同的 Prompt 提取术语
kiku-cli --use-app-settings extract 议程.docx 资料.pptx            # 每行一个术语
kiku-cli --use-app-settings extract 议程.docx 资料.pptx --json     # 原始 JSON
kiku-cli extract 议程.docx --text-only                              # 只看本地提取出的文字，不调用 API

# 语音合成到文件（测试 TTS 设置）
kiku-cli tts "这是语音合成测试。" --out speech.wav --use-app-settings
KIKU_TTS_ENDPOINT=https://api.openai.com/v1/audio/speech KIKU_TTS_MODEL=gpt-4o-mini-tts KIKU_TTS_API_KEY=... \
  kiku-cli tts "Hello" --out hello.wav --voice alloy
# 临时 Azure 服务商：azure-* 协议自动用 Ocp-Apim-Subscription-Key 请求头，模型可不填
KIKU_TTS_ENDPOINT=https://japaneast.tts.speech.microsoft.com/cognitiveservices/v1 KIKU_TTS_PROTOCOL=azure-tts KIKU_TTS_API_KEY=... \
  kiku-cli tts "こんにちは" --out hello.wav --voice ja-JP-NanamiNeural

# 用一份字幕模拟会议中的滚动纪要（会中只追加要点，结束时再分组；会产生费用）
kiku-cli transcribe 会议.wav --mode local --language en --format json --out full.json
kiku-cli --use-app-settings minutes full.json --from 3300 --to 5100 --out run1 --trace
```

`minutes` 按字幕的结束时间模拟会议时钟：每 15 秒看一次，攒够 12 行或等满 150 秒（至少 1 行）就用快速模型追加要点，最后用纪要模型把要点分成主题（`--no-final` 跳过分组）。进度行在滚动时打印要点数，结束后打印要点数和议题数。
输出目录里是 `minutes.json`、`meeting-minutes.md`，加 `--trace` 时还有 `trace.jsonl`（每次请求的用户消息与原始回复，不含密钥）。

路径默认：运行库 `<exe 目录>/tools/sherpa-onnx`（没有则 `./tools/sherpa-onnx`），模型 `<exe 目录>/models/sherpa`。
可用 `--runtime-dir`、`--model-dir`，以及 `--model` / `--tokens` / `--vad` / `--speaker-model` 单独覆盖。
翻译的环境变量是 `KIKU_TRANSLATION_ENDPOINT`、`KIKU_TRANSLATION_MODEL`、`KIKU_TRANSLATION_API_KEY`（可选 `KIKU_TRANSLATION_AUTH_MODE`）；`extract` 用会议要点（纪要）的服务商、模型和密钥，对应 `KIKU_SUMMARY_ENDPOINT`、`KIKU_SUMMARY_MODEL`、`KIKU_SUMMARY_API_KEY`（参数 `--summary-endpoint`、`--summary-model`、`--summary-api-key`）；
ASR 另有 `KIKU_ASR_PROTOCOL`（`chat-audio` | `qwen-asr` | `openai-transcriptions` | `azure-fast-transcription` | `azure-short-audio`，参数 `--asr-protocol`）；
语音合成是 `KIKU_TTS_ENDPOINT`、`KIKU_TTS_MODEL`、`KIKU_TTS_API_KEY`、`KIKU_TTS_PROTOCOL`（`openai-speech` | `dashscope-tts` | `azure-tts`）、
`KIKU_TTS_VOICE`（参数 `--tts-endpoint`、`--tts-model`、`--tts-api-key`、`--tts-protocol`、`--voice`）。
参数优先于环境变量，环境变量优先于 `--use-app-settings`。给了 ENDPOINT 的功能是临时服务商，不沿用桌面版该功能的协议（没给协议时 ASR 用 `chat-audio`、TTS 用 `openai-speech`，与旧版一致）。
`--use-app-settings` 遇到还没迁移的旧设置时只在内存里迁移，不写桌面版的文件。标准错误会打印每个功能用的服务商名称（不打印地址和密钥）。

本地模式（`transcribe --mode local` 与 `realtime`）用 `--language ja|en|zh` 选模型（`--use-app-settings` 时默认用设置里的本地识别语言，否则 ja），英语、中文模型按 `--model-dir` 下的 catalog 布局查找；`--model` / `--tokens` 只覆盖日语 CTC。可加 `--hotwords <文件>`（每行一个术语，可带 ` :2.5`；旧格式 `热词<Tab>替换` 或 `热词 = 替换` 导入替换一栏的写法，`#` 开头为注释）和 `--hotword-score <分>`（默认日语 3.0、英语和中文 1.5）。给了热词文件时，日语走 `kiku-ctc`，英语、中文走 sherpa `modified_beam_search`；没给时都是 sherpa 贪心。`realtime` 的 JSON 里有 `language` 和 `model`。`realtime --engine api` 用桌面版语音识别服务商的流式协议（设置里是分段协议时用该预设的流式模型）；调参用环境变量 `KIKU_STREAM_COMMIT_MIN`（秒）、`KIKU_STREAM_TRAIL`（毫秒）、`KIKU_STREAM_MAX_UNITS`，`KIKU_RT_EVENTS=<文件>` 把每个字幕事件写成 JSONL（两种引擎都可用）。

## 11. API 设置（服务商与功能）

设置页「API 设置」一处配置所有云端 API。模型在 `kiku-config::api`（数据、预设、解析、迁移），请求在 `kiku-ai`
（`providers.rs` 拼 URL，`transcription.rs` / `tts.rs` 按协议组请求、解析响应），界面在 `ui/src/components/ApiSettings.svelte`。

**服务商档案**（`settings.json` 的 `ApiProviders`）：`Id`、`Preset`（`bailian` / `openai` / `azure` / `custom`）、`Name`、
`Region` 与 `WorkspaceId`（百炼用来生成地址；Azure 的 `Region` 是资源区域，如 `japaneast`，小写字母和数字，不是机密）、`AuthMode`（Bearer / ApiKeyHeader / None）与 `HeaderName`、`Proxy`、`ApiVersion`（只加在聊天请求上）、
`TimeoutSeconds`（5–600）、`MaxRetries`（0–10）、`ExactChatUrl`。**地址和 API Key 不进 settings.json**：分别是 DPAPI 密文
`secrets\provider-<id>.url` 与 `provider-<id>.key`（entropy 含服务商 id，文件改名后不能解密）。界面保存后只显示「已保存 / 未保存」与「清除密钥」。
`PrimaryProviderId` 是主服务商。

**功能**（`ApiFeatures.Asr / Translation / Summary / Tts / SpeechTranslation`）：`ProviderId`（空 = 主服务商；指向已删除的服务商时也回到主服务商）、`Model`、
`Protocol`（ASR / TTS；空 = 该服务商预设的默认协议）、`Voice`（TTS）、`MaxConcurrency`（ASR，1–8）。请求时按功能解析出服务商，
密钥按功能在每次请求时读取（`FeatureKeys`），换服务商后下一次请求就生效。一般设置页保存时不会覆盖这些字段（`save_settings` 保留当前的 API 设置）。

**地址拼接**（`kiku_ai::endpoint_url`）：Base URL + `/chat/completions`、`/audio/transcriptions`、`/audio/speech`、`/models`（服务商测试）；
DashScope 语音合成用 `/compatible-mode` 之前的部分 + `/api/v1/services/aigc/multimodal-generation/generation`。
Base URL 本身以 `/chat/completions` 结尾（旧版迁移来的完整地址，可带查询串）也可以：聊天直接用它，其他接口去掉这个后缀。
`ExactChatUrl` 表示地址是网关的完整聊天 URL（不以 `/chat/completions` 结尾），只能用于翻译和会议要点，其他功能报配置错误。

Azure 语音（`kiku_ai::azure::azure_url`）的地址由区域生成；DPAPI 里保存了资源终结点（`https://<资源名>.cognitiveservices.azure.com`，可选）时改用它的主机名：

| 用途 | 按区域 | 按资源终结点 |
|---|---|---|
| 快速转写 | `https://{region}.api.cognitive.microsoft.com/speechtotext/transcriptions:transcribe?api-version=2025-10-15` | `https://{host}/speechtotext/transcriptions:transcribe?api-version=2025-10-15` |
| 短音频识别 | `https://{region}.stt.speech.microsoft.com/speech/recognition/conversation/cognitiveservices/v1` | `https://{host}/stt/speech/recognition/conversation/cognitiveservices/v1` |
| 语音合成 | `https://{region}.tts.speech.microsoft.com/cognitiveservices/v1` | `https://{host}/tts/cognitiveservices/v1` |
| 服务商测试（音色列表） | `https://{region}.tts.speech.microsoft.com/cognitiveservices/voices/list` | `https://{host}/tts/cognitiveservices/voices/list` |
| 语音同传（Speech SDK） | `wss://{region}.stt.speech.microsoft.com/speech/universal/v2` | `wss://{host}/stt/speech/universal/v2` |

Azure 预设固定用 `Ocp-Apim-Subscription-Key: <密钥>` 认证（`kiku_ai::provider_auth`，认证方式为 None 时除外）；不发 `api-version` 以外的聊天参数，也没有 `ExactChatUrl`。

**功能与服务商的匹配**：每个预设声明自己能提供哪些功能（`Preset::supports`）。Azure 只提供语音识别、语音合成和语音同传，**不提供翻译和会议要点**。
`resolve_feature` 的顺序是：功能自己选的服务商 → 主服务商（若能提供该功能）→ 第一个能提供该功能的服务商 → 主服务商 → 第一个服务商；最后两步得到的服务商不能提供该功能时，
设置为「不可用」并提示另选服务商。功能里保存的协议属于别的服务商类型时（例如换成 Azure 后仍是 `qwen-asr`），回到该预设的默认协议。界面的服务商下拉框只列出能提供该功能的服务商。

**协议**

| 功能 | 协议 id | 请求 | 词典 / 提示 |
|---|---|---|---|
| 语音识别 | `chat-audio` | 聊天接口，system 为转写规则，user 为说明文字 + `input_audio`（base64 WAV，`format: wav`）；与旧版相同 | 说明文字里列出词典显示形式 |
| 语音识别 | `qwen-asr` | 聊天接口：user 只有 `input_audio.data = "data:audio/wav;base64,…"`；词典放在 system 消息（上下文）；语言非 auto 时顶层 `asr_options: {language}`（相当于 SDK 的 `extra_body`）；不发 `max_tokens`/`temperature` | system 上下文 |
| 语音识别 | `openai-transcriptions` | multipart：`file`（segment.wav）、`model`、`response_format=json`、`language`（非 auto 且模型不是 `gpt-transcribe*`）、`prompt`；返回 `{"text"}` | `prompt` |
| 语音合成 | `openai-speech` | JSON `{model, input, voice, response_format: "wav"}` → 音频 | — |
| 语音合成 | `dashscope-tts` | JSON `{model, input: {text, voice}}` → `output.audio.url`（有效 24 小时，**不带密钥**下载，同一代理）；`output.audio.data` 非空时直接用 | — |
| 语音识别 | `qwen-asr-realtime` | 流式：DashScope 实时 WebSocket（`wss://{host}/api-ws/v1/realtime?model=…`，host 由 Base URL 推出），只用于实时字幕，见 §4「流式云端识别」 | 不支持（只进纪要和翻译的术语表） |
| 语音识别 | `azure-fast-transcription` | multipart：`audio`（segment.wav）+ `definition`（JSON）：语言非 auto 时 `locales: ["ja-JP"]`，auto 时不写 `locales`（多语言语种识别）；`profanityFilterMode: "None"`；返回 `combinedPhrases[].text` | `definition.phraseList.phrases`（最多 500 条） |
| 语音识别 | `azure-short-audio` | 原始 WAV，`Content-Type: audio/wav; codecs=audio/pcm; samplerate=16000`，查询串 `language=ja-JP&format=simple`；返回 `RecognitionStatus` / `DisplayText`；**最长 60 秒，必须指定语言**（auto 报配置错误） | 不支持 |
| 语音合成 | `azure-tts` | SSML `<speak><voice name="…">文本</voice></speak>`（文本做 XML 转义，`xml:lang` 取音色名的前缀），`X-Microsoft-OutputFormat: riff-24khz-16bit-mono-pcm`、`User-Agent: KikuCaption` → WAV | — |
| 语音同传 | `azure-speech-translation` | Speech SDK 原生语音翻译（`TranslationRecognizer`），见 §12 与 [PushToTalk.md](PushToTalk.md) | — |

聊天请求的体有两种：OpenAI 预设用 `max_completion_tokens` 且不发 `temperature`/`top_p`（GPT-5 系列拒绝 `max_tokens` 与非默认采样）；其他服务商与旧版相同。
所有协议都要求 HTTPS（流式识别为 WSS）、响应大小上限、错误只记 de-identified 的 code；字幕段最长 120 秒（16 kHz WAV 120 秒约 3.8 MB）。
语言检测、翻译目标 = 界面语言等行为在协议之外，与之前相同；字幕不做任何词典替换。

**预设**（2026-12-15 核对；页面无法直接访问的部分来自搜索引擎对官方文档的摘录，已在下表注明）

| 预设 | Base URL | 语音识别 | 翻译 | 会议要点 | 语音合成 |
|---|---|---|---|---|---|
| 阿里云百炼（通义） | 北京 `https://dashscope.aliyuncs.com/compatible-mode/v1`；新加坡 `https://dashscope-intl.aliyuncs.com/compatible-mode/v1`；弗吉尼亚 `https://dashscope-us.aliyuncs.com/compatible-mode/v1`；填业务空间 ID 时 `https://{WorkspaceId}.cn-beijing.maas.aliyuncs.com/compatible-mode/v1` / `…ap-southeast-1.maas…` | 流式 `qwen-asr-realtime`，`qwen3-asr-flash-realtime`（新设置默认）；分段 `qwen-asr`，`qwen3-asr-flash`（文件转写、按键同传总用它） | `qwen-flash`（备选 qwen-plus、qwen-turbo、qwen3-max） | `qwen-plus` | `dashscope-tts`，`qwen3-tts-flash`，音色 `Cherry` |
| OpenAI (ChatGPT) | `https://api.openai.com/v1` | `openai-transcriptions`，`gpt-transcribe`（备选 gpt-4o-mini-transcribe、gpt-4o-transcribe） | `gpt-5.4-mini` | `gpt-5.4-mini` | `openai-speech`，`gpt-4o-mini-tts`，音色 `alloy`（共 13 个：alloy、ash、ballad、coral、echo、fable、nova、onyx、sage、shimmer、verse、marin、cedar） |
| Azure AI Speech | 由区域生成（见上表），或填资源终结点 | `azure-fast-transcription`（备选 `azure-short-audio`），不需要模型 | 不提供 | 不提供 | `azure-tts`，音色 `en-US-AvaMultilingualNeural`（可改任意神经音色名） |
| 自定义 OpenAI 兼容 | 自填 | `chat-audio`，模型自填 | 自填 | 自填 | `openai-speech`，自填 |

Azure 预设的语音同传：协议 `azure-speech-translation`，音色留空 = 按目标语言选默认音色（ja → `ja-JP-NanamiNeural`、en → `en-US-AvaNeural`、zh → `zh-CN-XiaoxiaoNeural`，其他见 `kiku_ai::azure::default_voice`）。
语言映射（`azure_locale`）：`ja` → `ja-JP`、`en` → `en-US`、`zh` → `zh-CN`、`zh-Hant` → `zh-TW` 等；同传的翻译目标用 Translator 代码（`zh` → `zh-Hans`）。

来源与说明：

- Azure AI Speech（2026-12-16 访问）：
  <https://learn.microsoft.com/en-us/azure/ai-services/speech-service/fast-transcription-create>（`transcriptions:transcribe`、`api-version=2025-10-15`、multipart `audio` + `definition`、不写 `locales` 时做语种识别、`phraseList`、`combinedPhrases`）、
  <https://learn.microsoft.com/en-us/azure/ai-services/speech-service/rest-speech-to-text-short>（短音频接口、60 秒上限、不支持语种识别、`format=simple` 的字段）、
  <https://learn.microsoft.com/en-us/azure/ai-services/speech-service/rest-text-to-speech>（SSML、`X-Microsoft-OutputFormat`、必须带 `User-Agent`、音色列表接口）、
  <https://learn.microsoft.com/en-us/azure/ai-services/speech-service/language-support?tabs=tts>（默认音色名）、
  <https://learn.microsoft.com/en-us/azure/ai-services/speech-service/speech-translation>、<https://learn.microsoft.com/en-us/azure/ai-services/speech-service/how-to-translate-speech>
  （`SpeechTranslationConfig` 的目标语言与 `VoiceName` 合成、语种识别需要 `wss://{region}.stt.speech.microsoft.com/speech/universal/v2`，用 `FromEndpoint`）、
  <https://learn.microsoft.com/en-us/azure/ai-services/speech-service/speech-sdk>。Speech SDK 的 C API 签名取自 NuGet 包 `Microsoft.CognitiveServices.Speech` 1.53.1 的
  `build/native/include/c_api` 头文件。**本机没有 Azure 密钥，以上请求都没有做过真实调用**，只有请求构造与解析的单元测试；请用「测试」按钮确认。
- **DeepSeek 预设已移除**（2026-12-16，用户决定）。旧版保存的 `Preset: "deepseek"` 档案在读取时改成 `custom`（地址和密钥不变；名称为空时填 “DeepSeek”）：
  DeepSeek 的聊天接口兼容 OpenAI，翻译和会议要点照常可用。`deepseek-asr` / `deepseek-tts` 协议 id 在读取时清空（TTS 同时清空音色），
  该功能回到自定义预设的默认协议（`chat-audio` / `openai-speech`），因为没有模型而显示「未就绪」，需要用户另选服务商或填写模型
  （`ApiFeatures::drop_unknown_protocols`，测试 `saved_deepseek_profiles_load_as_custom_and_drop_their_protocols`）。
- 阿里云百炼：<https://help.aliyun.com/en/model-studio/base-url>（三个地域的兼容模式地址；业务空间专属域名；API Key 按地域区分）、
  <https://help.aliyun.com/en/model-studio/qwen-asr-api-reference>（`qwen3-asr-flash` 走兼容模式 `chat/completions`，音频放 `input_audio.data`，`asr_options` 不是 OpenAI 标准参数、用 `extra_body` 传）、
  <https://help.aliyun.com/en/model-studio/qwen-tts-api>（`qwen3-tts-flash` 走 DashScope 原生 `multimodal-generation/generation`，`output.audio.url` 有效 24 小时，**没有** OpenAI 兼容的 `/audio/speech`）、
  <https://help.aliyun.com/zh/model-studio/machine-translation>（`qwen-mt-*` 不接受 system 消息，要用 `translation_options`）。
  这些页面在本机网络下无法直接打开，内容来自搜索结果中的官方文档摘录。未能确认的细节：`input_audio.data` 用 data URL（按文档“支持 Base64”的通常写法）、
  词典放 system 消息做上下文增强、`asr_options.language` 的取值；`Cherry` 以外的音色名。请用界面的「测试」按钮确认。
  因为 `qwen-mt-*` 需要专用参数，翻译预设用通用模型 `qwen-flash`，没有接入 qwen-mt。
- OpenAI：<https://developers.openai.com/api/docs/guides/speech-to-text>、<https://developers.openai.com/api/docs/guides/text-to-speech>、
  <https://developers.openai.com/api/docs/models/gpt-5.4-mini>、<https://developers.openai.com/api/docs/deprecations>。同样只能通过搜索结果读取：
  `gpt-4o-transcribe` / `gpt-4o-mini-transcribe` / `whisper-1` 已弃用，**2027-02-26 停用**，替代是 `gpt-transcribe`（文件）/ `gpt-live-transcribe`（实时）；
  gpt-4o 系列转写只支持 `response_format=json`；`gpt-transcribe` 用 `languages` 列表代替 `language`（所以对它不发 `language`）；
  `tts-1`、`tts-1-hd`、`gpt-4o-mini-tts` 已弃用，**2027-01-06 停用**，官方建议改用 Realtime API（`/audio/speech` 不支持其替代模型），到时 OpenAI 的语音合成需要另做 Realtime 适配；
  `gpt-5.4-mini` 支持 Chat Completions，默认快照 `gpt-5.4-mini-2026-03-17`。

**迁移**（`kiku_config::api::migrate_legacy`，启动时执行一次，`ApiSettingsVersion` 0 → 1）：

1. 读取旧的翻译设置（`translation.endpoint` / `translation.key`，没有保存过地址时用 `appsettings.json` 里仍可能存在的 `Translation.Endpoint`、`Model`、`ApiVersion`；随包样例不再写这三项）和 ASR 设置（`asr.endpoint` / `asr.key` 与 `AsrApi*` 字段）。
2. 两者地址（忽略末尾 `/` 和大小写）、密钥、认证方式与请求头、代理、api-version 都相同 → 合成一个服务商，超时和重试取两者较大值；否则各建一个。地址按域名识别预设（百炼并识别地域）；
   地址不以 `/chat/completions` 结尾时设 `ExactChatUrl`。
3. 翻译和会议要点用翻译的服务商与模型（会议要点以前就用翻译的 API），语音识别用 ASR 的服务商、模型、并发，协议固定 `chat-audio`（与旧版行为相同）；主服务商是翻译的（没有时是 ASR 的）。
4. 写 `provider-<id>.url/.key`，第一次迁移时把 `settings.json` 复制为 `settings.json.pre-api-providers.bak`（已存在则不覆盖），再保存新设置。
   保存时不再写回 `Translation*`（除仍在用的 `TranslationEnabled`）和 `AsrApi*`，所以迁移后的 `settings.json` 里这些键消失。备份文件仍是迁移前的原文。旧密钥文件不删除，旧版本可以从备份和密钥文件读取；解不开的旧密钥文件保留原样，对应服务商没有密钥，日志记下文件名。迁移失败时不改动任何设置，下次启动再试。
5. `kiku-cli --use-app-settings` 遇到未迁移的设置只在内存中迁移。

**测试按钮**：服务商「测试」= 带密钥 `GET {base}/models`（404/405 视为可达）；功能「测试」先保存当前选择，然后：语音识别发 1 秒 440 Hz 测试音、
翻译翻一句固定例句、会议要点发一行固定提示、语音合成合成一句固定短句并在界面播放。都不发送会议内容。
语音同传：协议 `qwen-livetranslate` 时只检查已保存的模型和非空密钥（认证方式不是 None），再用上面的服务商探测看地址是否可达，不发送语音；协议 `pipeline` 时按识别、翻译、语音合成的顺序复用那三项测试；
协议 `azure-speech-translation` 时先加载 Speech SDK（缺少时报 `AzureComponent`，加载失败报 `AzureRuntime`），用同一个 Azure 资源的语音合成把一句固定例句（源语言）合成出来，
再送进按键同传用的同一个引擎，返回识别文字 → 译文和合成的译文语音并在界面播放。Azure 服务商的「测试」是带密钥 `GET voices/list`。

## 12. 按键同传（配置与安装命令）

会话、热键和播放在 `kiku-voice` 与 `kiku-app/src/voice.rs`。这一侧负责配置、设备枚举和安装。设计见 [PushToTalk.md](PushToTalk.md)。

**`settings.json`（PascalCase，缺字段用默认值，旧文件仍能读）**

| 字段 | 类型 | 默认 | 校验 |
|---|---|---|---|
| `VoiceInstalled` | bool | false | 本程序里的安装标记。为 false 时同时把 `VoiceEnabled` 写成 false 并调用 `voice::shutdown` |
| `VoiceEnabled` | bool | false | 开关。未安装时界面不允许打开 |
| `VoiceHotkey` | string | `Ctrl+Alt+Space` | 组合键文本 |
| `VoiceSourceLanguage` | string | `auto` | |
| `VoiceTargetLanguage` | string | `auto` | 新安装的默认。`en` / `ja` / `zh` 原样使用。`auto` 在每一句开始时解析：会议进行中用该会议的识别语言，否则用当前字幕模式在首页选的语言（API 为 `RecognitionLanguage`，本地为 `LocalRecognitionLanguage`）。解析结果是 `auto` 或不在 en/ja/zh 里时用英语。已保存的具体语言不会被改成 `auto`。旧文件里的 `VoiceCancelHotkey` 仍能读入，保存时不再写回 |
| `VoiceMicrophoneDeviceId` | string | `""` | 空 = 跟随 `MicrophoneDeviceId`，再否则默认麦克风 |
| `VoiceOutputDeviceId` | string | `""` | 空 = 名称含 “CABLE Input” 的播放设备 |
| `VoiceMonitorDeviceId` | string | `""` | 空 = 不监听 |
| `VoiceMonitorVolume` | number | 0.6 | 0..=1；非有限值在读取时回到 0.6 |
| `VoicePassthrough` | bool | true | 未按键时原声直通 |
| `VoiceWriteToCaptions` | bool | true | 写入会议字幕，说话人 id `voice-me` |
| `VoicePreRollMs` | number | 300 | 0..=1000 |
| `VoiceMinHoldMs` | number | 300 | 0..=2000 |
| `VoiceMaxHoldSeconds` | number | 60 | 5..=300 |

`ApiFeatures.SpeechTranslation` 仍是普通的 `FeatureSettings`（`ProviderId` / `Model` / `Protocol` / `Voice`）。`Protocol` 是 `qwen-livetranslate`、`pipeline` 或 `azure-speech-translation`（`VoiceProtocol`）。百炼预设：模型 `qwen3.5-livetranslate-flash-realtime`，候选再加 `qwen3.8-livetranslate-flash-realtime`，音色 `Tina`。OpenAI、自定义预设的协议是 `pipeline`。
Azure 预设是 `azure-speech-translation`（Speech SDK 原生语音翻译，运行库 `<exe 目录>/tools/azure-speech`，见 `kiku_voice::azure`）；**Azure 没有流水线回退**，缺少运行库时环境页显示 `azure-component`。空的 `ProviderId` 回落主服务商。`ApiSettingsVersion` 仍是 1，不因此再迁移一次。

**播放设备**（`kiku-audio`，`RenderDevice`，camelCase）：`render_devices()` 列出已启用的输出端点；`find_vb_cable_input()` 找名称含 “CABLE Input” 的那个；`vb_cable_output_present()` 看采集端点里有没有 “CABLE Output”。

**本侧 Tauri 命令**（`voice_setup.rs`，camelCase）：

| 命令 | 作用 |
|---|---|
| `voice_setup_status` | `{ installed, enabled, vbCableInstalled, vbCableDeviceName, cableOutputPresent, providerReady, providerMessage }`。`providerMessage` 在未就绪时是 `no-provider` / `no-key` / `no-model` / `bad-config` / `azure-component` / `pipeline-asr` / `pipeline-translation` / `pipeline-tts` |
| `voice_install_vbcable` | 从 `https://download.vb-audio.com/Download_CABLE/VBCABLE_Driver_Pack46.zip` 下载（页面 [vb-audio.com/Cable](https://vb-audio.com/Cable/) 上的 “New Package”，2026-12-16 核对；只接受仍落在 `download.vb-audio.com` 的 HTTPS），解压到临时目录，用 `ShellExecuteW` 的 `runas` 启动 `VBCABLE_Setup_x64.exe`。不打包驱动。临时目录留给安装程序，不在命令返回时删除 |
| `voice_set_installed` | 写 `VoiceInstalled`；`false` 时同时 `VoiceEnabled=false` 并 `voice::shutdown` |
| `render_devices` | `Vec<RenderDevice>` |

运行时命令（`voice_enable`、`voice_disable`、`voice_reload`、`voice_status`、`voice_test`）和 `voice` 事件由会话模块注册。界面保存一般设置后会调用 `voice_reload`；命令还不存在时保存仍然成功。关闭同传或退出时取消进行中的句子；没有单独的清空队列命令。`LoadRecentOnStartup` 仍能从旧 `settings.json` 读入，保存时不再写回，启动时也不再打开最近的会议。
