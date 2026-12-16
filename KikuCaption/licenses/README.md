# 许可证全文索引（licenses/）

本目录汇总 KikuCaption 第三方依赖的许可证类型与获取方式。汇总清单见仓库根目录
[`THIRD_PARTY_NOTICES.md`](../THIRD_PARTY_NOTICES.md)。为避免在版本库中冗余复制大量文本，各依赖的**许可证全文**
以下述权威来源为准；对外分发时应随包附上相应全文。

| 许可证 | 适用组件（示例） | 全文来源 |
|---|---|---|
| MIT | Tauri、tokio、rusqlite、wasapi、Svelte、serde、base64、thiserror、winpthreads、ONNX Runtime、realfft、Silero VAD | https://opensource.org/license/mit |
| Apache-2.0 | hound、sherpa-onnx、3D-Speaker CAM++、X-ASR zh-en 中文模型权重；多数 Rust crate（含 ort、rustfft）为 MIT OR Apache-2.0 双许可 | https://www.apache.org/licenses/LICENSE-2.0 |
| CC-BY-4.0 | Parakeet TDT-CTC 0.6B 日语、Parakeet TDT 0.6B v3（英语）模型权重 | https://creativecommons.org/licenses/by/4.0/ |
| BSD-3-Clause | `WebView2Loader.dll`（Microsoft Edge WebView2 SDK） | https://www.nuget.org/packages/Microsoft.Web.WebView2/ （包内 LICENSE.txt） |
| GPL v3 + GCC Runtime Library Exception | libstdc++-6.dll、libgcc_s_seh-1.dll | https://www.gnu.org/licenses/gcc-exception-3.1.html |
| GPL v3 | **FFmpeg（精简静态构建）** | https://www.gnu.org/licenses/gpl-3.0.txt |
| GPL v2+ | **libx264** | https://www.gnu.org/licenses/old-licenses/gpl-2.0.txt |
| Public Domain | SQLite 本体 | https://www.sqlite.org/copyright.html |
| Microsoft Software License Terms（专有，可按 REDIST 清单再分发） | Azure AI Speech SDK `Microsoft.CognitiveServices.Speech.core.dll` 1.53.1（`tools/azure-speech`） | 本目录 [`Microsoft-CognitiveServices-Speech-LICENSE.txt`](Microsoft-CognitiveServices-Speech-LICENSE.txt)、[`Microsoft-CognitiveServices-Speech-REDIST.txt`](Microsoft-CognitiveServices-Speech-REDIST.txt)（取自 NuGet 包，原文未改） |

## 分发前检查清单

1. 若发布包**捆绑了 GPL 的 FFmpeg**：随附本目录 + 上述 GPL v3 / GPL v2 全文，并履行源码提供义务（见 THIRD_PARTY_NOTICES.md）。
2. 附上 Rust 依赖锁定清单 [`rust/Cargo.lock`](../rust/Cargo.lock)。
3. 附上 [`THIRD_PARTY_NOTICES.md`](../THIRD_PARTY_NOTICES.md) 与本 README。
4. 若发布包**带有 Azure 语音 SDK**（`tools/azure-speech`）：随附本目录的两份 Microsoft 许可文件，并满足许可证第 2 节的分发要求（见 THIRD_PARTY_NOTICES.md）。
5. 不在包中包含任何 API Key、DPAPI 密文、用户设置、会议文件或日志。
