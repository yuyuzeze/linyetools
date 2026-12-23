# 录屏设计

> `rust/crates/kiku-recording`：以结构化参数管理 FFmpeg 子进程，录制屏幕/窗口 + 会议音频为 MP4。
> FFmpeg 获取/版本/许可证见 [FFmpeg.md](FFmpeg.md)。

| 文件 | 职责 |
|---|---|
| `args.rs` | FFmpeg 命令行（每个参数一个 token，不经 shell） |
| `recorder.rs` | FFmpeg 生命周期、音频泵、时钟驱动的输出循环、正常停止与结果校验 |
| `timeline.rs` | 连续音频时间轴（纯逻辑，可单测） |
| `pipe.rs` | 仅当前用户可访问的命名管道 |
| `windows.rs` | 可录制的顶层窗口枚举 |
| `preview.rs` | 屏幕与窗口的缩略图（GDI），以及单块屏幕的 gdigrab 区域 |
| `probe.rs` | 编码器探测（真实短编码） |
| `mp4.rs` | 录制结束后的 MP4 结构校验（纯 Rust：ftyp/moov、视频轨、mvhd 时长；跳过 mdat，不读整文件） |
| `resolve.rs` | 定位 ffmpeg（配置路径 → 向上查找 `tools/ffmpeg` → PATH） |
| `job.rs` | kill-on-close Job Object |

## 桌面与窗口捕获

- **整屏**：`-f gdigrab -framerate 15 -i desktop`。
- **某一块屏幕**：开始会议时按缩略图点选。命令在 `-i` 前加上 `-offset_x`、`-offset_y`、`-video_size`，
  坐标是虚拟屏幕坐标（gdigrab 在设置了 `video_size` 时把偏移当作绝对坐标）。只选中一块、且它盖住整个虚拟桌面时，
  仍用 `desktop`，不传偏移。目标记成 `display:\\.\DISPLAY1` 这种设备名，开录时再查当前矩形。
- **指定窗口**：`-f gdigrab -framerate 15 -i title=<窗口标题>`。窗口通过 user32 `EnumWindows` 枚举
  （可见、有标题、排除 shell 窗口）。开始对话框里每个窗口有一张缩略图（优先 `PrintWindow`，黑屏时改抓屏幕上该窗口的可见区域）；开始前复核目标窗口仍存在。
- **参数全部作为独立参数传给进程**（`title=...`、输出路径均为单个 token），**绝不经 cmd/PowerShell 字符串拼接**，
  含空格/特殊字符也不会命令注入。

### gdigrab 已知限制

- 最小化窗口无法正确捕获；硬件加速/DWM 合成窗口可能录成黑屏；
- 多个同名窗口无法区分（按标题匹配第一个）；标题变化会导致匹配失效；
- DPI 缩放/多显示器下坐标与分辨率可能与预期不同（桌面按缩放后尺寸记录）。
- 因此“指定窗口”并非对所有窗口都可靠；普通顶层应用窗口通常可用。

## 视频编码

默认 **15 FPS、H.264**；优先 `h264_qsv`（经真实短编码探测，`-global_quality 25`），失败回退
`libx264 -preset veryfast -crf 23`。`-pix_fmt yuv420p -movflags +faststart`。界面显示实际使用的编码器。

## 会议音频与音画复用

- 录制音频取自会议混音器（`kiku-audio/src/mixer.rs`：系统声音 WASAPI 回环 + 可选麦克风，16 kHz/mono/int16），
  与识别分支各自独立消费，互不施加背压；不使用混音器时由录屏模块自行打开一个回环捕获。
- PCM 经**每次录制唯一、DACL 仅授予当前用户**的命名管道送入 FFmpeg：`-f s16le -ar 16000 -ac 1 -i \\.\pipe\<guid>`，
  输出 AAC（16 kHz/mono）。管道写入在独立线程、有界队列之后，输出循环从不阻塞；队列持续满即视为 FFmpeg 停止消费（stall）。
- 写入 raw PCM 不加 `-use_wallclock_as_timestamps`（否则突发写入会把音频时间戳挤到 ~0），由采样率推导时间戳。

## 连续音频时间轴

“仅在有 PCM 时才写管道”会丢失启动/静音间隔，导致音频比视频短、内容错位。因此使用**以单调时钟驱动的
连续音频时间轴**（`timeline.rs`）：

- **单调时钟**：FFmpeg 启动后建立录制纪元，丢弃 warm-up 积压。
- **期望样本数**：`expected = floor(elapsed × 16000)`；输出循环每 20 ms 产出 `due = expected − written` 的整帧——
  **有音频数据写真实 PCM，无数据写零值静音**，音频时间轴从不暂停。
- **无累计漂移**：产出量由时钟决定而非累加（单测验证长时间样本数）。
- **有界 jitter buffer**：默认 1 s，溢出丢最旧样本并计数（`dropped_late_samples`）；捕获侧追加为非阻塞，内存有界。
- **停止补齐/裁剪**：停止时补齐或裁剪到会话结束时刻（`target = floor(end × 16000)`），绝不过写。

## 时间基准与同步

- 字幕 `start/end` 与 MP4 时间轴都以录制开始为基准，同一 Session ID。
- 已知限制：FFmpeg 从命名管道读取音频略慢于实时，停止时管道尾部可能被丢弃，造成 MP4 音轨比视频短约 1–2 秒的
  **恒定尾部差**（不是漂移，内容同步不受影响）。未用硬编码 `-itsoffset` 掩盖。

## 正常停止流程

1. 记录会话结束时刻，停止音频泵与输出循环；
2. 将时间轴补齐/裁剪到结束时刻并写入管道尾部，关闭管道（音频 EOF），等待 300 ms 让 FFmpeg 读完；
3. 向 FFmpeg `stdin` 写入 `q` 优雅停止；
4. 等待退出（≤15 s），超时才强制结束；读取退出码；用 `mp4.rs` 校验容器/视频轨/时长；
5. 生成录制结果（**仅当退出正常且 MP4 校验可播放才 `is_complete=true`**）；
6. 更新会话的 `RecordingPath` 与 `session.json`。

## 异常退出与文件保留

- FFmpeg 启动失败/运行中崩溃/目标窗口关闭/管道失败：**保留已生成文件、不删除**，标记未完成并给出信息，
  **绝不把 0 字节或不可播放文件当成功**。
- Windows **Job Object（kill-on-close）** + 显式结束：应用退出/崩溃不留孤儿 FFmpeg。
- 不使用 fragmented MP4/临时容器 remux（保持 `+faststart` 标准 MP4）。

## 与会话/字幕的协调

- 录屏 MP4 写入**当前会话目录** `Meetings/<ts>_<id>/meeting.mp4`。
- **录屏失败不影响字幕**（字幕继续实时保存）；字幕失败时录屏继续，界面状态明确。
- 界面阻止重复开始、未选窗口就开始、FFmpeg 缺失时静默失败。

## 已知限制

- 见上文 gdigrab 限制；录制音频为 16 kHz（低保真）；QSV 需 Intel 硬件，无则 libx264（CPU 占用更高）。
- 发布包随附 `tools/ffmpeg`；也可在设置中指定 FFmpeg 路径。
