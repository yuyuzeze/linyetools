# 本地 CTC 热词：ort + Rust 解码器 vs 改 sherpa-onnx

只做了调研，没有改 `rust/`、`scripts/`、`docs/` 下的任何文件。原型和数据都在本目录：

- `proto/`：一次性的 Rust 原型，包含 fbank、ort 推理和带热词的 CTC prefix beam。它通过 path 依赖只读地引用仓库里的 `kiku-sherpa`，为的是让 sherpa 和 ort 在同一个进程里对比。
- `py/`：前端参照实现、knf 比对、扰动敏感性和变体搜索脚本。
- `results/`：原始输出（逐段文本）和打分。

源码行号以 sherpa-onnx **v2.0.4**（2026-12-09，提交 `4d40f91e`）为准。master（`986f8257`，2026-12-15）与 v2.0.4 之间，下文涉及的 CTC、特征和 C API 解码路径都没有变化（`git diff v2.0.4 HEAD` 只动了 VAD、cohere、diarization 等）。

## 0. 结论先行

1. **上游还没有 offline CTC 热词。** v2.0.4 和 2026-12-15 的 master 都只有 greedy 和 FST 两种解码。唯一相关的实现是 k2-fsa 成员 pkufool 的 PR [#1439 “[WIP] add CTC prefix beam search / hotwords”](https://github.com/k2-fsa/sherpa-onnx/pull/1439)，2024-10 开的，至今未合并，最后更新 2026-04（23 个文件，+837/−67）。有人在 PR 下追问过合并时间，没有得到时间表。
2. **方案 1（ort + Rust 解码器）原型已经在本机跑通**，用的是 MSYS2 UCRT64 的 `x86_64-pc-windows-gnu`，rustc 1.100.1：
   - `ort 2.0.0-rc.15` 配 `load-dynamic`，直接加载 `tools/sherpa-onnx/onnxruntime.dll`（**1.28.2**）。和 sherpa 在同一进程里拿到的是**同一个 HMODULE**，两边的 session 同时可用，没有出现冲突。
   - 5 分钟片段的 23 段上：ort greedy 的 CER 是 16.06%，sherpa greedy 是 15.87%。热词 beam（score 3.0，加了下面第 4 条的守卫）CER **15.24%**，召回 **3/19 → 11/19**，误插入 0。10 个无关词的负对照只改了 1 段，CER 只差 +0.05 点。
   - 4 线程下的 RTF：模型前向 0.043，和 sherpa 的 0.044 相同；Rust fbank 0.0002；beam32 只有 0.014（Python 版整条链路是 0.083）。ort-only 进程峰值工作集 884 MB，旧 bench 测的 sherpa 是 909 MB RSS。
3. **和 sherpa 逐字一致做不到，这也不是该追的目标。** 我按 sherpa 的源码完整复刻了前端，和真正的 kaldi-native-fbank 1.23.3 比，最大误差只有 6e-5。即便如此，23 段里也只有 12–13 段和 sherpa 逐字相同。原因在模型：这个 int8 模型对输入极其敏感，在特征上加 **1e-6** 的噪声就有 11/23 段改变，加 1e-7 也有 4/23 段改变。所以剩下的差异是数值噪声，不是前端做错了。要比较的应该是 CER 和召回。
4. **两个方案都会踩到的解码器缺陷**（旧 `ctc_decode.py` 也有）：一个热词前缀没走完时（例如 今井智章 的“今井”），带着 pending 加分、一直吐 blank 的假设会占满整个 beam，把正常的续写挤掉。第 7 段因此丢了整段后半句，CER 从 16.01% 涨到 16.59%。给 pending 加一个超时就修好了：连续 2–4 个输出帧（160–320 ms）没有在热词 trie 上前进，就收回加分、回到根节点。sherpa 的 transducer 也有同一个问题，上游 PR [#4193](https://github.com/k2-fsa/sherpa-onnx/pull/4193) 正在为它补 fallback paths。**不管选哪个方案，解码器都必须带这道守卫。**
5. **建议走方案 1**：sherpa 继续负责 VAD 和说话人嵌入，ASR 改用 ort，两者共用 sherpa 带来的那份 onnxruntime。方案 2 要自己在 4 个平台上编 C++、维护 fork，换来的收益只是“和 sherpa greedy 共用前端”，而第 3 条已经说明这点收益没有实际意义。

## 1. 现状回顾（仓库内）

- `rust/crates/kiku-sherpa/src/runtime.rs`：先按完整路径预加载 `onnxruntime.dll`（第 177–186 行，避开 System32 里那份旧 DLL），再用 `LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR` 加载 `sherpa-onnx-c-api.dll`。版本锁死在 2.0.4。
- `rust/crates/kiku-sherpa/src/ctc.rs`：`nemo_ctc` 加 `greedy_search`，`hotwords_file` 为 NULL。每次 `transcribe` 都新建一个 stream，所以这个类型是 `Send + Sync`。
- 调用方：`kiku-app/src/state.rs:609`、`kiku-cli/src/commands.rs:123`、`kiku-cli/src/realtime.rs:176`、`kiku-app/src/smoke.rs:65`，都通过 `kiku_speech::OfflineTranscriber` trait 使用。
- `tools/sherpa-onnx/onnxruntime.dll` 的文件版本是 **1.28.2**（17.8 MB）。`sherpa-onnx-c-api.dll` 是 5.3 MB，Windows 上用的是 MT（静态 CRT）构建。
- 模型元数据（直接读 ONNX）：输入 `audio_signal [N,80,T]` 和 `length [N]`（int64），输出 `logprobs [N,T',3073]`（已经过 log-softmax，3072 是 `<blk>`）。`normalize_type=per_feature`，`subsampling_factor=8`，`model_type=EncDecHybridRNNTCTCBPEModel`。

## 2. sherpa 对 NeMo CTC 到底做了什么（复刻 sherpa 所需的全部信息）

| 环节 | sherpa 2.0.4 的做法 | 出处 |
|---|---|---|
| 频带与窗 | `low_freq=0`，`high_freq=0`（即 8000），`is_librosa=true`，`remove_dc_offset=false`，`window_type="hann"` | `offline-recognizer-ctc-impl.h` 125–131 |
| 未改动的默认值 | `dither=0`、`preemph_coeff=0.97`、`snip_edges=false`、25 ms/10 ms、`round_to_power_of_two=true`（512 点）、`normalize_samples=true`（样本在 [-1,1]） | `features.h` 20–62 |
| Hann 窗 | **周期**型：`a = 2π/N`（NeMo 用的是 `periodic=False`） | knf `feature-window.cc` 39–49 |
| 分帧 | kaldi 的 snip_edges=false：帧数 `(n+80)/160`，帧中心在 `160f+80`，越界部分反射 | knf `feature-window.cc` 93–200 |
| 预加重 | 逐帧做（kaldi 方式），不是整段做（NeMo 方式） | knf `feature-window.cc` 246–281 |
| mel | librosa 风格：Slaney 刻度 + Slaney 归一化，80 bin，功率谱 | knf `mel-computations.h` 93–99，`.cc` 300–400 |
| log | `log(x + FLT_EPSILON/2)`（加法保护，和 NeMo 一致），条件是 `nemo_normalize_type` 非空 | `offline-stream.cc` 72–79 |
| 归一化 | per_feature，**总体方差**（不是 NeMo 的 n−1），std 加 1e-5 | `offline-stream.cc` 370–384，`math.cc` 134–164 |
| 输入 | `[1,T,80]` 转置成 `[1,80,T]`，`length=T` | `offline-nemo-enc-dec-ctc-model.cc` 53–74 |
| **解码帧数** | `out_len = T / subsampling_factor`（整除）。模型实际输出的 T' 往往多一帧，**最后一帧被丢掉** | 同上 61–65；`offline-ctc-greedy-search-decoder.cc` 34 |
| greedy | 逐帧 argmax，合并重复，去掉 blank | 同上 27–49 |

最后一行很关键。第一次比对时没截断，每段末尾都多出一个“。”或“?”，只有 0/23 段相同。截断到 `T/8` 之后变成 11–13/23。旧 bench 的 ORT 行没做这个截断，前端也用的是 nemo80，这就是之前“差 0.2 个 CER 点”的一部分来源。

前端核对（`py/knf_cmp.py`）：numpy 复刻和 pip 版 `kaldi-native-fbank==1.23.3` 在第 0 段 1541 帧上，最大绝对差 6.0e-5。Rust 复刻（`proto/src/fbank.rs`）沿用同一套公式。

变体搜索（`py/variants.py`，ORT 1.28.0）：基线 13/23。改成 `log_floor` 只有 8/23，改成样本方差是 11/23。基线就是 sherpa 的配置。

敏感性（`py/sens.py`）：在归一化特征上加高斯噪声 1e-7 时有 4/23 段改变，1e-6 和 1e-5 时都是 11/23。把归一化改用 float64 计算，结果仍是 13/23。sherpa 自己 1 线程和 4 线程的输出逐字相同，ort 也是。结论：要和 sherpa 逐字相同，需要 bit-exact 的 FFT 和 Eigen 归约顺序，没有必要去追。

## 3. 方案 1：Rust `ort` + 自写 CTC 解码器

### 3.1 ort 现状（crates.io，2026-12-15）

- 最新版是 **2.0.0-rc.15**（2026-10-19），MSRV 1.92，许可 MIT OR Apache-2.0。2.0 正式版还没有发布，rc 之间会有破坏性改动。例如 rc.15 要求 `Session::builder(&env)`，`init_from(..)` 返回 `EnvironmentBuilder` 后要调 `.build()`，不再有 `.commit()`；`Session::run` 需要 `&mut self`。**必须用 `=` 精确锁定版本。**
- 默认 feature 是 `download-binaries`（下载 pyke 的预编译 ORT，Windows 上是 MSVC 构建，会在链接期绑定）和 `api-31`。
- **`load-dynamic`** 打开 `ort-sys/disable-linking`，构建期不链接任何 native 库，运行时用 `libloading::Library::new(path)` 打开 DLL（`ort/src/lib.rs` 115–178），再检查 `GetVersionString()` 的 minor 版本必须 ≥ `ORT_API_VERSION`。`ORT_API_VERSION = 17 + 已开启的 api-N 数量`（`ort-sys/src/version.rs`）。
  - 我们的 DLL 是 1.28.2，所以必须 `default-features = false` 并选 **api-28 或更低**。原型用的是 `features = ["std", "load-dynamic", "api-24"]`。DLL 比 API 新是允许的，只会记一条 info 日志，所以 sherpa 以后升级 ORT 不会把它弄坏。
- 原型 Cargo 依赖：`ort =2.0.0-rc.15`、`realfft 3`、`serde_json`、`libloading`。用 UCRT64 的 cargo 直接 `cargo build --release` 一次通过。windows-gnu 没有问题，因为根本不链接 ORT。**本机没有 MSVC**，所以 MSVC 路线没有试，也不需要。
- int8 模型：ORT CPU EP 原生支持（DynamicQuantizeLinear / MatMulInteger 等），原型直接加载 `model.int8.onnx`，没有任何额外设置。
- 线程：`with_intra_threads(n)`、`with_inter_threads(1)`，图优化用 `Level3`（等于 ORT_ENABLE_ALL，和 sherpa 的默认一致，见 `session.cc` 441–460）。sherpa 把 inter 也设成 n，对单个 session 的顺序执行没有影响。
- 许可：ort 是 MIT/Apache-2.0，onnxruntime 是 MIT，应用本身是 MIT，三者兼容。

### 3.2 和 sherpa 共用一个 onnxruntime

原型实测：

- `SherpaRuntime::load` 先按完整路径预加载 `onnxruntime.dll`。之后对同一完整路径再 `LoadLibrary`，返回同一个 HMODULE（原型打印 `same HMODULE for repeated load: true`）。`ort::init_from(<tools/sherpa-onnx/onnxruntime.dll>)` 拿到的就是 sherpa 已经在用的那份 1.28.2。
- 同一进程里 sherpa 的 CTC recognizer 和 ort session 交替跑完了 23 段，都正常。ORT 的 `OrtEnv` 是进程级单例，按引用计数共享，后创建的一方复用前一方的 env，日志设置以先创建的为准。sherpa 的 VAD 和说话人嵌入因此可以照常保留。
- 风险点：
  1. 如果 ort 先于 sherpa 初始化，并且传的是相对名 `onnxruntime.dll`，就可能被解析到 System32 里的旧版本。**一律传完整路径。** ort 内部用的是不带 `LOAD_LIBRARY_SEARCH_*` 标志的 `Library::new`，但 onnxruntime.dll 只依赖系统 DLL，所以没有问题。
  2. macOS/Linux 上 sherpa 的 `.dylib`/`.so` 通过 rpath 加载 `libonnxruntime.*`。ort 要 `init_from` **同一个文件**：dlopen 按路径和 soname 去重，同路径会得到同一个句柄。这一点在 mac/Linux 上**没有实测**。
  3. 两边绝对不能各自带一份**不同版本**的 onnxruntime。Windows 上两份同名 DLL 只有一份会被加载；mac/Linux 上会出现符号混用。只要坚持“只用 sherpa 带来的那份”，这个风险就不存在。

### 3.3 Rust fbank 选型

| 选项 | 评价 |
|---|---|
| 自己移植（原型 `fbank.rs`，约 120 行，依赖 `realfft`） | **推荐。** 公式就是第 2 节那张表；已经和 knf 核对过。 |
| `kaldi-native-fbank` 的 Rust 移植（`knf-rs` 等） | 多数只实现 kaldi 默认的 povey 窗和 kaldi mel，没有 librosa/Slaney mel、NeMo 加法 log 保护和 per_feature 归一化，还得自己补。**没有逐个审查**。 |
| `mel_spec` 等 whisper 风格的库 | center-STFT、log10、whisper 那套归一化，和这里不是一回事。 |

### 3.4 原型结果（`results/`，5 分钟片段 23 段，4 线程，同进程同 DLL）

| 行 | CER | 热词召回 | 误插入 | 备注 |
|---|---|---|---|---|
| sherpa 2.0.4 greedy（kiku-sherpa） | 15.87% | 3/19 | 0 | 和旧 REPORT 一致 |
| ort greedy（Rust fbank，截断 T/8） | 16.06% | 3/19 | 0 | 12/23 段和 sherpa 逐字相同，见第 2 节 |
| ort prefix beam 32/top-60，无热词 | 16.01% | 3/19 | 0 | |
| 同上，热词 3.0，**无守卫** | 16.59% | 11/19 | 0 | 第 7 段后半句被吞 |
| 同上，热词 2.0，守卫 idle=2 | 15.63% | 7/19 | 0 | |
| **同上，热词 3.0，守卫 idle=2** | **15.24%** | **11/19** | **0** | idle=4 和 8 时是 15.34% |
| 负对照（10 个无关词），3.0，守卫 | 16.06% | — | 0 | 和无热词 beam 相比 22/23 段逐字相同 |

- Rust beam 和 `ctc_decode.py` 在同一份 log-probs 上的输出逐字相同（`py/beam_cmp.py`，score 0 和 3.0 都核对过）。
- RTF（相对语音时长）：sherpa greedy 0.044；ort 前向 0.0435；Rust fbank 0.00016；greedy 0.00002；beam32 0.0142。线程数改为 1 时，前向是 0.113，beam 不变。
- 加载时间：sherpa runtime 加 CTC 共 4.1 s，ort session 1.9 s。两者不能直接比，sherpa 那 4.1 s 里还包括了 sherpa 自身。
- 内存：ort-only 进程（也加载了 sherpa runtime DLL，但没有建 sherpa 的 CTC）峰值工作集 **884 MB**。把两个识别器都建起来的那次测量写错了，没有测成，不过显然会接近两倍（模型 625 MB）。集成时**只能保留一个 CTC 识别器**。
- 原型 exe 是 3.5 MB，其中包括 kiku-sherpa 等 crate。ort 本身没有 native 部分，Rust 代码增量估计在 1 MB 左右（**没有单独测量**）。安装包**不需要新增任何 DLL**。

### 3.5 解码器设计要点（集成时）

- 用 sherpa `ContextGraph` 的语义（Aho-Corasick：`fail`、`output` 两种弧，`ForwardOneStep`、`Finalize`；`context-graph.h` 22–87，`.cc` 95–169）替换原型里的简易 trie。这样在一个热词的中途失配时，能跳到另一个热词的前缀上继续（例如“深掘り”和“深掘りFM”），每个词也可以带自己的分数（`词 :2.5` 这种写法）。
- 加分方式：每个 token 先给 pending，走完才转成 banked。
- **守卫**：pending 超过 G 个输出帧没有前进就收回（原型用 G=2–4）。可以再参考 #4193 的思路，额外保留 F 条“不带 pending 排名”的假设。
- 剪枝选 token 时用加过分的分数（否则热词 token 永远进不了 top-k），给假设打分时只用原始声学分。
- 截断到 `T/8`（和 sherpa 保持一致），也可以不截断（会多出末尾的标点）。这是产品上的选择。
- 热词切分：没有 SentencePiece 模型文件，只有 `tokens.txt`。原型用最长匹配，外加大小写和前导 `▁` 变体。上游 [#4088](https://github.com/k2-fsa/sherpa-onnx/pull/4088) 指出，最大匹配切出来的结果可能不是模型实际会吐的切分。更稳妥的做法是在 tokens.txt 上枚举所有切分，或者取 Top-N，全部放进图里。这一项列为开放问题。

## 4. 方案 2：修改 sherpa-onnx，保留现有 Rust API

### 4.1 上游现状核对

- `offline-recognizer-ctc-impl.h` 187–220：有 FST 图就走 `OfflineCtcFstDecoder`，`greedy_search` 走 greedy，**其他解码方法一律在 218 行 `SHERPA_ONNX_EXIT(-1)`**。
- `offline-recognizer-impl.h` 36–39：`CreateStream(const std::string &hotwords)` 的默认实现直接退出。CTC impl 只重写了无参版本（223 行）。
- `OfflineCtcDecoder::Decode(log_probs, log_probs_length)`（`offline-ctc-decoder.h` 44）**拿不到 stream**，因此也拿不到每个 stream 自己的 ContextGraph。#1439 正是为此扩展了接口，让 decoder 接收 stream 上下文。
- 在线 CTC（`online-recognizer-ctc-impl.h` 331–341）同样只有 FST 和 greedy，其他方法报 “Unsupported decoding method”。
- transducer 的热词路径可以照搬：`offline-recognizer-transducer-impl.h` 171–204 实现了按 stream 的热词（`/` 分隔，`EncodeHotwords`，再和全局词表合并成 `ContextGraph`）；`offline-transducer-modified-beam-search-decoder.cc` 42–50、145–172 在每一步调 `ForwardOneStep`，最后调 `Finalize`。
- 热词编码（`utils.cc` 116 起）：`modeling_unit` 可以是 cjkchar、bpe、cjkchar+bpe，其中 bpe 需要 `bpe_vocab`，而这个模型只有 tokens.txt。v2.0.4 已经合入 #4088：以 `▁` 开头的短语按 tokens.txt 里的 piece 原样使用；不以 `▁` 开头时，空格分隔的 token 走 `EncodeBase`（旧 probe 用的 `今 井 智 章` 就是这种写法）。
- C API 里该有的字段**都已经有了**：`SherpaOnnxOfflineRecognizerConfig.decoding_method`、`hotwords_file`、`hotwords_score`（`c-api.h` 1234–1242），以及 `SherpaOnnxCreateOfflineStreamWithHotwords`（1371–1380 行起）。只要 C++ 侧支持，`ffi.rs` 的结构体布局**不用改**，只需新解析一个函数。
- 结果结构 `SherpaOnnxOfflineRecognizerResult` 里有 `ys_log_probs`（`c-api.h` 1565），但那是 transducer 每个 token 的分数。CTC 的 `Convert` 不填这个字段，**C API 没有任何地方暴露 CTC 的帧级 log-prob**。官方 Rust crate 也只是包装这个 C API，同样没有。

### 4.2 改法

1. 以 #1439（`pkufool:ctc-prefix-beam-search`）为基础 rebase 到 v2.0.4。PR 里 offline 和 online 的 prefix beam、热词、RNNLM 融合都已勾选完成。冲突应该不大，因为这些文件 2026 年改动不多，但 **没有实际 rebase 过**。
2. `OfflineRecognizerCtcImpl::Init()` 接受 `decoding_method == "prefix_beam_search"`（#1439 用的名字），或者复用 `modified_beam_search`；按 `hotwords_file` 加 `modeling_unit` 构建全局 `ContextGraph`；重写 `CreateStream(hotwords)`。
3. 把**pending 守卫**补进 C++ 解码器（#1439 里没有。它和 #4193 想解决的是同一类问题）。
4. kiku-sherpa：`ctc.rs` 新增 `decoding_method` 和 `hotwords_score`，按 stream 调 `create_offline_stream_with_hotwords`，`ffi.rs` 多解析一个符号。改动很小。
5. 自建二进制：sherpa 的 CI（`.github/workflows/windows-x64.yaml` 83–139）就是 CMake 加 `BUILD_SHARED_LIBS`、`SHERPA_ONNX_USE_STATIC_CRT`、`SHERPA_ONNX_ENABLE_TTS=OFF`，onnxruntime 用预编译包（`cmake/onnxruntime-*.cmake`，同样钉在 1.28.2）。fork 后在 GitHub Actions 上跑 win-x64（MSVC，MT）、linux-x64、osx-arm64、osx-x64 四个 job，产出和官方同样布局的 tar.bz2。`fetch-sherpa-onnx.sh` 改指我们的 release 和新的 SHA。我们只通过 C API 加载 DLL，所以 MSVC 编出来的 DLL 没有问题。
6. 版本号：fork 的 `SherpaOnnxGetVersionStr` 仍会返回 “2.0.4”。`runtime.rs` 的精确版本检查要么接受 `2.0.4-kiku.N` 这类后缀，要么另加一个能力探测，否则无法区分官方版和 fork 版。

### 4.3 官方 Rust crate（`sherpa-onnx/rust/sherpa-onnx`，2.0.4）要不要换

不建议换。它的 `sherpa-onnx-sys/build.rs` 默认是 `static`，会在**构建期下载并链接**预编译库（`SHERPA_ONNX_LIB_DIR` 可以覆盖）。Windows 的静态库和导入库都是 MSVC 产物，和我们的 GNU 目标不匹配，`shared` 模式也要链接 `.lib`。kiku-sherpa 用 libloading 在运行时加载，正好绕开了这个问题，还有版本锁和 SHA 校验。官方 crate 的 API 面也不包含 CTC 热词（因为 C++ 侧本来就没有），换了也得不到任何新能力。

### 4.4 上游 PR 的可能性

#1439 的作者是 k2-fsa 成员，功能也已基本完成，却搁了两年，说明维护者在这件事上的优先级不高，原因不明。近期别人的热词相关 PR 合得很快（#4088 从 10-23 开到合入只用了几周）。如果我们只提一个小而干净的 PR（只做 offline CTC prefix beam 加 ContextGraph 加守卫，附测试），被接受的可能性中等。但时间不受我们控制，在此之前只能维护 fork。

## 5. 方案 3（混合）及其他

- **3a：给 sherpa 打一个最小补丁，暴露 CTC log-probs**（例如新增 `SherpaOnnxOfflineStreamGetCtcLogProbs`），解码器写在 Rust 里。好处是前端和模型调用完全沿用 sherpa；代价是方案 2 的自建 4 平台二进制和 fork 维护一样都少不了。第 2 节已经说明“前端一致”没有可测的收益，所以**不推荐**。只有在上游愿意接受这个小 API 时才值得考虑，那时它比 #1439 更容易被合入。
- **3b：等上游合 #1439**：时间不确定。即使合了，也还要补守卫，并核对日语 tokens.txt 的热词切分。
- **3c：ort 承担全部 CTC，sherpa 只做 VAD 和说话人**：就是方案 1 的终态。等热词路径稳定以后，可以把 `kiku-sherpa::CtcRecognizer` 下线，只保留一份模型。

## 6. 对比

| 维度 | 方案 1：ort + Rust 解码器 | 方案 2：fork sherpa（基于 #1439） | 3a：sherpa 暴露 log-probs + Rust 解码器 |
|---|---|---|---|
| 实现工作量（人日，估计） | **8–11**：fbank 0.5（已有原型）；ort 封装和共享加载 1；ContextGraph 解码器加守卫 2–3；热词切分、配置和 UI 接线 1.5–2；测试和基准 2；mac/Linux 验证 1–2 | **10–15**：rebase #1439 加守卫 3–4；C API 和 kiku-sherpa 接线 1；4 平台 CMake 和 CI 3–5（含 mac dylib 签名）；fetch 脚本和版本检查 0.5；测试 2 | 9–13：C++ 补丁 1；4 平台 CI 3–5；Rust 解码器 3–4；测试 2 |
| 技术风险 | 低到中：ort 仍是 rc，API 会变（需精确锁版本）；mac/Linux 共享加载未实测 | 中：C++ 改动和 rebase 冲突；4 平台构建链；fork 版本识别 | 中：兼有两边的风险 |
| 与现有输出的一致性 | CER 和 sherpa greedy 同级（16.06 对 15.87，属噪声级），逐字不一致 | greedy 路径不变，逐字一致；beam 路径是新输出 | 前端 bit-exact，beam 是新输出 |
| 性能 | 前向 RTF 0.043，和 sherpa 相同；beam 0.014（Rust）；内存相同（需替换 sherpa CTC，不能并存） | 前向相同；C++ beam 应该不比 Rust 慢；内存不变 | 同方案 1 |
| 二进制体积 | 安装包不增加 DLL，exe 约 +1 MB（估计） | DLL 大小基本不变（自建版可能有 ±几百 KB 差异） | 同方案 2 |
| 跨平台 | 纯 Rust，加上已经随 sherpa 发布的 ORT 动态库；Win 已实测，mac/Linux 待测 | 要自己为 4 平台出包（CI） | 同方案 2 |
| 维护负担 | 跟随 ort rc 升级；sherpa 照常升级官方版 | 每次升级 sherpa 都要 rebase fork 并重新出包 | 同方案 2，补丁更小 |
| 对现有代码的影响 | 新 crate（建议叫 `kiku-ctc`）或 kiku-sherpa 下的新模块；`kiku-app/state.rs`、`kiku-cli/{commands,realtime}.rs` 选择识别器；fetch 和 publish 脚本**不变** | `kiku-sherpa/{ctc,ffi,runtime}.rs` 小改；`fetch-sherpa-onnx.sh` 改源和 SHA；`publish-rust.ps1` 不变；新增 CI | 两边都要改 |
| 可测试性 | 好：fbank、解码器、切分都能做纯 Rust 单测（固定 log-prob 的 golden 文件），不依赖模型 | C++ 单测要在 fork 里跑；Rust 侧只能做集成测试 | 解码器能单测，补丁要在 fork 里测 |
| 和 VAD/说话人（sherpa）的关系 | 已实测可共存：同一个 onnxruntime.dll，同一个 HMODULE | 天然共存 | 天然共存 |
| 许可 | ort MIT/Apache-2.0，ORT MIT | Apache-2.0（fork 要保留 NOTICE） | 同方案 2 |

## 7. 建议与集成步骤（未实施）

推荐**方案 1**：

1. **新 crate `rust/crates/kiku-ctc`**，依赖 `ort = { version = "=2.0.0-rc.15", default-features = false, features = ["std", "load-dynamic", "api-24"] }`（API 上限要 ≤ 1.28）和 `realfft`。
   - 模块：`fbank.rs`（移植第 2 节的表）、`model.rs`（session 和 `[1,80,T]` 输入）、`context_graph.rs`（AC 自动机，语义同 sherpa）、`decode.rs`（greedy 和带守卫的 prefix beam）、`hotwords.rs`（tokens.txt 切分）。
   - `Session::run` 需要 `&mut`。可以用 `Mutex<Session>`（当前管线是单 worker 串行转写），或者每个 worker 一个 session（内存会翻倍，不推荐）。
2. **加载顺序**：仍然先 `SherpaRuntime::load`（VAD 和说话人要用），再 `ort::init_from(SherpaRuntime::default_dir(base).join(onnxruntime 文件名))`，传完整路径。为方便起见，可以在 `SherpaRuntime` 上加一个 `onnxruntime_path()`。
3. **识别器选择**：实现 `kiku_speech::OfflineTranscriber`。用户词表非空时，`state.rs` 和 `cli` 构造 `kiku-ctc` 的识别器，**不再建 sherpa 的 `CtcRecognizer`**（避免内存翻倍）；词表为空时，第一阶段继续用 sherpa greedy，零风险。
4. **默认参数**：beam 32，top-60，score 3.0，守卫 idle 2–4，截断 T/8。在 bench 里加上会议片段（帳票）和更多音频，再定参数。
5. **测试**：fbank 对 knf 的 golden 测试（误差小于 1e-4）；解码器用固定 log-prob 文件做 golden 测试；负对照（无关词不改输出）；第 7 段这类“前缀吞句”的回归用例。
6. **跨平台**：在 mac 和 Linux 上验证 `init_from` 同路径去重，以及 `libonnxruntime.so.1.28.2` 和 `.dylib` 的文件名（fetch 脚本已经保留了 `libonnxruntime*`）。
7. **第二阶段**：稳定后考虑让 kiku-ctc 也承担 greedy，下线 `kiku-sherpa::CtcRecognizer`，CTC 只保留一套实现。

## 8. 开放问题和没有验证的部分

- 没有在 macOS 和 Linux 上实测 ort 与 sherpa 共用 `libonnxruntime`。
- 没有实际 rebase 或编译 #1439，也没有自建 sherpa 二进制。方案 2 的工作量是按代码量和 CI 配置估的。
- 两个识别器同时存在时的峰值内存没有测成（测量脚本出错），只测了 ort-only 的 884 MB。exe 体积增量也没有单独测量。
- 热词切分和模型实际切分是否一致（参见 #4088）：现在用的是最长匹配加变体，召回上限可能因此受限。
- 守卫的 G、热词分数、beam 大小只在 5 分钟播客上看过。会议片段（帳票）没有用新解码器重跑。
- ort 2.0 正式版的发布时间和 API 稳定性不确定。
- 截断 `T/8` 会丢掉末帧（常常是句末标点）。要不要保持和 sherpa 一致，属于产品选择。
