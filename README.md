<div align="center">

# Answer Autopilot

**真正能 7×24 无人值守的企业微信 AI 英语答疑引擎**

*把企业微信窗口当成单核 CPU —— 仿 FreeRTOS 协作调度 × 零侵入后台视觉 × 红笔分色特写 × 多模型防幻觉核验 × 纯原生 Rust 后端*

[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/Backend-Rust%202024-orange.svg)](rust/)
[![Platform](https://img.shields.io/badge/Platform-Windows-0078D6.svg)](#快速开始)
[![WeCom](https://img.shields.io/badge/Automation-Zero--Intrusive%20Win32-2ea44f.svg)](#1-零侵入纯后台-win32-视觉驱动)

<p align="center">
  <b>简体中文</b> ·
  <a href="README.en.md">English</a> ·
  <a href="README.es.md">Español</a> ·
  <a href="README.fr.md">Français</a> ·
  <a href="README.ru.md">Русский</a> ·
  <a href="README.ar.md">العربية</a>
</p>

</div>

---

> **这不是一个调一次 API 的聊天机器人 Demo，而是一套在高频真实答疑群里千锤百炼打磨出来的纯原生 Rust 生产级无人值守系统。**
>
> 它不 Hook 协议、不抢鼠标焦点、不占剪贴板；它能读懂满页红黑笔迹的拍题照片、识别纯 Emoji/图形昵称的学生消息、展开转发聊天记录卡片、解析 Word/PDF 作文；它会在回答前做原题对齐、盲解复核与三票判决；它还自带**局域网手机远程接管**、**外部服务自愈守护**、**脱敏工单邮件告警**、**非值守错题归档**，以及一套完整的 **AI Native 分级验证、隐私门禁、性能基准与安全回滚工程体系**。
>
> 如果你对 **Windows 无侵入桌面自动化**、**复杂试卷的多模态视觉工程**、**LLM 生产级防幻觉与成本控制** 或 **原生 Rust（Edition 2024）工程化实践** 感兴趣，欢迎先点一颗 **⭐ Star** 收藏！

---

## 核心架构一览

```mermaid
flowchart LR
    subgraph W["① 零侵入后台窗口层 (Win32 PrintWindow + PostMessage)"]
        A[4s 后台扫帧<br/>红点未读角标中断] --> B[仿 FreeRTOS 调度内核<br/>多群读写 / 老化防饿死]
        B --> C[动态布局与已读游标<br/>引用 / 撤回 / 图形昵称 / 聊天记录 / Word·PDF]
    end

    subgraph V["② 视觉与证据链层 (Rust Vision + U2-Flash + 本地原卷库)"]
        C --> D[缓存高清原图匹配<br/>自动转正 & 双栏切分]
        D --> E[批改笔迹滞后分色<br/>Inpaint 去红 + 逐记号特写]
        E --> F[分级原题检索<br/>FTS5 原卷库 → 搜题 → 去手写]
    end

    subgraph M["③ 多模型规划与防幻觉层 (Ollama + DeepSeek)"]
        F --> G[本地 Ollama 九类意图<br/>JSON Schema 强约束]
        G --> H[DeepSeek 题型路由<br/>挂载 ANSWER Skill 逐任务作答]
        H --> I[多重核验闭环<br/>选项 / 文体 / 盲解复核 / 3票判决]
    end

    subgraph O["④ 拟人化交付、运维与工程闭环"]
        I --> J[多群轮转分段发送<br/>去机器味 + 补发中断重答]
        J --> K[零依赖 Web 工作台<br/>手机远程接管 / 邮件工单 / 安全更新回滚]
    end
```

---

## 为什么值得 Star？八大硬核亮点

### 1. 零侵入、纯后台 Win32 视觉驱动
- **完全不打扰日常办公**：基于 Win32 `PrintWindow` 后台截屏与 `PostMessage` 后台点击/输入/滚轮，**不抢前台焦点、不占用鼠标键盘、不碰系统剪贴板**，不注入进程也不 Hook 协议。
- **零固定坐标，全尺寸自适应**：每帧动态识别标题栏、侧栏、聊天区、背景色与输入框位置，自动适配多显示器不同 DPI 缩放和任意窗口尺寸。
- **只留防止真实伤害的铁律**：发送前强制核对当前群标题（绝不发错群）；发送中断后先查发送账本并在聊天记录里回读确认（绝不重复发，也不丢后半段）。

### 2. 仿 FreeRTOS 协作式窗口调度内核
企业微信窗口本质上是一颗**单核 CPU**（同一时刻只能操作一个会话），而模型推理可以在后台池高并发运行：
- **多任务优先级调度**：每群独立维护 `read`（周期任务）和 `send`（事件任务），外加全局 `context`（向上翻屏补语境任务）。
- **红点角标作“硬件中断”**：每 4 秒无点击后台扫帧，识别红色未读角标与免打扰群的 `[N条]` 预览数，立即以高优先级唤醒读取。
- **老化防饿死（Aging）与故障隔离**：等待超时自动提权穿插执行；单群读取失败或单题发送失败仅局部退避，绝不拖垮其他群。
- **极致精细的聊天流引擎**：自动滚底等待懒加载、日期错配保护、容忍长文 OCR 波动、**支持纯 Emoji/纯图形微信昵称采集与归题**、处理撤回消息与引用回复、**自动双击展开“转发的聊天记录”窗口**、**直接解析学生发来的 `.docx` / `.pdf` / `.txt` 作业文件**，缺题面时自动上翻历史补齐语境。

### 3. 像人眼一样看卷子：批改笔迹分色与逐记号特写
直接把学生拍的批改试卷扔给多模态模型，模型常把划掉重写的黑字当成红笔订正，或替学生“脑补做对”。Answer Autopilot 用扎实的传统 CV + 视觉模型组合彻底解决了这个问题：
- **滞后阈值笔迹分离 + Inpaint 还原**：自动识别红/绿/紫/蓝批改笔迹，排除纸背透字与边缘杂物（红笔/桌面/书皮）；修补出干净的**学生版**，再淡化底图、为每处批改画蓝框编号 `R1, R2...` 生成**红笔版**，切半并行识别，并保留可见但暂未归属的批改记号证据以防误漏。
- **逐记号特写 + 完形选项表按行定位**：对偏淡笔迹和疑似误读的空切局部特写复核；对倾斜的完形填空选项表按印刷题号与列坐标逐行精确定位。
- **真实标注实测提升**：

| 评测场景 | 朴素方案 | Answer Autopilot 方案 | 提升效果 |
|---|---|---|---|
| **批改试卷判对错**（37 空逐空人工标注） | 直接看原图：21/37 判对，错报 5 个 | 分色 + 编号 + 特写：**32/37 判对，错报 0–1 个** | 准确率 56% → **86%+** |
| **手写干扰下的语法填空作答**（72 空实测） | 仅照片 OCR：76%（仅去手写 OCR：64%） | 照片 OCR + 去手写 OCR + U2 空位上下文表 + 续页衔接 | 准确率 76% → **97%**（70/72） |
| **Prompt Cache 成本优化**（规划重跑） | 新消息置顶，仅系统提示命中 | 稳定材料目录置前，新提问置后；3 票判决首票预热 | 缓存命中率飙升至 **89%** |

- **“人眼能看清绝不甩锅学生”**：作答模型标出看不清的空时，程序先调视觉模型回原图特写复核；只有物理上人眼也看不清（被涂改/遮挡/拍糊/裁切）时，才生成礼貌具体的重拍请求。

### 4. 多模型协同流水线 + 课程 Skill 引擎
- **本地小模型守门（Ollama，如 `qwen3.5:9b`）**：用 JSON Schema 枚举锁死输出，1.5 秒完成九类意图分流（新题、追问、补充、异议、纯致谢、老师手打回执等）。纯致谢绝不误回“收到”；老师已人工回复自动退让。
- **DeepSeek 深度规划与教学**：支持阅读理解、七选五、完形填空、语法填空、读后续写、应用文、听力、方法问答等全题型路由，挂载外部课程方法库（如 [rockpunkgod/ANSWER](https://github.com/rockpunkgod/ANSWER)），同一学生保持 24 小时连续多轮对话。
- **整批追问 & 作文多篇自动补批**：面对“全部讲一遍”“其他空也看看”，按稳定图片目录跨页合并、同号异篇分开；发现学生漏提但附了手写作文的照片时，自动覆盖批改，绝不漏单。

### 5. 分级原题检索、本地原卷库与多重防幻觉核验
- **四级原题证据链**：本地 SQLite FTS5 原卷库（答案按可信度分级）→ 原图搜题（内置隐性降级探针，防止服务静默返回无关杂题）→ 本机分离笔迹、分栏复读印刷文字 → 三层文字叠加作答。
- **全链路核验闭环**：
  - **选项核对**：【汇总】里的字母与选项内容必须与原图一致，不符则回原图特写重答。
  - **文体核对**：自动提取应用文任务句文体（邮件/投稿/演讲稿/通知等），防止模型张冠李戴。
  - **原文独立盲解复核**：本地模型盲解阅读/七选五/完形，出现分歧时打乱选项标签复查，两次指向同一替代项才触发改判。
  - **3 票多数决最终判决**：当讲解结论与老师红笔订正或原题答案冲突时，调用高阶推理模型（如 `deepseek-v4-pro`）并行 3 票多数决（首票预热缓存），确保**不把对的改错，把错的改对**。

### 6. 极度拟人化的交付体验
- **自然节奏**：学生停发静默满设定时间后再回“收到”，等待设定延迟后按自然段逐条发送，作文范文单列保留内部换行；末尾【汇总】仅用于内部核对，不发进群。
- **去机器味（Humanize）**：自动把“图片4”转为“第4张图”，将暴露“识别/程序/去手写”等字眼的句子重写为自然老师口吻。
- **发送中途补发无缝重答**：若讲解提示缺材料、而学生在发送中途补发了照片/文字，程序会在两段之间自动暂停，保留已发记录，合并新材料重答，并自然衔接“收到你补发的了，接着讲”，绝不重复已讲内容。

### 7. 纯原生 Rust 后端 + 零依赖 Web 工作台 + 手机远程接管
- **纯原生 Rust（Edition 2024）正式后端**：`rust/` 包含 260+ 文件的原生 Rust 后端与 `answer-vision` 视觉引擎（集成 `rusqlite`、`windows-sys`、`tiny_http`、RapidOCR ONNX），已彻底移除旧 Python 后端，具备更低内存占用与更高运行稳定性。
- **零依赖 Web 工作台**：纯原生 HTML/CSS/JS，无任何前端构建依赖。实时可视化**三行九步处理链路图**、**调度内核任务表**、DeepSeek 与 U2 的 24 小时用量、账户余额和套餐积分（配套 Chrome/Edge 积分同步扩展），支持单题查看原图/规划/核验记录与一键重答/改稿/跳过。
- **手机局域网远程接管（PWA 体验）**：同一 Wi-Fi 下通过 6 位配对码安全配对（HttpOnly Cookie 哈希鉴权 + 敏感接口隔离），手机直接查看工作台与企业微信实时画面，一键“接管”暂停自动答疑并远程点击/打字/滚轮，离开、锁屏或超时自动交还控制权。

### 8. 生产级无人值守运维与 AI Native 工程化体系
- **双层自愈看护 & 脱敏工单邮件 & 非值守归档**：后台 Supervisor 看护工作进程（10 分钟无心跳自动重启），`keeper` 每 30 秒巡检并拉起 Ollama 与本机搜题服务；WARN/ERROR 自动脱敏并以修复工单邮件发出；值守结束后自动按题图去重合并痛点并推送私有 Git 知识库。
- **六大故障域回归 + L1–L4 分级验证 + 隐私门禁**：内置零隐私、零付费调用的 6 大故障域 Rust 集成回归套件（`rust/tests/regression_*.rs` + `tests/fault_samples/catalog.json`）；`cargo aa verify` 支持 L1–L4 分级验收、前端 Node 测试与敏感词/密钥门禁扫描，自动刷新 [`TEST_REPORT.md`](TEST_REPORT.md) 并接入 GitHub Actions CI。
- **基准对比、量化指标与安全回滚**：提供离线 P50/P95 性能基准对照（`cargo aa bench`）、严格只读四维业务指标引擎（`cargo aa metrics`）、静态变更影响分析（`cargo aa impact`）以及生产级预检/在线备份/安全更新/自动回滚工具（`cargo aa ops` + `VERSION` 统一版本身份）。

---

## 仓库结构

```text
AnswerAutopilot/
├── rust/                      # 纯原生 Rust (Edition 2024) 后端与视觉引擎（260+ .rs 文件）
│   ├── src/                   # 调度内核、收题游标、多模型流水线、工作台 API、看护与远程接管
│   ├── vision/                # 原生视觉与 RapidOCR 引擎（分色、完形选项表、页边手写定位）
│   ├── examples/              # 历史回放、性能基准（perf_bench）与边界契约验证入口
│   └── tests/                 # 六大故障域 Rust 集成回归测试套件
├── helpdesk/autopilot/        # 零依赖 Web 工作台前端（ui/）、答疑规范及原卷资料
├── tools/                     # 离线工程化工具链（verify / bench / metrics / impact / ops）
│   └── u2-quota-sync/         # Chrome / Edge 浏览器余额自动同步扩展
├── tests/                     # 故障样本目录（fault_samples/catalog.json）与工具链测试
├── docs/                      # 架构契约、运维回滚手册、量化指标口径与真实工单回放审计
├── AGENTS.md                  # 面向人类与 AI Agent 的唯一开发与维护规范（SSOT）
├── CHANGELOG.md               # 版本变更记录
├── TEST_REPORT.md             # 自动化分级验证报告
└── LICENSE                    # MIT License
```

---

## 快速开始

### 环境要求
- **操作系统**：Windows 10 / 11（已登录企业微信桌面端）
- **构建环境**：Rust Edition 2024 稳定工具链、x64 MSVC 和原生 OCR 依赖；前端验证使用 Node.js
- **模型凭证**：DeepSeek API Key（必填）；U2-Flash、本地 Ollama（推荐 `qwen3.5:9b`）、本机搜题服务均为可选增强项，全部可在网页工作台可视化开关与配置。

### 1. 编译与验证 Rust 正式版

在 x64 MSVC 环境中加载原生视觉依赖（ONNX Runtime、OCR 模型与 OpenCV 配置见 [原生视觉构建说明](rust/research/vision.md)）：

```powershell
git clone https://github.com/rockpunkgod/answer-agent.git
cd answer-agent/rust

$visionDependencyRoot = 'C:/path/to/native-dependencies'
. ./vision/use-windows-deps.ps1 -DependencyRoot $visionDependencyRoot

cargo build --locked --release --features native-ocr
cargo test --locked --release --features native-ocr --lib --bins --tests
```

也可直接运行分级自动化验证与性能基准（0 付费调用）：

```powershell
cargo aa verify --tier L1        # 快速验证（格式 / 编译 / clippy / 单测 / 前端 / 隐私门禁）
cargo aa verify --tier L2        # 六大故障域完整业务回归
cargo aa ops rehearsal           # 隔离环境打包、升级与回滚演练
```

### 2. 启动并在工作台完成配置（热加载，无需重启）

从已配置 OCR 模型和 DLL 的目录运行 `AnswerAutopilot.exe service`，然后打开工作台（默认 `http://127.0.0.1:8770/`）：
1. **设置页**：填入 DeepSeek Key（可一键测试连接），按需配置值守时段、静默合并时间、课程 Skill 目录、本地 Ollama、U2-Flash、本机去手写与清洗图补搜、邮件告警与手机局域网远程访问。
2. **群管理页**：添加需要值守的企业微信群名（支持 Emoji），建议先开启**测试模式**在专属测试群跑通全流程。
3. **总览与题目页**：通过实时链路图和调度任务表监控运行状态，随时查阅每道题的原图、识别文本、核验结果与分段发送进度。

---

## 可选增强组件与文档

<details>
<summary><b>1. 浏览器积分同步扩展（U2-Flash）</b></summary>

源码位于 [`tools/u2-quota-sync`](tools/u2-quota-sync)。在 Chrome 或 Edge 的扩展管理页开启“开发者模式”并加载该目录，保持云知声控制台登录即可每分钟将 U Plan 积分同步到工作台总览页。已加载旧版扩展时，请在扩展管理页重新加载并确认版本为 1.1.3 或更高。

</details>

<details>
<summary><b>2. 本机图片搜题服务（客观题原卷对齐）</b></summary>

支持接入独立的 [zyb-search-api](https://github.com/frs0n/zyb-search-api) 本机服务：

```powershell
python -m zyb_search_api --host 127.0.0.1 --port 8080
```

在工作台设置页开启后，仅对客观题按内容哈希去重检索，参考答案与解析不会泄漏给首轮作答模型，仅用于原题对齐与最终判决核验。

</details>

<details>
<summary><b>3. 架构契约、运维手册与维护指南</b></summary>

- 接手开发或二次定制（人类或 AI Coding Agent），请先阅读 [`AGENTS.md`](AGENTS.md)。
- 架构状态机见 [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md)，发布与回滚规范见 [`docs/OPERATIONS.md`](docs/OPERATIONS.md)，核心量化指标定义见 [`docs/METRICS_SPEC.md`](docs/METRICS_SPEC.md)。

</details>

---

## 致谢与关联项目

- 讲题方法与课程 Skill 体系源自 [rockpunkgod/ANSWER](https://github.com/rockpunkgod/ANSWER)
- 客观题搜题服务支持 [zyb-search-api](https://github.com/frs0n/zyb-search-api)

---

## 开源协议

本项目基于 [MIT License](LICENSE) 开源，Copyright (c) 2026 **rockpunkgod**。

---

<div align="center">

**觉得这套无人值守架构、视觉分色方案或纯原生 Rust 工程实践有启发？**

**点个 ⭐ Star 支持一下，也欢迎提 Issue 和 PR 一起打磨！**

</div>
