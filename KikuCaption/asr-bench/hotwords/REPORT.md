# Parakeet 日语本地模式的热词实验

只读实验，没有改 KikuCaption 的 Rust / scripts / docs。音频是深掘り FM 第 136 回开头 5 分钟（`136_5min.wav`，参照 `asr-bench/data/reference_5min.txt`），切段用的是现成的 `data/segments.json`（和现有 bench 同一套 Silero VAD）。线程数 4，CPU。CER 用 `common/score.py` 的同一套归一化（NFKC、去说话人标签、去标点空白）。热词召回同样先去掉说话人标签，所以稿里的 `今井智章:` 不会被算成一次口播。12 个热词在口播稿里一共 19 次。

模型：

- CTC：应用在用的 sherpa-onnx 导出 `parakeet-tdt_ctc-0.6b-ja-int8`（`model.int8.onnx` + `tokens.txt`，625.2 MB）。元数据 `comment = Only the CTC branch is exported`，`vocab_size = 3072`，输出 3073 维（最后一维是 `<blk>`）。
- TDT：`OpenVoiceOS/nvidia-parakeet-tdt_ctc-0.6b-ja-onnx` 的 int8（encoder 652 MB + decoder_joint 11 MB + vocab，合计 633.4 MB）。这不是 sherpa 的 encoder/decoder/joiner 三件套。

ORT 的 CTC 行用 onnx-asr 自带的 `nemo80` 前端（80 维 log-mel、per-feature 归一化）直接跑这份 ONNX。它和 sherpa 自己的 fbank 不完全相同，所以热词带来的变化要和 **ORT greedy** 比，不要和 sherpa 那一行比。两边 greedy 的 CER 只差 0.2 个点（15.87% 对 15.67%），热词命中同为 3/19。

## 1. sherpa-onnx 对这个 CTC 模型不理热词

版本是应用锁定的 **2.0.4**（2026-12-09）。结论：热词不会改变 CTC 的识别结果；按接口的不同，要么被丢掉，要么直接把进程打掉。

实证（第一段 0.358–15.772 s，`results/probe_sherpa.json`）：

| 做法 | 结果 |
|---|---|
| `from_nemo_ctc` + `greedy_search`，连跑两次 | 文本相同 |
| 只设 `hotwords_score=2.0`，`hotwords_file` 为空 | 和上面逐字相同 |
| 设了 `hotwords_file`，解码仍是 `greedy_search` | 进程没退出，文本仍逐字相同 |
| `create_stream(hotwords="今 井 智 章/...")`，以及 `hotwords=""` | 进程退出，码 `4294967295`（也就是 `-1`） |
| `decoding_method=modified_beam_search` 再加词表 | 进程退出 |

两次退出的 stderr 就是源码里的那两句：

- `sherpa-onnx/csrc/offline-recognizer-impl.h` 第 36–39 行。带热词的 `CreateStream` 默认实现直接 `SHERPA_ONNX_EXIT`：`Only transducer models support contextual biasing.` CTC 实现只重写了无参数的 `CreateStream()`（`offline-recognizer-ctc-impl.h` 第 223 行），所以只要 Python 传了非 `None` 的 hotwords（空字符串也算），就会走到这里。运行日志打在第 38 行。
- `offline-recognizer-ctc-impl.h` 第 192–219 行。没有 FST 图时，只接受 `greedy_search`，构造 `OfflineCtcGreedySearchDecoder`。其它解码方法在第 218 行退出：`Only greedy_search is supported at present.`
- 同一个文件里的 `DecodeStream` 只做特征、前向、greedy 解码、ITN。不读 context graph，也不读流上的热词。
- `offline-recognizer.cc` 第 94–100 行：`hotwords_file` 非空时要求 `modified_beam_search`，否则 `Validate()` 失败。命令行会在这里拦住。Python 的 `OfflineRecognizer(config)` **没有调用** `Validate()`，所以「词表 + greedy」能把识别器建出来，然后 CTC 解码器根本不看这个字段，输出与不加词表相同。
- `python/sherpa_onnx/offline_recognizer.py` 的 `from_nemo_ctc`（约 1116–1195 行）参数里没有 `hotwords_file` / `hotwords_score`。`create_stream(hotwords=...)`（约 2024–2057 行）会把字符串传进上面那个会退出的 C++ 入口。

因此：不要在这条 CTC 路径上调用 `create_stream(hotwords=...)`，进程会被打掉。词表文件也不会带来任何偏置。

## 2. 同一检查点的 TDT 头，sherpa 加载不了

官方导出脚本 `scripts/nemo/parakeet-tdt_ctc-0.6b-ja/export-onnx-ctc.py` 在导出前把 `decoder_type` 设成 `ctc`，元数据写明只导出 CTC 支。k2-fsa 的 `asr-models` 发布物只有 `model.int8.onnx` 和 `tokens.txt`。`csukuangfj/sherpa-onnx-nemo-parakeet-tdt_ctc-0.6b-ja-35000-fp16` 是空仓库。没有 encoder.onnx / decoder.onnx / joiner.onnx 这种 sherpa NeMo transducer 格式。

onnx-asr 的导出是 encoder + **融合的** `decoder_joint`，sherpa 的 `nemo_transducer` 不读这种图。要在 sherpa 里跑 TDT beam，得用 NeMo 重新导出三件套。这台机器是 Windows，C 盘当时大约 14 GB 空闲，NeMo + PyTorch 是数 GB 的 Linux 向安装，这次没有装，导出没有做。

源码上，**如果**模型是 sherpa 的 NeMo transducer（含 TDT），2.0.4 是支持热词的：

- `offline-recognizer-transducer-nemo-impl.h` 第 51–69 行：`greedy_search` 走 greedy 解码器；`modified_beam_search` 才建 context graph，并把 `model_->IsTDT()` 和 `hotwords_score` 传给 beam 解码器。
- `offline-transducer-modified-beam-search-nemo-decoder.cc` 第 335–377 行：joiner 输出比词表宽时切出 duration logits；热词只加在 **选 top-k token** 的那份 logits 上（第 353–368 行），假设的真正得分走 context graph，短语没走完会把加分收回。每个假设有自己的 `frame_offset`，按预测的 duration 跳帧（第 199–212、475–476 行）。duration 为 0 的 blank 不会把帧卡死。

这是源码能力，不是这次能跑起来的模型。

## 3. 五分钟播客上的实测

热词见 `hotwords_136.txt`（今井智章、エグジット、GitHub、マックアドレス、CVS、ライト、バリバリ、ポインター、ヘッダー、DNA、深掘りFM、コピーペースト）。负对照见 `hotwords_negative.txt`（帳票、帳票ID、様式、CSV、OCR、新幹線、富士山、歌舞伎座、奈良の大仏、量子もつれ），这些词在参照稿里出现 0 次。

CTC 的 prefix beam：beam 32，每帧 top-60，外加当前热词 trie 能走下去的 token（否则加分永远进不了 beam）。加分是自然对数，加在短语的每个 token 上，**只有短语走完才保留**；中途放弃会丢掉 pending。TDT 的 “logit” 行是 greedy，在 argmax 之前给 trie 的后继加上同样的分数，不收回。TDT beam 是这次写的研究解码器（beam 4，token top-8，5 个 duration 全展开），不是 sherpa 的那份。

RSS 是进程峰值。CTC 各行是在加载 TDT 之前量的。TDT 各行是同一个进程里删掉 CTC session 之后量的，Windows 没有把那块堆还回去，所以 1705 MB 是上界，不是 TDT 单独的占用。文件体积是干净的。

| 运行时 | 解码 | 热词 | CER | 召回 | 误插入 | RTF | 体积 | RSS |
|---|---|---|---|---|---|---|---|---|
| sherpa-onnx 2.0.4 | CTC greedy | 无（接口拒绝） | 15.87% | 3/19 (15.8%) | 0 | 0.044 | 625 MB | 909 MB |
| ORT 1.32 + nemo80 | CTC greedy | 无 | 15.67% | 3/19 (15.8%) | 0 | 0.036 | 625 MB | 939 MB |
| 同上 | CTC prefix beam | 无 | 15.48% | 3/19 (15.8%) | 0 | 0.082 | 625 MB | 943 MB |
| 同上 | prefix beam | 1.0 | 15.05% | 7/19 (36.8%) | 0 | 0.082 | 625 MB | 948 MB |
| 同上 | prefix beam | 1.5 | 15.05% | 7/19 (36.8%) | 0 | 0.082 | 625 MB | 949 MB |
| 同上 | prefix beam | 2.0 | 15.00% | 8/19 (42.1%) | 0 | 0.083 | 625 MB | 948 MB |
| 同上 | prefix beam | **3.0** | **14.76%** | **11/19 (57.9%)** | **0** | 0.083 | 625 MB | 948 MB |
| 同上 | prefix beam | 负对照 1.5 | 15.48% | — | 0 | 0.083 | 625 MB | 949 MB |
| 同上 | prefix beam | 负对照 3.0 | 15.48% | — | 0 | 0.083 | 625 MB | 949 MB |
| pyctcdecode 0.5 | beam 16，无 LM | 无 | 15.53% | 3/19 | 0 | 0.037 | 625 MB | 951 MB |
| pyctcdecode 0.5 | beam 16 | weight 10 | 15.53% | 3/19 | 0 | 0.037 | 625 MB | 950 MB |
| onnx-asr 0.13 | TDT greedy | 无（库没有这个参数） | 20.13% | 4/19 (21.1%) | 0 | 0.121 | 633 MB | 1705 MB* |
| 研究用 greedy 循环 | TDT greedy | 无 | 20.13% | 4/19 | 0 | 0.110 | 633 MB | 1703 MB* |
| 同上 | greedy + logit | 1.0 | 19.98% | 7/19 (36.8%) | 0 | 0.111 | 633 MB | 1703 MB* |
| 同上 | greedy + logit | 1.5 | 19.74% | 8/19 (42.1%) | 0 | 0.110 | 633 MB | 1703 MB* |
| 同上 | greedy + logit | 2.0 | 19.98% | 9/19 (47.4%) | 0 | 0.110 | 633 MB | 1703 MB* |
| 同上 | greedy + logit | 3.0 | 20.03% | 10/19 (52.6%) | 1 | 0.110 | 633 MB | 1703 MB* |
| 同上 | greedy + logit | 负对照 1.5 | 20.66% | — | 0 | 0.110 | 633 MB | 1703 MB* |
| 研究用 beam | TDT beam 4 | 无 | 27.67% | 4/19 | 0 | 0.324 | 633 MB | 1706 MB* |
| 同上 | beam 4 | 1.5 | 26.90% | 10/19 (52.6%) | 0 | 0.306 | 633 MB | 1706 MB* |
| 同上 | beam 4 | 3.0 | 24.63% | 14/19 (73.7%) | 3 | 0.301 | 633 MB | 1706 MB* |

\* 同一进程里 CTC 模型卸掉之后的水位，不是干净重启。

负对照 3.0 的 CTC 文本和「无热词的 prefix beam」逐字相同。无关词表没有伤 CER。

pyctcdecode 两行的假设也逐字相同。把 `<blk>` 换成空标签之后它能解码，但 `hotword_weight=10` 对这套 SentencePiece 没有作用。KenLM 没装，也不需要装：热词路径不依赖它。

CTC score 3.0 相对 ORT greedy，19 次里多对了这 8 次：今井智章 0→1（满）、エグジット 0→2（共 4）、マックアドレス 0→1、CVS 0→1、ライト 0→1、DNA 2→3（满）、深掘りFM 0→1。没动的是 GitHub、バリバリ、ヘッダー、コピーペースト，ポインター停在 1/3。前四个和声学差得远（ピットハーブ、ばりばり、ヘッダー被听成别的、コピー&ペースト）。

TDT greedy 的研究循环和 onnx-asr 0.13 的 greedy 在整段上 CER 相同（20.13%），第一段文本也逐字相同，循环是对齐的。logit 1.5 是 TDT 里 CER 最好的一档（19.74%，召回 42%，误插入 0）。负对照会把 CER 从 20.13% 拉到 20.66%：greedy 一旦把加分吃进 argmax 就不会收回。研究用 beam 比 greedy 差 4–7 个 CER 点，只能说明这个 Python beam 还不行，不能当成 sherpa 官方 beam 的成绩。

## 4. 会议片段（帳票）

`2026-11-05 10-37-14.wav` 上切了三段：0:10–1:20、34:40–35:25、1:41:40–1:42:50。参照是在应用现有转写上改了明显的错字（連場/徴兵/商標→帳票，洋式→様式），不是独立的全文听写。绝对 CER 只能当方向看，尤其后两段窗口里的话比参照长得多。

CTC prefix beam 在 score 3.0：

- 第一段：CSV 本来就对，帳票 仍然是 0/1。
- 第二段：帳票、帳票ID 仍是 0。様式、OCR 的计数超过了这份短参照（各多 1 次），所以出现 2 次「误插入」。更稳妥的读法是：加分没有把 帳票 拉出来。
- 第三段：様式和 CSV 本来就在，帳票 / 帳票ID 仍是 0。

TDT greedy logit 3.0 只在第三段打出 1 次帳票（2 次里的 1 次），前两段的帳票 仍是 0。第一段把本来没有的 CSV 补了出来。

和播客上的结果放在一起：bonus 救得了「听得很近」的词（ライト、CVS、DNA、深掘りFM），救不了汉字层面就换了的词（帳票 ↔ 連場/徴兵）。后一种更适合界面上的术语替换或用户确认，而不是单靠解码加分。

## 5. 其它运行时（这次没当成候选）

- **NeMo 自身**：文档里的 GPU-PB boosting tree 对 CTC 和 RNN-T/TDT 都能在解码时加短语，没有 CUDA 时走 PyTorch 实现（NeMo 维护者 2025-12 的说明）。CTC word spotter（`scripts/asr_context_biasing`）是另一条路：在 CTC 对数概率上做上下文图，再和 greedy 结果合并；混合模型的 transducer 头要借 CTC 头来做这件事。两边都要装 NeMo，这次没跑。
- **onnx-asr 0.13**：能跑这个日语模型的 CTC/TDT ONNX，`recognize` 没有热词参数。TDT 就是上面的 greedy 行。
- **parakeet-rs**（MIT OR Apache-2.0）：TDT greedy，外加 TurboBias（`set_hotwords`，对非 blank token 的 logit 加分，CTC 明确不支持）。模型列表是英语和多语 Parakeet，不是这份日语 CTC。机器上没有 `rustc`，没有编译。
- **transcribe-rs**（MIT）：ORT 上的 Parakeet TDT greedy，README 里没有 beam，也没有热词 API。同样没跑。
- **pyctcdecode**：见上表，热词无效。
- **torchaudio CTC decoder / k2 context graph**：要帧级 log-prob，我们已经从 ONNX 拿到了。prefix beam 就是这条路的一个小实现，不必再套一层 flashlight。
- **OpenVINO、TensorRT**：不提供热词解码。TensorRT 还要 NVIDIA GPU，这台机器按无 GPU 算。whisper.cpp 是另一类模型。直接用 ONNX Runtime 就是上面的 ORT 行，而且 TDT int8 的 ConvInteger 在 onnxruntime 1.22 上没有实现，1.32 可以加载。

## 6. 建议（先不改应用代码）

默认本地路径继续用现在的 **sherpa CTC greedy**。它最快（RTF 0.044），CER 15.87%，和 ORT greedy 同级。不要把热词传进 `create_stream`，那个调用会把进程杀掉。`modified_beam_search` 在这个 CTC 模型上同样会退出。

用户词表非空时，另开一条解码，不要换模型：

1. 仍用这份 CTC int8 ONNX，取出帧级 log-prob（输出名就是 `logprobs`）。前端可以用已经量过的 nemo80，也可以以后在 sherpa 里把 fbank 和 log-prob 露出来。两边 greedy 的 CER 差 0.2 个点。
2. 在 Rust 里做和 `ctc_decode.py` 一样的 prefix beam：beam 32、top-60，短语走完才保留加分。这次最好的工作点是 **score 3.0**：CER 14.76%（比 ORT greedy 低 0.9 个点），召回 15.8% → 57.9%，误插入 0；10 个无关词在 3.0 下没有改一个字。RTF 0.083，离实时还有一个数量级。
3. 词表只放专名和听写经常写错、但发音接近的说法。帳票 这种和 連場/徴兵 差一整块的汉字，这次加到 3.0 也没有被 CTC beam 改过来。
4. 不要为了热词改走 TDT。TDT greedy 的 CER 是 20.1%，即使用 logit 加分，最好也只到 19.7%，并且无关词会把 CER 抬高。sherpa 自己的 TDT beam 要等有人导出 encoder/decoder/joiner 才能评，官方脚本现在不导出那一支。
5. pyctcdecode、parakeet-rs 的 CTC 路径、NeMo 的 GPU boosting tree，都不适合作为 KikuCaption 的 Windows/macOS/Linux CPU 集成点。和现有引擎最贴的是：CTC ONNX + 应用侧的 token trie。

原始数字在 `results/summary.json`，sherpa 探针在 `results/probe_sherpa.json`。
