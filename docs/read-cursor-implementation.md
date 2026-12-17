# 已读位置实现与审查

> 2026-12-17（AA-185）起只保留原 `shadow` 模式下实际决定收题的读取路径。多证据定位器、`legacy`／`active` 模式和 `read_cursor_mode` 设置已删除，本文相关内容仅作历史参考。

历次变更、验证结果和待办见[已读位置修订记录](read-cursor-revisions.md)。

本文对应[原设计](read-cursor.md)。源码默认使用 `shadow`：同一批画面上比较两种定位结果，原读取器决定哪些消息入库。发送回执始终由发送器独立确认。此改动尚未安装，也没有改变任何群的开关。

## 对照原设计

| 原设计 | 实现位置 | 可审查的行为 |
|---|---|---|
| §2 E1、E7、§4.4 视口 | `cursor.Viewport`、`vision.parse_chat`、`reader.visit` | 对当前群采帧，按实时聊天区向下滚动，比较连续两帧的聊天区摘要；在 active 模式，像素不同时还可用位置稳定的消息序列确认。OCR 在过滤浮钮前取出“回到最新位置／N 条新消息”信号。稳定、没有浮钮、最后一个气泡底端距输入区 10–60 像素时确认到底。新模式最多尝试 3 轮，每轮最多 25 次向下滚动。缺少足够证据时保留原读位，交给该群已有退避。 |
| §3.7、§4.4 共用窗口 | `Viewport.page_up/restore`、`ReaderMixin._older_pages`、`fill_context`、`fetch_originals`、`DeliveryMixin._recover_delivery`、`RecordMixin.open_records` | 滚动前、滚动后和入库前核对群标题。legacy/shadow 允许同群画面变化，入库与保存读位均使用原先读到的那一帧；尾部新到消息由下一轮接续。active 另核对语义连续性，见下节。转发卡片先在同一事务提交条目、完成标记及释放判题等待，再尝试回到底部。恢复时群已变便不滚动。 |
| §3.2、§3.6、§4.1 断点与版本 | `cursor.Observation`、`CursorState.captured/from_legacy`、`reader._read_view/visit` | 同一个 `read_boundary:{群}` 保留旧签名、最后消息 ID 和旧格式尾部，附加 `cursor_state`。它包含最多 32 个观察、时间标签、解析器版本及可确定的末条发送记录 ID。数据库已先提交消息时优先用库内尾部。旧转发卡片继续经 `records.collapse_cards` 归一；旧图像解析版本先借现有映射迁移，再交新定位器。半截气泡不进入匹配。 |
| §3.3、§6.2 确认发送 | `delivery.send_due`、`cursor.SendLedger` | 只有正常提交后读到新增气泡，或重启后原回执恢复成功，才在同一 SQLite 事务写入 ACK／段号、原文台账并清除 pending。记录群、工单、种类、从 0 起的段序、确认时间和原文；每群保留 300 条，定位取最近 60 条。准备发送、结果未知、手动确认均不会制造客户端回执。 |
| §4.2 台账、序列 | `Locator.match_ledger/match_sequence` | 台账文字按归一化长度覆盖率至少 0.92、相似度至少 0.90 匹配。短 ACK 要求台账原文带学生前缀且归一化文字完全相同。已保存的末条气泡、台账条目及当前可见气泡要能对应；重复候选无独立定位力。序列独立评分，考虑邻接长度、长文字、发送者、时间与页深。 |
| §4.2 时间、否决 | `clock_time`、`annotate_clocks`、`Locator.match_clock/veto/locate` | 按采集时刻解析绝对分钟，包括跨午夜、相对日期和明确日期。排除日期倒退超过两天的候选和超过 15 屏的纯序列匹配。不同位置前两名分差不足 0.10 时放弃这次选点。时间粗边界须有上下时间标签夹住边界，且仍在重同步时限内；同分钟存在歧义时退回找其他证据。 |
| §4.3 读取、降级 | `reader._read_view/_first_read_boundary/ingest` | 新模式从最新画面开始，每往上翻一屏重新评分。高置信台账或序列确定后只接收其后的消息，时间粗边界单独记事件。过期或最多 15 屏仍无可靠点（包括全屏截断）时，回到本次的最新画面，复用已有首次读取与历史去重规则。确定前不推进游标。原算法沿用 15／30／配置上限的重试。 |
| §5、§6.1、§6.4 记录与回放 | `cursor.CaseRecorder`、`reader._read_view`、`tools/cursor_replay.py` | 记录定位失败、日期错配、降级及并跑分歧；跨群时只可保存最后一次已核对群的聊天区域。PNG 和 JSON 在本机数据目录的 `cursor-cases` 下。已完成案例默认保留 14 天；全部群共用 256 MiB 总预算，每群滚动一小时最多三次并跑分歧报告。目录已加入 Git 忽略。记录采集时刻、页序和重叠、旧决定、新证据及首次读取降级位置。失败案例没有预填正确答案。 |

## 模式、切换和回退

设置页的“已读位置”使用现有 `/api/settings`、`config.coerce/save` 和工作进程热加载。三个模式共用原群配置、队列、工单和发送事务。

- `legacy` 用原边界算法。主窗仍校验标题并恢复视口，保留发送台账和失败案例。
- `shadow` 是默认值。仍按旧算法入库；同一组实际看过的页面中，新旧决定首次不一致且仍有本小时配额时记工作台事件并留案例，不为影子定位另滚一次屏。稳定以外的两项到底信号仅作比较证据。
- `active` 使用三项到底证据和新定位结果。审核通过后可在设置页选择；需要回退时选 `shadow` 或 `legacy`。下一个任务热加载，同一读位继续使用。这些操作均不要求清库、重建游标或重发旧段。

相较原设计，台账锚点还有一个时间顺序要求：上次读取停止后才确认发送的段落，可能排在尚未读取的学生消息之后；不能拿它直接跨过这些消息。只有能对应上次已处理末条气泡的发送才参与台账定位。读游标从不凭台账给待回读的发件标记成功。

## 审查修订对应的运行行为

- **原 §4.3–4.4**　`Viewport.verify_view/page_up/to_latest` 保留滚轮后复读标题和等待加载。一次滚轮超时可由后续采帧或再次滚动恢复。在默认模式，同群的动图、缩略图加载、浮钮或尾部新消息改变像素时，仍可提交已读帧。
- **active 的连续性**　`Viewport.continuous/_overlap` 比较消息侧别、来源、顺序、指纹和相对位置。图片在原气泡内换帧或加载后变高时，用同一序列内稳定的独特消息作锚。尾部新增可以与原帧末尾重叠。主动上翻后要看到按正确方向重叠的消息；加载等待后仍是断页，或标题变了，就保留游标。只有同形图片或重复短句且无法确认连续性时仍可能暂缓。
- **原 §4.3 的重试**　`SchedulerMixin.run_window_task` 把视口中止计入独立的 `viewport_retries:{群}`，按 10–300 秒退避。定位用的 `groups.error_count` 保留原值，这次中止不会扩大历史回查页数或提前触发首次读取。正常初始化只记收题活动；过期重同步和日期倒退分别记录 `stale`、`false_match`。
- **原 §5 的保留策略**　`CaseRecorder.claim_shadow_report` 持久保存每群滚动一小时的报告次数；一次配额同时覆盖案例和工作台分歧事件。`record/prune` 在发布前核算截图及清单的总字节数，先清过期、必要时按最旧优先腾出空间。仅处理路径、清单及文件集合可识别的案例，跳过链接和 Windows 重解析点。未知文件占用额度且予以保留；无安全空间时放弃该案例，业务读取照常。
- **原 §4.4 及发送回执**　`vision._frame_ocr` 只在同一个抓屏对象、同一个矩形里复用原始 OCR 行。到底检查、带照片匹配的收题解析及发送回执可以各自解释这些行。新抓一帧就重新识别，即使像素相同。发送确认、待回读、段号和台账仍走原事务。

## 回放与验收

**复审后的三项调整。** `shadow` 在已核实同群、同窗口句柄、聊天区布局与像素完全相同时，复用上次的浮钮和底部间距；群身份验证失败或画面变化会使缓存失效。缓存只供到底判断，不能充当发送回执或新消息。每群连续第 3 次视口中止记一次工作台 WARN；第 4 次不会重复，成功读取后重新计数。

发送器在底部有动图时，可用连续两次经核群的抓屏确认消息顺序和位置稳定，并核对浮钮与底部间距。发送前保存最近完整气泡的有序基线。新格式允许同位置的图片换帧，但必须有独立文字锚，且只接受唯一边界之后新增的一个相符己方气泡。只有图片变化而没有回执时，结果仍待核对。原待发事务和已确认段号沿用同一数据库。

在本机保存案例后，从截图独立确定第一条未读消息；不要从原定位器复制预期结果。在 `case.json` 的 `expected` 填 `{"first_unread_index":7,"first_unread_fingerprint":"..."}`（`view` 下标从 0 起），或填写 `{"no_new":true}`、`{"refuse":true}`。旧的末条已读指纹标注只有唯一命中时才可计分。命令在仓库根目录执行：

```powershell
python -X utf8 -B tools/cursor_replay.py
python -X utf8 -B -m doctest docs/read-cursor-implementation.md
node --check helpdesk/autopilot/ui/app.js
git diff --check
```

第一条命令只在本机回放案例，可在末尾指定一个或多个案例目录。它按记录的采集时间和页序评分，将结果分为正确、正确拒绝、错误推进、漏读和拒绝；列出应定位／应拒绝的样本数。未标注、标注歧义、证据缺失及需要更多页的案例单列，不计入可评分分母。首次读取降级有独立的实际降级边界，不能按“没有高置信锚点”直接算作正确拒绝。

第二条命令检查下面的纯数据例子。两个相同的“收到”夹着一条未读消息时，台账不能任取后一个。未确认到底时，连一个完全匹配的气泡也不应产生未读后缀。

    >>> from datetime import datetime, timezone
    >>> from helpdesk.autopilot.cursor import CursorState, Locator, Observation
    >>> now = datetime(2026, 11, 19, tzinfo=timezone.utc)
    >>> ack = Observation('right', 'text', fingerprint='example收到', text='＠example 收到')
    >>> unread = Observation('left', 'text', fingerprint='question', text='question')
    >>> state = CursorState(observations=[ack], saved_at=now.isoformat())
    >>> ledger = [dict(id=1, kind='ack', text=ack.text, at=now.isoformat())]
    >>> Locator().locate([ack, unread], state, ledger, now=now).boundary
    0
    >>> Locator().locate([ack, unread, ack], state, ledger, now=now).boundary is None
    True
    >>> Locator().locate([ack], state, ledger, bottom_confirmed=False, now=now).new([ack])
    []

**本轮合成检查。** 使用非学生内容、临时 SQLite 和受控窗口输入，检查了三个模式、重复 ACK、长段 OCR 漂移、日期倒退、同分钟歧义、深翻弱证据、15 屏降级、误切群、浮钮及上下边距、部分提交后重启和数据库先于画面快照前进。另走原发送事务，确认提交待回读时不写台账，重启后补得回执才记 ACK，后续正文只确认一次。没有启动企业微信收发或模型请求。

**仍待现场验收（原 §6.5–6、§7）。** 本机检查时真实案例为 0，可评分分母为 0。尚需采集并独立标注 E1–E7、对照并跑分歧；在「测试」群验证长回答分段、刷屏、跨 3 小时间隔、转发卡片和切群。随后观察连续三个值守夜的旧消息误收、超过 15 屏回查，以及发送是否因定位停留超过 5 分钟。三个到底信号在不同布局、稀疏会话的覆盖也需现场确认；当前新模式缺少这些信号时会自动退避。源码通过本地检查不代表达到切换门槛。

### 审查修订的验证记录

同一气泡里动图换帧、后面追加图片时，原有长文字仍能证明两个视口重叠。下面的例子也由上面的 doctest 命令执行。

    >>> from dataclasses import replace
    >>> from helpdesk.autopilot.cursor import Viewport
    >>> from helpdesk.autopilot.reader import ReaderMixin
    >>> from helpdesk.autopilot.vision import Message
    >>> viewport = Viewport(ReaderMixin(), 'example')
    >>> text = Message('left', 'fixture', 'text', box=(20, 40, 160, 63), fingerprint='synthetic question')
    >>> gif = Message('left', 'fixture', 'image', box=(20, 80, 120, 160), fingerprint='01' * 128)
    >>> changed = replace(gif, fingerprint='10' * 128)
    >>> added = replace(gif, box=(20, 175, 120, 255), fingerprint='0011' * 64)
    >>> viewport._overlap([text, gif], [text, changed, added], allow_media_change=True)
    2
    >>> viewport._overlap([text, gif], [replace(text, fingerprint='unrelated'), changed], allow_media_change=True)
    0

本机合成输入经过三种模式的读取器、调度和独立 SQLite。首帧有一条文字和一张图片，提交前的校验帧出现另外两张编号图片；首轮入库两条，下一轮累计四条，再读仍为四条。三个模式的 `error_count` 均为 0。另验证了同位置动图换帧、图片加载、滚轮超时、active 断页和切群；一次错群中止后原有定位错误数 1 保持不变，视口重试数为 1。转发记录入库后模拟恢复时换群，子记录只有一条，未向错群发滚轮。

同帧底部判断与收题的聊天区 OCR 共一次；回执使用另一张像素相同的新帧，再识别一次。合成待回读记录在未确认时保持原段号，取得回执后仅前进一段。持久限额、容量腾挪、非案例文件保留、14 天清理及首次同步三种原因也已用临时目录核对。回放工具用显式指定的合成案例评分，真实回放分母不增加。

**现场验收状态。** 个人微信和企微进程可见，正式程序运行中，正式默认数据库里「测试」群已启用。往同一个群发样例可能被正式收题，单独使用临时数据库无法阻止正式程序稍后读取。因此本轮现场发送 0 条，未取得现场入库计数、错误计数变化或 `CHAT_MOVED_WHILE_READING` 的实测结论。

满足现场隔离后，在「测试」群保留一个位置不动、画面持续变化的动图；再连续发 2–3 张分别编号的合成图。记录首帧采集、其中一张图到达或缩略图加载、该轮提交三者的顺序。核对本轮和下一轮合计每张恰好入库一次、前后 `groups.error_count` 与有无视口中止。如果只能证明照片在两轮之间到达，只计接收数，读取期间到达的竞态仍待验证。

### 顶端裁切与重试显示

发送前先确认群和最新位置。只有顶端被裁且有足够长的精确末尾文字时，可用该群最后一笔确认发送作为边界；这段残文不能作新回执。无法绑定台账的旧残泡从完整序列中排除；仅有残泡时可保留已观察的文本末尾辅助寻找新增回执。底部被裁或无法判断方向时重新读。重试次数和时间来自工作台概览，找不到配置群单列为定位失败。钦苒实跑时检查超高消息后紧接下一段、底部动图下的送达、群组页的视口重试次数，以及连发图片仅收一次。
