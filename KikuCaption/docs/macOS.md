# macOS 版（移植进度与手工验证清单）

macOS 移植分三期。本文件记录**第一期**（在 Mac 上跑通实时字幕）的实现方式、系统要求、权限、
已知缺口，以及只能在真机上完成的手工验证清单。

原则：优先使用 macOS 自带的系统框架（Core Audio、AudioToolbox、Security、CommonCrypto、AppKit），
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
| 图标 | `icons/icon.ico` | `icons/icon.png`（由 ico 转出，32×32，打包期再换高分辨率 icns） |

`kiku-recording` 在非 Windows 上提供同名 API 的桩：开始录制返回 `recording_unsupported`。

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

`.github/workflows/kikucaption-macos.yml`（push 到 `macos` 分支时在 macos-latest / arm64 上运行）：
逐个 crate `cargo check --all-targets` + `cargo test`，任一失败则 job 失败；每个失败的 crate 生成一条多行错误
annotation（可在不登录的情况下通过 check-runs annotations API 读取）。随后真实下载 osx-arm64 的
sherpa-onnx 运行库并加载、核对版本（不下载模型）。

CI 上**不能**验证：真实音频设备、TCC 权限、钥匙串弹窗（CI 上钥匙串测试在不可用时自动跳过）。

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

## 已知缺口（留给第二、三期）

- **屏幕录制与窗口缩略图**（第二期）：计划用 ScreenCaptureKit（`SCStream` / `SCRecordingOutput`）+
  AVAssetWriter 替代 FFmpeg；当前开始录制会返回「此平台暂不支持屏幕录制」，录制相关预览为空。
- **Azure Speech SDK**（kiku-voice 的 Azure 推送说话翻译）在 macOS 上尚未接入。
- **VB-CABLE / 虚拟麦克风**：Windows 专用；macOS 上需要另行评估（如 Core Audio AudioServerPlugIn 驱动），第一期不做。
- **打包、签名、公证**（第三期）：`.app` / `.dmg`、Hardened Runtime、`com.apple.security.device.audio-input`
  等 entitlement、高分辨率 icns；首次运行时 `appsettings.json` 的放置位置。
- 系统音频的私有聚合设备**只包含 tap、不挂任何真实子设备**：这样切换输出设备不会中断捕获，也不会把
  带麦克风的耳机（输入输出同一设备）的麦克风声道混进系统音频。若真机上发现聚合设备不出数据（清单第 5 项
  字幕始终为空且权限已授予），退路是按 Apple 示例把默认输出设备设为主子设备
  （`kAudioAggregateDeviceMainSubDeviceKey` + `kAudioAggregateDeviceSubDeviceListKey`），并只取 tap 对应的输入流。
- 设备的采样率在会议中途被修改（「音频 MIDI 设置」）时，当前实现不会重新配置重采样器。
- Linux 仍为桩实现。
