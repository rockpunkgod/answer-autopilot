use super::{Result, Runtime, Settings, cfg, get, list, number, on, rows, strv, truthy};
use crate::{
    settings_view::{key, youdao},
    usage::{Usage, describe},
};
use rusqlite::Connection;
use serde_json::{Map, Value, json};

fn iff(active: bool, line: impl Into<String>) -> String {
    if active { line.into() } else { String::new() }
}
fn number_line(count: i64, label: &str) -> String {
    iff(count != 0, format!("{label} {count} 道"))
}
fn node(
    id: &str,
    title: impl Into<String>,
    sub: impl Into<String>,
    state: &str,
    count: Option<i64>,
    lines: Vec<String>,
    doing: Vec<Value>,
) -> Value {
    json!({"id":id,"title":title.into(),"sub":sub.into(),"state":if !doing.is_empty()&&!matches!(state,"bad"|"off"){"active"}else{state},
        "count":count,"lines":lines.into_iter().filter(|l|!l.is_empty()).collect::<Vec<_>>(),"now":doing})
}
#[expect(
    clippy::too_many_arguments,
    reason = "Inputs are the same frozen overview values already returned to the client"
)]
pub(super) fn view(
    db: &Connection,
    s: &Settings,
    rt: &Runtime,
    groups: &[Value],
    activities: &[Value],
    scheduler: &Value,
    held: &[i64],
    delivery: &[Value],
    writing: &Value,
    duty: bool,
    paused: bool,
    has_key: bool,
    today: &str,
) -> Result<Value> {
    let mut counts = Map::new();
    for r in rows(
        db,
        "SELECT status,COUNT(*) AS n FROM questions GROUP BY status",
        [],
    )? {
        counts.insert(strv(&r, "status").into(), r["n"].clone());
    }
    let n = |status: &str| counts.get(status).and_then(Value::as_i64).unwrap_or(0);
    let ack_due=db.query_row("SELECT COUNT(*) FROM questions WHERE ack_state='DUE' AND status NOT IN ('SENT','IGNORED','SKIPPED','HUMAN','FAILED')",[],|r|r.get::<_,i64>(0))?;
    let mut labels = Map::new();
    for r in rows(
        db,
        "SELECT intent_result FROM questions WHERE created_at LIKE ? AND intent_result IS NOT NULL",
        [format!("{today}%")],
    )? {
        if let Ok(v) = serde_json::from_str::<Value>(strv(&r, "intent_result"))
            && let Some(label) = v["label"].as_str().filter(|s| !s.is_empty())
        {
            let old = labels.get(label).and_then(Value::as_i64).unwrap_or(0);
            labels.insert(label.to_owned(), json!(old + 1));
        }
    }
    let mut sorted: Vec<_> = labels.iter().collect();
    sorted.sort_by_key(|(_, v)| -v.as_i64().unwrap_or_default());
    let labels = sorted
        .into_iter()
        .map(|(k, v)| format!("{k} {v}"))
        .collect::<Vec<_>>()
        .join("、");
    let enabled: Vec<_> = groups.iter().filter(|g| truthy(&g["active"])).collect();
    let broken = enabled
        .iter()
        .filter(|g| truthy(&g["last_error"]))
        .map(|g| strv(g, "name"))
        .collect::<Vec<_>>();
    let window = activities
        .iter()
        .find(|a| a["slot"] == "window")
        .unwrap_or(&Value::Null);
    let what = strv(window, "what");
    let window_now = |active: bool| -> Vec<Value> {
        if active {
            vec![json!({"what":what,"seconds":window["seconds"]})]
        } else {
            vec![]
        }
    };
    let reading = what.starts_with("读取")
        || ["查找", "往前翻", "往上翻屏", "转发的聊天记录"]
            .iter()
            .any(|p| what.contains(p));
    let task = list(&scheduler["tasks"])
        .iter()
        .find(|t| t["state"] == "RUNNING")
        .map(|t| t["name"].clone());
    let doing = |words: &[&str]| {
        activities
            .iter()
            .filter(|a| a["slot"] == "model" && words.iter().any(|w| strv(a, "what").contains(w)))
            .map(
                |a| json!({"what":a["what"],"question_id":a["question_id"],"seconds":a["seconds"]}),
            )
            .collect::<Vec<_>>()
    };
    let spent = Usage::new(&s.home).summary_at(24., rt.moment.timestamp_micros() as f64 / 1e6);
    let classify = ["classify", "batch_plan_review"];
    let local = &rt.health["local"];
    let local_down = truthy(local) && !truthy(&local["ok"]);
    let zyb = &rt.health["zyb"];
    let no_u2 = key(&s.home, "u2.key", "UNISOUND_API_KEY").is_empty();
    let zyb_on = on(s, "zyb_enabled");
    let youdao_on = on(s, "youdao_erase_enabled");
    let writing_down = truthy(writing) && writing["available"] == false;
    let archive = get(db, "archive:last_run")?;
    let archive_error = truthy(&archive["error"]);
    let group_line = if on(s, "test_mode") {
        format!("测试模式：全天只读「{}」", cfg(s, "test_group"))
    } else {
        format!("{}/{} 个群开启", enabled.len(), groups.len())
    };
    let nodes = vec![
        node(
            "read",
            "企业微信读取",
            "后台截图 + 本地 OCR；未读角标唤醒，定时兜底",
            if !broken.is_empty() {
                "bad"
            } else if enabled.is_empty() {
                "off"
            } else {
                "ok"
            },
            None,
            vec![
                group_line,
                iff(
                    !broken.is_empty(),
                    format!("读取出错：{}", broken.join("、")),
                ),
            ],
            window_now(reading),
        ),
        node(
            "collect",
            "归题",
            format!(
                "学生停发 {} 秒算发完；嗯嗯、好的这类回应不开新题",
                number(s, "settle_seconds") as i64
            ),
            "ok",
            Some(n("COLLECTING")),
            vec![number_line(n("COLLECTING"), "收集中")],
            vec![],
        ),
        node(
            "intent",
            format!("本地意图（{}）", cfg(s, "local_model")),
            "是不是提问；新题、追问、补充、异议……",
            if !on(s, "local_intent_enabled") {
                "off"
            } else if local_down {
                if on(s, "local_model_fallback") {
                    "warn"
                } else {
                    "bad"
                }
            } else {
                "ok"
            },
            Some(n("READY")),
            vec![
                iff(
                    on(s, "local_intent_enabled") && local_down,
                    if on(s, "local_model_fallback") {
                        "本地模型未连接，暂由 DeepSeek 代判"
                    } else {
                        "本地模型未连接，题目会停住"
                    },
                ),
                iff(!labels.is_empty(), format!("今日：{labels}")),
                number_line(n("READY"), "等待判断"),
            ],
            doing(&["本地模型判断"]),
        ),
        node(
            "u2",
            format!("U2-Flash 看图判对错（{}）", cfg(s, "u2_model")),
            "客观题照片上哪些题错了；学生点了题号就不看",
            if !on(s, "u2_enabled") {
                "off"
            } else if no_u2 {
                "bad"
            } else {
                "ok"
            },
            None,
            vec![
                iff(on(s, "u2_enabled") && no_u2, "没有配置 U2-Flash Key"),
                describe(&spent, "u2", None, &[], "调用"),
            ],
            doing(&["U2-Flash 看图判对错"]),
        ),
        node(
            "plan",
            format!("DeepSeek 判题型、拆任务（{}）", cfg(s, "classify_model")),
            "题型、讲哪几题；整卷题号按试卷编号核对",
            if !has_key { "bad" } else { "ok" },
            Some(n("NEEDS_CONTEXT")),
            vec![
                iff(!has_key, "没有配置 DeepSeek Key"),
                number_line(n("NEEDS_CONTEXT"), "往前翻找题面"),
                describe(&spent, "deepseek", Some(&classify), &[], ""),
            ],
            doing(&["判断题型"]),
        ),
        node(
            "search",
            "原题检索与印刷文字识别",
            "原题帮 DeepSeek 看清题面、作答后核对答案",
            if !zyb_on && !matches!(cfg(s, "print_reader"), "local" | "joint") {
                "off"
            } else if zyb_on && truthy(zyb) && !truthy(&zyb["ok"]) {
                "warn"
            } else {
                "ok"
            },
            None,
            vec![
                if zyb_on {
                    format!(
                        "作业帮：{}",
                        if truthy(zyb) {
                            strv(zyb, "message")
                        } else {
                            "检查中"
                        }
                    )
                } else {
                    "作业帮搜题已关闭".to_owned()
                },
                format!(
                    "有道去手写：{}",
                    if cfg(s, "print_reader") == "local" || !zyb_on {
                        "当前模式不使用"
                    } else if !youdao_on {
                        "已关闭"
                    } else if truthy(&youdao(&s.home)["youdao_configured"]) {
                        "已开启"
                    } else {
                        "缺 Key"
                    }
                ),
                format!(
                    "印刷文字：{}",
                    match cfg(s, "print_reader") {
                        "local" => "本机分色和 OCR",
                        "assisted" => "有道保留题面，本机补查原卷",
                        "joint" => "本机分色优先，必要时按设置使用有道",
                        _ => "有道去手写",
                    }
                ),
                format!(
                    "本地原卷库：{}",
                    match cfg(s, "paper_bank_mode") {
                        "off" => "已关闭",
                        "shadow" => "并跑记录",
                        "supplement" => "补充原卷",
                        v => v,
                    }
                ),
                describe(&spent, "youdao", None, &[], "去手写"),
            ],
            doing(&["作业帮"]),
        ),
        node(
            "answer",
            format!("DeepSeek 作答（{}）", cfg(s, "answer_model")),
            "按任务逐个讲；作文看原图，看不清的空让 U2 复核",
            if !has_key {
                "bad"
            } else if writing_down {
                "warn"
            } else {
                "ok"
            },
            Some(n("CLASSIFIED") + n("ANSWERING")),
            vec![
                number_line(n("ANSWERING"), "作答中"),
                number_line(n("CLASSIFIED"), "等待作答"),
                iff(
                    on(s, "semantic_review_enabled"),
                    if local_down {
                        "原文复核：本地模型未连接"
                    } else {
                        "阅读、七选五与完形开启原文复核"
                    },
                ),
                iff(writing_down, "作文模型未通过看图自检，作文按文字作答"),
                describe(&spent, "deepseek", None, &classify, ""),
            ],
            doing(&["DeepSeek 作答", "看图复核", "本地模型对照原文"]),
        ),
        node(
            "send",
            "发送",
            format!(
                "先回“收到”，{} 秒后逐段发；每段发后回读确认",
                number(s, "answer_delay_seconds") as i64
            ),
            if held.is_empty() { "ok" } else { "bad" },
            Some(ack_due + n("ANSWERED") + n("SENDING")),
            vec![
                number_line(ack_due, "待回“收到”"),
                number_line(n("ANSWERED"), "待发讲解"),
                number_line(n("SENDING"), "发送中"),
                iff(
                    !held.is_empty(),
                    format!(
                        "{} 道发送结果无法确认，等人工处理：#{}",
                        held.len(),
                        held.iter()
                            .map(i64::to_string)
                            .collect::<Vec<_>>()
                            .join("、#")
                    ),
                ),
                iff(
                    !delivery.is_empty(),
                    format!("队列 {} 条到期", delivery.len()),
                ),
            ],
            window_now(what.starts_with("发送")),
        ),
        node(
            "archive",
            "作答时段空闲归档",
            "已答的题写成 Markdown，痛点汇总",
            if !on(s, "archive_enabled") {
                "off"
            } else if archive_error {
                "bad"
            } else {
                "ok"
            },
            None,
            vec![iff(
                on(s, "archive_enabled") && truthy(&archive),
                format!(
                    "上次：{}{}",
                    strv(&archive, "at")
                        .chars()
                        .take(16)
                        .collect::<String>()
                        .replace('T', " "),
                    if archive_error { "，出错" } else { "" }
                ),
            )],
            activities
                .iter()
                .filter(|a| strv(a, "what").starts_with("整理归档"))
                .map(|a| json!({"what":a["what"],"seconds":a["seconds"]}))
                .collect(),
        ),
    ];
    Ok(
        json!({"nodes":nodes,"window":{"what":what,"seconds":window["seconds"].as_i64().unwrap_or(0),"task":task},"duty":duty,"paused":paused}),
    )
}
