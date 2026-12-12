# 主程序 ↔ 语音识别程序（kiku-worker）协议

> 状态：**已实现**，协议版本 **v=1**（依据 PROJECT.md 8.3、13）。
> 主程序端：`rust/crates/kiku-speech/src/protocol.rs`（消息与校验）、`process.rs`（进程与传输）、`whisper.rs`（识别器）。
> Worker 端：`rust/crates/kiku-worker/src/main.rs`（whisper.cpp）。

## 传输

- 主程序以长期驻留子进程方式启动 `kiku-worker.exe --model-dir <models/whisper-cpp>`，无控制台窗口。
- 使用 **stdin/stdout 上的 JSON Lines**（每行一个紧凑 JSON 对象）。
- `stdout` 只输出协议消息；一切诊断/日志写入 `stderr`（主程序由独立任务读取，见并发约束）。
- 单条音频消息上限 **`MAX_AUDIO_BYTES = 16000×2×10`（10 s）**，两端都校验。

## 通用字段（每条消息）

| 字段 | 类型 | 说明 |
|---|---|---|
| `v` | int | 协议版本，必须为 1，否则回 `error(version_mismatch)` |
| `type` | string | 消息类型 |
| `sessionId` | string | 会话 GUID |
| `seq` | int | 发送方单调递增序号 |

## 消息类型

| 方向 | type | 关键字段 |
|---|---|---|
| 主程序→Worker | `initialize` | `model`,`device`,`computeType`,`beamSize`,`language`(ja/zh),`modelCacheDir?`,`initialPrompt?`,`hotwords?` |
| Worker→主程序 | `ready` | `modelLoadMs`,`model`,`device`,`computeType` |
| 主程序→Worker | `audio` | `pcm`(Base64 int16 LE mono 16k),`frames` |
| Worker→主程序 | `partial` | `start`,`end`,`text` |
| Worker→主程序 | `final_candidate` | `start`,`end`,`text`,`confidence?` |
| 主程序→Worker | `flush` | — |
| Worker→主程序 | `flushed` | `count`（本批 final 段数，作为完成标记） |
| Worker→主程序 | `error` | `code`,`message` |
| 主程序→Worker | `shutdown` | — |

`flush` 语义：Worker 对已缓冲音频转写，先对每段发 `partial`，随后对每段发 `final_candidate`，最后发 `flushed`。

## 校验（不可信输入边界，PROJECT.md 13）

- `v` 必须匹配；`type` 必须已知；`sessionId`/`seq` 必填。
- `audio.pcm` 必须是合法 Base64；解码后长度必须为偶数（int16）、非空、且 ≤ `MAX_AUDIO_BYTES`；
  若带 `frames` 则须与 `len(pcm)/2` 一致。
- Worker 收到非法消息时回结构化 `error`，不会把诊断信息写到 stdout。
- 主程序发送前也校验 PCM 长度/大小。

## 并发与背压

- **单一 stdout 读取者**：`JsonLinesChannel` 的一个后台任务读 stdout → 有界通道（默认 256）。
  消费慢时经 OS 管道对 Worker 施加背压，不无限增长。
- **stdin 写入串行化**：同一时间只有一个识别请求，不会交叉写入一行 JSON。
- **音频不无界累积**：逐块发送并等待写入完成，Base64 不在内存堆积。
- `stderr` 由独立任务读取，保留最近 200 行（不含 PCM 和字幕文本）。

## 生命周期与防孤儿

- 关闭时先发 `shutdown`，关闭 stdin（EOF），等待超时后才强制结束进程。
- 子进程被分配到 **Windows Job Object（kill-on-close）**：即使主程序崩溃，Worker 也会被终止，避免孤儿进程。
- Worker 崩溃/退出：读取任务结束 → 挂起的初始化/识别快速失败，主程序不受影响。

## 渐进字幕

渐进字幕**复用本协议，没有额外消息**：实时管线（`kiku-speech/src/pipeline.rs`）每个 partial 周期把“当前语句”的
完整音频以 `audio…` + `flush` 发给 worker，得到的 `final_candidate` 只作为**候选**；随后由
`stabilization.rs` 的稳定前缀与 Finalizer 决定 partial/final。滑动窗口、稳定前缀、Finalizer 全部在主程序侧，
不在 worker 内。

## speech.cpp 引擎

可选引擎 `speech.exe`（`kiku-speech/src/speech_cpp.rs`）使用它自己的 JSON Lines 协议（v4：`chunk` → `transcribe` →
`end`/`error`/`cancelled`），由适配层映射到与 kiku-worker 相同的识别接口，实时管线无需区分引擎。
