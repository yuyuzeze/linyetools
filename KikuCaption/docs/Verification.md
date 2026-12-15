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
