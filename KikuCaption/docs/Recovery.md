# 异常恢复

程序启动时由 `AppState::recover_on_startup`（`rust/crates/kiku-app/src/state.rs`）执行：会话恢复
（`kiku-storage/src/recovery.rs`）、清理中断删除留下的隔离文件夹、恢复翻译任务。结果在首页显示一次。

## 会话恢复流程

1. 初始化数据库：若数据库损坏则报错，**恢复报错、不谎称成功**。
2. 查询未完成会话（状态不是 `Completed` / `Recovered`，即 `Running` / `StoppedDiskFull`）。
3. 对每个会话（相互隔离，单个失败不影响其它）：
   - 确保输出目录存在；
   - 删除残留 `*.tmp`（中断的原子写临时文件）；
   - 若 `transcript.json` / `session.json` 无法解析 → 改名备份为 `<文件名>.corrupt-<时间>.bak`（**不静默覆盖唯一副本**）；
   - 从 SQLite 重新导出 `transcript.json/.txt/.srt`、`translation.srt`、`session.json`；
   - 标记会话为 `Recovered`。
4. 返回恢复数与失败数；首页显示「启动恢复：已恢复 N 个会话」或失败提示（详情见日志）。

## 关键性质

- **幂等**：重导出由 SQLite 决定，确定且无重复；标记 `Recovered` 后下次启动不再重复恢复。
- **不丢不重**：字幕来源于 SQLite 已提交的 final，按 `SequenceNumber` 稳定排序。
- **不删用户数据**：只删自己写的 `*.tmp`、只对损坏文件改名备份；从不删除无法识别的用户文件。
- **不伪装完成**：恢复只把会话标记为 `Recovered`，不会把未结束会话标成 `Completed`。
- **数据库损坏**：立即报错，用户仍可查看其它会话目录中的既有文件。

## 翻译任务恢复

翻译队列随程序启动时执行**幂等**恢复（`kiku-ai/src/translation.rs`）：

1. 把遗留的 `InProgress`（上次运行崩溃于翻译途中）重置为 `Pending`。
2. 把所有 `Pending` / `RetryScheduled`（到达 `NextAttemptAt` 后）重新排入队列继续翻译。

**SQLite 是可靠的待处理队列**：已入队任务在崩溃/重启后不丢；`Succeeded` 不重发；一个字幕段只有一个有效任务；
程序退出时取消当前 HTTP 请求但**保留 `Pending`**，下次启动继续；**翻译失败从不修改/删除原文 final**。

## 手工验证

1. 开始一次会议，产生若干 final（此时 SQLite 已有记录，会话 `State=Running`）。
2. 在任务管理器中强制结束 `KikuCaption.exe`——请使用**测试会话**，勿破坏真实数据。
3. 重新启动：首页应显示「启动恢复：已恢复 N 个会话」，该会话目录中的 `transcript.*` / `session.json`
   被重建且与 SQLite 一致；重复重启不产生重复字幕。

> 自动化：`kiku-storage/tests/storage.rs`（真实 SQLite）覆盖恢复、重导出与旧版本数据兼容。
