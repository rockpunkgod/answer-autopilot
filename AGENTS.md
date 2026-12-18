# Answer Autopilot — AI Agent 维护规范

> 本文档是 AI Agent 与维护者的**唯一开发规范事实来源**。当前正式后端全部位于 `rust/`（Rust Edition 2024），旧 Python 后端已移除；任何历史文档不得覆盖当前源码行为。

---

## 1. 项目目标与业务边界

Answer Autopilot 是在 Windows 企业微信桌面端无人值守运行的英语答疑系统：后台零侵入读消息（Win32 `PrintWindow` + `PostMessage`）→ 归题与原图 OCR / 批改识别 → 本地 Ollama 意图分流 → DeepSeek 题型规划、原卷检索、按 ANSWER 课程 Skill 作答与多重核验 → 分段拟人化发送 → 邮件告警、手机局域网接管与空闲归档。

**单一事实来源（SSOT）索引：**

| 信息类型 | 唯一事实来源 |
| --- | --- |
| AI 开发与维护规范 | 本文件 (`AGENTS.md`) |
| 当前代码结构 | `rust/src/`、`rust/vision/src/`（可用时结合 ArchMap 或 `cargo aa impact`） |
| 架构契约与状态机 | [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) |
| 仓库现状审计 | [`docs/REPO_AUDIT.md`](docs/REPO_AUDIT.md) |
| 需求与故障生命周期 | [`TASKS.md`](TASKS.md) |
| 版本变更记录 | [`CHANGELOG.md`](CHANGELOG.md) |
| 自动化测试报告 | [`TEST_REPORT.md`](TEST_REPORT.md)（由 `cargo aa verify` 自动生成） |
| 核心业务指标定义 | [`docs/METRICS_SPEC.md`](docs/METRICS_SPEC.md)（由 `cargo aa metrics` 计算） |
| 故障样本与回归目录 | [`tests/fault_samples/catalog.json`](tests/fault_samples/catalog.json) |
| 构建、发布、运维与回滚 | [`docs/OPERATIONS.md`](docs/OPERATIONS.md)（由 `cargo aa ops` 执行） |
| 生产运行状态 | 本机 `%LOCALAPPDATA%\AnswerAutopilot\` 数据库与运行日志（只读检查） |
| 历史迁移与回放归档 | [`docs/README.md`](docs/README.md) 中标明的历史归档目录（只读参考，不作现行规范） |

---

## 2. 不可违反的业务规则

以下规则优先级高于任何代码注释或文档，改动交付规则前必须先经用户确认：

1. **不做多余防御性拦截。** 鲁棒性靠重试、退避、可恢复状态与自动重启，不靠拒绝执行导致丢题。仅保留防真实伤害的两条硬检查：
   - 发送前核对当前会话群标题，绝不发错群；
   - 发送中断后先查发送账本与聊天回读，绝不重复发，也不漏后半段。
2. **群隔离与测试红线。** 实机测试仅允许在企业微信「测试」群进行；三个正式群（`27S🌟English答疑1群`、`27S💡English【答疑2群】`、`28E🍊English答疑3群`）的开关只能由用户在工作台控制，Agent 严禁开启、关闭或发送测试消息。
3. **交付节律与格式（已确认，变更前先问用户）：**
   - 学生停发满 `settle_seconds`（默认 120s）归题完成并回“收到”；
   - “收到”后等待 `answer_delay_seconds`（默认 300s）发讲解；
   - 讲解按自然段逐条发送，首段以全角 `＠学生名 ` 开头；作文范文单列一条并保留内部换行；超长才拆段，保留全文；
   - 末尾 `【汇总】` 仅作内部核对，不发进群；
   - 发出前学生补发并入同一工单重答；同一学生维持连续对话上下文；缺题面先往前翻记录，翻不到再请补发；多题先拆任务逐个讲；
   - 作文、写作、素材类必须走写作 Skill，禁止路由至阅读；
   - 请学生重拍清晰图**唯一标准是人眼能否看清印刷字**（挡住/涂改/拍糊/漏拍），程序没认出但人眼能看清的必须改识别，不得推给学生；
   - 全天读群收题。自动处理只在作答时段内开始，时段外的新题等到开窗后再回“收到”、讲解；已开始的工单答完、发完。工作台手动重判、重生成照常执行。
4. **全配置可前端化。** 新增设置项必须同步更新 `rust/src/settings_defaults.json`、`rust/src/config.rs`、`rust/src/settings_view.rs`（及必要路由 `rust/src/workbench_router.rs`）和 `helpdesk/autopilot/ui/app.js`。
5. **外部课程仓库只读。** 默认课程快照 `E:\作业帮\.tools\ANSWER-acceptance-90d66fb-writing-798a1a65` 和回退目录 `E:\作业帮\.tools\ANSWER-acceptance-90d66fb` 均只读不改。群交付规范见 `helpdesk/autopilot/answer_spec.md`。
6. **授权边界。** 未经用户明确授权，严禁执行 `git commit`、`git push`、正式发布、替换 GitHub Release、重启或修改正在运行的生产实例。

### 2.1 调度、核验与发送安全关键不变量

- **并发与时限**：同一学生严格串行（前一题未完下一题等待）；模型结果写库必须条件更新 `WHERE status=?`（防补发后过期覆盖）。`ack_state` 独立流转（`PENDING → DUE → SENT/FAILED/SKIPPED`），发讲解等“收到”，但“收到”失败不阻断讲解；工作台重生成/重判按 `deadline_from:{id}` 重算时限；“收到”超时记 WARN，答完超时记 ERROR。
- **发送恢复与防误操作**：中断回读最多查 12 屏，连续两次（间隔 ≥20s）确证不在则重发；10 分钟仍未知时，**讲解段按未发补发**（绝不漏后半段），**“收到”不再补发**（讲解照常）；打字期间工单变为 `SKIPPED`/`HUMAN` 必须立即中止提交。**严禁用 `↓`/`End`/`Home` 清空企微输入框**（焦点在会话列表时会切走私聊/他群），仅允许点草稿末尾按 `Backspace`；段内换行用 `U+2028`（`Enter` 直接发送），称呼用全角 `＠`。
- **参考答案隔离与核验成本**：搜题标准答案与解析**严禁泄露给首轮作答模型**（仅作对齐与三票核验输入）；`check_summary` 核对不阻断发送；Prompt 保持稳定材料目录在前、当前提问在后（维持 Prompt Cache）；三票判决第 1 票先预热缓存再并发 2、3 票；`classify_model` 保持思考模式（`deepseek-flash`）；**作文原图仅发官方 DeepSeek**（`deepseek-v4-pro` 静默忽略图片）；`【看不清】` 由看图模型（`mark_reader`，默认作答模型的视觉）充当人眼判定，看不清的空跳过不答、汇总标 `待定`，末段附重拍提醒。
- **游标、OCR 与搜题防坑**：已读位置超过 `resync_after_hours`（3h）按新视图重同步，禁止盲翻 120 屏（仅当记有角标未读没读到的欠账 `unread_owed` 时，先回找原读位，最多 15 屏）；细长窄图（`h > 8w`）送 RapidOCR 前必须左右补白防内存暴涨；搜题异常仅标 `DEGRADED` 降级继续作答，严禁阻断作答或绕过设备/IP 限制。

---

## 3. 核心模块与必要入口

| 层级 | 路径 | 职责边界 |
| --- | --- | --- |
| 桌面与 CLI 入口 | `rust/src/main.rs`、`rust/build.rs` | `open`/`service`/`run`/`status`/`peek`/`enable`/`disable`/`pause`/`resume`/`version`/`group-*` 与版本身份 |
| 存储与配置 | `rust/src/store.rs`、`rust/src/schema.sql`、`rust/src/config.rs`、`rust/src/duty.rs` | SQLite WAL + 事务与自动列迁移、设置校验与热加载、值守窗口 |
| 调度与收题 | `rust/src/cursor/`（`kernel.rs`、`reader.rs`、`read_anchor.rs`、`wecom.rs`）、`rust/src/intake.rs` | FreeRTOS 风格单窗口调度、红点中断、游标与补语境、学生消息归题 |
| 视觉与原图 | `rust/vision/src/`（feature `native-ocr`）、`rust/src/originals.rs`、`rust/src/photo_catalog.rs` | RapidOCR ONNX、笔迹分色、完形选项表、作文多篇绑定、原图缓存 |
| 规划、作答与核验 | `rust/src/local_intent.rs`、`rust/src/planning/`、`rust/src/brain/`、`rust/src/answer_flow/`、`rust/src/worker/` | Ollama 九类意图、DeepSeek 规划作答、FTS5 原卷库、选项/文体/语义复核与三票判决 |
| 分段与发送 | `rust/src/segments.rs`、`rust/src/cursor/delivery.rs`、`rust/src/cursor/ledger.rs`、`rust/src/cursor/queue.rs` | 分段与去机器味、群标题核对、发送账本、三态回读与中断恢复 |
| 服务、工作台与运维 | `rust/src/service/`、`rust/src/workbench_router/`、`rust/src/overview.rs`、`rust/src/usage.rs`、`helpdesk/autopilot/ui/` | Supervisor/Keeper 看护、脱敏邮件告警、局域网远程接管、Web 工作台、用量账本 |
| 工程化工具链 | `cargo aa verify`、`cargo aa metrics`、`cargo aa bench`、`cargo aa ops`、`cargo aa impact`、`cargo aa watch` | 分级测试与报告、量化业务指标、性能基准对比、发布/安全更新/回滚、影响范围分析 |

---

## 4. 代码修改约束

1. **最小必要改动。** 保留现有核心架构和已验证业务行为，不做无必要重构，不引入无必要依赖或后台服务。
2. **确定性优先。** 能由确定性程序完成的工作不使用大模型；能自动生成的报告/索引不要求人工手抄。
3. **保留兼容与 LF 换行。** `.gitattributes` 为 `* -text`，所有源码与脚本保持 LF（`\n`）；不修改 `rust/Cargo.lock` 除非有明确依赖变更；不对未改动的历史 Rust 文件做全仓格式化。
4. **删除前必须验证。** 严禁仅凭文件名删除旧模块或脚本，必须完成引用关系检查、编译验证和回归测试。
5. **不碰生产运行态。** 排查生产库必须使用只读连接（`?mode=ro` 或在线备份副本）；从代理环境启动服务前须清除 `HTTP_PROXY` / `HTTPS_PROXY` / `NO_PROXY`。

---

## 5. 测试、回归与性能验收要求

### 5.1 故障回归铁律
- **每修复一个可复现 Bug，必须同步在 `rust/tests/regression_*.rs`（或对应套件）新增/更新回归测试，并登记到 `tests/fault_samples/catalog.json`。**
- 暂时无法离线复现的故障，必须在 `catalog.json` 如实记录 `evidence_gap`，**严禁虚构测试或通过删测试/降标准换取通过**。

### 5.2 分级验证矩阵（禁止每次小改动跑全量 L3）

| 等级 | 适用范围 | 必跑命令 | 付费调用 |
| --- | --- | --- | --- |
| **L1 快速验证** | 普通改动、文档/工具/单模块调整 | `cargo aa verify --tier L1` | 0 |
| **L2 业务回归** | 核心业务逻辑（收题/归题/核验/发送/存储/看护） | `cargo aa verify --tier L2` | 0 |
| **L3 发布验收** | 正式版本发布前、高风险改动、性能/迁移验证 | `cargo aa verify --tier L3 --write-report` | 0（隔离）；测试群实机需显式授权 |
| **L4 生产观察** | 正式部署后基于自然来单被动观测 | `cargo aa verify --tier L4 --db <只读库>` | 0（严禁发假消息） |

### 5.3 性能与量化指标验收
- 影响吞吐、延迟或资源占用的优化必须执行同口径前后对照：先在干净基线提交采集并保存到被 `.gitignore` 忽略的 `benchmarks/baseline.json`（`cargo aa bench --iterations 25 --require-clean --save-baseline benchmarks/baseline.json`，不提交进 Git 避免脏树循环），优化后执行 `cargo aa bench --compare benchmarks/baseline.json`，校验输出校验和与 P50/P95 无退化；CI 基准随构建产物按提交归档（详见 [`benchmarks/README.md`](benchmarks/README.md)）。
- 业务评估以四项核心指标为准（[`docs/METRICS_SPEC.md`](docs/METRICS_SPEC.md)）：真实答疑正确率（禁止用模型自检冒充）、无人干预完成率、单工单平均直接成本、有效值守连续无故障时长。
- 现有月度业务绩效统计口径保持独立，不与工程运行指标混淆。

---

## 6. 安全与隐私规范

1. **严禁将真实学生数据、姓名、聊天记录、试卷截图、数据库、日志或密钥提交进仓库。**（`.gitignore` 不拦截 `*.png`，调试截图必须放在临时目录并在用后立即删除。）`cargo aa verify`（L1/L2/L3 与 CI）及 `cargo aa ops package` 均内置复用 `common::privacy_scan` 隐私与密钥门禁（存在 `gitleaks` 时自动联动，支持通过仓外环境变量 `AA_PRIVACY_BLOCKLIST_FILE` 挂接私有敏感词表）。
2. 回归测试夹具只能使用合成数据或彻底脱敏数据。
3. 邮件告警必须经 `rust/src/service/mail.rs` 的 `Privacy::redact` 脱敏；局域网手机访问必须遵守 `LAN_BLOCKED` 敏感接口隔离。
4. GitHub Actions CI 仅运行可移植隔离测试，绝不注入或暴露生产凭证。

---

## 7. 发布、更新与回滚规范

- 统一版本身份由根目录 `VERSION` + `rust/build.rs` + `cargo aa ops package` 生成（版本号、Git SHA、脏工作区 `-dirty` 标识、构建时间、平台、Schema/Config 兼容版本、产物 SHA-256、关联测试报告）。`rust/build.rs` 与 `cargo aa ops package` 均独立检查未暂存、已暂存及未跟踪文件（防 Cargo 增量缓存导致版本身份失真），正式发布包强制要求干净工作区（`git_dirty == false`）且核对二进制 `version` 与当前源码一致；未提交工作区仅允许 `--allow-unverified-dev` 本地调试包（标 `dev-only` 禁止部署）。
- 发布流程：**源码确认 → L2/L3 自动化验证 → 构建与清单生成 → 候选版验收 → 用户授权部署 → 升级后健康检查**。禁止自动部署未经验证的 `main` 提交；`cargo aa verify` 的隔离自动化通过（`ISOLATED_PASS_PENDING_LIVE_ACCEPTANCE`）、历史快照演练（`HISTORICAL_SNAPSHOT_CHECK_ONLY`）或本地运行结果不得冒充远程 CI 通过、完整发布验收或线上 Rust L4 验收。
- 生产更新必须经 `cargo aa ops` 执行前置检查（无在途工单/回读锁定）、暂停并等待停机解锁后再做数据库在线备份、旧版保留、完整哈希与新二进制 `version` 校验、恢复原暂停状态及自动失败回滚。**正常生产回滚默认保留最新数据库，仅回退兼容程序版本**；数据库覆写仅限独立授权的特殊灾难恢复（须同时传入 `--disaster-restore-auth` 与 `--acknowledge-irreversible-external-sends`，系统基于工单全量状态变化、发送账本/回执/游标内容哈希及不可逆外部消息判定风险，而非仅看最大 ID 或条数）。详见 [`docs/OPERATIONS.md`](docs/OPERATIONS.md)。
- **运行依赖隔离**：`tools/maintain/` 是独立的 Rust 研发、验收与运维工具，**严禁成为 `rust/` 正式后端的运行时依赖**。

---

## 8. 常用开发命令

```powershell
# 1. L1 快速验证（格式/编译/clippy/单测/前端语法）
cargo aa verify --tier L1

# 2. L2 完整业务与故障回归（含 6 大故障域）
cargo aa verify --tier L2

# 3. L3 发布前验收并自动刷新 TEST_REPORT.md
cargo aa verify --tier L3 --write-report

# 4. 变更影响范围与风险等级分析
cargo aa impact

# 5. 性能基准采集与基线对比
cargo aa bench --compare benchmarks/baseline.json

# 6. 量化业务指标统计（严格只读，不影响线上库）
cargo aa metrics --db <只读数据库路径> --out-json test-results/metrics.json --out-md test-results/metrics.md

# 6b. 核对待验证的修复是否复现（严格只读，信号登记在 tests/watch_signals.json）
cargo aa watch --db <只读数据库路径>

# 7. 发布打包、演练与部署前检查（部署需显式 --confirm-deploy）
cargo aa ops preflight --home <数据目录>
cargo aa ops rehearsal
```

---

## 9. Agent 日常维护标准工作流

收到新任务后，按以下顺序执行：

1. **明确需求与验收标准**：核对用户目标、不可违反的业务规则与 `TASKS.md` 任务编号。
2. **检查现状与影响范围**：阅读相关 Rust 源码、历史故障样本（`tests/fault_samples/catalog.json`），运行 `cargo aa impact`（有 ArchMap 时优先结合使用）判定风险等级。
3. **选择最小必要方案**：坚持确定性优先，不扩大改动面。
4. **实施修改与回归保护**：改代码；若为可复现 Bug，必须同步增补回归测试并更新 `catalog.json`。
5. **分级验证与性能对照**：按影响等级运行 L1/L2/L3；涉及性能路径运行 `cargo aa bench --compare`。
6. **同步事实来源**：更新受影响的文档、`TASKS.md` 状态与验证证据（未验证不得标为`已完成`）及 `CHANGELOG.md`。
7. **提交可核查报告**：如实报告命令输出、通过/失败/跳过/环境受限项、风险与回滚路径，禁止用“全部正常”代替证据。

**单 Agent 与多 Agent 协作规则：**
- **小型任务**（单模块修复、文档、单测补充）：单个 Agent 独立闭环完成，不制造形式化协作开销。
- **高风险任务**（核心状态机、发送安全 `cursor/delivery`/`ledger`、数据库迁移 `store`/`schema.sql`、局域网安全 `workbench_router/lan`、重大架构改动）：引入独立审查 Agent，共用同一 `TASKS.md` 编号、影响分析与验证证据，避免重复全仓扫描和重复执行相同测试。
