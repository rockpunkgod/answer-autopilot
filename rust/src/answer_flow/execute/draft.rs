use super::*;
use crate::{
    planning::quoted::review_kind,
    service::{probes, question_review},
};

pub(super) struct Draft {
    pub body: String,
    pub summary: String,
    pub unclear: Option<UnclearPart>,
    pub check: Value,
}

fn split(answer: &str) -> (String, String) {
    let clean = segments::split_unclear(answer).0;
    let (b, s) = segments::split_summary(&clean);
    (b.into(), s.into())
}

fn cloze_source(ctx: &Review, q: &Value, t: &Value, body: &mut String) -> Result<()> {
    let (text, detail) = cloze::disclose(q, t, body);
    *body = text;
    if !detail.is_empty() { ctx.event("INFO", &detail)?; }
    Ok(())
}

/// Original exercise pages may be attached to a DeepSeek request.
fn originals(ctx: &Review) -> Result<bool> {
    let probe = ledger::kv(ctx.db, "writing_vision_status")
        .map_err(|e| e.to_string())?
        .unwrap_or_default();
    Ok(choice_visual::original_pages_available(
        truthy(&ctx.cfg.values["writing_vision"]),
        ctx.cfg.values["deepseek_base_url"]
            .as_str()
            .unwrap_or_default(),
        probes::vision_model(ctx.cfg),
        &probe,
    ))
}

/// Whether a page of this task has no record from the grading pass.
fn ungraded(q: &Value, t: &Value) -> bool {
    let graded: BTreeSet<i64> = list(&q["grading"]["images"])
        .iter()
        // A single page reading lists what is wrong; it does not vouch for the corrections.
        .filter(|r| r["status"] == "GRADED" && r["reader"] != "page")
        .filter_map(|r| {
            let page = list(&q["image_catalog"]).iter().rev().find(|p| p["id"] == r["message_id"]);
            page.map_or(&r["image"], |p| &p["image_number"]).as_i64()
        })
        .collect();
    list(&t["images"]).iter().filter_map(Value::as_i64).any(|n| !graded.contains(&n))
}

fn prepare<T: Transport>(
    ctx: &Review,
    teacher: &mut Teacher<T>,
    q: &Value,
    t: &mut Value,
    numbers: &BTreeSet<u32>,
) -> Result<(Value, bool)> {
    let kind = s(t, "type").to_owned();
    let mut facts = json!({});
    let numbered = numbers.iter().map(u32::to_string).collect::<BTreeSet<_>>();
    if kind == "七选五" {
        let (items, relations) = gap_review::prepare(q, t, &numbered);
        t["_gap_print"] = items.clone();
        if truthy(&items) {
            t["_semantic_items"] = items;
        }
        facts = relations;
    }
    let facts_count = facts.as_object().map_or(0, |m| m.len());
    let entire = facts_count != 0
        && (numbered.iter().all(|n| facts.get(n).is_some()) && facts_count == numbered.len()
            || matches!(s(t, "targets"), "全部" | "全篇" | "整篇") && facts_count == 5);
    if truthy(&ctx.cfg.values["semantic_review_enabled"])
        && matches!(review_kind(t), "阅读理解" | "完形填空" | "七选五")
    {
        let wanted = if numbered.is_empty() {
            (1..100).map(|n| n.to_string()).collect()
        } else {
            numbered.clone()
        };
        if !entire {
            match evidence::material_items(q, t, &wanted) {
                Ok(items) => t["_semantic_items"] = items,
                Err(e) => ctx.event(
                    "WARN",
                    &format!("读取原卷题面时遇到问题，继续使用照片文字：{e}"),
                )?,
            }
        }
        t["_semantic_tried"] = json!(wanted);
    }
    let direct = originals(ctx)?;
    let mut pages = choice_visual::Pages::new();
    t["_choice_visual"] = choice_visual::notes(
        teacher.ocr,
        q,
        t,
        numbers,
        &model::figure_config(ctx.cfg),
        teacher.figure_reader,
        |why| teacher.log.write("WARNING", "autopilot", why),
        (direct && kind == "阅读理解").then_some(&mut pages),
    )
    .into();
    let missing = numbers
        .iter()
        .filter(|n| t["_semantic_items"].get(n.to_string()).is_none())
        .copied()
        .collect::<BTreeSet<_>>();
    if direct
        && ((kind == "阅读理解" && !missing.is_empty())
            || (kind == "七选五"
                && !entire
                && (!missing.is_empty()
                    || numbered.is_empty()
                        && t["_semantic_items"].as_object().map_or(0, |m| m.len()) != 5)))
    {
        if kind == "阅读理解" {
            t["_reading_figures"] = model::pages_value(&pages);
        }
        let selected = set(&t["images"]);
        pages = list(&q["image_catalog"])
            .iter()
            .filter_map(|p| {
                let n = p["image_number"]
                    .as_i64()
                    .filter(|i| selected.contains(i) && truthy(&p["image_path"]))?;
                let mut wanted = missing.clone();
                if let Some((_, figures)) = pages.iter().find(|(i, _)| *i == n) {
                    wanted.extend(figures);
                }
                Some((n, wanted.into_iter().collect()))
            })
            .collect();
    }
    // The transcript of a filled-in sheet mixes the student's handwriting into
    // the printed sentence, or misreads the word in brackets. Whoever fills the
    // blank has to see the paper (AA-193).
    if direct && matches!(kind.as_str(), "语法填空" | "完形填空") {
        let selected = set(&t["images"]);
        pages = list(&q["image_catalog"])
            .iter()
            .filter(|p| truthy(&p["image_path"]))
            .filter_map(|p| p["image_number"].as_i64().filter(|i| selected.contains(i)))
            .map(|n| (n, numbers.iter().copied().collect()))
            .collect();
    }
    if !pages.is_empty() {
        t["_choice_pages"] = model::pages_value(&pages);
    }
    Ok((facts, entire))
}

pub(super) fn one<T: Transport>(
    ctx: &Review,
    teacher: &mut Teacher<T>,
    local: &impl LocalModel,
    q: &Value,
    t: &mut Value,
) -> Result<Draft> {
    let kind = s(t, "type").to_owned();
    let targets = s(t, "targets").split(['（', '(']).next().unwrap_or("");
    let numbers = question_numbers(targets).map_err(|e| e.to_string())?;
    let (facts, entire) = prepare(ctx, teacher, q, t, &numbers)?;
    teacher.concluded.clear();
    teacher.drafting = crate::answer_flow::first_draft(ctx.db, ctx.row["id"].as_i64().unwrap_or(0))?;
    let raw = teacher.answer(q, t, ctx.index, ctx.total);
    teacher.drafting = false;
    let raw = raw?;
    if raw.trim().is_empty() {
        return Err("EMPTY_COMPLETION".into());
    }
    let restored = grammar_review::restore_wrong_batch(q, t, &raw);
    let checked_batch = restored.is_some();
    let raw = restored.unwrap_or(raw);
    let (answer, unknown) = segments::split_unclear(&raw);
    let (answer, unclear) = if unknown.is_empty() {
        (answer, None)
    } else {
        reread::unclear(ctx, teacher, q, t, answer, unknown.clone())?
    };
    let (mut body, mut summary) = split(&answer);
    let mut details = Vec::new();
    let mut remarks = Vec::new();
    let mut supported = json!({});
    let mut reviewed = false;
    let mut deferred_mark = None;
    if is_writing(&kind) {
        if kind == "应用文"
            && let Some(again) = reread::genre(ctx, teacher, q, t, &body)?
        {
            if again.trim().is_empty() {
                return Err("作文文体修正尚未生成".into());
            }
            (body, summary) = split(&again);
        }
    } else {
        summary = followup::summary(q, t, &body, &summary);
        (body, summary) = repairs::repair_printed_draft(q, t, &body, &summary);
        let events = repairs::reading_events(q, t);
        if truthy(&events) {
            (body, summary, _) =
                repairs::repair_reading_events(&body, &summary, &events, numbers.len() == 1);
        }
        if !entire && !checked_batch {
            let target_summary = semantic::review_summary(t, &summary)?;
            if let Some(again) = options::check(ctx, teacher, q, t, &target_summary, &body)?
                .filter(|s| !s.trim().is_empty())
            {
                (body, summary) = split(&again);
            }
            let target_summary = semantic::review_summary(t, &summary)?;
            let mut disputes = json!({});
            let mut report = None;
            let blanks = kind == "语法填空";
            if truthy(&ctx.cfg.values["semantic_review_enabled"])
                && (blanks && truthy(&t["_choice_pages"])
                    || matches!(review_kind(t), "阅读理解" | "完形填空" | "七选五"))
            {
                // The local text review has no rules for blanks; they go straight to the photo.
                let local = if blanks {
                    Ok(semantic::Report::unread(&keys::summary_answers(&target_summary, true)))
                } else {
                    semantic::check(local, ctx.cfg, q, t, &target_summary)
                };
                match local {
                    Ok(mut result) => {
                        if !result.unchecked.is_empty() && crate::planning::is_objective(&kind) && originals(ctx)? {
                            let chosen = keys::summary_answers(&target_summary, blanks);
                            let read = semantic::picture::review(&kind, &chosen, &mut result, |ns| {
                                teacher.blind(q, t, ns)
                            });
                            if let Err(e) = read {
                                ctx.event("INFO", &format!("看原图独立复核未完成：{e}"))?;
                            }
                            let again = semantic::picture::recheck(&target_summary, &mut result, &kind);
                            if !again.is_empty() {
                                // Two readings out of three settle what the page shows.
                                for _ in 0..2 {
                                    let open = semantic::picture::unsettled(&result, &again, blanks);
                                    if open.is_empty() {
                                        break;
                                    }
                                    match teacher.blind(q, t, &open) {
                                        Ok(next) => semantic::picture::confirm(&mut result, &next, &chosen, blanks),
                                        Err(e) => ctx.event("INFO", &format!("看原图再次复核未完成：{e}"))?,
                                    }
                                }
                            }
                        }
                        for (n, v) in result
                            .disputes
                            .as_object()
                            .into_iter()
                            .flatten()
                            .filter(|(_, v)| truthy(&v["confirmed"]) && !truthy(&v["refuted"]))
                            // The judge reads text only and cannot settle what a blank looks like.
                            .filter(|(_, v)| {
                                !truthy(&v["picture"]) || truthy(&v["twice"]) || !matches!(kind.as_str(), "语法填空" | "七选五" | "完形填空")
                            })
                        {
                            disputes[n] = v.clone();
                        }
                        if kind == "阅读理解" {
                            let mut independent = json!({});
                            for (n, v) in result
                                .checked
                                .as_object()
                                .into_iter()
                                .flatten()
                                .chain(disputes.as_object().into_iter().flatten())
                                .filter(|(_, v)| !truthy(&v["picture"]))
                            {
                                independent[n] = v["letter"].clone();
                            }
                            t["_independent_reading"] = independent;
                        }
                        report = Some(result);
                    }
                    Err(e) => details.push(format!("原文语义未核对：{e}")),
                }
            }
            for key in ["_red_seen", "_pen_seen"] {
                t.as_object_mut().unwrap().shift_remove(key);
            }
            if matches!(kind.as_str(), "阅读理解" | "七选五" | "完形填空") && originals(ctx)? {
                let chosen = keys::summary_answers(&target_summary, false);
                let red = verdict::corrections(q, t, false);
                let mut doubted: BTreeSet<u32> = number_keys(&red)
                    .iter()
                    .filter(|n| chosen.get(n.as_str()).is_some_and(|a| *a != red[n.as_str()]))
                    .filter_map(|n| n.parse().ok())
                    .collect();
                // A page the grading pass never saw may carry corrections nobody has read.
                let blind = ungraded(q, t);
                let unread: BTreeSet<u32> = if blind {
                    number_keys(&chosen).iter().filter_map(|n| n.parse().ok()).filter(|n| !doubted.contains(n)).collect()
                } else {
                    BTreeSet::new()
                };
                let conflicts = doubted.clone();
                // Before a second opinion goes to the judge, see whether the paper has
                // already answered: the judge once voted 3 to 0 for the very letter the
                // student had crossed out (ticket 592).
                doubted.extend(number_keys(&disputes).iter().filter_map(|n| n.parse::<u32>().ok()));
                let disputed: BTreeSet<u32> = doubted.iter().copied().filter(|n| blind && !conflicts.contains(n)).collect();
                let unread: BTreeSet<u32> = unread.into_iter().filter(|n| !doubted.contains(n)).collect();
                doubted.extend(&unread);
                if !doubted.is_empty() {
                    ctx.activity("看两遍原图上题旁改写的字母")?;
                    use crate::brain::marks::{Look, agreed};
                    let seen = agreed(&doubted, &unread, &disputed, &chosen, |look| match look {
                        Look::Pages => teacher.marks(q, t, &doubted),
                        Look::Lines(n) => teacher.pens(q, t, n),
                    });
                    match seen {
                        Ok((mut seen, mut pens)) => {
                            let alone = crate::brain::marks::to_solve(&mut pens, &disputes, &kind, &chosen);
                            let firm = crate::brain::marks::confirmed(&alone, |n| teacher.fresh(t, n));
                            for (n, letter) in firm.as_object().into_iter().flatten() {
                                ctx.event("INFO", &format!("第{n}题旁的字母是换了一支笔改成 {letter} 的，只看印刷题面独立做两遍也是 {letter}，按卷面订正处理"))?;
                                seen[n.as_str()] = letter.clone();
                                pens.as_object_mut().unwrap().shift_remove(n);
                            }
                            t["_red_seen"] = seen;
                            t["_pen_seen"] = pens;
                        }
                        Err(e) => {
                            // Not confirmed, the first reading stays an opinion.
                            let mut seen = json!({});
                            for n in &conflicts {
                                seen[n.to_string()] = "".into();
                            }
                            t["_red_seen"] = seen;
                            ctx.event("INFO", &format!("题旁订正未能复读：{e}"))?
                        }
                    }
                }
            }
            if let Some(again) =
                verdict::check(ctx, teacher, q, t, &body, &target_summary, &disputes)?
                    .filter(|s| !s.trim().is_empty())
            {
                (body, summary) = split(&again);
            }
            reviewed = true;
            if let Some(mut result) = report {
                for n in number_keys(&t["_picture_upheld"]) {
                    if result.disputes.get(&n).is_some() {
                        result.disputes[&n]["upheld"] = t["_picture_upheld"][&n].clone();
                    }
                }
                let (notes, warnings) =
                    semantic::assessment(&summary, &result, &t["_semantic_items"], kind == "语法填空");
                details.extend(warnings);
                remarks.extend(notes);
                supported = result.checked;
            }
        }
        if kind == "语法填空" && !checked_batch {
            let wanted = numbers.iter().map(u32::to_string).collect();
            let bounds = evidence::task_grammar_evidence(
                q,
                &q["image_catalog"],
                &t["images"],
                &wanted,
                t["material"].as_str().filter(|v|!v.is_empty()).unwrap_or(s(t,"focus")),
            );
            if truthy(&bounds) {
                (body, summary) =
                    grammar_review::check(ctx, teacher, q, t, &body, &summary, &bounds, &unknown)?;
            }
        }
        if kind == "完形填空" {
            if let Some((b, s, _)) =
                cloze::mixed_review(&body, &summary, &cloze::reviewed_items(q, t))
            {
                body = b;
                summary = s;
            }
            // The existing cloze source note only covers blank 46. When that
            // correction is under review, pick its one note from the final summary.
            if reviewed {
                deferred_mark = t["_paper_conflicts"]["46"]["mark"].as_str().map(str::to_owned);
            }
            if deferred_mark.is_none() { cloze_source(ctx, q, t, &mut body)?; }
        }
        body = if checked_batch {
            segments::humanize(&body, None)
        } else {
            segments::humanize(&body, Some(&mut |text| teacher.human_sentence(text).ok()))
        };
        if truthy(&facts) {
            (body, summary) =
                gap_review::checked_draft(ctx, teacher, q, t, &body, &summary, &facts)?;
        }
        (body, summary) = repairs::repair_printed_draft(q, t, &body, &summary);
        summary = followup::summary(q, t, &body, &summary);
        body = followup::finish_reading_choice(t, &body, &summary);
        let missing = evidence::missing_targets(s(t, "targets"), &summary);
        if !missing.is_empty() {
            details.push(format!("汇总缺少指定题号 {}", missing.join("、")));
        }
        // The photo text may miss an option that a second reading of the page
        // chose as well; that gap is noted without asking for a check.
        let last = keys::summary_answers(&summary, false);
        for issue in options::issues(q, t, &summary, &body)? {
            let confirmed = issue.3 == "absent"
                && supported[&issue.0]["letter"]
                    .as_str()
                    .is_some_and(|l| last[&issue.0] == l);
            if confirmed { &mut remarks } else { &mut details }.push(issue.reason());
        }
    }
    if truthy(&q["image_catalog"]) {
        let cleaned = segments::without_retake_requests(&body);
        if cleaned != body.trim() {
            body = cleaned;
            if body.is_empty() && unclear.is_none() {
                body = super::UNDECIDED.into();
            }
        }
    }
    if let Some(corrected) = grammar_review::repair_explanation(&kind, &body) {
        body = corrected;
        ctx.event("INFO", "已将语法讲解中的概括限定在适用条件内")?;
    }
    let mut note =
        question_review::check_concluded(&body, &summary, is_writing(&kind), &teacher.concluded);
    let keyed = verdict::key_note(q, t, &summary);
    let review = (!note.starts_with("讲解与汇总相符") && !note.starts_with("无题号答案"))
        || !details.is_empty()
        || keyed.contains("不一致")
        || keyed.contains("不在该版本");
    if !keyed.is_empty() {
        details.push(keyed);
    }
    for d in details.iter().chain(&remarks) {
        note.push('；');
        note.push_str(d);
    }
    let material = t["material"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("任务{}", ctx.index));
    if let Some(mark) = deferred_mark
        && keys::summary_answers(&summary, false)["46"].as_str()
            .is_none_or(|a| a == mark || !matches!(a.as_bytes(), [b'A'..=b'G']))
    {
        cloze_source(ctx, q, t, &mut body)?;
    }
    if reviewed {
        verdict::explain_paper_conflicts(ctx, &mut body, &summary, t)?;
    }
    Ok(Draft {
        body,
        summary,
        unclear,
        check: json!({"material":material,"note":note,"review":review}),
    })
}
