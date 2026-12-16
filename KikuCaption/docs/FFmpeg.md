# FFmpeg 获取、版本与许可证

## 来源与版本（本次实际使用）

- **来源**：自行编译的精简静态构建，脚本 [`scripts/build-ffmpeg-min.sh`](../scripts/build-ffmpeg-min.sh)（在 MSYS2 UCRT64 下运行）。
  只启用应用实际用到的组件：gdigrab / lavfi 输入、s16le 与 mov 解复用、bmp / h264 / aac 解码、
  libx264 / h264_qsv / aac / pcm_s16le 编码、mp4 / wav / null 封装，以及少量滤镜。
- **源码**：`https://ffmpeg.org/releases/ffmpeg-8.1.4.tar.xz`（已用 FFmpeg 发布签名密钥
  `FCF986EA15E6E293A5644F10B4322F04D67658D8` 校验 `.asc` 签名）
  - SHA-256：`8155BDAF6640BFCEC206D543A152832D1737A225EB64EDF7D9E4F912F0F04BAC`
- **为何是 8.x**：FFmpeg 9.0 起 `-thread_queue_size` 只能用于输出，而 `kiku-recording/src/args.rs` 把它当输入选项用，9.x 会直接报错。
- **静态链接的依赖**（MSYS2 包）：x264 `0.165.r3222.b35605a`、libvpl `2.17.0`、gcc `16.2.0`。
  产物只依赖 Windows 系统 DLL（KERNEL32、GDI32、USER32、ole32、UCRT 等）。
- **大小**：`ffmpeg.exe` ≈ 10.2 MB，`ffprobe.exe` ≈ 10.0 MB（原 BtbN 全功能构建各 ≈ 138.7 MB）。
- **SHA-256**
  - ffmpeg.exe：`BC96D6D0436B560A0BB49DC3E9286BB88BD3F0F84361FD7BF55529D5C5BBBA1B`
  - ffprobe.exe：`3803DC3ECFC60903C0800FA8118BC37BA4BB1C4A36B3B27A3B5BFEE43242BFC3`
- 新增用到 FFmpeg 的功能时，要同步在脚本里启用对应组件（脚本开头列出了每个调用点）。

## 许可证影响（重要）

该构建的 `configuration` 含 `--enable-gpl --enable-libx264`，
因此这份 FFmpeg 二进制为 **GPL**（因静态链接 GPL 的 x264）。

- 使用该二进制进行录制无问题；但**分发**该二进制或包含它的安装包时，需遵守 GPL v3（提供对应源码等义务）。
- 若需避免 GPL：可改用 **LGPL** 构建，但通常不含 `libx264`；本项目的软件回退依赖 `libx264`，因此选择了 GPL 构建。
  如需 LGPL 方案，可改为仅用 `h264_qsv`（需 Intel QSV 可用）或改用其它 H.264 编码器，属需确认的方案变更。

## 定位顺序（运行时）

`settings.json` 的 `FFmpegPath`（设置页里的路径） → 从应用运行目录**向上查找** `tools/ffmpeg/ffmpeg.exe` → PATH。
`ffprobe.exe` 优先取 `ffmpeg.exe` 同目录。开发时（在仓库内运行）向上查找会命中仓库的 `tools/ffmpeg`；
**部署时**请将 `tools/ffmpeg` 随应用一同发布，或在设置里填写 `FFmpegPath` 的绝对路径。`appsettings.json` 不再有 `Recording` 段。

## 编码器能力探测

启动录制前对定位到的 FFmpeg 做**真实能力探测**：读取 `-version`，并尝试一次 0.2 秒的 `h264_qsv` 实际编码
（`-f lavfi -i color=... -c:v h264_qsv -f null -`）。成功→用 `h264_qsv`；失败→脱敏记录原因并回退 `libx264`。
本机实测：QuickSync 探测 **False**（无可用 Intel QSV）→ 使用 `libx264`。

## 磁盘预算

`tools/ffmpeg`（ffmpeg+ffprobe）≈ **20 MB**（原全功能构建 ≈ 277 MB）。会议 MP4 属用户数据，不计入应用静态占用。
