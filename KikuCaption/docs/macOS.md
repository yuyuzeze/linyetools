# macOS 版（移植进度与手工验证清单）

macOS 移植分三期。本文件记录**第一期**（在 Mac 上跑通实时字幕）的实现方式、系统要求、权限、
已知缺口、只能在真机上完成的手工验证清单，**第二期**（用 ScreenCaptureKit 录屏，不需要 FFmpeg），
以及**第三期**（`.app` / `.dmg` 打包与签名）的安装说明。

原则：优先使用 macOS 自带的系统框架（Core Audio、AudioToolbox、Security、CommonCrypto、AppKit、
ScreenCaptureKit、AVFoundation / VideoToolbox、CoreMedia），
不引入 cpal / ffmpeg 一类的第三方封装。macOS 专用依赖只写在
`[target.'cfg(target_os = "macos")'.dependencies]` 下（objc2 系列绑定 + libc），Windows 构建不受影响。
Linux 仍是返回「不支持」的桩。

## 系统要求

- **macOS 14.4 或更高**（Apple Silicon 为主要目标）。系统音频捕获使用 Core Audio process tap
  （`AudioHardwareCreateProcessTap`，14.2 引入；14.4 起行为稳定），在更早的系统上二进制无法启动
  （符号缺失），因此 `Info.plist` 写了 `LSMinimumSystemVersion = 14.4`，
  `tauri.macos.conf.json` 写了 `bundle.macOS.minimumSystemVersion = 14.4`。
- sherpa-onnx 运行库：`scripts/fetch-sherpa-onnx.sh osx-arm64`（或 `osx-x64`）下载官方
  `sherpa-onnx-v2.0.4-osx-*-shared-no-tts-lib` 并校验 SHA-256，放到 `tools/sherpa-onnx/`
  （`libsherpa-onnx-c-api.dylib` + `libonnxruntime*.dylib`）。CI 会真实下载 osx-arm64 版并加载、核对版本。

## 第一期：各平台桩被替换成了什么

| 位置 | Windows | macOS 实现（系统 API） |
|---|---|---|
| `kiku-audio` 系统音频（`Source::System`） | WASAPI loopback | Core Audio **process tap**：`CATapDescription initMonoGlobalTapButExcludeProcesses:`（排除本进程，避免把自己播放的译音录回去；私有 tap）→ `AudioHardwareCreateProcessTap` → 私有聚合设备（`AudioHardwareCreateAggregateDevice`，只含该 tap，`tapautostart`）→ IOProc |
| `kiku-audio` 麦克风（`Source::Microphone(id)`） | WASAPI 捕获端点 | HAL IOProc（`AudioDeviceCreateIOProcID` / `AudioDeviceStart`）直接挂在输入设备上。`id` 是 Core Audio 设备 **UID**；找不到时回退到系统默认输入设备 |
| 采样格式 | WASAPI autoconvert 到 16 kHz mono i16 | IOProc（实时线程）只把各声道平均成 mono f32 写入无锁环形缓冲；捕获线程每 10 ms 取出，用 AudioToolbox **AudioConverter** 重采样并转成 16 kHz mono i16，再调用回调。实时线程中不分配、不加锁 |
| `kiku-audio` 播放（`Render`） | WASAPI 渲染端点 | AudioToolbox **AudioQueue**（i16 mono，任意采样率，队列负责转换）；回调排在渲染线程自己的 CFRunLoop 上，因此 `fill` 仍在渲染线程执行。指定设备用 `kAudioQueueProperty_CurrentDevice`（设备 UID），与 Windows 一样**不回退** |
| `kiku-audio` 设备列表 | WASAPI 枚举 | `AudioObjectGetPropertyData`：`kAudioHardwarePropertyDevices`、默认输入/输出、`DeviceUID`、`Name`、`Streams`（按输入/输出 scope 区分）、`DeviceIsAlive`。macOS 没有「通信」默认设备，以默认输入设备代替 |
| `kiku-config` 密钥（`dpapi.rs`） | DPAPI | 每个用户一把随机 32 字节主密钥，作为通用密码项（service `KikuCaption`，account `secrets-master-key`）存在登录钥匙串（`SecItemCopyMatching` / `SecItemAdd`，`kSecUseAuthenticationUIFail` 不弹窗）。加密：CommonCrypto AES-256-CBC + HMAC-SHA256（encrypt-then-MAC，`entropy` 作为关联数据参与 MAC）。密文格式 `"KIKU" 0x01 | IV | 密文 | 标签`，带版本号，不会与 DPAPI 密文混淆 |
| `kiku-config` 数据目录 | `%LOCALAPPDATA%\KikuCaption` | `~/Library/Application Support/KikuCaption` |
| `kiku-storage` 剩余空间 | `GetDiskFreeSpaceExW` | `statfs`（64 位块计数，`f_bavail × f_bsize`） |
| `kiku-cli` 进程 CPU / 线程数 | `GetProcessTimes` / ToolHelp | `getrusage(RUSAGE_SELF)` / `proc_pidinfo(PROC_PIDTASKINFO)` |
| `kiku-app` 会前资料选择 | `GetOpenFileNameW` | AppKit **NSOpenPanel**（多选，过滤 txt / md / docx / pptx，`UTType`），经 `run_on_main_thread` 在主线程运行 |
| `kiku-app` 应用目录 | exe 所在目录 | 开发运行时同 Windows（exe 所在目录）；在 `.app` 包内运行时（`Contents/MacOS` 签名后只读）改用 `~/Library/Application Support/KikuCaption`，日志、模型、`appsettings.json`、默认 `Meetings` 都在这里 |
| 字幕浮窗（透明、置顶、无边框） | 直接支持 | 需要 Tauri 的 `macos-private-api` 特性 + `app.macOSPrivateApi: true`（tauri-build 在所有平台检查两者一致，所以写在公共配置里；对 Windows 无影响）。注意：使用私有 API 的应用不能上架 Mac App Store |
| 图标 | `icons/icon.ico` | `icons/icon.icns`（应用包图标）；`icons/icon.png` 是窗口与菜单栏托盘的默认图标（Tauri 在 macOS 上取 `bundle.icon` 中第一个 PNG） |

录屏见下文「第二期」。`kiku-recording` 只在 Linux 上仍是桩：开始录制返回 `recording_unsupported`。

## 第二期：屏幕录制（ScreenCaptureKit + AVAssetWriter，无 FFmpeg）

macOS 上录屏完全使用系统框架，**不需要、也不查找 FFmpeg**：环境页的 FFmpeg 一行换成「屏幕录制权限」，
会前预检的 FFmpeg 一项换成「屏幕录制权限」，编码器固定为 `videotoolbox`（不做 FFmpeg 能力探测）。
所有 Objective-C / CoreMedia 的 `unsafe` 调用都集中在 `crates/kiku-recording/src/mac/`；
与平台无关的部分（目标解析、输出尺寸、码率、音频时间戳）在 `capture_plan.rs`，在所有平台上做单元测试。

| 位置 | Windows | macOS |
|---|---|---|
| 录制（`ScreenRecorder`） | FFmpeg gdigrab + 命名管道传 PCM | `SCStream`（一个显示器或一个窗口）→ `AVAssetWriterInput`（H.264，`AVVideoCodecTypeH264`，由 VideoToolbox 硬件编码）+ AAC 音轨（16 kHz 单声道），写 MP4 |
| 显示器目标 | `display:\\.\DISPLAY1`；不选为整个虚拟桌面 | `display:<CGDirectDisplayID>`；不选为主显示器。一个 `SCStream` 只能录一个显示器，所以开始对话框里**没有**「整个桌面」卡片 |
| 窗口目标 | 窗口标题 | `"<窗口标题> - <应用名>"`（与 Windows 标题栏的写法相同；无标题的窗口不列出），只列 layer 0、在屏幕上、不小于 40 pt 的窗口 |
| 窗口列表 / 缩略图 | `EnumWindows` + GDI | `SCShareableContent`（排除桌面窗口，只取屏幕上的窗口）+ `SCScreenshotManager captureSampleBuffer…`（BGRA，最长边 280 px）|
| 显示器几何 | `EnumDisplayMonitors` | `CGGetActiveDisplayList` / `CGDisplayBounds`（不需要权限） |
| 音频 | `AudioTimeline` → 管道 → FFmpeg | 同一个 `AudioTimeline` → `CMSampleBuffer`（s16 PCM）→ AAC |

设计要点：

- **AVAssetWriter，而不是 SCRecordingOutput。** `SCRecordingOutput`（macOS 15+）只能写入 `SCStream`
  自己捕获的系统声音 / 麦克风，无法写入会议的混音（`RecordingAudio::Mixed`，与实时字幕同一路混音），
  而且最低系统要求是 14.4。用 AVAssetWriter 可以把 Windows 的「单调时钟音频时间线」原样搬过来。
- **音视频同一时钟。** 录制起点（epoch）= 第一帧画面的呈现时间（host time 时钟，`CMClockGetHostTimeClock`）。
  音频与 Windows 完全相同：采集先预热，epoch 时清空预热积压；之后每 20 ms 按单调时钟取出「应写的样本数」
  （有真实 PCM 用真实的，没有就补数字静音，抖动缓冲 1 s），时间戳 = epoch + 已写样本数 / 16000
  （在纳秒时间刻度上是精确整数），所以音轨不会漂移，也不会因为没有声音而变短。停止时把音频补齐到停止时刻。
- **静止画面。** ScreenCaptureKit 只在画面变化时送帧；停止时把最后一帧以新时间戳（停止前一个帧间隔）
  再写一次，并给它**显式时长**直到停止时刻，再 `endSessionAtSourceTime`。否则 AVAssetWriter 会猜最后一帧的
  时长，只有 edit list 被截断，视频轨的媒体时长（`mdhd`）会比音轨长（CI 上实测曾长 0.65 s）。
- **`OwnLoopback`**（只录屏不识别时）：与 Windows 一样用应用自己的系统声音采集（第一期的 Core Audio
  process tap），不使用 `SCStreamConfiguration.capturesAudio`，两种模式的音轨格式一致。
- **字幕浮窗不排除。** Windows 的 gdigrab 会录下屏幕上的一切（包括字幕浮窗和本应用窗口），macOS 保持一致：
  显示器用 `initWithDisplay:excludingWindows:` 且排除列表为空。
- **输出尺寸**：源像素（点 × `pointPixelScale`）等比缩小到 3840×2160 以内并取偶数；帧率取设置值（1–60）；
  平均码率约 0.1 bit/像素/帧（1–24 Mbit/s），关键帧间隔 2 s，**不用 B 帧**（`AVVideoAllowFrameReorderingKey = NO`：
  屏幕流是变帧率的，允许重排时编码器的合成时间偏移约等于一个帧间隔，CI 上实测让视频轨的媒体时长与 edit list
  多出 0.6–2 s）。只接收比已写入帧更新的帧，停止时刻之后的帧不写。
- **停止**：停止音频 → 补齐音频尾部 → `stopCapture` → 补最后一帧 → `markAsFinished` / `finishWriting`
  （最多等 30 s）→ 用 `mp4::inspect` 检查文件。只有写入器正常完成**且** MP4 可播放（有视频轨等）时
  `is_complete = true`；否则保留文件并标记「可能不完整」，消息里写明原因。启动失败时删除半成品。
- 错误码（`RecordingError.code`，消息为中文）：`screen_recording_denied`（未获权限）、`target_missing`
  （窗口已关闭 / 显示器已断开）、`capture_no_frames`（5 s 内没有画面，例如窗口被最小化）、
  `capture_start_failed`、`capture_content_failed`、`capture_timeout`、`writer_failed`、`audio_start_failed`。

### 屏幕录制权限

- 录屏需要「系统设置 → 隐私与安全性 → **屏幕与系统录音**」（macOS 14 叫「屏幕录制」）中允许 KikuCaption。
  这与第一期的「仅系统录音」是同一页上的**不同**开关：只授权了系统录音时字幕可用，但不能录屏。
- 屏幕录制没有 Info.plist 用途说明键，也不需要额外的 entitlement（Hardened Runtime 下同样可用）。
- 何时请求：开始会议的预检（`CGPreflightScreenCaptureAccess` 为假时调用一次 `CGRequestScreenCaptureAccess`，
  系统只在第一次弹窗），以及打开开始对话框加载预览时。未授权时：预检给出警告「未获得屏幕录制权限（可仅字幕，不录屏）」，
  本次会议只做字幕；环境页该行显示警告并给出设置路径；开始对话框只列出显示器（没有缩略图、没有窗口）。
- 授权后必须**退出并重新打开应用**才生效（macOS 的限制）。
- ad-hoc 签名的构建每次重新安装后签名身份会变，macOS 会要求重新授权（在设置里先删掉旧的 KikuCaption 条目再加）。
- 用命令行 `cargo test` 测试时，权限归属于终端程序（Terminal / iTerm）。

## 权限

| 权限 | 触发时机 | Info.plist 键 |
|---|---|---|
| 麦克风 | 第一次用麦克风开始会议 | `NSMicrophoneUsageDescription` |
| 系统录音（「屏幕与系统录音」中的「仅系统录音」） | 第一次以系统音频开始会议（创建 process tap / 启动聚合设备） | `NSAudioCaptureUsageDescription` |
| 钥匙串 | 一般不弹窗（本应用创建的条目）；若登录钥匙串被锁定，保存 API Key 会失败并提示，不会写明文 | — |

`Info.plist` 放在 `crates/kiku-app/` 下，Tauri 打包时合并，开发构建也会嵌入二进制。
权限未授予时，Core Audio 通常仍能启动但只给静音数据：字幕没有内容时先检查「系统设置 → 隐私与安全性」。
用命令行（`kiku-cli`）测试时，权限归属于终端程序（Terminal / iTerm）。

## CI

`.github/workflows/kikucaption-macos.yml`（push 到 `macos` 分支时在 macos-latest / arm64 与 macos-15-intel 上运行）：
逐个 crate `cargo check --all-targets` + `cargo test`，任一失败则 job 失败；每个失败的 crate 生成一条多行错误
annotation（可在不登录的情况下通过 check-runs annotations API 读取）。随后真实下载 osx-arm64 的
sherpa-onnx 运行库并加载、核对版本（不下载模型）。之后（crate job 没有失败时；arm64 runner 被 GitHub 取消
不算失败）`package` job 生成 `.app` / `.dmg`（macos-15-intel 上 universal，macos-latest 上 arm64），见下文「安装」。

`kiku-recording` 的 `tests/mac_capture.rs`（只在 macOS 上编译）：没有屏幕录制权限时
断言每个入口都**干净地**失败（`screen_recording_denied`，不崩溃、不挂起、不留下文件）；
有权限时真实录 2 秒主显示器（带生成的 440 Hz 会议音频），断言 MP4 完整可播放、音视频时长相差不超过 250 ms。
GitHub 托管的 macOS runner（arm64 与 Intel）实际上**已授予**屏幕录制权限，所以 CI 走的是真实录制分支。
工作流的「ScreenCaptureKit smoke」一步把结果（含各轨道的 mvhd / mdhd / elst / stts 摘要）写进 notice annotation，
例如：视频 `mdhd` 2.092 s、edit list 从 0 开始、`mvhd` 2.092 s，音频 edit 2.092 s（另有 AAC 前置的 2112 个样本）。

CI 上**不能**验证：真实音频设备、TCC 权限弹窗（及拒绝后的流程）、带声音内容的真实会议、钥匙串弹窗（CI 上钥匙串测试在不可用时自动跳过）。

## 真机手工验证清单（第一期）

在 macOS 14.4+ 的 Mac 上，`KikuCaption/rust` 下：

1. **单元测试与被忽略的设备测试**
   - `cargo test --workspace`
   - `cargo test -p kiku-config dpapi -- --nocapture`：钥匙串往返测试应**执行**（不是 skipped）。
     之后在「钥匙串访问」里能看到 `KikuCaption` / `secrets-master-key.test`，可以删除。
   - `cargo test -p kiku-audio -- --ignored --nocapture`：
     - `captures_system_audio_for_a_moment`（首次会请求系统录音权限，授权后重跑）
     - `captures_the_default_microphone_for_a_moment`（首次请求麦克风权限）
     - `plays_a_tone_on_the_default_device`（应听到 300 ms 的 440 Hz 提示音）
2. **运行库**：`scripts/fetch-sherpa-onnx.sh`（自动识别 arm64/x64），然后应用「环境」页显示运行库已就绪、版本 2.0.4。
3. **应用启动**：`npm run build`（ui）后 `cargo run -p kiku-app`。
   - [ ] 主窗口正常显示；菜单栏出现托盘图标，菜单可用。
   - [ ] 设置页的麦克风 / 输出设备列表显示真实设备名，默认设备有标记；插拔 USB 耳机后刷新列表能看到变化。
4. **密钥**：在 API 设置里保存一个服务商的 Key，退出重开后仍能读取（「已配置」）；
   `~/Library/Application Support/KikuCaption/secrets/` 下的文件以 `KIKU` 开头，不含明文。
5. **本地实时字幕（系统音频）**：下载 Parakeet/Silero 模型，播放一段日语/英语视频，开始会议（系统音频）。
   - [ ] 首次弹出系统录音授权；授权后字幕持续出现，延迟与 Windows 相当。
   - [ ] 播放 TTS / 译音时（本进程的声音）不会被重新识别（tap 排除了本进程）。
   - [ ] 中途切换输出设备（如连上 AirPods）后字幕不中断。
   - [ ] 停止会议后「音频 MIDI 设置」里没有残留的 `KikuCaption System Audio` 聚合设备。
6. **麦克风**：选择麦克风模式开始会议；选择一个已拔出的设备时回退到默认输入；会议中拔出麦克风应报「麦克风设备中断」。
7. **混合模式**（系统 + 麦克风）：两路同时进入，电平表都有动作。
8. **字幕浮窗**：透明背景、无边框、置顶（可在全屏应用之上验证）、点击穿透开关有效、可拖动缩放。
9. **会前资料**：点击选择文件弹出 NSOpenPanel，可多选，只能选 txt/md/docx/pptx。
10. **磁盘空间**：开始会议时的剩余空间提示数值与「关于本机 → 存储」一致。
11. **翻译播放**（如启用 TTS）：能在默认输出与指定输出设备上播放；拔出指定设备时报「音频输出设备中断」。

## 真机手工验证清单（第二期：录屏）

1. **测试**：给终端授予「屏幕与系统录音」后运行
   `cargo test -p kiku-recording --test mac_capture -- --nocapture`：应打印 `SCK recorded: …`
   （而不是 `SCK start refused`），并通过（完整、可播放、音视频时长差 ≤ 250 ms）。
2. **权限流程**（打包后的应用，先在设置里删掉 KikuCaption 的屏幕录制条目）：
   - [ ] 第一次开始会议时系统弹出屏幕录制授权；预检显示「未获得屏幕录制权限」警告，本次只做字幕，不崩溃。
   - [ ] 「环境」页「屏幕录制权限」一行为警告，并给出设置路径；授权并重开应用后变为正常，且整页没有 FFmpeg 相关内容。
3. **开始对话框**：
   - [ ] 每个显示器一张卡片（主显示器在前、有缩略图），没有「整个桌面」；窗口卡片名为「标题 - 应用」并有缩略图。
   - [ ] 多显示器：选择副屏录制，录到的是副屏；拔掉副屏后开始会议，预检提示捕获目标无效。
4. **录制显示器**（系统音频 + 麦克风混音，开字幕）：录 2–3 分钟，期间播放视频、说话、切换应用。
   - [ ] `meeting.mp4` 可在 QuickTime 播放；画面清晰（Retina 下为物理像素，超过 4K 时缩到 3840×2160 以内）、鼠标可见。
   - [ ] 音画同步（拍手 / 视频口型），结尾不错位；时长与会议时长一致。
   - [ ] 中间有一段完全静音时，音轨仍连续（静音），后面的声音不提前。
   - [ ] 字幕浮窗出现在录像里（与 Windows 一致）。
5. **静止画面**：录制期间 1 分钟不动鼠标、不变画面 → 视频长度仍与音轨等长，最后一帧保持到结尾。
6. **录制窗口**：选择一个窗口（如浏览器），录制中移动 / 缩放 / 遮挡它 → 只录到该窗口，大小变化时按比例缩放。
   - [ ] 录制中关闭该窗口：录制停止后文件仍可播放（截止到关闭时）。
   - [ ] 选择已最小化的窗口：开始时报 `capture_no_frames` 的中文提示，而不是卡住。
7. **只录屏不识别**（关闭语音识别）：音轨是系统声音（process tap），没有本应用播放的译音。
8. **性能**：4K / 60 fps 录制时 CPU 占用（活动监视器）明显低于软件编码，`VTEncoderXPCService` 承担编码；字幕延迟不受影响。
9. **停止**：点停止后几秒内完成，`meeting.mp4` 完整；在录制中直接退出应用，下次打开会议列表不崩溃（文件可能不完整，会被标记）。

## 已知缺口（留给第二、三期）

- 录屏（第二期）只录**一个**显示器或一个窗口；Windows 的「整个虚拟桌面（多屏拼接）」在 macOS 上没有对应项。
- 录制中修改显示器分辨率 / 把窗口移到另一台显示器时，输出尺寸不随之改变（按比例缩放进原尺寸）。
- **Azure Speech SDK**（kiku-voice 的 Azure 推送说话翻译）在 macOS 上尚未接入。
- **VB-CABLE / 虚拟麦克风**：Windows 专用；macOS 上需要另行评估（如 Core Audio AudioServerPlugIn 驱动），第一期不做。
- **公证**：没有 Apple Developer 账号，CI 产物只有 ad-hoc 签名（见下文「安装」与「公证会改变什么」）。
- 系统音频的私有聚合设备**只包含 tap、不挂任何真实子设备**：这样切换输出设备不会中断捕获，也不会把
  带麦克风的耳机（输入输出同一设备）的麦克风声道混进系统音频。若真机上发现聚合设备不出数据（清单第 5 项
  字幕始终为空且权限已授予），退路是按 Apple 示例把默认输出设备设为主子设备
  （`kAudioAggregateDeviceMainSubDeviceKey` + `kAudioAggregateDeviceSubDeviceListKey`），并只取 tap 对应的输入流。
- 设备的采样率在会议中途被修改（「音频 MIDI 设置」）时，当前实现不会重新配置重采样器。
- Linux 仍为桩实现。

## 安装（未签名的 CI 构建，第三期）

CI（`.github/workflows/kikucaption-macos.yml` 的 `package` job）每次 push 到 `macos` 分支都会生成：

| Artifact | 内容 |
|---|---|
| `KikuCaption-<版本>-macos-universal.dmg` | Apple silicon + Intel 通用版（在 macos-15-intel 上交叉编译 arm64，每次都有）。**一般下载这个** |
| `KikuCaption-<版本>-macos-universal.app.zip` | 同一个 `.app` 的 zip（`ditto` 打包，保留签名） |
| `KikuCaption-<版本>-macos-arm64.dmg` / `.app.zip` | 仅 Apple silicon（macos-latest 上原生构建并在 Apple silicon 上跑过自检与启动测试；GitHub 分配不到 arm64 runner 时这一项会缺） |

保留 14 天。GitHub 下载 artifact **必须登录**：打开仓库 → Actions → 「KikuCaption macOS」→ 对应的 run →
页面底部 Artifacts。下载得到的是 zip，解压后才是 `.dmg`（或 `.app.zip`）。

1. 打开 `.dmg`，把 `KikuCaption.app` 拖进「应用程序」（Applications）。
2. **第一次打开**：该构建只有 ad-hoc 签名、未经公证，从浏览器下载的文件带有隔离属性（quarantine），
   直接双击会提示「无法验证开发者」或「已损坏」。任选一种：
   - Finder 里**右键（Control-点按）→ 打开**，在对话框里再点「打开」（macOS 15 起此路不一定出现
     「打开」按钮：改为先双击一次，再到「系统设置 → 隐私与安全性」底部点「仍要打开」）；或
   - 终端执行：`xattr -dr com.apple.quarantine /Applications/KikuCaption.app`，然后正常双击。
3. **权限**：
   - 第一次用麦克风开始会议时弹出麦克风授权 → 允许。
   - 第一次以系统音频开始会议时弹出「系统录音」授权 → 允许（在「系统设置 → 隐私与安全性 →
     屏幕与系统录音」的「仅系统录音」一栏，也可以事后在那里打开）。
   - 拒绝过或没有弹窗时：到上述设置页手动打开 KikuCaption，然后**重启应用**。没有字幕时首先检查这里
     （未授权时 Core Audio 只给静音数据，不报错）。
   - 重新安装一个新的 ad-hoc 构建后，签名身份变了，macOS 可能把它当成新应用，需要重新授权。
4. 数据（设置、日志、模型、默认的 `Meetings`）在 `~/Library/Application Support/KikuCaption`；
   API Key 由登录钥匙串中的主密钥加密保存。卸载：删除 `/Applications/KikuCaption.app`，需要时再删除上述目录
   与钥匙串里 `KikuCaption` / `secrets-master-key` 一项。
5. 本地字幕模型仍在「环境」页下载（不随包附带）；sherpa-onnx 运行库已在包内，「环境」页应直接显示就绪。

### 应用包里有什么

```
KikuCaption.app/Contents/
  Info.plist                      # 合并了 crates/kiku-app/Info.plist（用途说明、LSMinimumSystemVersion 14.4）
  MacOS/KikuCaption               # 应用本体（universal：arm64 + x86_64）
  Frameworks/
    libsherpa-onnx-c-api.dylib    # 官方 sherpa-onnx v2.0.4 shared-no-tts 构建
    libonnxruntime.dylib          # sherpa-onnx 所链接的 onnxruntime（1.28.2）
  Resources/icon.icns
  Resources/sherpa-onnx-NOTICE.txt
  _CodeSignature/CodeResources
```

- 运行库是只读代码，放在包内 `Contents/Frameworks`，随应用一起签名；可写数据在 Application Support。
  查找顺序：`SherpaRuntime::app_dir` —— 可执行文件位于 `*.app/Contents/MacOS` 且 `../Frameworks` 里有
  `libsherpa-onnx-c-api.dylib` 时用它，否则（Windows、开发运行）仍是 `<应用目录>/tools/sherpa-onnx`。
- 安装名：两个 dylib 的 id 都改成 `@rpath/<文件名>`，C API 库只保留一条 rpath `@loader_path`，
  因此它只会从 `Contents/Frameworks` 加载 onnxruntime。CI 检查包内所有 Mach-O 的依赖与 rpath 只含
  `@rpath` / `@loader_path` / `@executable_path` / `/usr/lib` / `/System`。
- 不含：识别模型、FFmpeg（macOS 上录屏用 ScreenCaptureKit，不需要它）、`kiku-cli`（Windows 发布包也不带）。
- `KikuCaption --version` 打印版本；`KikuCaption --self-check` 不开窗口，只加载应用会用的运行库并打印
  sherpa-onnx / onnxruntime 版本与目录。CI 把签好名的应用复制到别处后运行它（universal 包在 Intel runner 上
  只能执行 x86_64 切片；arm64 切片由 arm64 job 原生验证），再把真正的应用启动 15 秒确认没有崩溃。

### 签名

`scripts/package-macos.sh`（在 Mac 上：`bash scripts/package-macos.sh [universal-apple-darwin]`，
产物在 `publish/macos/`）：

1. `npm ci && npm run build`（UI），`npx @tauri-apps/cli@2 build --bundles app --target <triple>`
   （`tauri.macos.conf.json` 只对 macOS 生效：`bundle.active = true`、targets `app` + `dmg`、类别、版权、
   最低 14.4、图标、entitlements；Windows 仍是 `bundle.active = false`，打包流程不变）。
2. 下载官方 sherpa-onnx（universal 时 osx-arm64 与 osx-x64 各一份，用 `lipo` 合并），复制进
   `Contents/Frameworks`，用 `install_name_tool` 改安装名与 rpath。
3. 由内而外签名：先逐个签 `Frameworks/*.dylib`，再签整个 `.app`；都带 Hardened Runtime
   （`--options runtime`），应用带 `crates/kiku-app/entitlements.plist`：
   - `com.apple.security.device.audio-input`：Hardened Runtime 下使用麦克风必需。
   - `com.apple.security.cs.disable-library-validation`：ad-hoc 签名没有 Team ID，库验证会拒绝
     dlopen 包内的第三方 dylib。换成 Developer ID 签名后（同一 Team ID 重新签过这些 dylib）可以去掉。
   签名身份取 `KIKU_SIGN_IDENTITY`，默认 `-`（ad-hoc）。Apple silicon 要求代码至少有 ad-hoc 签名才能运行。
4. 检查：`codesign --verify --deep --strict`、Mach-O 依赖/rpath 检查、`--self-check`、`spctl --assess`
   （ad-hoc 构建会被 Gatekeeper 拒绝，只打印不判失败）。
5. `ditto` 生成 `.app.zip`，`hdiutil` 生成 `.dmg`（含指向 `/Applications` 的快捷方式），挂载 dmg 再验一次签名。

### 公证会改变什么

有 Apple Developer Program 账号后：

- 用「Developer ID Application」证书签名（`KIKU_SIGN_IDENTITY="Developer ID Application: … (TEAMID)"`，
  脚本自动加 `--timestamp`），再 `xcrun notarytool submit … --wait` + `xcrun stapler staple` 公证 dmg。
  工作流里已写好被注释掉的两个步骤（导入证书、公证与 staple），所需 secrets：`APPLE_CERTIFICATE`
  （base64 的 .p12）、`APPLE_CERTIFICATE_PASSWORD`、`KEYCHAIN_PASSWORD`、`APPLE_SIGNING_IDENTITY`、
  `APPLE_ID`、`APPLE_PASSWORD`（App 专用密码）、`APPLE_TEAM_ID`。仓库里不保存任何密钥。
- 用户下载后可直接双击打开，不再需要右键打开或 `xattr`；Gatekeeper（`spctl`）通过。
- 签名身份固定，更新版本后麦克风 / 系统录音 / 屏幕录制授权得以保留。
- 可去掉 `disable-library-validation`（dylib 与应用同一 Team ID）。
- 字幕浮窗用了 `macOSPrivateApi`，所以只能走 Developer ID 分发，不能上架 Mac App Store。

### 只能在真机上确认的（第三期）

- [ ] 从浏览器下载 dmg → 拖入「应用程序」→ 右键打开（或 `xattr`）能启动，Dock / 菜单栏图标正确（新图标）。
- [ ] 「环境」页显示 sherpa-onnx 运行库就绪（路径为 `KikuCaption.app/Contents/Frameworks`），下载模型后本地字幕可用。
- [ ] Hardened Runtime 下麦克风、系统录音授权弹窗正常出现，授权后有字幕（清单第 5–7 项）。
- [ ] Intel Mac 上 universal 包同样可用。
- [ ] 窗口、托盘、字幕浮窗（透明、置顶）在打包后的应用中与 `cargo run` 一致。
- [ ] 打包后的应用（Hardened Runtime、ad-hoc 签名）能获得屏幕录制权限并录屏（第二期清单第 2–4 项）。
