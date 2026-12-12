# Rust 版（Tauri 2 + Svelte）开发说明

KikuCaption 正在从 C#/WPF 迁移到 Rust。Rust 版位于 `rust/`，目标是**功能与 C# 版一致、直接沿用现有用户数据**，
同时减小体积、降低内存与翻译延迟。C# 版（`src/`、`tests/`）暂时保留，作为对照与回退。

| 项目 | C#/WPF 版 | Rust/Tauri 版（实测） |
|---|---|---|
| 主程序 | 自包含 .NET 约 177 MB | `KikuCaption.exe` 约 11 MB + `WebView2Loader.dll` |
| 发布包（含 FFmpeg、kiku-worker） | zip 约 72 MB | 文件夹 35.6 MB / zip 14.1 MB |
| 主进程内存（空闲） | — | 约 30–40 MB（另有系统共享的 WebView2 进程） |

## 1. 现状

已完成并与 C# 版对齐：

- 会议：预检、开始/停止、屏幕或窗口录制（FFmpeg）、系统声音 + 麦克风混音、实时字幕、SQLite 实时保存、
  JSON/TXT/SRT 导出、崩溃恢复、退出时先安全停止会议。
- 翻译：持久化翻译队列（并发 2）、会议中开关翻译、译文实时补到时间线与浮窗。
- 会议要点（摘要）生成、会后校正（手动，或按设置在会议结束后自动运行，可取消）。
- 历史会议、删除（隔离后删除）、回放窗口（点击字幕跳转、倍速、字幕偏移、搜索）。
- 字幕浮窗（透明、置顶、鼠标穿透、拖动）、托盘（开始/停止、浮窗、最小化/关闭到托盘）。
- 页面：首页、音频（设备、麦克风电平、系统声音录 WAV、WAV 识别）、词典、设置（常用/字幕/翻译/关于）、
  环境（依赖检查、模型下载）。
- 界面三语（简中/English/日本語），文案直接由 C# 的 `LocalizedStrings.cs` 生成。

尚未完成或与 C# 版不同之处见第 8 节。

## 2. 与 C# 版共用的数据

Rust 版读写的文件格式与位置和 C# 版相同，两个版本可以交替使用同一份数据：

| 数据 | 位置 |
|---|---|
| 用户设置 | `%LOCALAPPDATA%\KikuCaption\settings.json`（PascalCase 字段） |
| API Key（DPAPI，当前用户） | `%LOCALAPPDATA%\KikuCaption\secrets\` |
| 专业术语词典 | `%LOCALAPPDATA%\KikuCaption\dictionaries.json` |
| 管理员默认配置（可选） | 程序目录 `appsettings.json`（缺省时使用内置默认值） |
| 会议输出与数据库 | 默认 `<程序目录>\Meetings\`，数据库 `kikucaption.db` |
| 模型 | `<程序目录>\models\whisper-cpp\ggml-*.bin` |
| 日志 | `<程序目录>\logs\app-YYYYMMDD.log`（按 `LogRetentionDays` 清理） |

Rust 版额外产生：WebView2 用户数据目录 `%LOCALAPPDATA%\com.linye.kikucaption\`（界面缓存，可删除）。

## 3. 目录结构

```text
rust/
├─ Cargo.toml              # workspace
├─ crates/
│  ├─ kiku-core            # 领域模型：会话、字幕段、翻译任务、状态机、时间
│  ├─ kiku-config          # appsettings.json、settings.json、词典、DPAPI 密钥
│  ├─ kiku-storage         # SQLite、导出（txt/srt/json）、崩溃恢复、安全删除、会话记录器
│  ├─ kiku-audio           # WASAPI 采集（回环/麦克风）、混音分发、电平表、WAV 读写
│  ├─ kiku-recording       # FFmpeg 录屏，音频经私有命名管道送入
│  ├─ kiku-speech          # 识别客户端：worker 进程、字幕稳定、实时管线、会后校正
│  ├─ kiku-ai              # OpenAI 兼容 API：翻译队列、会议要点
│  ├─ kiku-components      # 环境检查、GGML 模型目录与下载、worker 试加载
│  ├─ kiku-asr             # whisper.cpp 识别核心（whisper-rs）——由识别优化工作单独维护
│  ├─ kiku-worker          # 常驻识别进程 kiku-worker.exe（JSON Lines 协议 v1）——同上
│  └─ kiku-app             # Tauri 2 桌面程序 KikuCaption.exe
└─ ui/                     # Svelte 5 前端（Vite 构建到 ui/dist，编译时嵌入 exe）
```

### kiku-app 模块

| 文件 | 职责 |
|---|---|
| `main.rs` | Tauri 启动、托盘、窗口事件（关闭/最小化到托盘）、退出前停止会议并取消校正 |
| `state.rs` | `AppState`：设置、存储、翻译队列、识别管线与工厂、实时 API 设置、启动恢复 |
| `host.rs` | 会议生命周期：开始（预检、建会话、启动采集/录屏/识别）、停止、实时翻译开关 |
| `commands.rs` | 前端可调用的全部命令 |
| `views.rs` | 发给前端的数据形状（camelCase JSON） |
| `correction.rs` | 会后校正：同一时间一个任务，可取消；新会议开始或退出时自动取消 |
| `audio_tools.rs` | 音频页工具：系统声音录 WAV、WAV 识别 |
| `i18n.rs` / `logging.rs` | 托盘菜单文案、日志 |

## 4. 运行时结构

```text
KikuCaption.exe ─┬─ WebView2（主窗口；浮窗与回放窗口按需创建、关闭即释放）
                 ├─ kiku-worker.exe（whisper.cpp，或 speech.exe）── JSON Lines（stdin/stdout）
                 └─ ffmpeg.exe（录屏；会后校正时抽取音频）
```

所有子进程都以无控制台窗口方式启动（`CREATE_NO_WINDOW`）。

会议数据流：

```text
WASAPI 回环 + 麦克风 ─► 混音器（16 kHz mono i16，按时钟出帧）─┬─► FFmpeg 命名管道 ─► meeting.mp4
                                                             └─► 识别管线 ─► partial / final 字幕
final 字幕 ─► SQLite + 导出（防抖）─► 事件 caption ─► 前端
          └─► 翻译队列（开启时）─► 事件 translation ─► 前端时间线 / 浮窗
```

会议结束：停止识别 → 停止混音 → 结束录屏 → 完成会话与导出 → 若开始时启用了自动校正且有录屏，后台开始校正。

## 5. 前端（`rust/ui/src`）

| 路径 | 内容 |
|---|---|
| `App.svelte` | 按 `?view=overlay|playback` 选择窗口内容；默认是主窗口 `views/Shell.svelte` |
| `views/` | `Shell`（左侧导航 + 页面）、`Overlay`（字幕浮窗）、`Playback`（回放窗口） |
| `pages/` | `Home`、`Audio`、`Dictionary`、`Settings`、`Environment` |
| `components/` | `Timeline`、`StartDialog`、`SummaryDialog`、`Modal` |
| `api.ts` | 所有命令的类型化封装、事件订阅 `on()`、格式化工具 |
| `store.svelte.ts` | 全局状态（设置、会话状态、时间线、历史、校正状态）与事件监听 |
| `i18n.svelte.ts` | `t(key, ...args)`，`{0}` 占位符；查找顺序：`strings.extra.ts` → 当前语言 → 中文 → key |
| `strings.ts` | **生成文件**，勿手改：`python scripts/gen-ui-strings.py` 从 C# `LocalizedStrings.cs` 生成 |
| `strings.extra.ts` | Rust 版新增或覆盖的文案（三种语言） |

### 事件（后端 → 前端）

`caption`、`translation`、`session`、`meeting`、`meeting-deleted`、`session-fault`、`preflight`、`settings-changed`、
`overlay-visible`、`model-progress`、`summary-progress`、`correction`、`playback-open`。类型定义见 `api.ts` 的 `Events`。

## 6. 构建与运行

需要：Windows 11、Node.js、MSYS2 UCRT64（`mingw-w64-ucrt-x86_64-rust`、`gcc`、`cmake`、`ninja`、`clang`）。
Cargo 统一通过 `scripts/cargo-ucrt.sh` 调用（可在 Git Bash 或 PowerShell 中运行，内部切换到 UCRT64，
目标为 `x86_64-pc-windows-gnu`）。

```bash
cd rust/ui && npm install && npm run build && cd ../..   # 前端（修改 UI 后都要重新构建）
scripts/cargo-ucrt.sh build --release -p kiku-app          # -> rust/target/release/KikuCaption.exe
```

`KikuCaption.exe` 运行时需要同目录的 `WebView2Loader.dll`（构建时自动放到输出目录）。开发时直接运行
`rust/target/release/KikuCaption.exe`；程序目录即 exe 所在目录，所以 `models/`、`tools/`、`Meetings/` 也在那里查找。

> 若启动失败且日志/标准错误中出现 WebView2 `0x800700AA`，说明上次异常退出留下了占用用户数据目录的
> `msedgewebview2.exe`，结束命令行含 `com.linye.kikucaption` 的这些进程后重试。

## 7. 测试

```bash
scripts/cargo-ucrt.sh test --workspace --exclude kiku-asr --exclude kiku-worker
scripts/cargo-ucrt.sh clippy --no-deps --workspace --exclude kiku-asr --exclude kiku-worker --tests -- -D warnings
cd rust/ui && npm run check      # svelte-check（TypeScript + Svelte）
```

`kiku-asr` / `kiku-worker` 依赖的 whisper-rs-sys 需要打补丁才能用 GNU 工具链编译（它对所有 Windows 目标都加了
MSVC 专用的 `/utf-8` 参数）。`scripts/build-kiku-worker.sh [--test]` 会自动打补丁，但它**同时会覆盖安装**
`tools/kiku-worker`。只想跑测试时，在 UCRT64 中先确保补丁目录 `rust/target/patched/whisper-rs-sys` 已存在，然后：

```bash
export LIBCLANG_PATH=$(cygpath -w /ucrt64/bin) CMAKE_GENERATOR=Ninja
cd rust && cargo test --release -p kiku-asr -p kiku-worker \
  --config "patch.crates-io.whisper-rs-sys.path='$(cygpath -m target/patched/whisper-rs-sys)'"
```

需要真实设备或程序的测试默认跳过，用环境变量打开：`KIKU_REAL_AUDIO=1`（WASAPI）、`KIKU_REAL_FFMPEG=1`、
`KIKU_REAL_WORKER=1`（需要 kiku-worker 与模型）。

2026-12-12 实测：工作区 145 个测试全部通过（kiku-app 9、kiku-ai 15、kiku-audio 6、kiku-components 25、
kiku-config 9、kiku-core 17、kiku-recording 11、kiku-speech 28、kiku-storage 13、kiku-asr 6、kiku-worker 6），
clippy `-D warnings` 无告警，svelte-check 0 错误。

## 8. 发布

```powershell
.\scripts\publish-rust.ps1                  # Full 版
.\scripts\publish-rust.ps1 -Edition RecordingOnly
```

脚本依次构建前端和 `kiku-app`（`--target x86_64-pc-windows-gnu`），组装
`publish\KikuCaption-<版本>-<edition>-rust-x86_64-pc-windows-gnu\` 与 zip、SHA-256。包内含 `KikuCaption.exe`、
`WebView2Loader.dll`、`tools/ffmpeg`、`tools/kiku-worker`、README、用户文档与许可证；不含模型、`appsettings.json`、
会议、日志、设置和密钥。WebView2 Runtime 由 Windows 11 自带。

## 9. 已知差异与待办

- **speech.cpp 引擎未打包**：发布包只含 `kiku-worker`（whisper.cpp）。若默认引擎改为 speech.cpp，需要把
  `speech.exe` 与其模型加入发布脚本。
- **WAV 识别没有文件选择对话框**：音频页可输入路径、把文件拖进窗口或使用刚录的 WAV（未引入 dialog 插件以控制体积）。
- **窗口位置不保存**：与 C# 版一致（C# 版也只保存时间线宽度）。
- 界面各功能已完成移植，正在进入问题修复阶段；发现的问题请记录到对应模块后修复。
