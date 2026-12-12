# Answer Autopilot 架构契约

> 本文档定义当前 Rust 正式后端的架构边界、数据契约、状态机与核心不变量。实现细节以 `rust/src/` 和 `rust/vision/src/` 源码为准。

---

## 1. 四层系统架构

```mermaid
flowchart LR
    subgraph W["1. 零侵入后台窗口层 (cursor/*)"]
        A["4s 后台扫帧<br/>未读角标中断"] --> B["单窗口协作调度内核<br/>read / send / context + 老化"]
        B --> C["动态布局、游标定位<br/>引用 / 转发记录 / Word·PDF"]
    end
    subgraph V["2. 视觉与证据链层 (vision/*, worker/search_native/*)"]
        C --> D["缓存原图匹配<br/>转正与分栏 OCR"]
        D --> E["批改笔迹分色特写<br/>完形表 / 作文多篇"]
        E --> F["FTS5 原卷库 → 搜题 → 去手写"]
    end
    subgraph M["3. 多模型规划与核验层 (local_intent, planning, brain, answer_flow)"]
        F --> G["Ollama 九类意图分流"]
        G --> H["DeepSeek 规划与 Skill 作答"]
        H --> I["汇总 / 选项 / 文体 / 语义 / 三票核验"]
    end
    subgraph O["4. 交付与运维层 (segments, cursor/delivery, service/*, workbench_router)"]
        I --> J["多群轮转分段发送<br/>账本 + 三态回读恢复"]
        J --> K["Web 工作台 / 手机接管<br/>看护 / 脱敏邮件 / 归档"]
    end
```

---

## 2. 进程与运行目录契约

- **Windows 升级入口**　`tools/maintain/examples/aa_update.rs` 在 Cargo 启动前检查宿主作业，和桌面入口共用 `rust/shared/job_lifetime.rs`。它与运维命令共用更新参数，核对当前检出与固定别名后同步执行一次 `cargo aa ops update`。仅显式确认部署才检查独立启动许可。预检、备份、健康检查和失败回退均由原运维命令执行。

- **Windows 桌面启动**　桌面入口和更新程序在编译时共用 `rust/shared/service_launch.rs`。只对首个后台主服务关闭启动器的句柄继承。启动器所属作业在关闭时回收子进程且明确许可独立启动时，申请在本次登录中独立运行。策略未知、未许可或已自动处理时使用常规启动。独立启动因访问被拒而没有创建进程时按常规方式重试一次。直接执行 `service`、工作进程和备用进程保留原有运行关系。运行时无需维护工具。
- **主服务、工作进程与备用进程**　工作台主服务负责 Web、Supervisor、Keeper、邮件与可选手机访问。Supervisor 通过专用管道管理一个 `run --supervised`，以本轮写入的心跳确认启动。主服务与工作进程按数据目录的规范路径和角色分别互斥。工作台或手机监听失败只重建相应监听。
- **异常接管**　主服务另启动一个同会话的 `service --standby`。等待期间阻塞读专用管道，不轮询数据库。主动停止先通知备用退出。异常断管时备用进程尝试取得维护锁及服务互斥，再接管主服务、复用原工作进程恢复流程并建立新的备用进程。原受管工作进程因管道关闭退出。接管退避从 2 秒倍增，最多 60 秒，稳定 5 分钟后重置。主服务每 5 秒检查备用进程是否需要补建。无额外 Windows 计划任务或系统服务。
- **程序目录与数据目录分离**：
  - 安装目录：`%LOCALAPPDATA%\Programs\AnswerAutopilot\`（含 `AnswerAutopilot.exe`、`BUILD.txt`、`opencv_world4130.dll` 及 `_internal/` 只读资源与 ONNX 模型）。
  - 数据目录：优先 `ANSWER_AUTOPILOT_HOME`，默认 `%LOCALAPPDATA%\AnswerAutopilot\`（含 `config.json`、`autopilot.db`、`*.key`、`usage-YYYY-MM.jsonl`、`autopilot.log`、`heartbeat`、`thumbs/`、`paper-bank.db`）。
- **配置热加载**：75+ 设置项定义在 `rust/src/settings_defaults.json`，经 `rust/src/config.rs` 校验写入（临时文件原子替换），工作进程感知配置变化后热加载。

---

## 3. SQLite 数据与事务契约（Schema Version 1）

源码权威定义：[`../rust/src/schema.sql`](../rust/src/schema.sql) 与 [`../rust/src/store.rs`](../rust/src/store.rs)。

- **连接模式**：`PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; busy_timeout=30s`。关键状态与发送账本写入均使用 `BEGIN IMMEDIATE` 事务。
- **五张核心表**：
  - `groups`：群开关、初始化状态、最近成功时间、错误计数与局部退避 `retry_at`。
  - `messages`：消息流（`side`/`sender`/`kind`/`fingerprint`/`text`/`image_path`/`role`/`question_id`/`seen_at`/`quote`）。
  - `questions`：工单主表（状态、题型、目标、答案、冻结分段 `answer_messages`、`ack_state`/`ack_at`、`sent_segments`、尝试次数、计划与核验记录）。
  - `kv`：JSON 键值状态存储（`paused`、`scheduler`、`activity:*`、`read_boundary:*`、`send_ledger:*`、`sent_answer_receipts:*:*`、`delivery_queue_v1`、`delivery_pending:*`、`delivery_retry:*`、`delivery_confirmed:*`、`review:*`、`incomplete:*`、`interrupt:*`、`late:*`、`deadline_from:*`、`remote:takeover`、`keeper:*`、`mail_notice:*`、`balance:*`）。
  - `events`：最近 5,000 条 `INFO`/`WARN`/`ERROR` 运行事件（驱动工作台动态与邮件告警）。
- **迁移兼容**：`Store::open` 启动时自动检查并增量 `ALTER TABLE ADD COLUMN`（向后兼容）；若未来引入不可逆结构变更，必须递增 `SCHEMA_VERSION`（`rust/build.rs`）并提供数据库恢复方案。

---

## 4. 工单状态机与安全不变量

### 断线恢复与补查题面

- 收题定位底部时，首个滚轮超时即结束本批并重新确认，不将失败当成到底。发送回读、普通回翻和转发窗口仍按原距离执行。临时位图在选入及还原失败时放弃本帧，释放内存 DC 后清理位图。
- 影子读位模式仅在同一窗口、已核对目标会话、两帧内各有两张完整且逐像素一致的表情、两处变化完全同步、其余消息和至少两个不同的长文本位置一致时，把表情内部的局部变化判定为静止。局部判定遇到未读提示或跳转箭头即失效。不能作为发送回执。
- 题面补查在已核实的翻页出现断页后记录原始步幅和断开的轮次，重试只拆小该轮。第一张图片出现后再查一轮，以完整轮次判断结束。
- `unread:{group}` 中的 `count` 是待收总数。`prior` 记录已确认打开、仍未完成收题的旧批次总数。新角标在同一批内取最大值。只有核对目标标题成功才标记 `opened`。聊天区上方未读提示与侧栏提示取较大值。成功收题后清除该记录。
- 普通错误和视口错误各自退避。只有确实翻过历史且没有找到读位才推进 `anchor_retries:{group}`。已确认最新画面的历史定位依次查 15 屏、30 屏和配置上限。成功、新读位和校准清零。窗口消失后重新获得可用侧栏时只提前唤醒此前缺窗失败的群一次。过期画面与未确认最新位置仍执行各自的重同步规则。
- `NEEDS_CONTEXT` 按工单的 `next_try_at` 重试。待判补发时让出队列。客户端缺窗等技术错误不消耗两次查找机会。`context_attempts:{id}` 按 `updated_at` 区分工单版本。材料在写事务外准备完毕，事务内核对群、学生、工单状态、版本、原重试时刻及补发，再一起写入材料和事件。成功提交后才保存缩略图。人工接管和跳过保持原状态，回执独立流转。

```text
COLLECTING ──静默满 settle_seconds──▶ READY ──意图与规划──▶ CLASSIFYING
   ▲                                                          │
   │                    ┌────── 非问题 / 纯致谢 ───────────────┼──▶ IGNORED
   │                    │      缺题面且未补查 ──▶ NEEDS_CONTEXT ──翻历史──┐
   │                    ▼                                                ▼
   │               CLASSIFIED ◀──────────────────────────────────────────┘
   │                    │
   │                    ▼
   │               ANSWERING ──逐任务作答与核验──▶ ANSWERED ──收到已发且延迟满──▶ SENDING ──▶ SENT
   │                                                                              (逐段续发)
   └── 发出前同一学生补发有效内容：重置回 COLLECTING 重答；
       SENDING 期间仅当标记 incomplete:{id} 时触发 interrupt:{id} 暂停未发段并合单重答
旁路终态：HUMAN（老师已人工回复）、SKIPPED（人工跳过）、FAILED（超限/重试耗尽）
```

**核心不变量：**
1. **单窗口互斥 + 局部退避 + 乐观锁串行**：`read:{group}` 失败仅退避该群读取；`send:{group}` 失败仅退避该题（`delivery_retry:{id}`），不拖垮其他群；同一学生严格串行处理，模型结果写库一律使用条件写 `WHERE status=?` 丢弃补发后的过期结果。`ack_state` 独立流转（`PENDING → DUE → SENT/FAILED/SKIPPED`），“收到”失败不阻断讲解；重生成/重判通过 `deadline_from:{id}` 重算时限。发送轮次仍按各群轮转出现（读群所占窗口份额不变），轮到发送时先发各群到期的“收到”，再按工单开始时间（或 `deadline_from`）先后发讲解（`queue::pick`、`kernel::urgent_send`）；同一群里仍按工单先后；讲解发到一半等重试时，同群只放行“收到”，不开始另一篇讲解。窗口任务超过 5 秒时，另起连接每 3 秒把收题完成的工单交给模型线程池（暂停时不分派，窗口正在读的群读完再转待分析），模型侧不等窗口。
2. **发送安全两条铁律**（`rust/src/cursor/delivery.rs` + `ledger.rs` + `receipts.rs`）：
   - 打开/打字/提交前必须核对当前群标题，标题变化立即中止（`GROUP_CHANGED_DURING_DELIVERY`）；清空输入框仅定位草稿末尾按 `Backspace`，严禁用 `↓`/`End`/`Home` 避免误切会话；
   - 输入前检测已有非本段草稿须保留（`COMPOSER_DRAFT_PRESERVED`）；提交前落盘 `delivery_pending:{id}`，中断重启按三态回读（最多查 12 屏：已找到 / 连续两次 ≥20s 确证不在则重发 / 600s 仍未知时讲解段按未发补发、“收到”不再补发）和发送账本（`send_ledger:{group}`，每群留 300 条并滚动归档）决定续发或跳过。
   - 发送准备事务记录本群最后一条入库消息的 ID。讲解只采信这条记录之后的新气泡作为入库回读证据。旧记录无此 ID 时仍可从窗口核对。无法确定的回读会清除上次缺失时间，已更换或撤销的待发记录不受旧回读影响。
   - 在 `SENDING` 中点立即重试只解除退避，保持发送版本和段序。点击中断后，进入重发流程时若发现原稿仍在，需核对输入区图像摘要、完整正文和再次读屏结果。核对不上时保留草稿。
   - 同一轮输入和复查绑定原窗口及其所属进程和线程。窗口失效时停止当前操作，下一轮重新定位和核群。已输入未点击的草稿恢复也要核对全文和摘要。输入框为空时先查入库回读，再按同一缺席计时与超时规则决定能否重发。
3. **打字期间撤回守卫**：点击发送前再次复查工单状态，若已在工作台 `SKIPPED`/`HUMAN`/`IGNORED` 则立即中止（`Error::Withdrawn`）。
4. **答案可靠等级与参考答案隔离**（`rust/src/worker/search_native/bank.rs`、`answer_flow/`）：已核实原卷 > 匹配版本原题答案 > 老师红笔订正 > 学生自述 > 模型意见；搜题标答严禁泄露给首轮作答模型（仅作对齐与三票核验输入）；`check_summary` 不阻断发送；细长窄图（`h > 8w`）送 RapidOCR 前左右补白防内存暴涨；已读游标超 3h 按新视图重同步。
5. **局域网安全边界**（`rust/src/workbench_router/lan.rs`）：LAN 端口仅限已配对设备的 HttpOnly 令牌（数据库仅存哈希），敏感操作（改 Key、停服务、打开本机文件、配对管理、修改远程配置）在 `LAN_BLOCKED` 强制拒绝；接管心跳超时（45s）/无操作（180s）/最长时限（1800s）自动交还控制权。

6. **阅读规划与原图归属**
   - 完全相同的阅读任务只保留一次。纯文字追问绑定原图后，按原图消息 ID 与题号匹配旧任务，图片编号只在各自工单中有效。
   - 学生明确所问题数时，如果逐题规划只遗漏一页一题，程序会复核那一页。只有唯一的题号旁笔迹与唯一的原选识别冲突指向同一道阅读题，才补入任务。保留原选不确定，不据此判定正误。

---

## 5. 可测试 Trait 边界（零实机依赖回归基础）

| 子系统 | Trait / 纯函数入口 | 离线回归用途 |
| --- | --- | --- |
| 发送与恢复 | `cursor::delivery::WindowDelivery`、`cursor::receipts::Pages` | 模拟群切换、草稿冲突、崩溃恢复、多段续发与账本落盘 |
| 归题与队列 | `intake::record_student`、`cursor::queue::{schedule,pick,next_job,yielded}`、`cursor::kernel::urgent_send` | 工单合并、追问、静默致谢、补发中断、发送轮次轮转与按急迫度选发 |
| 游标与值守 | `cursor::read_anchor::{minute,recall,history_anchor}`、`cursor::reader::sequence::passed_read_position`、`cursor::reader::record_read`、`duty::{in_duty,group_on}` | 跨天时间锚、撤回过滤、本账号长讲解丢行仍可定位、库内被截讲解按发送账本原文比对、第一屏无证据在最新处时稍后重读且不从该画面重建（重读 3 次、翻一次 15 屏、再重读 2 次，首次未确认满 10 分钟后带报错继续；未确认次数记在 `unconfirmed_reads:{group}`，读群出错的计数与退避由 `record_read` 记账）、画面出现库内最新时间标签及其上方更早标签即停止翻页、跨午夜值守与测试模式隔离 |
| 截图识别 | `answer_vision::ocr::LineModels`、`recognize_lines` | 逐行识别的分批与倒置核对：被判成倒置的行正着、倒着各读一遍，取把握更大者 |
| 答案核验 | `answer_flow::Models`、`answer_flow::verdict::check`、`segments::*` | 汇总一致性、三票多数决、七选五防重选、重写失败兜底 |
| 基础设施 | `service::keeper::Actions`、`workbench_router::Host`、`service::mail::*` | 外部服务假死拉起、LAN 路由拦截、邮件分类与 PII 脱敏 |
