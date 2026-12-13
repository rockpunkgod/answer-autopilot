# 量化业务评估体系与指标口径

> 本文档是 Answer Autopilot **工程质量与业务效果量化评估**的唯一口径定义，由 [`cargo aa metrics`](../tools/maintain/src/metrics.rs) 确定性计算并输出机器可读 JSON + 人类可读 Markdown 报告。
>
> **统计边界声明**：本体系用于衡量系统工程质量与优化前后对照，**与现有月度业务绩效统计保持完全独立**，不改动也不替代现有绩效统计规则与调用方式。

---

## 一、四项核心指标

### 1. 真实答疑正确率（`true_accuracy`）

$$\text{真实答疑正确率} = \frac{\text{经独立验收确认正确的工单数}}{\text{已独立验收工单数}}$$

- **证据要求**：仅接受来自独立标答库或可靠人工抽检文件（`--reviews <jsonl/csv>`）的验收结果。
- **硬约束**：**严禁将模型自检通过率（`check_note` 为空、三票判决通过率等）直接当作真实答疑正确率**。当缺少独立验收样本时，主指标必须明确输出 `null`（状态 `unknown`），模型自检信号仅作为独立辅助项列出。
- **细分项**：抽检覆盖率（`reviewed / completed_valid`）、各题型正确率、原题匹配正确率、题目识别正确率、最终答案正确率、解析正确率、错误原因分布。

### 2. 无人干预完成率（`autonomous_completion_rate`）

$$\text{无人干预完成率} = \frac{\text{在规定时限内无需人工干预完成的有效工单数}}{\text{全部应处理有效工单数}}$$

- **分母（全部应处理有效工单）**：排除 `status='IGNORED'`（纯致谢/转述/无关消息）以及未结案在途工单（或按观察窗口明确区分在途数）；**严禁通过排除 `FAILED`、`SKIPPED`、`HUMAN` 或超时工单虚增完成率**。
- **分子**：在规定时限（`answer_deadline_minutes`，默认 60 分钟，或 `deadline_from:{id}` 重算基准）内无需人工介入完成的工单（含 `normal_autonomous`、`retried_autonomous`、`degraded_autonomous`）。
- **七类明确归因**：
  1. `normal_autonomous`：自主正常完成（`SENT`，时限内，无重试、无降级、无人工改稿/干预）。
  2. `retried_autonomous`：自动重试后完成（`SENT`，时限内，`attempts > 0` 或存在重试事件）。
  3. `degraded_autonomous`：自动降级后完成（`SENT`，时限内，出现搜题降级、看图回退、本地模型回退等降级事件）。
  4. `human_takeover`：人工接管完成（`status='HUMAN'`，或存在人工保存改稿/人工介入事件）。
  5. `completed_late`：超时完成（`SENT` 但超过答完时限或存在 `late:{id}` / `答完超时` 事件）。
  6. `abandoned_or_rejected`：放弃、失败或拒答（`FAILED`、`SKIPPED`，同时单列 `请先批改`/`确认批改` 类业务拒答引导计数）。
  7. `missed`：漏单（基于 `可能漏收` 告警与外部核查记录统计；若无外部人工漏单审计，必须标注 `unobserved_gap`）。
- **值守窗口口径**：严格沿用 `config.json` 中的 `duty_hours`、`weekend_duty_start`、`duty_timezone`、`ack_deadline_minutes`、`answer_deadline_minutes`。

### 3. 单工单平均直接成本（`avg_cost_per_ticket`）

$$\text{单工单平均直接成本} = \frac{\text{统计周期内全部云端模型及第三方服务实际直接费用}}{\text{成功完成工单数}}$$

- **数据来源**：数据目录 `usage-YYYY-MM.jsonl`（由 `rust/src/usage.rs` 写入）+ 价格配置（`--pricing`）。
- **费用透明度约束**：
  - 明确区分 `actual_billed`（实际账单/精确单价计算）、`estimated`（按参考单价估算）、`unknown_price`（无单价或缺少 `usage-*.jsonl`）；
  - **本地推理（Ollama / RapidOCR）仅记录调用次数与资源占用，严禁混入云端实际账单金额**。
- **细分项**：总调用次数、Token 消耗（`prompt`/`hit`/`miss`/`output`/`reasoning`）、Prompt Cache 命中率、按供应商与模型拆分、第三方服务（U2、作业帮及停用前的有道）调用次数与费用、重试成本占比、失败工单浪费消耗。

### 4. 连续无故障运行时间（`continuous_fault_free_duty_hours`）

- **计算口径**：仅统计**有效值守时段**内（按 `duty_hours` / `weekend_duty_start` / `duty_timezone` 计算）连续未发生**影响业务故障**的时长，不把非值守空闲时间计为无故障时长。
- **区分进程存活与业务正常**：进程存活但持续报 `window_error`/`model_key`/`service_down`/`failed`/`worker` 等业务阻断故障仍计为故障。
- **配套指标**：
  - 影响业务的故障次数（按 `mail_rules.json` 严重类别统计）
  - 自动恢复成功率与平均恢复时间（MTTR，秒）
  - 人工介入次数
  - 当前工单积压量（Open Backlog）
  - 接收（回“收到”）SLA 与解答 SLA 达成率
  - 端到端处理耗时（`created_at` → `sent_at`）的 P50 / P95（秒）

---

## 二、同口径前后对照要求

任何重要优化必须满足：**同时间窗或固定样本集 + 同配置口径 + 同工具脚本**：

```powershell
# 采集优化前基线
cargo aa metrics --db <只读快照.db> --data-dir <数据目录> --out-json before.json

# 优化后同口径对比
cargo aa metrics --db <优化后快照.db> --data-dir <数据目录> --baseline before.json --out-json after.json --out-md diff.md
```

历史数据缺失的维度（例如尚未建立人工抽检文件或快照未附带 `usage-*.jsonl`）必须输出 `null` / `unknown`，从当前版本起持续积累真实基线，禁止推算伪造。
