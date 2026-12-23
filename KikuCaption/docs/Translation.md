# 翻译（公司 OpenAI 兼容 API）

启用翻译时，程序把**已确认的 final 字幕文本**逐条异步发送到公司内部 OpenAI 兼容 API，翻译成目标语言（中文、日文或英文）
并显示、保存。**不上传音频、partial、PCM 或视频**（见文末「不会上传哪些数据」）。

实现：`rust/crates/kiku-ai`

| 文件 | 职责 |
|---|---|
| `chat.rs` | OpenAI 兼容 Chat Completions 客户端（翻译与会议要点共用）、错误分类、退避 |
| `translation.rs` | 版本化 Prompt、入队规则、单条翻译、持久化后台队列 |
| `minutes.rs` / `template.rs` | 滚动会议纪要（`minutes.json` → `meeting-minutes.md`） |

## 配置（全部可配置，不硬编码厂商域名/deployment/api-version）

管理员默认值在 `appsettings.json` 的 `Translation` 段（**绝不包含 ApiKey**），用户在「设置 → API 设置」中的配置（服务商与翻译模型，见 [Rust.md](Rust.md) 第 11 节）保存在
`settings.json` 并优先生效：

```json
"Translation": {
  "Enabled": false,
  "MaxConcurrency": 1,
  "SourceLanguage": "ja"
}
```

随包样例只留这三项。`Endpoint`、`Model`、`ApiVersion` 仍能从旧的 `appsettings.json` 读入，并且只在第一次把旧设置迁到服务商时，作为「用户没存过地址」的默认值；样例里不再写它们。认证方式、Header、代理、超时、重试在服务商档案里。`TargetLanguage` 不再是配置项，目标语言是当前界面语言。

- `Endpoint`（服务商地址，或旧文件里的迁移默认值）：**完整请求地址**。`ApiVersion` 非空时追加 `?api-version=<v>`（兼容 Azure 风格），为空则原样 POST。
- `Endpoint` 必须为 **HTTPS**，否则拒绝（`InvalidConfig`）。
- `Model`：模型或 deployment 名，写入请求体 `model` 字段。
- `MaxConcurrency`：同时进行的翻译请求数。样例为 1；缺文件时程序内默认 2（重叠下一条字幕的网络往返），使用时至少为 1。
- 来源语言是这一句字幕的语言（本地模式为日语；API 模式为检测到的语言）。`SourceLanguage` 是管理端默认来源。目标语言是当前界面语言。两者相同时不翻译。界面语言改变后，之后的新字幕使用新的目标语言。命令行 `kiku-cli translate` 仍使用显式的 `--from` / `--to`。

## 认证模式

| 模式 | 行为 |
|---|---|
| `Bearer` | `Authorization: Bearer <secret>` |
| `ApiKeyHeader` | 可配置 Header（默认 `api-key: <secret>`） |
| `None` | 不加客户端认证（公司网关已认证，或受控测试） |

密钥在**每次请求时**从 DPAPI 存储读取，**绝不进入日志、配置或 SQLite**。

## 请求格式

```
POST {Endpoint}[?api-version=...]
Content-Type: application/json
{认证头}
{
  "model": "<Model>",
  "messages": [
    { "role": "system", "content": "<版本化 Prompt>" },
    { "role": "user",   "content": "<单条 final 原文>" }
  ],
  "temperature": 0.2, "top_p": 0.9, "max_tokens": <按输入长度上界>, "stream": false
}
```

- system 与原文**分离在不同 message**；原文**绝不拼进 system prompt**。
- 有本场会议的术语表时（活动词典 + 会前资料的临时术语，以及已知误听），术语表放在版本化 Prompt **之前**，并在最后再写一遍输出语言；没有术语时只发版本化 Prompt，逐字不变。术语表是英文的参考文字：接在 Prompt 末尾时，模型会跟着用英文回答（实测日→中 3 句里 2 句变成英文，其中一句根本没有术语），所以目标语言必须是模型最后读到的那一句（`output_requirement`）。术语表只是提示，**不改写字幕原文**：

```text
GLOSSARY (spellings for this meeting): Gemini, Kubernetes
If the source contains a misrecognized or phonetic form (e.g. katakana) of one of these, write the listed spelling in the translation.
Known misrecognitions: ジェミニ → Gemini

<版本化 Prompt>

Output only the translation, in Simplified Chinese (zh). The glossary never changes the output language.
```

  术语表在任务执行时解析（`TranslationQueue::start` 收到的 `GlossaryProvider`，按会议 ID 读识别语言的当前词典和会议目录的 `materials.json`），Prompt 版本不变。
- 对输出做去空白、非空、长度、大小（≤ 512 KB）与 JSON 结构校验；空/非 JSON/错误 HTML/超大响应一律视为失败。
- 输入超过 4000 字（代码常量，不再读 `MaxInputCharacters`）直接拒绝（`InputTooLong`），不发送。
- Prompt 带版本号。`prompt_version_for(source, target)` 决定写入任务的版本：只有日语→中文用版本 1（固定的日中会议 Prompt）；
  其他语言对用 `PROMPT_VERSION = 2`（按来源/目标语言生成，不总结、不解释、不添加信息，保留产品名与技术术语，只输出译文）。
  调用方不要写死 `1`，否则中→日或日→英会仍要求输出中文。任务记录创建时的 Prompt 版本，未知版本不会被静默升级。
  命令行 `kiku-cli translate` 走同一条 `Translator` 路径。

## 触发规则（同时满足才入队）

翻译已启用；字幕为 final（或之前翻译失败，用于重试）；字幕语言等于会议的来源语言；文本非空；尚无译文；
同一字幕段没有活动任务。**不翻译** partial，不对同一 final 重复请求，不一次性发送整场历史。

## 队列与并发

final 原文 →（立即保存 + 界面立即显示）→ 写入 `TranslationJob(Pending)`（**SQLite 是可靠的待处理队列**）→
有界通道（容量 100，代码默认，不再读 `MaxQueueLength`）+ 每秒一次的补漏轮询 → 后台翻译任务（并发 `MaxConcurrency`）→ 公司 API →
保存译文 → 事件 `translation` 按字幕段 ID 原地更新时间线与浮窗 → 刷新 `translation.srt`。

- 不阻塞识别、音频采集、录屏和原文写入。
- 队列满时**不丢任务**：SQLite 中的 Pending 行由轮询兜底。
- 乱序返回按字幕段 ID 更新对应行，不产生重复行。
- 会议中可随时开关翻译；关闭后不再创建新任务。

## 重试与错误分类

| 分类 | 触发 | 策略 |
|---|---|---|
| `Timeout` / `Network` / `ServiceUnavailable`(5xx) / `RateLimited`(429) | 超时、网络暂时错误、5xx、429 | **重试**：指数退避（1 s 起，最长 60 s）+ 0–50 % jitter，≤ `MaxRetries`，429 遵循 `Retry-After`；超限 → `FailedPermanent` |
| `BadRequest`(400) / `Auth`(401/403) / `InvalidConfig` | 明确不可重试 | **不重试** → `FailedPermanent` |
| `Cancelled` | 程序退出 | 当前请求取消，任务保留为 `Pending`（下次恢复） |

## TranslationJob 状态

`Pending / InProgress / Succeeded / RetryScheduled / FailedPermanent / Cancelled`，另记录尝试次数、下次尝试时间、脱敏错误类别、
来源/目标语言、Prompt 版本和模型（表结构见 [Storage.md](Storage.md)）。
**不保存**：API Key、Authorization Header、完整请求正文、完整响应。

- 每个字幕段只有一个活动任务（部分唯一索引）。
- 成功不重发；启动时把遗留的 `InProgress` 幂等恢复为 `Pending`，继续处理 `Pending`/`RetryScheduled`。
- **翻译失败不修改/删除原文**（原文 `Text` 不变，仅 `Status → TranslationFailed`）。

## 界面

「设置 → API 设置」：翻译与会议要点各自选择服务商（默认主服务商）和模型；服务商档案里是 Base URL、API Version、认证模式、Header 名、代理、超时、
最大重试次数和 API Key 安全输入（保存/清除，只显示是否已保存）；**测试**按钮。启用开关在「设置 → 常用」，目标语言跟随界面语言。
（上面 `appsettings.json` 的 `Translation.Enabled` 是管理员强制开关，`MaxConcurrency` / `SourceLanguage` 是队列默认值。`Endpoint` / `Model` / `ApiVersion` 只在第一次迁移旧设置、且用户没存过地址时作为默认值。）

- **测试连接**：发送固定的非敏感示例句（日语 `本日の会議を始めます。` 或中文 `今天的会议现在开始。`），
  **绝不发送真实会议字幕**，按错误类别显示本地化结果，不回显密钥。
- 字幕显示：原文立即显示；译文返回后**原地补到同一行**（时间线、浮窗），不新增重复行；失败保留原文并显示「翻译失败」。

## translation.srt 与导出

成功后更新 `TranscriptSegment.Translation` + `Status=Translated`、`TranslationJob=Succeeded`，并重新导出
`transcript.json`（含原文+译文）、`translation.srt`、`session.json`（`translatedCount`）。

`translation.srt`：沿用原字幕段的起止时间；序号连续；只输出翻译成功且非空的段；UTF-8；时间格式 `HH:mm:ss,fff`；
顺序与原文一致；可随时由 SQLite 重建。原文文件（transcript.srt/txt/json）继续保存原文。

## 离线与错误行为

- 翻译关闭 / 无 Key / 网络断开 / 认证失败：**原文字幕与录屏照常运行**，不阻塞、不丢原文。
- 程序退出：取消当前 HTTP 请求，`Pending` 任务保留，下次启动自动继续。

## 真实公司 API 验证步骤（需要**非敏感**的配置信息）

1. 在「设置 → API 设置」添加「自定义 OpenAI 兼容」服务商：Base URL（或勾「完整聊天 URL」填完整请求地址）、API Version（如需要）、认证模式与 Header 名；翻译一行填 Model/Deployment。
2. 输入 API Key 并保存（DPAPI 加密到本机，**不要贴进代码或聊天**）。
3. 点「测试连接」确认连通与认证。
4. 用一条非敏感测试句走完整流程，确认译文原地出现、`translation.srt` 生成。
5. 若真实 API 格式与标准 OpenAI Chat Completions 明显不同，需要提供一个请求/响应示例以新增适配。

## 会议要点里的说话人

要点的 Prompt 版本为 2。字幕若带中性标签（`S1`、`S2`…），用户消息会写成 `[S1] 原文`。系统提示允许用这些标签区分发言
（例如「S1 提议…」），并禁止把它们当成真实姓名，也不推断主持人等角色。没有标签的行不归给任何人。标签不是声纹，声纹不会进入要点请求。

## 不会上传哪些数据

以下针对**翻译和会议要点**。语音识别可以用另一个服务商：LLM API 字幕模式会把切好的语音片段发给它，见 [Security.md](Security.md)。

- ❌ 会议音频、PCM、录屏视频（不发给翻译 / 要点接口）
- ❌ 声纹向量
- ❌ partial 字幕
- ❌ 一次性整场历史字幕（会议要点除外：只发送最终原文字幕，可带 `[S1]` 标签，不含译文、录音或视频）
- ❌ API Key / Authorization Header（只出现在请求头中）
- ✅ 仅**逐条 final** 原文（启用翻译时）随固定 Prompt 发送
