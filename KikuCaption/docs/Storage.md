# 存储设计

> `rust/crates/kiku-storage`（rusqlite + serde_json + 文件 IO）。数据格式与旧版本完全兼容：
> `tests/fixtures/dotnet-v4` 是旧版本写出的数据库与导出文件，测试验证能读取它并逐字节重现导出结果。

| 文件 | 职责 |
|---|---|
| `repo.rs` | SQLite 会话/字幕段/翻译任务存储、schema 版本与迁移 |
| `search.rs` | 跨会议搜索：FTS5 trigram 索引、短查询 `LIKE`、纪要与说话人名 |
| `recorder.rs` | 会议进行中的实时保存（有界队列、后台写入、防抖导出、磁盘监控） |
| `export.rs` | `transcript.json/txt/srt`、`session.json` 导出 |
| `recovery.rs` | 启动时崩溃恢复 |
| `deletion.rs` | 会议删除（先隔离文件夹再删记录） |
| `disk.rs` / `paths.rs` | 磁盘空间、输出根与路径校验、存储选项 |

## 数据库位置

单个 SQLite 数据库：`<输出根>/kikucaption.db`。
输出根 = `Storage.OutputDirectory`（相对路径基于程序目录）。连接开启 `PRAGMA foreign_keys=ON` 与 `journal_mode=WAL`。

## Schema 版本

`PRAGMA user_version`；当前 `SCHEMA_VERSION = 6`。

- `user_version==0`：创建全部表（含搜索索引）并置为 6。
- `1..5`：按顺序执行**显式事务迁移**，每步成功后递增版本；失败回滚并报 `migration_failed`，**保留旧数据、不静默重建**。
- `==6`：直接使用。
- `>6`：拒绝打开（`schema_newer`），避免破坏更新版本的数据。
- 文件损坏/非数据库：`db_init_failed`，不静默重建。

| 迁移 | 内容 |
|---|---|
| v1 → v2 | `TranslationJob` 加 `NextAttemptAt`、`LastErrorCode`；建活动唯一索引 `IX_TranslationJob_ActiveSegment` |
| v2 → v3 | `TranslationJob` 加 `SourceLanguage`、`TargetLanguage`、`PromptVersion`；`MeetingSession` 加 `TranslationEnabled/Source/Target` |
| v3 → v4 | `TranslationJob` 加 `Model`；`MeetingSession` 加 `TranslationModel` |
| v4 → v5 | `TranscriptSegment` 加 `Speaker TEXT NULL`（本机声纹聚类的 `S1`、`S2`…；旧行保持 NULL） |
| v5 → v6 | `SearchDoc` / `SearchFts`（FTS5 trigram，外部内容表，触发器保持同步）和 `SearchSide`（纪要、说话人文件的 mtime）。迁移时把已有字幕段回填进索引。查询先做 NFKC 与大小写折叠；不足 3 个字用折叠后的 `LIKE`，否则走 trigram |

## 表结构

`MeetingSession`：`Id(PK)`, `StartedAt`, `EndedAt`, `RecognitionLanguage`, `OutputDirectory`, `RecordingPath`, `State`,
`TranslationEnabled`, `TranslationSource`, `TranslationTarget`, `TranslationModel`, `CreatedAt`, `UpdatedAt`。

`TranscriptSegment`：`Id(PK)`, `SessionId(FK)`, `SequenceNumber`, `StartTicks`, `EndTicks`, `Language`, `Text`,
`Translation`, `Status`, `Confidence`, `CreatedAt`, `UpdatedAt`, `Speaker`；唯一索引 `(SessionId, SequenceNumber)`。
`Speaker` 可空，只存 `S1` 这类标签，不存声纹向量。

`TranslationJob`：`Id(PK)`, `SessionId(FK)`, `SegmentId(FK)`, `State`, `AttemptCount`, `NextAttemptAt`, `LastErrorCode`,
`LastError`, `SourceLanguage`, `TargetLanguage`, `PromptVersion`, `Model`, `CreatedAt`, `UpdatedAt`。
状态 `Pending/InProgress/Succeeded/RetryScheduled/FailedPermanent/Cancelled`（见 [Translation.md](Translation.md)）。
活动唯一索引 `WHERE State IN ('Pending','InProgress','RetryScheduled')` 保证**每个字幕段只有一个有效任务**。
`LastErrorCode` 只存脱敏错误类别；**绝不存** Key/Header/请求正文/完整响应/完整字幕。
翻译成功后仅更新 `TranscriptSegment.Translation` + `Status=Translated`；**原文 `Text` 从不因翻译失败被修改**。

其他索引：`MeetingSession(State)`。时长以 100 ns `Ticks`（无损）存储，时间戳以带时区偏移、7 位小数的
ISO-8601 存储（`kiku-core/src/time.rs`）。

## 字幕段写入规则

- `SequenceNumber` 首次插入按到达顺序赋值；按 `Id` 幂等 upsert，不改序号。
- **仅 `Final` 段落库**，partial 永不写入。
- 同一事务里更新搜索索引：字幕原文、非空译文各一行。翻译写回和删除会议也会改索引。`Partial` 不进入索引。

## 实时保存策略与延迟

`final → 有界队列（默认容量 256，满则背压不丢弃）→ 后台写入 → SQLite 立即提交（每条 final 独立事务）
→ 标记脏 → 防抖（默认 1000 ms）后从 SQLite 重新导出文件`。

- SQLite 中 final **立即存在**（界面不等待磁盘）。
- 文件（JSON/TXT/SRT/session.json）**最大延迟 ≈ 防抖间隔**；停止时做最终导出。
- 写入失败：停止接收并通过事件上报，**不伪装成功**。
- 停止：先排空队列（不丢最后一条），再标记结束并最终导出。

## 文件格式

- `transcript.json`（UTF-8，缩进）：数组，元素含 `id, sessionId, sequenceNumber, start, end, language, text, translation,
  status, confidence, createdAt`；有说话人时另加 `speaker`（没有则省略该字段，旧文件保持原样）；`start/end` 为秒（double，整数值写作 `3` 而非 `3.0`）；按 `sequenceNumber` 排序；
  原子写（临时文件 + 替换）。
- `transcript.txt`（UTF-8）：每行 `"[HH:mm:ss] 原文"`，有说话人时为 `"[HH:mm:ss] [S1] 原文"`；若 `speakers.json` 给了显示名，方括号里用名字代替 `S1`。仅 final、无 partial、无重复。
- `transcript.srt`（UTF-8）：序号从 1 递增，时间 `HH:mm:ss,fff`，有说话人时正文为 `S1: 原文`（有显示名时用名字）；`transcript.json` 的 `speaker` 始终是标签。`Start ≤ End`（倒置则夹紧），保留中日文/换行，跳过空字幕。译文 SRT 不加重说话人前缀。
- `speakers.json`（UTF-8）：`{"S1":"张三","S2":"李四"}`。只影响显示和 TXT/SRT。文件缺失或内容不是「字符串到字符串」的对象时，当作没有名字。空白名字在保存时去掉；一个都不剩就删除文件。原子写。
- `session.json`（UTF-8）：`sessionId, startedAt, endedAt, recognitionLanguage, state, outputDirectory, recordingPath,
  segmentCount, appVersion, dataFormatVersion(=1)`（`recordingPath` 为 `meeting.mp4` 路径，未录屏时为空）。

## 磁盘空间

开始前检查输出根可用空间 ≥ `MinimumFreeSpaceGb`，不足报 `insufficient_disk`；运行中每 500 ms 复查，
跌破阈值 → 停止接收并通知界面安全停止会议。

## 删除

先把会议文件夹改名为隔离名，再删除数据库记录；记录删除失败则把文件夹改回原名。启动时清理残留的隔离文件夹。

## 隐私

参数化 SQL；日志只记录会话/字幕段 ID、序号与文本长度，**不记录字幕正文、partial、PCM、音频**。
路径统一规范化并校验位于输出根内，拒绝路径穿越。
