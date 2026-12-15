# 本地模式的英语、中文模型选型（2026-12-15）

结论：**英语用 NVIDIA Parakeet TDT 0.6B v3（sherpa-onnx int8 transducer），中文用 X-ASR zh-en（Zipformer transducer，带标点，int8）**。两者都在 sherpa-onnx 2.0.4 上跑，都能做热词解码；日语保持现在的 Parakeet-ja CTC。应用只加载所选语言的模型。

## 0. Parakeet 是不是“多语言流式模型”

不完全是。按 Hugging Face 模型卡（2026-12-15 查询）：

- `nvidia/parakeet-tdt-0.6b-v3`：25 种欧洲语言（含英语、俄语、乌克兰语），**不含中文和日语**，CC-BY-4.0。它是**离线**模型（FastConformer + TDT），能自动判断语言。NeMo 可以用局部注意力处理长音频，也可以用分块（buffered）脚本模拟流式，但模型本身不是 cache-aware 流式。
- `nvidia/parakeet-tdt_ctc-0.6b-ja`：只做日语，就是我们现在用的模型（离线）。
- Parakeet 名下的其他模型（`parakeet-tdt-0.6b-v2`、`parakeet-ctc-0.6b/1.1b`、`parakeet-rnnt-0.6b/1.1b`、`parakeet-tdt-1.1b`、`parakeet-tdt_ctc-110m`）都是英语；另有越南语（`parakeet-ctc-0.6b-Vietnamese`）、丹麦语（`parakeet-rnnt-110m-da-dk`）。**没有中文的 Parakeet**。
- 真正的流式（cache-aware FastConformer，只算新到的块）是这些：`parakeet_realtime_eou_120m-v1`（英语，带句尾检测）、`nemotron-speech-streaming-en-0.6b`（英语）、`multitalker-parakeet-streaming-0.6b-v1`（英语多人）、`parakeet-unified-en-0.6b`（英语，离线和流式同一个模型）、`stt_en_fastconformer_hybrid_large_streaming_multi`。除最后一个是 CC-BY-4.0 外，都是 NVIDIA Open Model License。
- 覆盖中文的 NVIDIA 开放模型：`nvidia/nemotron-3.5-asr-streaming-0.6b`（2026-06，cache-aware 流式 RNN-T，编码器就是 Parakeet FastConformer，40 个语言区域，OpenMDW-1.1 许可，可商用、可再分发）。但模型卡把普通话列为“broad-coverage”档，FLEURS 上 CER 约 19.3–20.6%（日语约 11.5–13.9%），sherpa-onnx 也没有它的导出（只有英语版 `nemotron-speech-streaming-en-0.6b`）。更老的 `stt_zh_conformer_transducer_large`、`stt_zh_citrinet_1024_gamma_0_25`（2022，AISHELL-2 训练）不叫 Parakeet。

所以“多语言”要分开看：v3 只覆盖欧洲语言；同时覆盖中日英又是流式的，只有 Nemotron 3.5 ASR，而它的中文精度和部署条件目前都不适合我们。

## 1. 测试条件

- 机器、模拟器、线程数都与之前的日语/英语测试相同：Windows 11 VM，Ryzen 7 7700（16 逻辑核），无 GPU；`common/stream_sim.py`，Silero VAD 切段，说话中每 1 s 出一次临时字幕，段结束后整段出最终字幕，单识别线程，4 线程推理。运行时是应用锁定的 sherpa-onnx **2.0.4**（Python 包）。
- 英语：NASA 播客第 403 期前 5 分钟，参考稿同前（`data/en_reference_5min.txt`）。nasa.gov 上的 mp3 已经重新上传、去掉了开头 36 s 的电台宣传，所以这次从 0:00 截取，内容与之前相同；Silero 切成 23 段（之前 24 段），因此英语数字全部重测，不沿用 12-14 的结果。
- 中文会议：AISHELL-4 测试集 `S_R004S03C01`（Apache-2.0），小会议室 8 通道远场阵列取第 0 通道，695.5–995.5 s，两位说话人（超市、蛋糕店经营讨论），36 段。参考是该窗口内的 TextGrid 标注。
- 中文对话：ASCEND 测试集第 3 场（CC BY-SA 4.0），香港两位学生的普通话夹英语自由对话，按原始时间放回时间轴，61 段。参考是数据集转写。
- 打分：英语 WER（Whisper 规范化）。中文去说话人标签、NFKC、繁转简、阿拉伯数字转汉字数字（参考稿用汉字写数字）、去标点空格，按“汉字 + 整个英文单词”计错误率；ASCEND 因夹英语，实际是 MER。
- RTF = 最终字幕解码耗时 ÷ 语音时长；占用率 = 临时 + 最终字幕总耗时 ÷ 音频时长；内存是进程峰值 RSS（Python 进程，含约 30 MB 解释器）。
- 复现方法见 `README.md`。原始结果在 `../results/ml-*.json`，汇总表 `summary.md`。

## 2. 英语

| 模型（sherpa-onnx int8） | 架构 | WER | CER | RTF | 占用率 | 最终字幕延迟 p50/p90 | 峰值内存 | 模型 | 热词 | 许可 |
|---|---|---|---|---|---|---|---|---|---|---|
| **Parakeet TDT 0.6B v3** | FastConformer + TDT | **4.45%** | 3.37% | 0.045 | 0.32 | 0.93 / 1.15 s | 1194 MB | 640 MB | 可（modified beam search） | CC-BY-4.0 |
| Parakeet Ultra（Moondream 对 v3 的后训练） | 同上 | 4.57% | 3.40% | 0.056 | 0.40 | 1.12 / 1.57 s | 1191 MB | 640 MB | 可 | CC-BY-4.0 |
| X-ASR zh-en | Zipformer transducer | 4.68% | 3.07% | 0.020 | 0.14 | 0.60 / 0.75 s | 575 MB | 168 MB | 可 | Apache-2.0 |
| Parakeet TDT-CTC 110M（CTC 分支） | FastConformer CTC | 6.56% | 5.02% | 0.018 | 0.12 | 0.58 / 0.71 s | 478 MB | 126 MB | kiku-ctc 可复用 | CC-BY-4.0 |
| SenseVoice Small（原版 2024-07-17） | SANM CTC | 7.38% | 5.78% | 0.025 | 0.17 | 0.65 / 0.80 s | 423 MB | 229 MB | 否 | FunASR 模型协议 |
| SenseVoice（sherpa 2025-09-09，粤语微调版） | SANM CTC | 38.64% | 16.45% | 0.024 | 0.17 | 0.64 / 0.78 s | 421 MB | 226 MB | 否 | Apache-2.0 |

参考：12-14 的测试（旧切段）里 Qwen3-ASR-0.6B 3.04%、whisper-large-v3-turbo 3.40%，但在这台 CPU 上都跟不上实时（占用率约 1.0，延迟 10–28 s）。

- v3 和 Ultra 的差别在噪声范围内，v3 更快，是 NVIDIA 官方模型，选 **v3**。
- X-ASR 的英语也很好（4.68%），而且只有 168 MB；但 v3 更准，且英语是它的主场。
- 110M CTC 小而快，但 WER 高 2 个点。

### 英语热词

热词表 `hotwords_en.txt`（16 个本期节目的人名、术语），负对照 `hotwords_en_negative.txt`（10 个未出现的词）。召回只计口播（去掉稿子里 “Chris Williams:” 这样的说话人标签），共 24 次。

| 配置 | WER | 召回 | 误插入 | 占用率 |
|---|---|---|---|---|
| v3 贪心 | 4.45% | 23/24 | 0 | 0.32 |
| v3 beam 4，负对照 | 3.98% | 23/24 | 0 | 0.46 |
| v3 beam 4 + 热词，**热词按 tokens.txt 最少片数切** | 6.21% | 22/24 | 0 | 0.49 |
| 同上，分 2.5 | 7.38% | 22/24 | 0 | 0.46 |
| 同上，beam 8 / 16（只测最终字幕） | 8.78% / 8.55% | 23/24 | 0 | — |
| 同上，去掉长短语 “Houston We Have a Podcast” | 4.22% | 23/24 | 0 | — |
| **v3 beam 4 + 热词，sherpa 用模型自带 bpe.vocab 编码** | **3.86%** | **24/24** | 0 | 0.45 |
| 同上，负对照 | 3.98% | — | 0 | 0.46 |

- 自己按 `tokens.txt` 切热词时，切法可能和模型实际输出的 SentencePiece 切法不同（`▁Pod cas t` 对 `▁pod cast`）。长短语的前半段匹配上、尾巴对不上时，带着未完成热词加分的路径会占满 beam，把后半句整段吞掉（“Houston we have a” 之后的一大段丢了）。sherpa 2.0.4 没有上游 PR #4193 的 fallback 修复。
- 改成把原词交给 sherpa、用 v3 自带的 `bpe.vocab` 编码（`modeling_unit=bpe`）后，切法与模型一致，WER 3.86%（四个配置里最好），唯一漏掉的 Brigham（贪心写成 Bringham）也纠正了，负对照无误插入。**应用采用这种方式**，因此 catalog 里给 v3 多下载一个 `bpe.vocab`（117 KB）。
- 注意：sherpa 只要遇到一个编码成 `<unk>` 的词就会**整份丢弃**热词表，所以应用在交给 sherpa 前会跳过含有词表里没有的字符的词（例如英语词典里混进的汉字）。
- 束搜索比贪心慢：占用率 0.32 → 0.45，最终字幕 p50 0.93 → 1.22 s。

## 3. 中文

### 会议（AISHELL-4，远场）

| 模型（sherpa-onnx int8） | CER | RTF | 占用率 | 最终延迟 p50/p90 | 峰值内存 | 模型 | 热词 | 许可 |
|---|---|---|---|---|---|---|---|---|
| **X-ASR zh-en（punct）** | **4.44%** | 0.021 | 0.13 | 0.59 / 0.71 s | 570 MB | 168 MB | 可 | Apache-2.0 |
| FireRedASR2（CTC 分支） | 4.44% | 0.221 | 0.84 | 1.68 / 5.14 s | 975 MB | 740 MB | 否 | Apache-2.0 |
| SenseVoice Small（原版，指定 zh） | 4.72% | 0.025 | 0.16 | 0.59 / 0.74 s | 420 MB | 229 MB | 否 | FunASR 模型协议 |
| SenseVoice Small（原版，auto） | 4.91% | 0.025 | 0.15 | 0.59 / 0.73 s | 420 MB | 229 MB | 否 | 同上 |
| Paraformer-zh（2025-10-07） | 5.37% | 0.020 | 0.12 | 0.58 / 0.69 s | 384 MB | 228 MB | 否 | FunASR 模型协议 |
| SenseVoice（粤语微调版，zh） | 5.65% | 0.027 | 0.17 | 0.59 / 0.75 s | 417 MB | 226 MB | 否 | Apache-2.0 |
| Zipformer CTC zh（2025-07-03） | 8.06% | 0.026 | 0.16 | 0.61 / 0.74 s | 928 MB | 350 MB | 否 | Apache-2.0 |

### 对话夹英语（ASCEND）

| 模型 | MER | RTF | 占用率 | 峰值内存 |
|---|---|---|---|---|
| **X-ASR zh-en** | **19.35%** | 0.028 | 0.07 | 489 MB |
| SenseVoice Small（原版，zh） | 22.73% | 0.029 | 0.07 | 417 MB |
| SenseVoice Small（原版，auto） | 23.46% | 0.029 | 0.07 | 414 MB |
| SenseVoice（粤语微调版） | 25.51% | 0.030 | 0.07 | 414 MB |
| FireRedASR2 CTC | 27.13% | 0.253 | 0.48 | 931 MB |
| Zipformer CTC zh | 39.74% | 0.030 | 0.07 | 708 MB |
| Paraformer-zh | 83.87% | 0.024 | 0.06 | 385 MB |

ASCEND 的绝对值偏高：说话轻、夹杂大量英语，参考稿还包含很多“嗯”。看相对差距即可。Paraformer 在夹英语时会大量插入错字。

### 中文热词（X-ASR）

| 配置 | 会议 CER / 召回 | ASCEND MER / 召回 |
|---|---|---|
| 贪心 | 4.44% / 12/12 | 19.35% / 16/22 |
| beam 4，负对照（10 个无关词） | 4.35% / 12/12，误插入 0 | 18.91% / 16/22，误插入 0 |
| beam 4 + 热词（`hotwords_zh_*.txt`） | 4.72% / 12/12 | **18.62% / 18/22** |

X-ASR 的中文 token 是带词首标记的单字（`▁的`），英文是区分大小写的 BPE，没有 `bpe.vocab`。所以中文热词逐字写成 `▁自 ▁制 ▁力`，英文按 tokens.txt 切。加热词后 `知识力→自制力`、`U S team→UST` 被纠正；会议上 12 个词贪心时已经全对，热词只带来“他/它”之类的随机差异（+0.3 点）。没有出现英文 v3 那种吞句。

### 选择

**X-ASR zh-en**：两份中文测试里都是最好或并列最好；夹英语的对话明显领先（19.4% 对第二名 22.7%）；自带标点和大小写；能做热词；模型只有 168 MB、RTF 0.02；Apache-2.0。FireRedASR2 在会议上一样准，但慢 10 倍（会议上占用率 0.84，最终字幕 p90 5 s）、740 MB、不能热词。SenseVoice 原版是第二选择（会议 4.72%，有语种识别），但 FunASR 模型协议不是标准开源许可（见第 5 节），也不能热词。

应用用的是 Hugging Face 上的文件（`csukuangfj2/sherpa-onnx-x-asr-zipformer-transducer-zh-en-punct-int8-2026-06-03`，提交 `ce812cc0`）。它的 encoder/decoder 和 GitHub 发布包里的不是同一次导出（字节数不同），两份都测了，三组音频上结果逐字相同。

## 4. 内存：只加载所选语言的模型

`mem_models.py`，每种组合一个新进程，加载后解码 10 s，进程 RSS：

| 加载的模型 | RSS |
|---|---|
| 日语 Parakeet CTC | 757 MB |
| 英语 Parakeet v3 | 833 MB |
| 中文 X-ASR | 390 MB |
| 日语 + 英语 | 1527 MB |
| 日语 + 中文 | 1085 MB |
| 英语 + 中文 | 1161 MB |

两个模型同时加载基本是相加，所以应用只加载当前本地识别语言的模型；切换语言时预热的旧模型被换掉。

## 5. 许可

| 模型 | 许可 | 再分发 / 商用 |
|---|---|---|
| Parakeet TDT 0.6B v3 | CC-BY-4.0 | 可以，需署名并注明许可 |
| X-ASR zh-en | Apache-2.0 | 可以 |
| Parakeet-ja（现有） | CC-BY-4.0 | 可以 |
| SenseVoice Small / Paraformer（未选） | FunASR Model Open Source License 1.1 | 允许使用、复制、修改、分享，需注明出处和模型名；但有“不得诋毁”的终止条款，且协议可单方修订并自动生效，**不是 OSI 开源许可**，商用前应由法务确认 |
| WSYue SenseVoice（sherpa 2025-09-09，未选） | Apache-2.0 | 可以 |
| FireRedASR2（未选） | Apache-2.0 | 可以 |
| Nemotron 3.5 ASR（未选） | OpenMDW-1.1 | 可以，需附许可全文和原有声明 |

模型都在运行时由用户下载，不打包进安装包；`THIRD_PARTY_NOTICES.md` 和 `licenses/` 记录署名和许可文本。

## 6. 局限

- 每种语言只有一段 5 分钟音频（中文两段），绝对数字有波动，看相对差距。
- 中文会议是远场阵列麦，和线上会议的系统声音不同；ASCEND 的对话按原始时间拼回，句间是静音而不是原始环境音。
- 所有模型都按 VAD 段整段识别（离线模型 + 应用的 partial 重识别），没有测各模型自己的流式模式。
- X-ASR 的英文热词仍按 tokens.txt 切（模型没有 `bpe.vocab`），长英文短语有和 v3 当初一样的切法不一致风险；中文热词不受影响。
