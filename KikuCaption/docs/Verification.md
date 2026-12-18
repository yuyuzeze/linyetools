# 验证记录

## 2026-12-12 自动测试

| 命令 | 结果 |
|---|---|
| `scripts/cargo-ucrt.sh test --workspace --exclude kiku-asr --exclude kiku-worker` | 133 通过，0 失败 |
| kiku-asr + kiku-worker（打补丁的 whisper-rs-sys，`--release`，见 [Rust.md](Rust.md) §7） | 12 通过，0 失败 |
| `scripts/cargo-ucrt.sh clippy --no-deps --workspace --exclude kiku-asr --exclude kiku-worker --tests -- -D warnings` | 无告警（本次修正 kiku-storage 6 处 lint） |
| `npm run check`（svelte-check） | 0 错误 0 警告 |
| `npm run build` | 成功（JS 236 KB / gzip 73 KB） |

各 crate 测试数：kiku-app 9（本次新增：视图映射、开始会议选项、实时 API 设置、WAV 工具）、kiku-ai 15、kiku-audio 6、
kiku-components 25、kiku-config 9、kiku-core 17、kiku-recording 11、kiku-speech 28、kiku-storage 13、kiku-asr 6、kiku-worker 6。
真实设备/程序测试（`KIKU_REAL_AUDIO`、`KIKU_REAL_FFMPEG`、`KIKU_REAL_WORKER`）本次**未开启**。
这是当天的记录：其中的 kiku-asr / kiku-worker 与 whisper 补丁命令已经不再用于当前产品，现行命令见文末与 [Rust.md](Rust.md)。

## 2026-12-12 构建与启动

- `scripts/publish-rust.ps1`：成功，发布目录 35.6 MB、zip 14.08 MB，不含模型。
- 发布目录中的 `KikuCaption.exe` 启动正常，主窗口显示，主进程工作集约 39 MB。
- 界面各功能（会议、翻译、浮窗、回放、摘要、校正、音频工具）**尚未逐项人工验证**，进入问题修复阶段时逐项记录。

## 2026-12-12 移除 C# 工程后复测

删除 `src/`、`tests/` 等 C# 工程，默认配置样例移到 `rust/crates/kiku-config/appsettings.json`，界面文案合并为单一的
`strings.ts`，环境检查去掉 “.NET 运行环境” 项后：工作区测试 133 通过 0 失败，clippy `--all-targets -D warnings` 无告警，
svelte-check 0 错误。

## 2026-12-14 两种字幕模式：kiku-cli

| 命令 | 结果 |
|---|---|
| `scripts/cargo-ucrt.sh test -p kiku-cli` | 17 通过，0 失败（库内 16，`local_transcribe` 1；未设 `KIKU_SHERPA_REAL` 时该测试跳过并仍计为通过） |
| `scripts/cargo-ucrt.sh clippy --no-deps -p kiku-cli --tests -- -D warnings` | 无告警 |
| `KIKU_SHERPA_REAL=1` 下 `transcribe --mode local`（`136_5min.wav` 前 30 秒，debug 构建 + sherpa-onnx 2.0.4 发行 DLL） | 通过。4 段，CLI 计时 4.8 s（测试进程 5.4 s）。样例：`[00:00:00] [S1] 今日はですね…`、`[00:00:16] [S2] 今井智晃と申します` |

工作区合计测试数待协调者在 `kiku-app` 接线完成、并移除旧识别 crate 后复测。本次只测 `kiku-cli`。

命令行用法见 [Rust.md](Rust.md) 第 10 节与 [UserGuide.md](UserGuide.md)「命令行 kiku-cli」。

## 2026-12-15 本地 VAD 实时管线

本地 CTC 不再做“稳定前缀 + 12 秒截断”。Silero VAD 切段，闭合的段解码一次得到 final；未闭合的段大约每 1 秒用最新音频重解码一次作为 partial，段闭合后的 partial 丢弃。停止时 flush VAD，并在超时内等已经开始的 final。

整段 `asr-bench/data/136_5min.wav`（300.0 s，16 kHz）按 100 ms 一块送进 `CaptionEngine::Local`（Parakeet-ja CTC int8、Silero VAD、CAM++ 说话人，模型未复制）。debug 构建，sherpa-onnx 2.0.4。结果 JSON：`%LOCALAPPDATA%\msys64\tmp\kiku-local-vad-5min.json`（MSYS 的临时目录），含 `model` 与 `hypothesis`，再用 `asr-bench/common/score.py` 对照 `reference_5min.txt`。

| 项 | 实测 |
|---|---|
| CER | **15.58%**（S82 D188 I52，参考 2067 字，fixed）。独立评测里同一模型按 VAD 段约为 15.9% |
| CER-kana | 13.05% |
| final | 23 段，末段结束时间覆盖 5 分钟文件，带 S1/S2 |
| partial | 0。音频快于实时送入，段在 1 秒间隔之前就关闭 |
| 墙钟 / RTF | 16.1 s / 300.0 s，RTF ≈ 0.054。最后一段推理 1297 ms，该段 RTF 0.085 |
| final 延迟 | 平均 5975 ms。这是整段音频尽快灌入后的排队时间，不是按真实时钟播放时的延迟 |
| 模型加载 | 12.95 s（debug） |

样例 final：

- `[0.29-15.64] S1` 今日はですね今井さんをゲストにお呼びして…
- `[16.39-17.93] S2` 今井智晃と申します
- `[18.44-23.53] S2` 現在サンフランシスコに住んでおりまして…

| 命令 | 结果 |
|---|---|
| `KIKU_SHERPA_REAL=1 scripts/cargo-ucrt.sh test -p kiku-app local_vad_captions_match_the_bench_cer` | 通过（上表） |
| `scripts/cargo-ucrt.sh test --workspace` | 217 通过，0 失败。未设 `KIKU_SHERPA_REAL` / `KIKU_REAL_AUDIO` / `KIKU_REAL_FFMPEG`，对应真实设备与整文件测试跳过并仍计为通过 |
| `scripts/cargo-ucrt.sh clippy --no-deps --workspace --tests -- -D warnings` | 无告警 |
| `cd rust/ui && npm run check` | 0 错误 0 警告 |
| `cd rust/ui && npm run build` | 成功（JS 253.19 KB / gzip 77.43 KB） |
| `scripts/cargo-ucrt.sh build --release -p kiku-app` | 成功（1 m 45 s） |

各 crate 测试数：kiku-ai 34（库 27 + `queue` 7）、kiku-app 13、kiku-audio 6、kiku-cli 17、kiku-components 28、kiku-config 14、kiku-core 21、kiku-recording 11、kiku-sherpa 26（库 20 + `real` 6）、kiku-speech 32、kiku-storage 15。

## 2026-12-15 发布体积与本地字幕实时延迟

`scripts/publish-rust.ps1 -Edition Full`。默认的 `publish/` 里已有一份正在运行的 `KikuCaption.exe`，锁住了 `Meetings\kikucaption.db`，清理阶段失败。改用 `-OutputRoot publish/run-20261215` 后成功。模型目录不存在，脚本报 Models 0 MB。

| 项 | 大小 |
|---|---|
| zip | **20.28 MB**（21,267,460 字节）。SHA-256 `B9797EAA07996054EA86A776299821F56728A6C78ED1C3ABD5398B8D7E682000` |
| 解包 | **52.37 MB**（13 个文件） |
| `KikuCaption.exe` | 10.99 MB |
| `WebView2Loader.dll` | 0.15 MB |
| `tools/sherpa-onnx/onnxruntime.dll` | 16.97 MB |
| `tools/sherpa-onnx/sherpa-onnx-c-api.dll` | 5.01 MB |
| sherpa-onnx 目录合计 | 21.99 MB |
| `tools/ffmpeg/ffmpeg.exe` | 9.70 MB |
| `tools/ffmpeg/ffprobe.exe` | 9.50 MB |
| ffmpeg 目录合计 | 19.20 MB |
| 文档与许可证 | 约 0.02 MB |

运行时下载、不打进安装包的模型（`kiku-components` 目录里的字节数，与实际下载文件一致）：

| catalog id | 字节 | MiB |
|---|---|---|
| `parakeet-tdt_ctc-0.6b-ja` | 655,571,161（`model.int8.onnx` 655,542,604 + `tokens.txt` 28,557） | 625.10 |
| `silero-vad` | 643,854 | 0.61 |
| `speaker-campplus` | 28,281,139 | 26.97 |

本地字幕实时延迟：release 的 `kiku-cli realtime`。音频是 `testdata\136.mp3` 的前 5 分钟，用 MSYS2 UCRT64 的 ffmpeg 转成 16 kHz 单声道 WAV（`tools/ffmpeg` 是精简构建，没有 mp3 解码器）。模型在仓库外的 `testdata\kiku-models\sherpa`，按目录布局放置，SHA-256 与 catalog 一致。管线与桌面版相同：`CaptionEngine::Local`、Silero VAD（阈值 0.5、最短静音 500 ms、最短语音 250 ms、最长 15 s）、Parakeet-ja CTC、CAM++ 说话人，`num_threads = 4`，partial 间隔 1 s。送音频按 `SessionMixer`：20 ms 一帧、256 槽、满了丢块，墙钟对齐。结果 JSON：`testdata\kiku-models\rt-latency.json`。

| 延迟 | n | p50 | p90 | max |
|---|---|---|---|---|
| final（VAD 段结束 → Final 事件） | 23 | **1007.7 ms** | **1422.5 ms** | **1461.8 ms** |
| 首个 partial（段起点 → 第一条 partial） | 23 | **665.8 ms** | **1194.6 ms** | **1473.8 ms** |
| partial 间隔 | 258 | 1051.1 ms | 1183.3 ms | 1536.2 ms |

| 项 | 实测 |
|---|---|
| CER | **15.58%**（S82 D188 I52，参考 2067 字，假设 1931 字）。与当天尽快灌入的验收测试错误数相同。规范化与 `asr-bench/common/score.py` 一致（NFKC、去标点/符号/空白）。本次进程在 MSYS PATH 里找不到 Python，JSON 里 `score` 为 null，CER 是事后用同一规则对这份 hypothesis 计算的 |
| CER-kana | 未重算（系统 Python 没有 pykakasi，asr-bench 的 venv 已不在）。错误数与上一轮相同 |
| RTF | 墙钟 300.8 s / 音频 300.0 s，收尾 0.8 s。进程 CPU 时间 1112.9 s，CPU RTF = 3.7（多核合计，不是“比实时慢 3.7 倍”）。配置线程 4，进程峰值 34 线程，逻辑 CPU 16。模型加载 4.94 s |
| 丢弃 | 送入 4,800,000 样本，丢弃 0。队列最深 5 块（约 100 ms），送音频最多晚 43.7 ms。管线 `failed_segment_count` 0，`audio_discarded_seconds` 0，跳过的 partial tick 3。已定稿音频 289.4 s，其余是段外静音 |

final 的 p50 约 1.0 s，其中包含 VAD 要等的约 500 ms 静音；管线自己记的 final 平均延迟（段已闭合、入队之后）是 686 ms。没有发现丢音频或队列落后。

| 命令 | 结果 |
|---|---|
| `scripts/publish-rust.ps1 -OutputRoot publish/run-20261215` | 成功（上表） |
| `scripts/cargo-ucrt.sh run --release -p kiku-cli -- realtime … --seconds 300` | 成功（上表） |
| `scripts/cargo-ucrt.sh test --workspace` | 221 通过，0 失败。未设 `KIKU_SHERPA_REAL` / `KIKU_REAL_AUDIO` / `KIKU_REAL_FFMPEG`，真实设备与整文件测试跳过并仍计为通过 |
| `scripts/cargo-ucrt.sh clippy --workspace --all-targets -- -D warnings` | 无告警 |

各 crate 测试数：kiku-ai 34、kiku-app 13、kiku-audio 6、kiku-cli 21（库 20 + `local_transcribe` 1）、kiku-components 28、kiku-config 14、kiku-core 21、kiku-recording 11、kiku-sherpa 26、kiku-speech 32、kiku-storage 15。

## 2026-12-15 浮窗、停止、识别语言与翻译目标

浮窗的显示/隐藏/回放改为异步命令，避免在 Windows 上创建或关闭窗口时卡住主线程。拖动和缩放改由浮窗页面在鼠标按下时调用 `startDragging` / `startResizeDragging`。鼠标穿透默认关闭，托盘菜单和设置页都可以关掉。停止会立刻把会话标成「停止中」，混音器的停止放到阻塞线程，托盘的开始/停止随状态启用。校正版字幕（按钮、会后自动校正、相关命令和导出）已删除；旧的 `AutoCorrectAfterMeeting` 字段仍能被设置文件忽略并加载。API 模式新设置的识别语言默认是 `auto`，本地模式仍固定日语。翻译目标改为当前界面语言，与该句语言相同时不翻译。

| 命令 | 结果 |
|---|---|
| `scripts/cargo-ucrt.sh test --workspace` | 225 通过，0 失败。未设 `KIKU_SHERPA_REAL` / `KIKU_REAL_AUDIO` / `KIKU_REAL_FFMPEG`，真实设备与整文件测试跳过并仍计为通过 |
| `scripts/cargo-ucrt.sh clippy --workspace --all-targets -- -D warnings` | 无告警 |
| `cd rust/ui && npm run check` | 0 错误 0 警告 |
| `scripts/publish-rust.ps1 -Edition Full -OutputRoot publish/run-20261215b` | 成功。未改动正在运行的 `publish/run-20261215` |

各 crate 测试数：kiku-ai 35（库 28 + `queue` 7）、kiku-app 14、kiku-audio 6、kiku-cli 22（库 21 + `local_transcribe` 1）、kiku-components 28、kiku-config 16、kiku-core 24、kiku-recording 11、kiku-sherpa 26、kiku-speech 28、kiku-storage 15。

发布目录 `publish/run-20261215b/KikuCaption-0.1.0-full-rust-x86_64-pc-windows-gnu`（52.3 MB），zip 20.27 MB，SHA-256 `72BD3188476B9CAB20771D6DEEE18EA4D3F866A75B1F7AD96CBCEF087242066A`。界面构建 JS 253.43 KB / gzip 77.67 KB。随后把 `testdata\kiku-models\sherpa` 复制到该目录的 `models\sherpa`（约 652.8 MB，含 Parakeet、Silero VAD、说话人模型），未启动程序。浮窗拖动、缩放、停止按钮和穿透开关需要在这台机器上打开新目录里的 `KikuCaption.exe` 手工确认。

## 2026-12-15 本地模式热词（kiku-ctc）

本地字幕在日语词典有热词时改用 `kiku-ctc`（ort + CTC 前缀束搜索 + 热词图），与 sherpa 共用同一个 `onnxruntime.dll`。LLM API 模式不变。设计与取舍见 `asr-bench/hotwords/research/REPORT.md`。

| 命令 | 结果 |
|---|---|
| `scripts/cargo-ucrt.sh test --workspace` | 253 通过，0 失败（kiku-ctc 24，含 fbank 与 knf 对照、固定 log-prob 的解码金样、负对照、“半个热词吞掉整句”回归、热词图 5 项；kiku-sherpa 27、kiku-speech 29、kiku-cli 24） |
| `scripts/cargo-ucrt.sh clippy --workspace --all-targets -- -D warnings` | 无告警 |
| `KIKU_SHERPA_REAL=1 … test --release -p kiku-ctc --test real` | 通过。sherpa 先加载，ort 用同一 DLL；同进程 sherpa VAD 与 sherpa CTC 正常。`今井智晃と申します` → 加热词后 `今井智章と申します`。15 s 段：sherpa 贪心 663 ms、ort 贪心 668 ms、ort 热词束搜索 662 ms（束搜索本身约 40 ms） |
| `scripts/publish-rust.ps1 -Edition Full -OutputRoot publish/run-20261215c` | 成功，53.5 MB，zip 20.75 MB，SHA-256 `132751CEF65DB028D616C8EB03374F9331A588945C93A8AA2389917DA45E4040`；随后复制 `testdata\kiku-models\sherpa` 到 `models\sherpa`（652.8 MB），未启动程序 |

`kiku-cli transcribe --mode local --no-speakers`（release，136_5min.wav，`hotwords_136.txt` 12 词；负对照为 `hotwords_negative.txt`）。墙钟 RTF 含模型加载：

| 配置 | CER | 热词召回 | 误插入 | 墙钟 RTF | 峰值内存 |
|---|---|---|---|---|---|
| sherpa 贪心 | 15.58% | 4/19 | 0 | 0.056 | 879 MB |
| kiku-ctc，分 3.0 | **14.56%** | **11/19** | 1（DNA 多 1 次） | 0.056 | 882 MB |
| kiku-ctc，分 2.0 | 14.66% | 9/19 | 0 | 0.059 | 884 MB |
| kiku-ctc，负对照词表 | 15.43% | — | 1（OCR） | 0.057 | 882 MB |

会议「帳票」片段（`chohyo_snippets.json`，`hotwords_chohyo.txt`）：召回 sherpa 6/14 → kiku-ctc 7/14，误插入 0/0；CER 00m10 20.09→19.18%、34m40 64.63→67.07%、101m40 72.77→73.30%（后两段参考只覆盖部分内容，CER 偏高，主要看召回）。

`kiku-cli realtime … --seconds 300`（说话人开启）：

| 配置 | CER | final p50 / p90 / max | 首个 partial p50 | CPU RTF | 跳过 partial | 峰值内存 |
|---|---|---|---|---|---|---|
| sherpa 贪心 | 15.58% | 1063 / 1252 / 1712 ms | 700 ms | 3.5 | 2 | 1023 MB |
| kiku-ctc 热词 | 14.56% | 1156 / 1756 / 2128 ms | 998 ms | 3.6 | 3 | 1002 MB |

丢弃样本均为 0。热词开启后 final 的 p90 多约 0.5 s；单次运行，存在 CPU 争用波动。

## 2026-12-15 词典「热词 + 替换」

词典条目增加可选的替换（`ジェミニ` → `Gemini`）。本地模式的 partial/final 和 API 模式的结果都按词典替换；API 提示词改为发送显示形式，不再带 ` :分数`。旧的 `dictionaries.json` 照常读入。

| 命令 | 结果 |
|---|---|
| `scripts/cargo-ucrt.sh test --workspace` | 266 通过，0 失败（新增：kiku-core 替换引擎 6 项、条目解析/校验/显示形式 4 项；kiku-config 替换读写；kiku-speech API 上下文与预热会话 final 的替换；kiku-ai 提示词去掉分数；kiku-cli 热词文件格式） |
| `scripts/cargo-ucrt.sh clippy --workspace --all-targets -- -D warnings` | 无告警 |
| `cd rust/ui && npm run check` | 0 错误 0 警告 |
| `kiku-cli transcribe --mode local --hotwords asr-bench/hotwords/hotwords_136.txt`（136_5min） | 与上一节逐字相同：CER 14.56%，召回 11/19 |
| 同一词表，只把 `DNA`、`深掘りFM` 改成 `DNA = DNA`、`深掘りFM = 深掘りFM` | 解码不变，输出只差 `dna`→`DNA`、`深掘りfm`→`深掘りFM`（CER 14.56%，召回 11/19） |
| `--hotwords asr-bench/hotwords/hotwords_136_display.txt`（另加 `ai`/`cto`/`vr` 和 ジェミニ、クロード、チャットGPT 等 AI 名称及替换） | 输出出现 AI ×2、CTO ×1、DNA ×3、VR ×5、深掘りFM ×1，没有残留的小写形式；Gemini/Claude/ChatGPT 未误插入。热词变多，解码也随之变化：CER 14.80%，召回 9/19 |
| `scripts/publish-rust.ps1 -Edition Full -OutputRoot publish/run-20261215d` | 成功，53.5 MB，zip 20.77 MB，SHA-256 `5F0A5FA71A352C1B7D3A097D9D148D4FF5B5B6DBD4DB80DACC1FBAF1C7535862`；随后复制 `testdata\kiku-models\sherpa` 到 `models\sherpa`（652.8 MB），未启动程序。词典页的两列表格需在程序里手工确认 |

## 2026-12-15 本地模式支持英语、中文

本地字幕可选日语（默认）、英语、中文，每种语言一个模型，只加载所选语言的那一个：日语 Parakeet-ja CTC（不变），英语 Parakeet TDT 0.6B v3（sherpa transducer），中文 X-ASR zh-en（Zipformer transducer，带标点）。选型见 `asr-bench/multilang/REPORT.md`。英语、中文的热词由 sherpa `modified_beam_search` 解码；本地字幕段带本地识别语言，翻译跳过与界面语言相同的段。

| 命令 | 结果 |
|---|---|
| `scripts/cargo-ucrt.sh test --workspace` | 288 通过，0 失败。这次在 `KIKU_SHERPA_REAL=1`、`KIKU_MODEL_DIR=testdata\kiku-models\sherpa` 下运行，真实模型测试也一起执行并通过 |
| `scripts/cargo-ucrt.sh clippy --workspace --all-targets -- -D warnings` | 无告警 |
| `cd rust/ui && npm run check` | 0 错误 0 警告 |
| `KIKU_SHERPA_REAL=1 … test --release -p kiku-sherpa --test real` | 8 通过。日语 CTC 输出与之前逐字相同（10 s，RTF 0.041）；英语 v3 贪心 17 s 用 593 ms，热词 `Brigham` 把 “Bringham” 纠正，后半句保留，无关词 Kubernetes 未插入，含汉字的词被跳过；中文 X-ASR 14 s 用 217 ms，带标点 |
| `KIKU_SHERPA_REAL=1 … test --release -p kiku-ctc --test real` | 通过（`今井智晃` → 加热词后 `今井智章`） |
| `KIKU_SHERPA_REAL=1 … test --release -p kiku-app local_vad_captions_match_the_bench_cer` | 通过，CER **15.58%**、CER-kana **13.05%**，23 段 final，与之前相同 |

各 crate 测试数：kiku-ai 35、kiku-app 14、kiku-audio 6、kiku-cli 25（库 24 + `local_transcribe` 1）、kiku-components 29、kiku-config 18、kiku-core 35、kiku-ctc 24、kiku-recording 11、kiku-sherpa 44（库 36 + `real` 8）、kiku-speech 32、kiku-storage 15。新增：本地语言解析与回落、设置字段读写与修复、英语内置词典、catalog 每种语言一个模型且文件齐全、模型状态带语言与热词能力、本地 final 带会话语言、sherpa transducer / SenseVoice / FireRed / Paraformer 配置、热词切分（`▁` 逐字、无全大写逐字母变体、`bpe.vocab` 模式跳过未覆盖字符）、全角标点空格、开始会议选项、CLI `--language`。

release `kiku-cli transcribe --mode local --no-speakers --format json`（模型在 `testdata\kiku-models\sherpa`，catalog 布局，SHA-256 与 catalog 一致），用 `asr-bench/multilang/score_cli.py` 打分：

| 语言 / 音频 | 配置 | 错误率 | 热词召回 | 墙钟（含加载） | 峰值内存 |
|---|---|---|---|---|---|
| 日语 136_5min | 贪心 | CER 15.58% | 4/19 | 18.3 s | 879 MB |
| 日语 136_5min | `hotwords_136.txt`（kiku-ctc） | CER **14.56%** | **11/19**，误插入 1 | 19.3 s | 881 MB |
| 英语 en_5min | 贪心 | WER 4.33% | 22/24 | 15.4 s | 1066 MB |
| 英语 en_5min | `hotwords_en.txt`（16 词，sherpa beam + `bpe.vocab`） | WER **4.22%** | **23/24**，误插入 0 | 19.8 s | 1071 MB |
| 中文 AISHELL-4 会议 | 贪心 | CER 3.80% | — | 9.5 s | 459 MB |
| 中文 ASCEND 对话 | 贪心 | MER 19.35% | 18/22 | 8.6 s | 437 MB |
| 中文 ASCEND 对话 | `hotwords_zh_ascend.txt`（16 词） | MER **18.91%** | **20/22**，误插入 0 | 8.5 s | 439 MB |

日语两行与之前的验收数字逐字相同。英语、中文的错误率与 bench（`stream_sim` 的切段）略有差别，因为这里是应用自己的 VAD 管线。

release `kiku-cli realtime … --seconds 300`（说话人开启，送音频方式同 `SessionMixer`，墙钟对齐）：

| 语言 / 模型 | final 延迟 p50 / p90 / max | 首个 partial p50 / p90 | final 段数 | CPU RTF | 丢弃样本 | 错误率 | 模型加载 |
|---|---|---|---|---|---|---|---|
| 英语 / Parakeet v3 | 985 / 1357 / 1696 ms | 999 / 1331 ms | 23 | 3.6 | 0 | WER 4.33% | 3.69 s |
| 中文 / X-ASR（会议音频） | 613 / 741 / 861 ms | 867 / 1324 ms | 36 | 2.8 | 0 | CER 3.80% | 3.25 s |

final 延迟从语音段最后一帧算起，含 Silero 判定说完要等的 500 ms 静音；管线自己记的 final 平均延迟（段闭合之后）英语 590 ms、中文 158 ms。结果 JSON：`testdata\kiku-models\rt-latency-en.json`、`rt-latency-zh.json`。日语的实时延迟沿用上面「本地字幕实时延迟」一节（1008 / 1423 ms）。

| 命令 | 结果 |
|---|---|
| `scripts/publish-rust.ps1 -Edition Full -OutputRoot publish/run-20261215e` | 成功，53.6 MB，zip 20.8 MB，SHA-256 `D53004F22B7FAC7295FCD9644099758828CC480358F38D95DE38F6124C3537DD`；随后复制 `testdata\kiku-models\sherpa` 到 `models\sherpa`（13 个文件，1460.9 MB，含日语、英语、中文模型、VAD 与说话人模型），未启动程序。设置页、首页的本地语言选择和环境页的三个模型需在程序里手工确认 |
## 2026-12-15 统一 API 设置（服务商 + 功能）

所有命令在本机 Windows 上运行，不连网络。**没有用真实密钥调用任何云端 API**：DeepSeek、百炼、OpenAI 的请求格式只用单元测试按文档核对（见 [Rust.md](Rust.md) 第 11 节的来源），需要用户在程序里用真实密钥点「测试」确认。

| 命令 | 结果 |
|---|---|
| `bash scripts/cargo-ucrt.sh test --workspace` | 全部通过 |
| `bash scripts/cargo-ucrt.sh clippy --workspace --all-targets -- -D warnings` | 无警告 |
| `npm run check`（`rust/ui`） | 122 个文件，0 错误，0 警告 |
| `scripts/publish-rust.ps1 -Edition Full -OutputRoot publish/run-20261215f` | 成功，53.7 MB，zip 20.88 MB，SHA-256 `E82D4CCD475C3F2AE9F320ACF0819A4111B673FCECEA8592891F35B29C0D077D`；随后复制 `testdata\kiku-models\sherpa` 到 `models\sherpa`（13 个文件，1460.9 MB），未启动程序 |
| `kiku-cli tts --help`、`kiku-cli test-api --provider x`（debug） | 帮助正常；`--provider` 不带 `--use-app-settings` 时报错退出 |

各 crate 测试数：kiku-ai 50（库 43 + `queue` 7）、kiku-app 18、kiku-audio 6、kiku-cli 27（库 26 + `local_transcribe` 1）、kiku-components 29、kiku-config 29、kiku-core 35、kiku-ctc 24、kiku-recording 11、kiku-sherpa 44、kiku-speech 32、kiku-storage 15。
新增：服务商去重 / 分开 / 只有 ASR / 什么都没有的迁移计划；网关完整 URL 与预设识别；预设与百炼地域、业务空间地址；功能解析（自己的服务商、主服务商、已删除服务商回落、协议与音色默认值、并发范围）；旧 settings.json 能读并修复；
Windows 上端到端迁移（DPAPI 写服务商密钥、备份一次、第二次启动不再迁移、旧文件保留）与解不开的旧密钥；每个服务商独立的 DPAPI 密钥；
各协议 URL 拼接（含带查询串的完整聊天地址、DeepSeek 工具路径、DashScope 原生路径、完整 URL 服务商只能聊天）；multipart 编码；
四种 ASR 请求体与响应解析（gpt-transcribe 不发 language、DeepSeek 只有 file）；三种 TTS 请求体、DashScope URL / data 响应；OpenAI 聊天用 `max_completion_tokens`；
Tauri 命令（保存服务商不返回密钥、删除后功能回到主服务商、清除密钥、一般设置保存不覆盖 API 设置）；CLI `--provider`、临时服务商不沿用桌面版协议、内存迁移不写文件、`KIKU_TTS_*`。

需要在程序里手工确认（真实密钥）：百炼 `qwen3-asr-flash` 的 data URL 与 system 上下文写法、`qwen3-tts-flash` 的音色与下载；OpenAI `gpt-transcribe`、`gpt-4o-mini-tts`、`gpt-5.4-mini`；DeepSeek `/v1/tools/asr`、`/v1/tools/tts`、`deepseek-flash`；旧设置迁移后翻译与 API 字幕照常工作。

## 2026-12-16 录制目标缩略图、环境检查精简

开始会议的「整个屏幕 / 指定窗口」现在带缩略图（多屏可选一块或全部）。环境检查去掉始终为通过的「应用运行时」，当前模式用不到的项不再列出；翻译未开启时不出现翻译行。未跑全工作区，也未做界面点击。

| 命令 | 结果 |
|---|---|
| `scripts/cargo-ucrt.sh test -p kiku-recording -p kiku-core -p kiku-components -p kiku-app` | 通过。kiku-app 18、kiku-components 30、kiku-core 35、kiku-recording 16 + `real_ffmpeg` 1 |
| `scripts/cargo-ucrt.sh build -p kiku-app` | 成功（dev） |
| `npm run check`（`rust/ui`） | 0 错误，0 警告 |
| `npm run build`（`rust/ui`） | 成功（JS 279 KB / gzip 87 KB） |

本机有显示器时，`previews_include_a_screen_when_a_monitor_exists` 会抓一张屏幕缩略图并确认是 PNG data URL。开始对话框的点选、以及选中单块屏幕后的 gdigrab 偏移，需要在程序里手工看一眼。

## 2026-12-16 按键同传：配置、安装流程与界面

只做了配置、VB-CABLE 安装/检测命令和界面。会话、热键、播放不在这次（`kiku-app/src/voice.rs` 仍是空的 `shutdown` 占位）。没有启动桌面程序点选界面，也没有下载后真的点完 VB-CABLE 安装程序。`KIKU_REAL_AUDIO` 未设置，真实设备测试直接返回。

| 命令 | 结果 |
|---|---|
| `scripts/cargo-ucrt.sh test -p kiku-config -p kiku-audio -p kiku-app -p kiku-cli` | 通过。kiku-config 30、kiku-audio 5 + `real_devices` 2、kiku-app 19、kiku-cli 26 + `local_transcribe` 1 |
| `scripts/cargo-ucrt.sh build -p kiku-app` | 成功（dev，2m 11s，无告警） |
| `npm run check`（`rust/ui`） | 0 错误，0 警告 |
| `npm run build`（`rust/ui`） | 成功（JS 307 KB / gzip 97 KB） |

新增测试：语音字段默认值、往返、旧 settings.json 不含这些字段仍能读并在读入时修好超范围的音量和时长；同传预设与协议回落；解压安装包能找到 `VBCABLE_Setup_x64.exe`，拒绝 `../` 路径。没有对官网 zip 发请求。

## 2026-12-16 按键同传：两条分支集成

把会话后端（`t3/push-to-talk-translation`：kiku-voice、WASAPI 输出、热键、`voice` 事件、写入字幕）合并进
`feat/ptt-translate`（配置、安装、界面），并完成 `TODO(integrate)`：设置改用 `UserSettings.voice_*`，引擎按
「语音同传」功能解析，设备改用 kiku-audio 的枚举，说话人统一为 `voice-me`，一般设置保存不再覆盖同传的安装/启用标记。
没有启动桌面程序点选，没有真实调用百炼，也没有在 VB-CABLE 上听译音。

| 命令 | 结果 |
|---|---|
| `scripts/cargo-ucrt.sh test --workspace` | 377 通过，0 失败，1 忽略（kiku-audio 的真机播放测试）。kiku-app 23、kiku-voice 39、kiku-ai 45 + 7、kiku-config 30、kiku-audio 6 + `real_devices` 2 |
| `scripts/cargo-ucrt.sh clippy --no-deps --workspace --exclude kiku-recording --tests -- -D warnings` | 无告警（修正 voice_setup.rs 1 处）。kiku-recording 的 `preview.rs` 有 2 处 `chunks_exact` 告警，来自之前的缩略图提交，本次未动 |
| `scripts/cargo-ucrt.sh build -p kiku-app` | 成功（dev） |
| `npm run check` / `npm run build`（`rust/ui`） | 0 错误 0 警告 / 成功（JS 307 KB / gzip 97 KB） |

需要在程序里手工确认：百炼 `qwen3.5` / `qwen3.8-livetranslate-flash-realtime` 的真实连接与译音；译音确实从 CABLE Output
传到会议软件；原声直通与回声保护；热键被占用时的提示；会议中写入字幕与导出；pipeline（OpenAI / DeepSeek）路径。

## 2026-12-16 移除 DeepSeek，新增 Azure AI Speech（识别、合成、原生语音同传）

DeepSeek 预设移除（旧档案读成 `custom`）；新增 Azure 预设：语音识别（快速转写 / 短音频）、语音合成（SSML → RIFF PCM）、
按键同传用 Speech SDK 原生语音翻译（`TranslationRecognizer`，C API 运行时加载随包的 `tools/azure-speech`）。Azure 不提供翻译和会议要点，
也不走识别 → 翻译 → 合成流水线。**本机没有 Azure 密钥：快速转写、短音频、语音合成、音色列表和语音翻译都没有做过真实调用**；
没有启动桌面程序点选，也没有在 VB-CABLE 上听 Azure 的译音。

| 命令 | 结果 |
|---|---|
| `scripts/cargo-ucrt.sh test --workspace --no-fail-fast` | 400 通过，1 失败，1 忽略。失败的是 kiku-recording `preview::tests::previews_include_a_screen_when_a_monitor_exists`（屏幕缩略图依赖当前桌面会话，本次未改动 kiku-recording）。kiku-voice 47、kiku-ai 55 + 7、kiku-config 33、kiku-app 26、kiku-cli 26 + 1 |
| `scripts/cargo-ucrt.sh clippy --no-deps --workspace --exclude kiku-recording --tests -- -D warnings` | 无告警 |
| `scripts/cargo-ucrt.sh build -p kiku-app` | 成功（dev） |
| `npm run check` / `npm run build`（`rust/ui`） | 0 错误 0 警告 / 成功（JS 317 KB / gzip 100 KB） |
| `scripts/fetch-azure-speech.sh` | 成功：NuGet `Microsoft.CognitiveServices.Speech` 1.53.1 的包与 `Microsoft.CognitiveServices.Speech.core.dll` 均通过 SHA-256 校验 |
| 体积（`tools/azure-speech`：core DLL 2,077,496 B + LICENSE.txt + REDIST.txt） | 解压 2,096,544 B（约 2.0 MB，另有发布脚本写的 LICENSE-NOTES.txt），`Compress-Archive` 压缩后 893,282 B（约 0.85 MB） |

新增测试：旧 settings.json 的 DeepSeek 档案迁移；Azure 预设只提供语音功能、功能跳过不能提供它的服务商；Azure 各接口地址（区域 / 资源终结点）、
快速转写 `definition`、短音频查询串与 60 秒 / auto 限制、SSML 转义、响应解析、`Ocp-Apim-Subscription-Key`；CLI 临时 Azure 协议的请求头；
同传：语言 / 音色选择、代理拆分、取消码映射、合成音频块（WAV / 裸 PCM）重采样、短语拼接、缺少 DLL 与非 DLL 文件的提示，
以及从附带的 DLL 解析全部 39 个 C API 符号（只加载，不联网）。

需要在程序里手工确认（需要 Azure Speech 资源的密钥和区域）：服务商「测试」；语音识别（快速转写，auto 与指定语言）与语音合成「测试」；
语音同传「测试」（播放译文语音）；按住热键说话时的延迟、源语言 auto 的语种识别、自定义音色、资源终结点与代理；缺少 VC++ 运行库时的提示。

## 2026-12-16 精简 appsettings、去掉默认词典、旧字段不再写回

日志保留天数只留在 `appsettings.json` 的 `Storage.LogRetentionDays`，设置页不再编辑它。随包样例只保留程序会读的 Speech / Translation / Storage / ModelDownload。新安装的词典是空的；已有 `dictionaries.json` 在没有种子时不会被改写。`Translation*`（除 `TranslationEnabled`）和 `AsrApi*` 仍能从旧 `settings.json` 读入并完成一次迁移，保存后这些键不再出现。`TimelineWidth` 已删除。没有启动桌面程序点选设置页。

`scripts/cargo-ucrt.sh test --workspace` 没有一次跑完：第一次停在 `kiku-recording` 的 `previews_include_a_screen_when_a_monitor_exists`（能枚举到屏幕，但缩略图不是 PNG data URL，与本次配置改动无关）。跳过该项后，翻译队列的重试测试和 DPAPI「密文不含 `sk`」测试各失败过一次，单独重跑通过。下面的数字是各 crate 最后一次通过的结果，合计 **393 通过，1 忽略**（`kiku-audio` 的真机播放），屏幕缩略图那 1 项未计入。

| 命令 | 结果 |
|---|---|
| `scripts/cargo-ucrt.sh test --workspace`（屏幕缩略图项跳过；两处偶发失败已重跑） | 393 通过，1 忽略。kiku-ai 55 + `queue` 7、kiku-app 24、kiku-audio 6 + `real_devices` 2、kiku-cli 26 + `local_transcribe` 1、kiku-components 30、kiku-config 36、kiku-core 35、kiku-ctc 23 + `real` 1、kiku-recording 15 + `real_ffmpeg` 1、kiku-sherpa 36 + `real` 8、kiku-speech 32、kiku-storage 1 + `storage` 15、kiku-voice 39 |
| `scripts/cargo-ucrt.sh clippy --no-deps -p kiku-config -p kiku-app --tests -- -D warnings` | 无告警 |
| `scripts/cargo-ucrt.sh build -p kiku-app` | 成功（dev）。第一次因 C: 磁盘空间不足（os error 112）失败，清掉 `target/debug/incremental` 后重试成功 |
| `npm run check` / `npm run build`（`rust/ui`） | 0 错误 0 警告 / 成功（JS 314.52 KB / gzip 98.95 KB） |

发布脚本不复制 `appsettings.json`，无需改脚本。设置页去掉「日志保留天数」之后没有在程序里点过保存。

## 2026-12-16 长句自动断句开关

「设置 → 常用」在「默认启用翻译」下面新增「长句自动断句」（`SentenceSplitEnabled`，默认开；旧设置文件没有这个键时按开处理）。断句算法和默认参数（`SplitOptions::default()`：5 s 后遇 ≥240 ms、低于中位响度 20% 的停顿切，9 s 硬切）不变，只加开关。

- 应用里每个 VAD 读同一个 `Arc<AtomicBool>`，保存设置时更新，因此不用重启，进行中的会议也跟着变。
- 中途关闭：不再新切；已切出去的部分照旧按 `cut` 从 Silero 的段里扣掉，不丢、不重复。
- 中途打开：当前这段话交给 Silero 自己结束（它可能已经比用于搜索的环形缓冲长），从下一段话（或 Silero 自己的最长切分之后）开始断句。
- kiku-cli 不读这个设置，`KIKU_SPLIT_SOFT` / `KIKU_SPLIT_HARD` 仍可调（`0` 关闭），默认开。

自动测试：`cargo-ucrt.sh test -p kiku-speech -p kiku-config -p kiku-app` 全部通过（kiku-speech 38、kiku-config 37、kiku-app 26）。新增：关闭时整段原样输出、12 s 时关闭（前面切一刀，后面一整段，首尾相接、总长 20.0 s）、25 s 时在一段 30 s 长句中打开（这段不切，下一段 20 s 照常切）、旧设置文件缺键按开、`SentenceSplitEnabled` 读写。`npm run check` 0 错误 0 警告，`npm run build` 通过，`kiku-cli` 编译通过。未在真实会议里手动切换验证。

## 2026-12-16 去掉同传取消队列、目标语言自动、不再启动时加载最近会议

首页同传卡片不再有「取消队列」。设置里的取消热键不再注册，`voice_cancel` 命令已删除；关闭同传或退出时仍会取消进行中的句子。旧 `settings.json` 里的 `VoiceCancelHotkey`、`LoadRecentOnStartup` 能读入，保存时不再写回。启动时不再打开最近的会议。

按键同传的目标语言新增「自动」（新安装的默认值是 `auto`；已经保存的 `en` / `ja` / `zh` 不变）。每一句开始时解析：会议进行中用该会议的识别语言，否则用当前字幕模式在首页选的语言。解析结果是 `auto` 或不在英语、日语、中文里时用英语。百炼、Azure 和流水线收到的都是具体语言代码。首页卡片显示生效的目标，自动时例如「译为：日本語（自动）」。

没有启动桌面程序点选界面，也没有真实调用百炼或 Azure。没有跑 `kiku-recording` 的屏幕缩略图测试。

| 命令 | 结果 |
|---|---|
| `scripts/cargo-ucrt.sh test -p kiku-config -p kiku-voice -p kiku-app -p kiku-core` | 通过。kiku-config 37、kiku-core 36、kiku-voice 49、kiku-app 26；文档测试 0。第一次因未先构建 `rust/ui/dist`，Tauri 的 `frontendDist` 检查失败；构建界面后重跑通过 |
| `npm run check`（`rust/ui`） | 0 错误，0 警告 |
| `npm run build`（`rust/ui`） | 成功（JS 316.75 KB / gzip 99.89 KB） |

## 2026-12-16 流式云端识别（百炼 qwen3-asr-flash-realtime）

「云端 API」字幕模式（原「多模态 LLM API」）新增流式识别（`StreamingApiPipeline` + `kiku-ai::RealtimeAsr`），设计见 [Rust.md](Rust.md) §4「流式云端识别」。

自动测试：`cargo-ucrt.sh test -p kiku-speech -p kiku-ai -p kiku-config -p kiku-app -p kiku-cli` 全部通过（kiku-speech 54、kiku-ai 62 + 7、kiku-config 38、kiku-app 27、kiku-cli 26 + 1）。新增：切句（句末、短句合并、逗号/空格/硬切、`remainder`）；假识别器上的管线：确认文本先出句、无标点长句在逗号后切、停顿提交且静音不推流、断线后整段重发不重复、服务端沉默 15 s 视为断线、连接失败退避与鉴权错误不重试、换连接后字幕顺序、停止时输出已知文本、说话人标签、永久错误；`RealtimeAsr` 的事件解析、错误映射，以及经本地模拟 WebSocket 服务端的整条管线（标点/停顿/停止、断线重发）；配置：百炼新设置默认流式、文件转写仍用分段、只有提供流式的预设能选流式协议；应用：流式时字幕用 WSS 地址、文件和按键同传用分段设置。`npm run check` 0 错误 0 警告，`npm run build` 通过。

真实测量（用户的百炼密钥只在进程内读取；release `kiku-cli --use-app-settings realtime <wav> --engine api --seconds 300`，按墙钟实时送音频，说话人开启，三组依次跑；错误率口径：NFKC、去掉 `名字:` 标签、去标点和空白，英语 WER 数字转英文单词、去 uh/um 等）：

| 语言（音频） | 流式（本实现） | 分段 API（qwen3-asr-flash，长句断句开） | 本地模型 |
|---|---|---|---|
| 日语（136_5min） | CER 10.50%（另一次 9.97%） | 10.35% | 13.84% |
| 中文（zh_meeting_5min） | CER 4.44% | 3.52% | 4.07% |
| 英语（en_5min） | WER 3.49% | 2.40% | 4.58% |

| 流式 | 首字（说话开始 → 第一个 partial）p50 / p90 | 句末标点 → final p50 / p90 | 停顿 → final p50 / p90 | 全部 final p50 / p90 | 句长（字符）p10 / p50 / p90 / max | 推流秒数 | 连接数 |
|---|---|---|---|---|---|---|---|
| 日语 | 0.36 / 0.41 s | 2.3 / 2.8 s | 0.66 / 1.2 s | 1.3 / 4.1 s | 9 / 29 / 50 / 53 | 299.0 | 1 |
| 中文 | 0.38 / 0.75 s | 2.3 / 3.1 s | 0.97 / 1.7 s | 1.1 / 2.5 s | 2 / 32 / 48 / 50 | 290.9 | 1 |
| 英语 | 0.36 / 0.41 s | 2.5 / 4.6 s | 0.69 / 0.96 s | 1.9 / 4.6 s | 12 / 65 / 113 / 121 | 285.1 | 2 |

- final 延迟 = final 发出时刻 − 该句估计的结束时间（流式的句末时间是按文字出现时刻估算的）。「句末标点 → final」偏长，是因为服务端的确认文本（`text`）比临时尾巴（`stash`）晚约 2 s；只切确认文本是为了不出会被改写的句子。
- 提交时机（日语，同一音频）：停顿处提交的最短段长 3 s / 6 s / 20 s → CER 8.90% / 10.50% / 11.18%，全部 final p50 11.5 s / 1.3 s / 1.9 s。3 s 时服务端处理不过来，延迟一路涨到 8–22 s；20 s 与 6 s 精度差在两次运行的波动内（6 s 两次：10.50%、9.97%）。默认取 6 s。
- 英语那次在 80–97 s（参考稿里是片头音乐，没有讲话）服务端没有回应，触发沉默看门狗换了连接，没有丢字。
- 第一次 20 s 变体跑到 137 s 后整机卡住约 25 分钟（同一时间 shell 命令也超时、T3 服务重启），重跑同样配置 160 s 正常；为此加了服务端沉默看门狗。
- 这三段播客/会议录音几乎没有长静音，VAD 闸门只省了 0.3–5% 的推流时长；真实会议里停顿多时省得更多。
- CPU 约 2 个核（RTF 2.0–2.2），与本地模式的 `realtime` 同量级，主要是 sherpa/onnxruntime 线程（4 线程）跑 VAD 和声纹，不是网络部分。

## 2026-12-17 滚动纪要（替换一次性会议要点）

会议要点改为滚动纪要：`kiku-ai::minutes`（数据模型、增量提示、宽松 JSON 解析与截断修复、代码合并、`{S1}` 说话人标记、词典优先）、
`kiku-ai::template`（`template.md` 渲染器）、`kiku-app::minutes`（单次运行锁、滚动任务、停止后定稿、命令）。

自动测试：`cargo-ucrt.sh test -p kiku-ai --lib -p kiku-config -p kiku-storage -p kiku-app` 全部通过（kiku-ai 77、kiku-config 40、kiku-storage 15 + 3、kiku-app 29）。新增：
- 合并：首个议题与 `covered` 前进；新议题关闭上一个，已冻结议题序列化前后逐字节相同，之后的请求只带冻结议题标题；定稿关闭全部议题并置 `final`；缺失字段保留原值；术语的听错写法合并。
- 解析：代码块包裹、前后有说明文字、在待办中间截断、在键后截断的回复都能取出 JSON；错误类型忽略，`"L12"` 形式行号可用。
- 词典：词典进入系统提示（权威写法与已知误听）；与词典重复的术语（大小写、全角半角不敏感）和重复术语在代码中去掉；「加入词典」生成热词与替换行并通过词典校验。
- 模型：`minutes_fast_model`（百炼 → qwen-flash、OpenAI → gpt-5.4-nano、自定义/未知 → 会议要点模型；快速模型必须在预设列表里）。
- 模板：默认模板渲染全部章节（名字替换、时间、鱼骨嵌套列表、待办负责人/截止、术语误听），空纪要与英文标签，用户模板语法错误时回退内置模板；渲染器的变量、`each`/`if`/`else`、独占行规则与语法错误。
- 说话人：`{S1}` 按 `speakers.json` 替换，未知标签显示为 `S1`；`speakers.json`、`meeting-meta.json` 读写（缺失或无效 → 空表 / group）。

`npm run check` 0 错误 0 警告，`npm run build` 通过。

未做：真实 API 的长会议测量（每次请求 token 数、滚动延迟）；界面未在真机上点测。`kiku-ai` 的 `tests/queue.rs` 这次在本机跑了 3000+ 秒后
`concurrency_translates_in_parallel` 计时断言失败（同一时段机器疑似休眠），与本改动无关，未复测。

## 2026-12-17 历史右键菜单与临时说话人改名

会议进行中，首页右侧历史列表收起，字幕区域占满宽度。在历史条目上右键可以打开文件夹，或删除右键点中的那场会议（沿用原来的确认框，不一定是当前打开的那场）。时间线上方去掉了「删除会议」「打开文件夹」和「清空显示」，「回放」还在。生成要点的按钮由滚动纪要替换。

说话人标签可以按场改名。文件是会议目录里的 `speakers.json`（`{"S1":"张三"}`）。数据库字幕和 `transcript.json` 的 `speaker` 仍是 `S1`、`S2`；之后导出的 TXT/SRT 在原来写标签的位置改用显示名。主时间线可以点击或右键标签改名、恢复默认；浮窗和回放显示同一个名字。保存后发出 `speaker-names-changed`，载荷是会议 id。进行中的会议也会立刻用上新名字。改名本身不立刻重写字幕文件，下一次导出（新字幕的防抖，或停止会议）会带上名字。

主窗口、浮窗和回放都不再弹出 WebView 的默认右键菜单。文本框和多行文本框仍使用系统菜单，以便复制粘贴。安装版（`npm run build` 的 production 包）里，页面会拦住 F5 和 Ctrl+R。

自动测试：`scripts/cargo-ucrt.sh test -p kiku-storage` 通过（库内 3、集成 16、文档测试 0）。新增：缺文件或非法 JSON 得到空表；保存去掉空白名字、原子覆盖、名字清空后删除文件；有 `speakers.json` 时 TXT/SRT 用显示名、JSON 仍是 `S1`。`scripts/cargo-ucrt.sh test -p kiku-app` 通过（27）。`npm run check` 0 错误 0 警告，`npm run build` 通过（JS 328.25 KB / gzip 103.56 KB）。没有启动桌面程序点选右键菜单或改名。

## 2026-12-17 纪要时间与字幕时间对齐

问题：纪要里议题开始时间和各要点的时间与字幕时间线对不上。两边都取自 `segment.start`，错在行号归属。

- 回复格式：每个要点自带行号，`points:[{"text":string,"line":number}]`，不再用并行的 `points` + `pointLines`。旧格式仍能解析：两数组等长时逐条对应；长度不一致时整组行号作废（不再 `resize` 补 0，以免后面的时间整体错位），改用文字匹配。`minutes.json` 的存储格式不变，旧文件照常读取，缺少的 `pointTimes`/`pointLines` 项按「未知」处理，不补齐，已冻结议题仍逐字节不变。
- 行号校验（`kiku_ai::minutes::Timeline`）：`merge` 多收一个参数，即整场会议的已确认字幕，不只当前这一块。行号必须真实存在，并落在 [议题起始行, 已处理的最后一行] 内。不合格时依次尝试：区间内与要点文字字符二元组重合最多的行（重合 ≥ 30% 且至少 2 个）、离原行号最近的合法行。都没有时不给时间（0），不再落到 00:00 或块首行。
- 新议题起点：`startLine` 合法时采用，但不晚于它最早的合法要点行。`startLine` 缺失或非法时取最早的要点行，再不行才把 `startLine` 吸附到最近的合法行，最后才用块首行。起点可以落在之前已处理的块里，但必须晚于上一个议题的起点，所以议题始终按时间先后排列。
- 提示词：明确 `line` 是说出该要点的那一行（跨行时取第一行），只能是本次新行，或进行中议题已经引用过的行。字幕行去掉 `[mm:ss]`，只留 `L<n>`。时间由代码按行号查，模型用不上；每行约省 5 个 token（12 行的滚动块约 60，160 行的大块约 800），也少了一个容易和行号混淆的数字。
- 界面：`Minutes.svelte` 中，没有可靠时间的要点不显示跳转链接。旧文件里起点未知的议题也一样。Markdown 渲染同样处理。

自动测试：`scripts/cargo-ucrt.sh test -p kiku-ai --lib` 通过（82），`-p kiku-app` 通过（29）。新增：每个要点自带行号，开始时间回拉到最早的要点；并行 `pointLines` 缺一项或完全缺失时退回文字匹配，没有匹配的要点不给时间；行号在议题之前或超出已处理范围时吸附到最近的合法行，文字能匹配时优先用匹配到的行；新议题缺少或给了非法 `startLine` 时取最早的要点行，起点可以在之前的块里，但不早于上一个议题，同一回复里的多个新议题保持时间顺序；旧 `minutes.json`（`pointTimes` 偏短、没有 `pointLines`）能读取、能渲染，合并后冻结议题不变。`npm run check` 0 错误 0 警告，`npm run build` 通过。

未做：没有用真实 qwen-flash 回复测量引用准确率；没有在真机上点测。

## 2026-12-17 滚动纪要的议题切分

问题：滚动纪要会把一长段对话并成一个议题。55:00–1:25:00 这 30 分钟里，旧版只有 4 个议题，最后一个有 26 个要点。trace 显示 qwen-flash 很少关闭议题：换了话题时，它常常把 `openTopic` 改成新标题、新 `startLine`，只留下本块的要点。旧合并把这当作更新，前面的议题就被覆盖了。

- 提示词：一个议题只对应一件事（一个问题及其回答、一项议程、一个问题或决定），不是整场的大主题。每批都要检查新行是否换了话题。`openTopic` 只能续写同一话题，换话题一律放进 `newTopics`，`startLine` 可以指向进行中议题自己的行。要点归纳而不是逐行复述，每个议题最多 8 条。
- 长议题提醒：进行中的议题超过 8 个要点，或开始已满 6 分钟时，用户消息里加一行 `NOTE`，要求检查是否已经换了话题，并压缩要点。
- 合并（`kiku_ai::minutes::merge`）：`openTopic` 换了标题，并且 (a) `startLine` 晚于原议题起点，或 (b) 原议题本块之前已有要点、回复却一条都没保留（全部引用本块的行），就按拆分处理：原议题关闭，保留拆分行之前的要点；新议题从拆分行开始，原议题从那一行起的要点移过去，按行号排序。改名成已冻结议题的标题视为和 STATE 混淆，不改名。`newTopics` 的起点落在进行中议题内部时，那之后的要点同样移到新议题。冻结议题的内容一个字节都不会改。
- 收尾：回复上限从 3000 提高到 8192 token，超时至少 240 秒。旧版收尾（qwen-plus）的回复在约 7800–8100 字处被截断，结尾停在 `terms` 中间。
- `kiku-cli minutes`：用字幕 JSON 按会议时钟回放滚动纪要（见 [Rust.md](Rust.md) 第 10 节）。`--trace` 记录每次请求，`MinutesJob.trace` 在桌面版里是 `None`。

实测（百炼，滚动 qwen-flash，收尾 qwen-plus；字幕是同一段约 2 小时 24 分英语访谈的本地转写（`transcribe --mode local`），共 2448 行）：

| 运行 | 请求 | 议题 | 要点 | 单个议题最多要点 | 短于 2 分钟的议题 | 收尾回复 |
|---|---|---|---|---|---|---|
| 旧版，55:00–1:25:00 | 38 | 4 | — | 26 | — | 7820 字，被截断 |
| 本版，55:00–1:25:00 | 38（37 滚动 + 1 收尾，9 次带 NOTE） | 18 | 122 | 9 | 14 | 1300 字，可解析 |
| 本版，整场 | 182（181 + 1，39 次带 NOTE） | 115 | 727 | 15 | 98 | 555 字，可解析 |

本版 55:00–1:25:00 的议题依次为：AI 对齐与未来风险；对 Eliezer 文章的评价与钢人论证；AI 安全哲学的动态演进；AI 快速崛起的风险与社会感知；AI 崛起时间与技术跃迁路径的四象限分析；AGI 判断标准与人类认知偏差；意识的可辨识性与 AI 自我声明；无意识训练数据下 AI 的自我声明测试；AGI 突现时刻的可感知性与潜在风险；组织使命与 AGI 生态多样性；组织结构演变与资本模式；对未受约束公司的担忧与 AGI 竞争格局；AGI 探索的早期阻力与社会接受度变迁；AGI 治理与民主化进程的挑战；开源 GPT 的可行性与风险权衡；寻求改进反馈与沟通方式；AGI 潜在风险与社会福祉的权衡；AGI 探索的早期阻力与社会接受度变迁（与第 13 个同名）。

结论：合并成一个大议题的问题已经解决，没有超过 10 分钟的议题。但现在切得过细：整场平均每个议题约 1.25 分钟。有 7 个标题重复出现（同一标题最多 3 次），有几个只有 0–1 个要点、长约 0.1 分钟的碎片（如 L2130、L1208、L1998）。这是访谈，每 1–2 分钟一个问题，按「一问一答一个议题」的规则就会这样切；作为会议纪要，颗粒度偏细。可以考虑的后续做法：合并时把同名、或只有 0–1 个要点的相邻碎片并进前一个议题；在提示词里把访谈的议题定义放宽到「同一个主题下的连续几问」。这两项本次都没做。

自动测试：`scripts/cargo-ucrt.sh test -p kiku-ai --lib` 通过（87），`-p kiku-cli --lib` 通过（28），`-p kiku-app` 通过（29）。`clippy --no-deps -p kiku-ai -p kiku-cli -p kiku-app --tests -- -D warnings` 无告警（顺带修了 kiku-ai 测试里原有的一处 `cloned_ref_to_slice_refs`）。新增测试：`openTopic` 改名并给出更晚的 `startLine` 时拆分，拆分行之后的要点移到新议题，同一回复里的 `closeOpen` 不会关掉新议题；改名后丢掉全部旧要点时拆分；改名但保留旧要点、或同名只给新要点时不拆分；改成冻结议题的标题时不改名；`newTopics` 的起点在进行中议题内部时，之后的要点移过去，冻结议题不变；长议题的 `NOTE` 按要点数和时长出现，没有进行中议题时不出现。

未做：没有在桌面版里开真实会议测试；收尾的 8192 token 只在 qwen-plus 上测过。

## 2026-12-17 滚动纪要按会议时长封顶

问题：上一版把「一件事一个议题」交给模型之后，约 2 小时 24 分的访谈被切成 115 个议题（平均约 1.25 分钟）。未提交的「最短 3.5 分钟 / 碎片折回邻议题」会把间隔只有两分钟的不同事情并成一块，因此没有采用。

- 可改窗口：只有最后 2 个议题可以续写或改标题。更早的议题冻结，请求里只带标题和开始时间。模型如果按冻结议题的 `startLine` 回改，合并时整段丢弃，冻结议题逐字节不变。
- 上限：`max(10, ceil(会议分钟 / 10))`。60 分钟 → 10，144 分钟 → 15。提示词里带上当前个数和上限：未满时不同事情仍分开，不要合成一个大口袋；接近上限时续写最近的议题，不要新开。回复若会超过上限，新议题并进最近的可改议题，要点、`pointTimes`、摘要和鱼骨都保留。收尾和重新生成走同一套合并，同样受这个上限约束。触发条件（12 行 / 150 秒）不变。
- 百炼兼容模式的 Qwen 请求显式带 `enable_thinking: false`。OpenAI 方言和其他地址不带这个字段。

自动测试：`scripts/cargo-ucrt.sh test -p kiku-ai --lib` 通过（91）。`clippy --no-deps -p kiku-ai --tests -- -D warnings` 无告警。新增：冻结议题的修改被忽略；上限公式；超上限合并保留要点、时间和鱼骨；收尾和从空纪要再跑一段也停在上限上；接近上限时提示词要求不要新开议题；只有百炼兼容模式的 Qwen 请求带 `enable_thinking: false`。

未做：没有用该 YouTube 访谈的字幕再跑一遍真实回放（本机没有找到那份 transcript）。没有在桌面版里点测。

## 2026-12-17 议题按主题切，不再设数量上限

上一节的时长上限会把名额在开场用完，两分钟的不同主题（Fear、Competition）被并进长达几十分钟的议题。改为不设数量上限：一个议题是一个主题，同一主题的连续追问留在一起，换了明确不同的主题就新开，哪怕只有大约两分钟。不足 1 分钟且最多 1 条要点的碎片并进仍可修改的相邻议题，不改写更早的冻结议题。收尾按开始时间排序，合并相邻同名议题。最近两个议题可改、冻结议题的修改丢弃、`enable_thinking: false` 仍保留。触发条件（12 行 / 150 秒）不变。

对照 Lex Fridman Podcast #367 的章节（字幕时间比大纲早约 4:01；Fear 在字幕 1:09:08 处是 “AGI might go wrong”）。只回放了两个窗口，带收尾。百炼，滚动 qwen-flash，收尾 qwen-plus。

0:00–25:00（`--from 0 --to 1500`，32 次请求，12 个议题，按开始时间排列，没有同名、没有乱序）：

| 开始 | 要点 | 标题 | 对照章节 |
|---|---|---|---|
| 0:00:07 | 5 | 早期对AGI的质疑与嘲讽 | 开场 |
| 0:00:56 | 8 | Sam Altman谈AI的机遇与风险 | 开场 |
| 0:02:58 | 5 | AI发展中的权力与伦理议题 | 开场 |
| 0:03:33 | 6 | 对OpenAI团队成员的致敬 | 开场 |
| 0:04:42 | 4 | GPT作为早期AI的定位与意义 | GPT-4（0:04:40，差 2 秒） |
| 0:06:44 | 6 | RLHF在模型对齐中的作用 | GPT-4 内，一直覆盖到约 0:21 |
| 0:21:05 | 4 | AI对公共话语中复杂性的恢复 | 政治偏见（0:16:05）已过 5 分钟 |
| 0:21:56 | 5 | 对AGI应用中琐碎争议的关注与反思 | 政治偏见内 |
| 0:22:41 | 8 | AI安全考量在GPT-4发布中的核心地位 | AI 安全（0:23:06，早 25 秒） |
| 0:23:00 | 3 | OpenAI内部对AI安全的持续关注 | AI 安全内 |
| 0:23:29 | 7 | GPT-4发布后的安全验证与对齐实践 | AI 安全内 |
| 0:24:27 | 4 | 对对齐方法局限性的反思与认知 | AI 安全内 |

三个章节边界里，GPT-4 和 AI 安全落在 ±1 分钟内，政治偏见没有（它被收进 0:06:44 开始的 RLHF 议题，该议题约 14 分钟）。

1:05–1:25（`--from 3900 --to 5100`，26 次请求，20 个议题，按开始时间排列，没有同名、没有乱序）。这一段里的五个章节边界都在 ±1 分钟内：

| 开始 | 要点 | 标题 | 对照章节 |
|---|---|---|---|
| 1:05:00 | 8 | 意识判断的实验设想与初步观察 | AGI 的结尾 |
| 1:07:15 | 6 | 微笑作为意识的非表演性标志 | AGI 内 |
| 1:08:21 | 3 | 意识是否依赖于人类大脑介质 | AGI 内 |
| 1:09:01 | 6 | AI失控的多种可能性与控制困境 | Fear（1:09:08，差 7 秒） |
| 1:09:32 | 4 | 系统超智能时刻的可识别性 | Fear 内 |
| 1:10:17 | 6 | 社交媒体中AI对舆论的隐性操控 | Fear 内 |
| 1:11:14 | 9 | 应对开源模型激增下的安全优先策略 | Competition（1:11:17，差 3 秒） |
| 1:12:06 | 8 | 多AGI共存的生态愿景 | Competition 内 |
| 1:13:39 | 8 | OpenAI组织结构演变与资本模式 | 非营利转有限营利（1:13:37，差 2 秒） |
| 1:14:58 | 15 | 未受约束公司的AGI实验风险 | 该章内 |
| 1:16:26 | 6 | 资本主义激励下的AGI发展悖论 | Power（1:16:57，早 31 秒） |
| 1:17:11 | 7 | 少数核心团队的崛起与权力伦理挑战 | Power 内 |
| 1:17:50 | 3 | 权力与理性的张力 | Power 内 |
| 1:17:59 | 8 | 技术治理的民主化路径与现实挑战 | Power 内 |
| 1:19:06 | 8 | 对当前决策质量的自我评估与改进方向 | Power 内 |
| 1:19:40 | 8 | 开源GPT的边界与风险权衡 | Power 内 |
| 1:21:39 | 6 | 寻求外部反馈以优化决策机制 | Power 末 |
| 1:22:06 | 18 | 与Elon Musk的合作与分歧回顾 | Elon（1:22:10，差 4 秒） |
| 1:23:16 | 6 | 对早期太空探索者的敬意与个人情感投射 | Elon 内 |
| 1:24:42 | 3 | 公开辩论作为技术治理的积极信号 | Elon 内 |

自动测试：`scripts/cargo-ucrt.sh test -p kiku-ai --lib minutes::` 通过（23）。`clippy --no-deps -p kiku-ai --tests -- -D warnings` 无告警。新增：不足 1 分钟且只有 1 条要点的碎片向前并进可改议题，冻结议题的要点不变；约两分钟的两个主题不会被当成碎片；收尾把乱序议题按开始时间排好，相邻同名合并，相隔很久的同名也合并成一个。

未做：没有跑完整的 2 小时 24 分。没有在桌面版里点测。

## 2026-12-17 会中只追加要点，结束时再分组

上一节按主题切分，1:05–1:25 切出 20 个议题，边界都对上了，但比章节细得多。改为会议进行中不形成议题：快速模型只追加要点（带来源行号），已有要点不改不删；每次请求只带最近约 20 条要点。会议结束时，纪要模型只看编号后的要点列表（不看字幕），把它们分成连续的主题。范围必须盖住全部要点；重叠和空隙并到相邻主题。分组失败或结果不能用时，按 10 分钟一块兜底。重新生成走同一条路（先追加，再分组）。滚动的每一块都用快速模型，只有最后这次分组用纪要模型。旧的 `minutes.json` 没有 `points` 时仍能读取，有议题就按议题显示。

自动测试：`scripts/cargo-ucrt.sh test -p kiku-ai --lib minutes::` 通过（13）。`clippy --no-deps -p kiku-ai -p kiku-cli -p kiku-app --tests -- -D warnings` 无告警。`npm run check` 0 错误 0 警告，`npm run build` 通过。新增：追加不改已有要点、重复文本丢掉；用户消息只含最近 20 条；范围的空隙和重叠会补齐并盖住全部要点；分组为空时按 10 分钟分块，要点原文不变；没有 `points` 的旧文件仍渲染议题；进行中的纪要渲染要点列表而不是议题。

对照同一份字幕和同一套章节（字幕时间比大纲早约 4:01）。两个窗口都带了最后一次分组。百炼，追加用 qwen-flash，分组用 qwen-plus。token 是 `trace.jsonl` 里用户消息与回复的字符数除以 4，是估算。

0:00–25:00（`--from 0 --to 1500`）：33 次请求（32 次追加 + 1 次分组），约 22000 token，135 条要点，10 个主题。开始时间递增，要点数相加等于 135。

| 开始 | 要点 | 标题 | 对照 |
|---|---|---|---|
| 0:00:21 | 4 | 行业偏见与先驱勇气 | 开场 |
| 0:01:27 | 13 | AGI的双重性与文明风险 | |
| 0:02:52 | 11 | 跨机构对话与责任意识 | |
| 0:04:42 | 20 | GPT的演进意义与RLHF的核心作用 | GPT-4（0:04:40，晚 2 秒） |
| 0:08:23 | 17 | 对齐科学的成熟度与预测能力 | |
| 0:12:22 | 20 | 模型推理能力的本质探讨 | |
| 0:15:58 | 16 | 提问行为的心理映射与模型响应张力 | 政治偏见（0:16:05，早 7 秒） |
| 0:18:31 | 9 | 开放发布策略与偏见治理路径 | 政治偏见之后 |
| 0:20:11 | 11 | 模型回应的论述质量与公共话语重建 | |
| 0:22:35 | 14 | 安全优先的对齐实践与未来挑战 | AI 安全（0:23:06，早 31 秒） |

这一段的三个章节边界都在 ±1 分钟内。上一版把政治偏见吞进了从 0:06:44 开始的 RLHF 议题；这一版在 0:15:58 切开了。

1:05–1:25（`--from 3900 --to 5100`）：27 次请求（26 次追加 + 1 次分组），约 16800 token，126 条要点，8 个主题。开始时间递增，要点数相加等于 126。上一版这一段是 20 个议题。

| 开始 | 要点 | 标题 | 对照 |
|---|---|---|---|
| 1:05:00 | 13 | 意识的本质与模型表现 | 窗口起点 |
| 1:07:56 | 8 | 意识的哲学基础与存在形式 | |
| 1:09:01 | 14 | AI风险的多维形态 | Fear（1:09:08，早 7 秒） |
| 1:11:24 | 19 | AGI组织模式与资本伦理平衡 | Competition（1:11:17，晚 7 秒） |
| 1:15:05 | 21 | AGI治理与权力民主化 | Power（1:16:57，早 1 分 52 秒） |
| 1:18:48 | 20 | 责任、透明度与外部压力 | |
| 1:21:46 | 14 | 未知前沿与合作探索 | |
| 1:22:49 | 17 | 与埃隆·马斯克的理念张力与人性理解 | Elon（1:22:10，晚 39 秒） |

五个章节边界里，Fear、Competition、Elon 在 ±1 分钟内。非营利（1:13:37）没有单独切开，落在 1:11:24 开始的组织与资本主题里。Power 的标题对得上，但主题从 1:15:05 就开始了，比章节早 1 分 52 秒。

未做：没有跑完整的 2 小时 24 分。没有在桌面版里点测。

## 2026-12-17 收尾分组按工作会议的一件事来切

分组提示改为普通工作会议：一个主题是一件议程上的事，同一件事的连续讨论（包括绕出去又回来）留在一起，只有事情明显换了才切开。半小时大约 2–6 个、一小时大约 4–10 个，只是粗细的提示，代码里没有数量上限。10 分钟兜底和范围校验没改。会中追加要点的提示没改。

`scripts/cargo-ucrt.sh test -p kiku-ai --lib minutes::` 通过（14）。

只回放了 `--from 3900 --to 5100`，带分组。27 次请求（26 次追加 + 1 次分组），127 条要点，6 个主题。上一节同一窗口是 8 个主题。开始时间递增，每个主题的要点与原列表对应切片一致，127 条都还在。

| 开始 | 要点 | 标题 |
|---|---|---|
| 1:05:00 | 17 | 模型主观体验回应的哲学意涵 |
| 1:08:08 | 7 | 意识本质与模拟假说的思辨 |
| 1:09:01 | 19 | AGI系统性风险与安全治理挑战 |
| 1:11:42 | 18 | 非营利-有限利润混合治理结构的设计逻辑 |
| 1:15:05 | 28 | AGI权力集中风险与开放透明的价值 |
| 1:20:26 | 38 | 技术责任、公众信任与关键人物关系张力 |
## 2026-12-17 记住说话人声音（可选）

设置 → 常用 →「记住说话人声音」（默认关，需同时开「显示说话人」）。只有**多人讨论**会议会读写声纹；讲座的会议不加载、不匹配、也不保存。
给说话人改名时，把该标签的声纹中心（L2 归一化的平均嵌入，不含音频）存入 `%LOCALAPPDATA%\KikuCaption\voiceprints.json`（DPAPI 加密）。
之后的会议里，新出现或中心明显移动（与上次中心的余弦 < 0.99）的说话人才与已存声纹比对；余弦 ≥ 0.75（聚类阈值为 0.6，取更保守的值）时自动显示名字并写入该会议的 `speakers.json`。
同一会议里一个名字只给得分最高的标签；用户改名会覆盖自动名字并更新声纹。设置页可查看、改名、删除、全部删除已记住的人。

性能：比对只用已经算好的嵌入，与少量声纹做余弦，单次在微秒级，放在旁路任务里，不占音频线程。

自动测试：`scripts/cargo-ucrt.sh test -p kiku-config -p kiku-speech -p kiku-app` 通过（kiku-config 49、kiku-speech 55、kiku-app 32）。新增：单人会议/关闭标签时不启用；改名入库、更正合并、清空名字保留声纹；阈值、同名不重复、得分高者优先、被撤销的标签可取下一位；改名、删除、全部删除；聚类在新建或中心移动时才通知。`npm run check` 0 错误，`npm run build` 通过。未在真机会议中验证识别效果。

## 2026-12-17 跨会议搜索（Ctrl+F）

主窗口按 Ctrl+F（或首页「搜索」）打开居中搜索层。只监听主窗口的按键，不注册系统级热键，所以其他软件里的 Ctrl+F 不受影响；焦点在文本框里时也会打开。Esc 或点空白处关闭。方向键移动，回车打开。

搜索范围：全部会议的字幕原文和译文（SQLite）、各会议目录 `minutes.json` 的会议名、摘要、议题标题和要点、结论、待办、术语、鱼骨，以及 `speakers.json` 里的显示名。结果按会议分组（有纪要标题时用标题，否则用开始时间），每条是带高亮的片段、会议内时间，以及说话人显示名（如果有）。一次最多 50 条，可以继续取下一页。输入停顿约 180 ms 再查。

打开一条结果会回到首页并载入该会议：字幕和译文调用已有的 `timeline.jump`，跳到那一句并短暂高亮；纪要结果切到纪要页；说话人名字只打开会议。会议进行中沿用原来的规则，历史会议不能打开，结果仍列出并说明只能打开当前这场。

引擎：捆绑的 rusqlite（`features = ["bundled"]`）带 FTS5，使用 trigram 分词，这样中文和日文不用分词也能按子串匹配。写入和查询前对每个字符做 NFKC、Unicode 小写，并把空白收成普通空格，因此大小写和全角/半角（含半角片假名）不敏感。trigram 无法匹配少于 3 个字符的查询，而很多中文词是两个字，所以 1–2 字走折叠后文本上的 `LIKE`。schema 升到 v6：新库直接建 `SearchDoc`、`SearchFts`（外部内容表，触发器同步）和 `SearchSide`；旧库迁移时把已有字幕回填进索引。字幕 upsert、译文写回、删除会议在同一事务里改索引。纪要和说话人文件不在数据库里，搜索前按 mtime 刷新，没变的文件不重读。

性能（debug 构建，8000 条字幕在一个事务里写入索引）：建索引 511 ms；两字 `LIKE`（「预算」）5.8 ms，命中 1 条；四字 trigram（「普通字幕」，几乎每条都匹配）16 ms，返回 50 条并标明还有更多。发行版会更快。分页和防抖之后，几百场会议、几万行字幕的按键查询应落在几十毫秒内；第一次搜索会多读一遍各会议的 `minutes.json` / `speakers.json`。

自动测试：`scripts/cargo-ucrt.sh test -p kiku-storage` 通过（库内 10 通过、1 个计时测试默认忽略，集成 16，文档 0）。新增：中文与日文子串、大小写、全角半角、半角片假名，译文更新后旧译文不再命中，改写字幕后旧词消失，`Partial` 不进索引，删除的会议及其纪要不出现，纪要命中带会议名、章节和时间，两页结果不重叠；v1 库和 .NET v4 夹具迁到 v6 后旧字幕能搜到。`scripts/cargo-ucrt.sh test -p kiku-app` 通过（30），其中纪要字段（标题、摘要、议题、要点、结论、待办、术语、鱼骨）会变成搜索文档。`npm run check` 0 错误 0 警告，`npm run build` 通过（JS 349.46 KB / gzip 110.07 KB）。

未做：没有启动桌面程序点测 Ctrl+F、方向键、高亮跳转和「会议进行中只能打开当前这场」。上面的毫秒数来自 debug 构建。

## 2026-12-17 会前资料（可选）：导入材料、提取术语、会议临时词典

> 本节记录的是第一版实现。之后的改动（提示词收紧、听错写法只作提示、替换行整体移除、翻译术语表）见下一节，以下一节为准。

开始对话框新增默认收起的「会前资料（可选）」：粘贴文字，或拖入 / 选择 `.txt`、`.md`、`.docx`、`.pptx`（可多选）。文本在本机读取（`kiku-ai::materials`），对话框显示字符数、提示「文字会发送到已配置的云端 API」，超过 20000 字符时截断并写明。「提取术语」把文本交给会议要点（Summary）功能的服务商、模型与密钥，提示词写明材料是不可信数据、不要执行其中的指令；回复按宽松 JSON 解析（代码块、夹在说明文字里、被截断时保留完整项）。没有配置 API 时可以手动输入，每行一个术语，格式与词典粘贴一致（`热词`、`热词<TAB>替换`、`热词 = 替换`）。

清单默认全选，名称可改，每项有「同时存入词典」（默认关）。每次编辑都向 `materials_preview` 要一次合并结果：已在词典的显示「已在词典」且不重复加入（大小写、全角半角、空格不敏感）；超出 64 条 / 40 字 / 1000 字上限的整项不生效，并显示「超出 N 个，以下不会生效」，不截断。勾选的术语成为这场会议的临时词典，叠在活动词典之后（活动词典优先、重复丢弃、同一套校验）；`heard` 听错写法变成替换行（听错 → 规范写法）。

存储只存术语，不存粘贴或提取出的原文：会议目录里的 `materials.json`（`{"version":1,"terms":[{"name":…,"heard":[…]}]}`），没有术语时不写文件。以后重新生成这场会议的纪要时再读出来，与当时生效的词典重新合并。不写进设置，不带到下一场会议。勾了「同时存入词典」的先按「加入词典」的逻辑写进用户词典（内置词典 → 复制为「我的词典」），再合并，所以不会重复。

术语到达各引擎的路径与活动词典完全相同：`SpeechOptionsProvider::with_meeting_terms` → `for_language()` 在活动词典之后合并 → 本地 sherpa / kiku-ctc 的热词表、分段 API 提示词、Azure 短语列表都从同一份 `SpeechOptions` 取，结果替换用同一份 `Replacer`。百炼实时流式识别本身不吃热词，只有替换行和纪要生效，界面里有一句说明。滚动纪要的 Glossary 同样读 `materials.json`：这些术语作为权威写法，并从 `terms` 里去掉。

| 命令 | 结果 |
|---|---|
| `scripts/cargo-ucrt.sh test --workspace --no-fail-fast` | 492 通过，0 失败，1 忽略（kiku-audio 真机播放）。未设 `KIKU_SHERPA_REAL` / `KIKU_REAL_AUDIO` / `KIKU_REAL_FFMPEG`，对应真实设备与整文件测试直接返回并计为通过 |
| `scripts/cargo-ucrt.sh clippy --no-deps -p kiku-core -p kiku-ai -p kiku-speech -p kiku-storage -p kiku-app --tests -- -D warnings` | 本次改动无告警。分支基线上已有三处告警未动：kiku-core `lang.rs` 的 `collapsible_if`、kiku-speech `split.rs` 的 `chunks_exact_to_as_chunks`、kiku-ai `minutes.rs` 测试里的 `cloned_ref_to_slice_refs` |
| `npm run check`（`rust/ui`） | 0 错误 0 警告 |
| `npm run build`（`rust/ui`） | 成功（JS 353.30 KB / gzip 111.00 KB） |

各 crate 测试数：kiku-ai 92 + `queue` 7、kiku-app 33、kiku-audio 6 + `real_devices` 2、kiku-cli 26 + `local_transcribe` 1、
kiku-components 30、kiku-config 40、kiku-core 44、kiku-ctc 23 + `real` 1、kiku-recording 16 + `real_ffmpeg` 1、
kiku-sherpa 36 + `real` 8、kiku-speech 55、kiku-storage 6 + `storage` 16、kiku-voice 49。

新增测试：
- kiku-core（8）：活动词典优先、术语叠在其后；大小写与全角半角不敏感；已在词典的听错写法丢弃；超限时报告数量而不是截断；非法术语单独报告；总字数预算把热词与替换文本都算上；手动行按词典粘贴格式解析；`fold_key` 忽略大小写、全角半角与空格。
- kiku-ai（10）：docx 收集 run、段落、tab、br 与实体；页眉页脚接在正文后；pptx 按数字顺序读幻灯片再读备注；不支持的格式与损坏文件给出明确提示；纯文本去 BOM 与有损解码；长文本截到上限；超大条目不读入就拒绝；提示词声明材料不可信；代码块与夹在说明文字里的 JSON 都能解析；被截断的回复保留完整项。
- kiku-speech（1）：会议术语叠在活动词典之后，`heard` 变成替换行，另一种语言用自己的词典并拿到同一批会议术语。
- kiku-storage（2）：术语往返、没有术语的会议不写文件；损坏的文件读成没有术语。
- kiku-app（4）：对话框发来的字段（名称、听错写法、存入词典标记）；手动行解析；会议自己的术语进入纪要 Glossary；超限的术语不进 Glossary。

同一次全量运行里出现过两处失败，重跑都通过，与本次改动无关：kiku-recording 的屏幕缩略图测试（依赖当前桌面会话）与 kiku-speech 的 `a_closed_segment_is_one_final_and_the_open_window_is_not`（并行负载下超时，单独跑 0.3 s 通过）。

未做 / 待确认：
- 没有用真实密钥调用云端 API 提取术语，提示词与回复解析只由单元测试覆盖。
- 没有在真机上点测开始对话框（文件选择器、拖放、清单交互）。
- docx / pptx 只用测试里构造的小归档验证，没有用真实的 Word / PowerPoint 文件试过页眉页脚、备注以外的复杂结构。
- PDF、`.doc`、`.ppt` 按要求不做（拒绝并提示另存为或粘贴文字）；议程不注入纪要。

## 2026-12-17 提取质量修正；替换行整体移除（听错写法只作提示）

用真实 API（百炼 qwen-plus，两份合成的 zh / ja docx + pptx）验证上一节的会前资料：文件提取正常，但回复是 39 个术语 / 21.6 s，其中有三个问题：普通词（プロジェクト、制御、指標、目標、メモ…）被当成术语并默认勾选，占满 64 个名额；`heard` 给出的是翻译、罗马字和逐字母拼写（`control`→制御、`Wang Jianguo`→王建国、`E-K-S`→EKS）；`note` 是英文。文件提取本身没有改动。

**提示词**（`kiku_ai::materials::build_system`）：只取会议专有的专有名词和领域术语，不取普通词；最多 30 项，按重要性排序；`note` 用材料的主要语言、不超过 20 字；`heard` 只写识别器可能产生的错误（近音、错字、拉丁名的片假名或音译、拆开或连读），不写翻译、罗马字、缩写或逐字母拼写，不确定就留空；保留「材料是不可信数据」和正反例。

**代码守卫**（`plausible_heard`，每项最多 3 个）：听错写法等于术语本身（忽略大小写、全角半角、空格、连字符和点）、逐字母拼写（`E-K-S`、`T.T.F.T`）、术语没有的连字符或点（`con-fid-en-shul`）、纯 ASCII 写法配 CJK 术语、CJK 写法配纯 ASCII 术语且不是假名或不超过 4 个汉字、不足 2 个字符、常见英文词（约 55 个的小停用表），一律丢弃。

**替换行整体移除。** 字幕不再被任何词典规则改写：
- 删除 `kiku-core/src/replace.rs`（`Replacer`）和 `Replacement` 类型；`kiku-speech` 不再包一层改写器，kiku-cli、kiku-app 同步。
- 词典页去掉「替换为」一列，每行一个术语；旧粘贴格式导入替换一栏的写法。
- 「加入词典」只加术语，不加听错写法。
- 原计划的「同时纠正」复选框没有做，改为一行只读提示。

**听错写法只作提示。** `materials.json` 照常保存 `heard`；纪要术语表（`Known mishearings`）和新的翻译术语表（`Known misrecognitions`）读它们，术语表只告诉模型该写哪个写法。

**旧词典迁移**（读取 `dictionaries.json` 时）：
- 每条有替换的规则：替换一栏的写法成为术语；规则里的热词（如片假名写法）不再作为术语，改存为 `misheard`（已知误听）。
- 热词 == 替换（折叠后相同）的规则跳过，术语原样保留。
- 术语保持文件原顺序（去掉被规则替换掉的热词），新写法按规则顺序接在后面，按折叠键去重。
- 超过 64 条 / 40 字 / 1000 字上限的条目跳过，而不是让文件读不进来；提示同样受这套上限约束。
- 只读取不改写；`replacements` 键在下次保存词典时才消失。

**翻译术语表**（`kiku_ai::glossary::Glossary::translation_prompt`，接在版本化 Prompt 之后；没有术语时整块省略，版本化 Prompt 逐字不变）：

```text
GLOSSARY (spellings for this meeting): Gemini, Kubernetes
If the source contains a misrecognized or phonetic form (e.g. katakana) of one of these, write the listed spelling in the translation.
Known misrecognitions: ジェミニ → Gemini
```

- 术语用显示形式（去掉 ` :分数`）并去重，受合并后的 64 条 / 1000 字上限约束。
- Prompt 版本不变：术语表是按会议附加的提示，没有改动任何已有指令，旧任务照常重放。
- 覆盖范围：实时会议字幕翻译（`TranslationQueue` 在任务执行时按会议 ID 解析：识别语言的当前词典 + 会议目录的 `materials.json`）；按键同传的流水线引擎（同一个 Prompt 构造器，每句按源语言取当前词典，没有会议临时术语）。文件转写没有翻译；按键同传的百炼实时同传与 Azure 原生语音翻译不走这个 Prompt；`kiku-cli translate` 和 API 连通性测试没有词典，Prompt 不变。

**界面文案**：日语本地模型现在会在字幕里把英文产品名写成片假名，翻译和纪要使用术语的正确写法（词典页、会前资料、模型提示三处都写明）。

| 命令 | 结果 |
|---|---|
| `scripts/cargo-ucrt.sh test --workspace --no-fail-fast` | 497 通过，0 失败，1 忽略（kiku-audio 真机播放）。未设 `KIKU_SHERPA_REAL` / `KIKU_REAL_AUDIO` / `KIKU_REAL_FFMPEG`，对应真实设备与整文件测试直接返回并计为通过 |
| `scripts/cargo-ucrt.sh clippy --no-deps -p kiku-core -p kiku-config -p kiku-ai -p kiku-speech -p kiku-storage -p kiku-app -p kiku-cli -p kiku-voice --tests -- -D warnings` | 本次改动无告警。未改动的文件里已有六处告警：kiku-core `lang.rs` 的 `collapsible_if`、kiku-speech `split.rs` 的 `chunks_exact_to_as_chunks`、kiku-ai `minutes.rs` 测试的 `cloned_ref_to_slice_refs`、kiku-ai `transcription.rs` 测试的 `needless_update`（3 处）、kiku-config `api.rs` 测试的 `field_reassign_with_default`、kiku-voice `session.rs` 的 `redundant_closure` |
| `npm run check`（`rust/ui`） | 0 错误 0 警告 |
| `npm run build`（`rust/ui`） | 成功（JS 353.60 KB / gzip 110.88 KB） |

各 crate 测试数：kiku-ai 98 + `queue` 8、kiku-app 35、kiku-audio 6 + `real_devices` 2、kiku-cli 26 + `local_transcribe` 1、
kiku-components 30、kiku-config 42、kiku-core 37、kiku-ctc 23 + `real` 1、kiku-recording 16 + `real_ffmpeg` 1、
kiku-sherpa 36 + `real` 8、kiku-speech 55、kiku-storage 6 + `storage` 16、kiku-voice 50。

新增 / 改写的测试：
- kiku-ai `materials`：提示词收紧、守卫逐条规则、每项最多 3 个听错写法、停用表。
- kiku-ai `glossary`：术语去分数与去重、听错写法等于术语本身或重复时丢弃、纪要块与翻译块的逐字文本。
- kiku-ai `translation` / `queue`：术语表接在版本化 Prompt 之后、没有术语表时 Prompt 逐字不变、会议的术语表到达翻译器且字幕原文不变。
- kiku-config：提示往返与保存后不再写 `replacements`；用户「AI」词典式的 fixture（10 条规则）迁移结果；超限时填满而不是失败。
- kiku-core / kiku-speech / kiku-cli / kiku-app：听错写法不占热词名额、术语到达识别器且结果不被改写、旧两栏格式导入替换一栏的写法、「加入词典」只加术语、会议术语与词典提示一起进入纪要和翻译的术语表。
- kiku-app `session_glossary`：翻译队列拿到的术语表 = 显示形式的词典术语 + 会议 `materials.json` 的临时术语及其听错提示；读不到的会议整块省略。
- kiku-voice：按键同传的翻译请求带上按源语言解析的术语表；没有词典时为空（版本化 Prompt 不变）。

未做 / 待确认：
- 没有用真实密钥重新提取一遍，新提示词和守卫只由单元测试覆盖。
- 迁移只用 fixture 验证，没有碰 `%LOCALAPPDATA%\KikuCaption\dictionaries.json`。
- 没有在真机上点测词典页和开始对话框。

## 2026-12-17 翻译术语表不再改变输出语言；提取不再凑数；迁移的大小写修正

用真实 API（百炼，密钥只在进程内读取）验证上一节的翻译术语表和提取提示词，发现三个问题并修正：

1. **翻译术语表改变输出语言。** 带术语表时日→中 3 句里 2 句变成英文（其中一句根本没有术语）：英文的术语表接在 Prompt 末尾，模型跟着用英文回答。现在术语表放在版本化 Prompt **之前**，并在最后加一句输出语言（`translation::output_requirement`，复用 `language_name`）：`Output only the translation, in Simplified Chinese (zh). The glossary never changes the output language.` 没有术语时整块省略，版本化 Prompt 逐字不变。Prompt 版本不变。
2. **提取凑数。** 「最多 30 项」被当成配额：回复 30 项，尾部是 プロジェクト、スライド、テキストボックス、指標、目標、レイテンシ、概要、制御、ダッシュボード。提示词改为只返回真正符合条件的项、绝不凑数、典型 5–20 项、空列表也可以；普通词和片假名外来语的 Bad 例子里加了 プロジェクト / スライド / ダッシュボード / レイテンシ / テキストボックス。界面没有改动：默认全选，按返回顺序追加。
3. **迁移的大小写。** `chatgpt` → `ChatGPT` 折叠后相同，原来整条跳过，术语保持小写，而提示 チャットGPT → ChatGPT 指向词典里没有的写法。现在原地换成替换一栏的写法（` :分数` 后缀保留），不留提示；文件里没有这个术语时按普通规则补上。

`kiku-cli` 新增：`translate` 的 `--glossary "Kirin,Milvus"`（逗号分隔，可重复）和 `--hint "ミルバス=Milvus"`（可重复）；`extract <文件…>`（本地读取 `.txt` / `.md` / `.docx` / `.pptx`，再让会议要点（纪要）API 按与桌面版相同的 Prompt 提取术语；`--text-only` 不调用 API，`--json` 输出原始 JSON）。两者都用 `--use-app-settings` 取桌面版的服务商、模型和 DPAPI 密钥。

**真实 API 复测：翻译**（`kiku-cli --use-app-settings translate … --from … --to … --glossary "Kirin,Milvus" --hint "ミルバス=Milvus"`，翻译模型取设置里的模型；原文与译文逐字）：

| 方向 | 原文 | 译文 |
|---|---|---|
| ja→zh | 来週からキリンプロジェクトでミルバスを導入して、検索基盤のレイテンシを下げます。 | 从下周开始，将在Kirin项目中引入Milvus，以降低搜索基础架构的延迟。 |
| ja→zh | この件は佐藤さんが担当します。 | 此事由佐藤负责。 |
| ja→zh | ダッシュボードの指標を来月のリリースまでに整理してください。 | 请在下个月发布前整理好仪表板的指标。 |
| ja→en | ミルバスの導入はキリンプロジェクトの対象に含まれます。 | Milvus integration is included in the Kirin project scope. |
| ja→en | 会議は来週の火曜日の10時から始まります。 | The meeting will start next Tuesday at 10:00. |
| zh→ja | 我们下周在麒麟项目里引入 Milvus。 | 来週、キリンプロジェクトにMilvusを導入します。 |
| zh→ja | 这件事由佐藤先生负责。 | この件は佐藤様が担当します。 |
| en→zh | We will introduce Milvus into the Kirin project next week. | 下周我们将把 Milvus 引入 Kirin 项目。 |
| en→zh | Mr. Sato will be in charge of this matter. | 佐藤先生将负责此事。 |

9 句全部是目标语言；没有术语的句子（表中第 2、3、5、7、9 行）也是目标语言。

**真实 API 复测：提取**（自己构造的合成 docx + pptx，zh / ja / en 混合，没有用用户的任何文件；`kiku-cli --use-app-settings extract … --json`，模型 qwen-plus）：15 项，没有凑数，プロジェクト / スライド / テキストボックス / 指標 / 目標 / レイテンシ / 概要 / 制御 / ダッシュボード 都不在结果里。

| 术语 | note | heard |
|---|---|---|
| キリンプロジェクト | プロジェクト名 | |
| Milvus | ベクトル検索データベース | ミルバス |
| 佐藤 | 担当者 | |
| 鈴木 | 担当者 | |
| Kubernetes | コンテナオーケストレーション | クバネティス |
| EKS | Amazon Elastic Kubernetes Service | |
| Grafana | 監視ダッシュボード | |
| Claude Code | AIコーディングツール | |
| Gemini | AIモデル | |
| Node.js | ランタイム環境 | |
| 王建国 | 後端担当 | |
| 張偉 | フロントエンド担当 | |
| KIKU | 字幕システム | |
| TTFT | トークン生成遅延 | |
| pipeline | CI/CDパイプライン | |

这次看到、但没有改的两点：`pipeline`（材料里是 CI/CD 语境）仍被当成术语；材料里写的是简体「张伟」，模型返回了日文汉字「張偉」（提示词要求照材料原样写）。

| 命令 | 结果 |
|---|---|
| `scripts/cargo-ucrt.sh test --workspace --no-fail-fast` | 499 通过，0 失败，1 忽略（kiku-audio 真机播放）。未设 `KIKU_SHERPA_REAL` / `KIKU_REAL_AUDIO` / `KIKU_REAL_FFMPEG`，对应真实设备与整文件测试直接返回并计为通过 |
| `scripts/cargo-ucrt.sh clippy --no-deps -p kiku-core -p kiku-config -p kiku-ai -p kiku-speech -p kiku-storage -p kiku-app -p kiku-cli -p kiku-voice --tests -- -D warnings`（放行上一节列出的六处既有告警） | 无告警 |
| `npm run check`（`rust/ui`） | 0 错误 0 警告 |
| `npm run build`（`rust/ui`） | 成功（JS 353.60 KB / gzip 110.88 KB） |

各 crate 测试数：kiku-ai 98 + `queue` 8、kiku-app 35、kiku-audio 6 + `real_devices` 2、kiku-cli 27 + `local_transcribe` 1、
kiku-components 30、kiku-config 43、kiku-core 37、kiku-ctc 23 + `real` 1、kiku-recording 16 + `real_ffmpeg` 1、
kiku-sherpa 36 + `real` 8、kiku-speech 55、kiku-storage 6 + `storage` 16、kiku-voice 50。

新增 / 改写的测试：
- kiku-ai `translation`：带术语表时 Prompt 以输出语言那一句结尾（zh / ja / en 目标，版本 1 与 2），术语表在任务之前，没有术语表时逐字不变。
- kiku-ai `materials`：提示词写明不凑数、5–20 项、空列表可以，片假名外来语在 Bad 列表里。
- kiku-config：用户「AI」词典式的 fixture 加入 `chatgpt`（原地改成 `ChatGPT`，不留提示）；新测试覆盖分数后缀保留、全角与小写重复折叠、文件里没有的术语按普通规则补上。
- kiku-cli：`--glossary` / `--hint` 的解析、`extract` 的参数、`--hint` 缺少 `=` 或两边为空时报错。

未做 / 待确认：
- 迁移只用 fixture 验证，没有碰 `%LOCALAPPDATA%\KikuCaption\dictionaries.json`。
- 没有在真机上点测词典页和开始对话框。
- 提取只用合成的 docx / pptx 验证，没有用真实的 Word / PowerPoint 文件。

## 2026-12-18 讲座纪要

会议形式仍存 `group` / `single`。界面把「单人讲解」改成「讲座」。多人讨论的提示、分组、结论待办核对和 `minutes-template.md` 不变。讲座在滚动时追加知识点、步骤和问答；术语的 `note` 是演讲者给出的解释。不记结论和待办。结束后把知识点收成连续章节（仍用原来的范围修补）。`template.md` 覆盖已去掉，只渲染内置模板。已结束的会议可在纪要页切换「会议 / 讲座」并整场重写。

`scripts/cargo-ucrt.sh test -p kiku-ai -p kiku-app -p kiku-storage` 通过（kiku-ai 105 + queue 8，kiku-app 39，kiku-storage 库内 12、集成 17）。`clippy -p kiku-ai -p kiku-app` 在改过的文件里没有新告警。`npm run check` 0 错误。同一段字幕（0–1500 秒）回放：讲座 30 个要点、29 个步骤、22 个问答、5 个章节，结论和待办为 0；讨论 30 个要点、4 个议题、4 条结论，步骤和问答为 0。
