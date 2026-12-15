# parakeet-tdt-0.6b-v2 / v3 (English) — sherpa-onnx int8, CPU

- 模型：k2-fsa sherpa-onnx release `asr-models` 中的两个 int8 导出，均为 encoder/decoder/joiner + tokens.txt，完整 TDT 解码：
  - `sherpa-onnx-nemo-parakeet-tdt-0.6b-v2-int8`：仅英文，约 661 MB。
  - `sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8`：25 种欧洲语言，自动识别语种，约 671 MB。
- 运行时：复用 `parakeet/.venv`（sherpa-onnx 2.0.4），`OfflineRecognizer.from_transducer(model_type="nemo_transducer")`，greedy 解码，4 线程。
- 选择版本：设置环境变量 `PARAKEET_EN_VERSION=v2|v3`，默认 v2。

下载模型：
```
cd asr-bench/parakeet-en/models
for v in v2 v3; do curl -L -o $v.tar.bz2 https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-nemo-parakeet-tdt-0.6b-$v-int8.tar.bz2 && tar xjf $v.tar.bz2 && rm $v.tar.bz2; done
```
运行：见 `../run_en.sh`。
