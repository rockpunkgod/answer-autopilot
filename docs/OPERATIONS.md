# 构建、发布、安全更新、回滚与排查手册

> 本手册覆盖 Answer Autopilot 原生 Rust 版的标准化构建、质量门禁、版本身份、生产安全更新、受控回滚与日常只读排查。

---

## 1. 统一版本身份

每次正式候选构建产出两份同源版本凭证：
1. **编译期元数据**（`VERSION` + `rust/build.rs`，通过 `AnswerAutopilot.exe version` 输出 JSON）：
   - `version` / `display_version`：正式语义化版本号及含提交/脏标的完整展示版本
   - `git_sha` / `git_dirty`：每次构建均独立执行 `git status --porcelain=v1 --untracked-files=all`（覆盖未暂存、已暂存与未跟踪文件），避免 Cargo 增量缓存导致版本身份失真
   - `build_time`：默认取 HEAD 提交时间戳（保证同源可复现，也可经 `AA_BUILD_TIME` 覆盖）
   - `target_platform`：目标平台三元组（如 `x86_64-pc-windows-msvc`）
   - `schema_version` / `config_version`：数据库结构与配置兼容版本
2. **发布包清单**（`cargo aa ops package` 生成 `release-manifest.json` + 兼容告警用的 `BUILD.txt`）：
   - 完整文件列表与逐文件 `SHA-256`
   - 关联自动化测试报告路径与 `SHA-256`
   - `irreversible_schema_migration` 标记（默认 `false`；如涉及不可逆表结构变更必须设为 `true`）

---

## 2. 标准发布流程与质量门禁

```text
源码确认 ─▶ L2/L3 自动化验证 ─▶ 正式构建与清单打包 ─▶ 候选版隔离烟测/演练 ─▶ 用户授权部署 ─▶ 升级后健康检查 & L4 观测
```

**硬门禁（禁止绕过）：**
- 禁止自动部署未经验证的 `main` 最新提交。
- `cargo aa ops package` 强制独立检测未暂存/已暂存/未跟踪文件（要求 `git_dirty == false`）、校验二进制 `version` 与当前源码一致，并关联通过的 L2 或 L3 验证报告（本地调试可显式传 `--allow-unverified-dev`，产物 `BUILD.txt` 与清单自动带 `-dirty` 及 `dev_only: true`，禁止部署）。
- 性能基线 JSON（`benchmarks/*.json`）统一被 `.gitignore` 忽略、不提交进 Git 仓库，干净源码基线由本地优化前采集或 CI 构建产物归档（见 [`../benchmarks/README.md`](../benchmarks/README.md)）。
- 生产部署命令 `cargo aa ops update` 必须显式传 `--confirm-deploy`，否则以只读 dry-run 退出；切换前自动暂停并等待静默停机（端口释放 + 可执行文件解锁）后再执行在线备份，更新完成或回滚成功后自动恢复原暂停状态。

### 本地 Windows 构建命令（x64 MSVC + `native-ocr`）

```powershell
# 1. 加载 MSVC 工具链与原生视觉依赖
. rust/vision/use-windows-deps.ps1 -DependencyRoot '<依赖根目录>'

# 2. 运行 L3 发布前验收并刷新 TEST_REPORT.md
cargo aa verify --tier L3 --features native-ocr --write-report

# 3. 打包发布候选目录（生成 BUILD.txt 与 release-manifest.json）
cargo aa ops package `
  --binary '<release/answer-autopilot.exe>' `
  --runtime-root "$env:LOCALAPPDATA\Programs\AnswerAutopilot" `
  --out-dir '<候选包目录>' `
  --test-report test-results/verify-L3-latest.json
```

---

## 3. 安全更新协议（生产连续性优先）

### Windows 本机前台升级入口

从临时启动器升级时，先在已验收的干净检出根目录构建以下入口，直接运行生成的可执行文件。用 `cargo run` 启动这个入口会让 Cargo 自己的作业对象先于入口生效，无法检查最初启动器的关闭策略。下面的命令仅预检，四个路径变量沿用本次更新的已核对值。

```powershell
cargo build --locked --manifest-path tools/maintain/Cargo.toml --target-dir target/aa-maintain --example aa_update --quiet
if ($LASTEXITCODE -ne 0) { throw "构建升级入口失败" }
& '.\target\aa-maintain\debug\examples\aa_update.exe' --package $package --home $aaHome --install-dir $install --backup-root $backupRoot
```

入口核对检出目录与 Cargo 别名，按原参数同步运行一次 `cargo aa ops update` 并返回其退出码。只有获得本次部署授权且前置检查通过后才在末尾追加 `--confirm-deploy`。值守中切换另需 `--allow-during-duty`。只有确认部署且宿主作业明确允许时才申请独立运行。启动后仍等待更新和可能的自动回退结束。若结果不明，先查运行版本、维护锁和备份，再决定如何处理。后台主服务无需该入口。该方式不增加计划任务，也不负责启动或登录企业微信。

### 更新过程

执行 `cargo aa ops update --package <候选包目录> --confirm-deploy` 时，脚本强制执行以下闭环：

### 更新前检查（`cargo aa ops preflight`）
1. 读取当前运行实例版本与 `BUILD.txt`；确认无手机远程接管（`remote:takeover` 为空）。
2. 检查 SQLite 完整性（`PRAGMA integrity_check`）与在途工单状态：确认无 `COLLECTING..SENDING` 工单、无未结算 `delivery_pending:*` / `review:*`。
3. 检查当前是否处于值守时段：若处于业务高峰值守时段，默认告警提示（除非显式 `--allow-during-duty`）。
4. 校验候选包 `release-manifest.json` 全部文件 `SHA-256`，确认不含任何 `.py`/`.pyc`/临时密钥文件。
5. 备份：对 `autopilot.db` 执行 SQLite Online Backup，备份 `config.json` 与当前安装目录（保留上一稳定版本及清单哈希）。

### 受控切换与更新后健康检查（`cargo aa ops healthcheck`）
1. 若原服务未暂停，先调 `/api/pause` 等待窗口调度进入空闲暂停，再次复核无新在途工单。
2. 停止旧服务并等待端口释放，将旧目录原子重命名为 `AnswerAutopilot.rollback-<时间戳>`，将候选目录原子移入安装目录。
3. **清除代理环境变量**（`HTTP_PROXY`、`HTTPS_PROXY`、`ALL_PROXY`、`NO_PROXY`）后启动新 `AnswerAutopilot.exe service`。
4. 更新后自动检查：
   - 服务与工作进程存活（`worker_alive == true`、`worker_restarts == 0`）、心跳已刷新；
   - `AnswerAutopilot.exe version` 与候选包 `release-manifest.json` 一致；
   - 数据库兼容且 `PRAGMA integrity_check == ok`、配置 `SHA-256` 与群开关状态未被篡改；
   - 发送账本（`send_ledger:*`）JSON 结构完整且与 `questions.sent_segments` 无冲突；
   - 若配置了 Ollama / 搜题服务，记录其当前可达状态（非致命依赖降级时告警，核心服务失败即回滚）。
5. 恢复原暂停状态并写出部署回执。

---

## 4. 受控回滚协议

- **自动回滚**：`cargo aa ops update` 在切换后任一健康检查失败时，自动停止故障实例、隔离故障目录为 `AnswerAutopilot.failed-<时间戳>`、还原上一稳定目录并重新拉起旧版服务验证健康。
- **手动常规回滚（默认保留最新数据库，仅回退兼容程序）**：
  ```powershell
  cargo aa ops rollback --backup-dir '<rollback 目录或 ops backup 目录>' --home '<数据目录>' --install-dir '<安装目录>' --confirm-rollback
  ```
  - 回滚前强制检查服务端口已关闭且二进制文件未被进程锁定，禁止在运行中覆盖程序目录；
  - 只要 Schema 向后兼容（`current.schema_version <= target.schema_version` 且 `irreversible_schema_migration == false`），常规生产回滚**仅回退程序目录、完整保留线上最新数据库**，避免丢失新工单或抹去已发群消息账本。
- **特殊灾难数据库恢复（严禁作为常规操作）**：
  - 仅在不可逆 Schema 迁移回退或经人工核对确认的灾难场景下，才允许传入 `--restore-db <backup.db>`，且**必须提供独立灾难恢复授权** `--disaster-restore-auth <审批/事故单号与原因>`；
  - 工具通过 `compare_db_states` 对线上库与备份库执行全维度状态比对（逐单 `status`/`ack_state`/`ack_at`/`sent_segments`/`sent_at`/`updated_at`/`attempts` 变化、`send_ledger*`/`sent_answer_receipts:*`/`delivery_confirmed:*`/`delivery_pending:*`/`read_boundary:*` 内容哈希变化、`messages`（含本账号已发消息）与 `events` 变化），**绝不依赖最大 ID 或记录条数判断安全性**；
  - 只要检测到任何状态差异或已产生的不可逆外部群消息，工具强制拦截，必须同时显式传入 `--acknowledge-irreversible-external-sends` 确认已人工核对群内历史消息；执行时自动先对当前线上库做在线备份（`autopilot.db.pre-rollback-*`）、写出审计回执（`disaster-restore-audit-*.json`）、清理残留 `-wal`/`-shm` 侧车文件后再恢复并验证完整性。
- **离线更新/回滚演练（零生产影响）**：
  ```powershell
  cargo aa ops rehearsal
  ```
  在独立临时目录完整演练：建库 → 打包校验 → 正常升级 → 注入故障触发自动回滚 → 不可逆迁移回滚拒绝与带库恢复。

---

## 5. 多平台与多实例预留

`release-manifest.json` 统一记录 `target_platform`、`version`、`git_sha`、`schema_version`、`config_version` 与 `artifacts` 哈希。后续扩展至 macOS 或多设备部署时，沿用同一清单格式与 `cargo aa ops healthcheck` 即可做跨实例版本一致性巡检，本次不引入多余分布式基础设施。

---

## 6. 日常只读排查速查（Rust 正式版）

### 6.1 工作台与 CLI 状态检查

```powershell
Invoke-RestMethod http://127.0.0.1:8770/api/overview
(Invoke-RestMethod http://127.0.0.1:8770/api/questions).items | Select-Object -First 10 id,group_name,status,kind,sent_segments
(Invoke-RestMethod 'http://127.0.0.1:8770/api/events?limit=30').items
(Invoke-RestMethod 'http://127.0.0.1:8770/api/log?lines=100').text
& "$env:LOCALAPPDATA\Programs\AnswerAutopilot\AnswerAutopilot.exe" version
& "$env:LOCALAPPDATA\Programs\AnswerAutopilot\AnswerAutopilot.exe" status
```

### 6.2 只读查询数据库与业务指标

自 1.1.59 起，生产 L4 同时检查工作进程和收题可用性。运行 `cargo aa verify --tier L4 --db "$env:LOCALAPPDATA\AnswerAutopilot\autopilot.db" --source-kind live_production`。本机只读查询 `/api/overview?check_intake=1` 额外返回企微主窗口是否存在和轮询间隔，不截图、不激活窗口。普通查询及手机请求不增加窗口枚举。

工作进程有心跳仍可能缺窗。缺窗或当前启用群存在读群错误，收题检查失败。暂停、手机接管、测试模式、没有启用群、旧版本没有窗口证据或本次启动后尚未完成各群读取时，收题证据不足。每个群须有最近一次成功读取，时刻在服务启动后且不晚于当前时间。观测范围取最长错误退避 300 秒与实际轮询间隔的较大值。此检查仅报告近期读取证据，不触发重试、切换开关或升级回滚。仍需通过自然来单验证真实收发。
```powershell
# 统一业务健康与四项核心指标（严格只读，使用 ?mode=ro）
cargo aa metrics --db "$env:LOCALAPPDATA\AnswerAutopilot\autopilot.db" --data-dir "$env:LOCALAPPDATA\AnswerAutopilot"

# 临时暂停发消息（保留全部工单状态）
Invoke-RestMethod -Method Post http://127.0.0.1:8770/api/pause -Body '{"paused":true}' -ContentType application/json
```

### 6.3 高频告警快速定位

| 告警 / 错误码 | 对应 Rust 模块 | 排查与处理 |
| --- | --- | --- |
| `DEEPSEEK_API_KEY_MISSING` / `HTTP_401` / `HTTP_402` | `rust/src/completion.rs`、`service/probes.rs` | 工作台设置页检查 Key 与余额，保存后自动重试 |
| `GROUP_NOT_FOUND` / `GROUP_CHANGED_*` | `rust/src/cursor/sidebar.rs`、`delivery.rs` | 核对企业微信窗口可见性与群名完全一致；有人切窗口时程序自动等待 |
| `COMPOSER_DRAFT_PRESERVED` / `MESSAGE_STILL_IN_COMPOSER` | `rust/src/cursor/delivery.rs` | 查 `delivery_pending:{id}` 与原群回读记录，避免覆盖人工草稿。程序自己留下的草稿会自动清掉并回读后重发；仍报这一条的是认不出的草稿，请删掉，不要按回车发出 |
| `搜题结果不可信` / `搜题服务不可用` | `rust/src/worker/search_native/`、`service/keeper.rs` | 查 `zyb-search-check.json`、`search-service.log` 及进程是否误带代理变量；提示“上游要求登录”时是上游不再给匿名搜题结果，程序停一小时再试，不绕过，答疑按原图照常进行 |
| `工作进程意外退出` / 心跳超时 | `rust/src/service/supervisor.rs` | 查 `autopilot.log` 退出前日志与 `events` 表 |
| 主服务异常退出或自动接管 | `rust/src/service/standby.rs` | 查 `autopilot.log` 的 standby 记录、旧 PID、exit 和新工作台 PID，再核对心跳及发送账本 |
| 工作台访问中断 | `rust/src/service/listener.rs` | 查 local listener failed/restored，区分工作台重绑和答疑进程退出 |
| `已读位置` / `可能漏收` | `rust/src/cursor/reader.rs`、`read_anchor.rs` | 对照群内原消息与工作台工单，必要时在群管理页执行“校准已读位置” |

### 1.1.40 起的无人值守恢复

通过 `/api/overview` 的 `service.pid` 确认当前主服务。接管后的主服务保留启动时的 `--standby` 命令行，按 PID 和父子关系区分。正常运行有一个主服务、一个受管工作进程和一个阻塞等候的备用进程。备用退出只补备用。工作进程孤立时自行退出，恢复后按原发送账本及回读规则续办，暂停状态和群设置保持原值。

需要停机时使用工作台停止服务或标准运维命令。仅结束主服务进程会触发接管。确认升级及回滚通过数据目录的 `service-update.lock` 互斥，持有文件锁期间备用不接管。该文件可以保留在磁盘上，是否持锁以操作系统为准。正常更新失败仍由 ops 自动回滚。常规回退保留最新数据库。

启动器退出后若三进程一起消失，检查 Windows 作业对象的关闭策略和允许范围。自 1.1.56 起，桌面打开和 ops 启动的主服务不持有启动器的输出管道。仅在启动器所属作业设置 `KILL_ON_JOB_CLOSE` 和 `BREAKAWAY_OK` 且未设置 `SILENT_BREAKAWAY_OK` 时，申请让主服务独立运行。外层作业仍可限制子进程生命周期。仅获知进程属于某个作业，无法据此判定其关闭策略或历史停机原因。

如果整组应用进程一起被终止，当前会话内没有剩余进程可以接管。重新打开已安装程序，核对主服务、工作进程新心跳和发送账本。未添加计划任务，未更改登录启动设置。历史故障的原因仍需凭原始退出证据确认。
