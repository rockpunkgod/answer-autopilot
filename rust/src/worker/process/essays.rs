use super::*;
static EARLIER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"刚才|刚刚|上次|上一|那几篇|那篇|刚发|前面|另一篇").unwrap());
static COUNT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(\d+|[一二两三四五六七八九十])篇").unwrap());
static LATIN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[A-Za-z]+").unwrap());
fn source(p: &Value) -> bool {
    p["image_path"]
        .as_str()
        .is_some_and(|path| !path.is_empty() && Path::new(path).is_file())
}
/// The photos an essay may be on, and whether the student's words are about their writing. In a
/// make-up the program began, the pages of the earlier ticket lie there to be looked at: an essay
/// among them has been corrected, and what the student wrote about it was answered.
fn in_question(q: &Value) -> (Vec<Value>, bool) {
    let late = q["context_plan"]["late_original"] == true;
    let pics = writing::current_photos(q)
        .into_iter()
        .filter(|p| !late || p["question_id"] == q["id"])
        .cloned()
        .collect();
    (pics, !late && writing::writing_intent(q))
}
fn linked_prompt_followup(q: &Value, ctx: &Value, tasks: &[Value], unit: &Value) -> bool {
    if q["intent"]["category"] != 2 || ctx["scope"] != "specific" {
        return false;
    }
    let mut writing = tasks.iter().filter(|t| is_writing(s(&t["type"])));
    let Some(task) = writing.next() else {
        return false;
    };
    if writing.next().is_some() || task["type"] != unit["kind"] || !truthy(&task["focus"]) {
        return false;
    }
    let prompt_ids = items(&unit["source_prompt"]);
    !prompt_ids.is_empty()
        && prompt_ids.iter().all(|link| {
            items(&q["image_catalog"]).iter().any(|p| {
                p["id"] == link[0]
                    && p["question_id"] != q["id"]
                    && items(&ctx["source_question_ids"]).contains(&p["question_id"])
                    && items(&q["history"]).iter().any(|h| {
                        h["id"] == p["question_id"]
                            && matches!(s(&h["status"]), "SENT" | "HUMAN")
                            && (!truthy(&h["partial"]) || truthy(&h["delivered"]))
                    })
            })
        })
}
pub(in crate::worker) fn unassigned_writing_pages<'a>(
    photos: &'a [Value],
    covered: &HashSet<i64>,
) -> Vec<&'a Value> {
    photos.iter().filter(|p| {
        p["image_number"].as_i64().is_none_or(|n| !covered.contains(&n))
            && marking::writing_page(p)
    }).collect()
}
pub(super) fn plan(
    store: &Store,
    st: &Settings,
    row: &Value,
    q: &mut Value,
    verdict: &mut Value,
    ocr: &mut PageOcr,
    stages: &mut impl Stages,
    local: &impl LocalModel,
    pending: Vec<Value>,
    supplement: &Value,
) -> WorkResult<Option<(Vec<Value>, Value)>> {
    let id = qid(row)?;
    let db = store.connection();
    let rechecking = q
        .get("writing_recheck_photos")
        .is_some_and(|v| !v.is_null());
    let added = rechecking && items(&q["parts"]).iter().any(|p| p["question_id"] == id);
    let makeup = truthy(supplement) && !added;
    let mut ts = items(&verdict["tasks"]).to_vec();
    let mut ctx = verdict["context_plan"].clone();
    if !ctx.is_object() {
        ctx = json!({})
    }
    let (pics, intent) = in_question(q);
    let asked = !makeup
        && (!pending.is_empty()
            || intent
            || is_writing(s(&verdict["type"]))
            || ts.iter().any(|t| is_writing(s(&t["type"]))));
    let covered = if makeup {
        HashSet::new()
    } else {
        ts.iter()
            .flat_map(|t| items(&t["images"]))
            .filter_map(Value::as_i64)
            .collect()
    };
    let stray = unassigned_writing_pages(&pics, &covered);
    let has_pending = !pending.is_empty();
    let study = !makeup && !has_pending && writing::material_study_request(q);
    let wants = (asked || !stray.is_empty()) && !study;
    let words = writing::words(q);
    let review_requested = writing::draft_review_requested(&words);
    let mut units = Vec::new();
    let mut missing = Vec::new();
    let mut unread = false;
    if truthy(&st.values["writing_vision"])
        && wants
        && (!pics.is_empty() || has_pending || truthy(&ctx["source_question_ids"]))
        && stages.writing_capable(store, st)?
    {
        let mut available = pics
            .iter()
            .filter(|p| source(p) && (asked || stray.contains(p)))
            .cloned()
            .collect::<Vec<_>>();
        if available.is_empty()
            && !has_pending
            && pics.is_empty()
            && truthy(&ctx["source_question_ids"])
        {
            let mut linked = items(&q["parts"])
                .iter()
                .filter_map(|p| p["quoted"]["question_id"].as_i64())
                .collect::<HashSet<_>>();
            if EARLIER.is_match(&words) {
                linked.extend(
                    items(&ctx["source_question_ids"])
                        .iter()
                        .filter_map(Value::as_i64),
                );
            }
            let own = rows(
                db,
                "SELECT id FROM questions WHERE group_name=? AND student=? AND id<?",
                params![s(&row["group_name"]), s(&row["student"]), id],
            )?
            .into_iter()
            .filter_map(|r| r["id"].as_i64())
            .collect::<HashSet<_>>();
            available = items(&q["image_catalog"])
                .iter()
                .filter(|p| {
                    p["question_id"]
                        .as_i64()
                        .is_some_and(|id| linked.contains(&id) && own.contains(&id))
                        && source(p)
                })
                .cloned()
                .collect();
        }
        if has_pending {
            units = pending;
            writing_followup::rebind(db, row, q, &mut units)?;
        } else if !available.is_empty() {
            match stages.inventory(ocr, &available, &words) {
                Ok(u) => units = u,
                Err(e) => {
                    unread = true;
                    let ids = available
                        .iter()
                        .map(|p| p["id"].clone())
                        .collect::<Vec<_>>();
                    if asked {
                        ctx["writing_inventory_fallback_ids"] = json!(ids)
                    } else if !makeup {
                        ctx["writing_unchecked"] = json!(ids)
                    }
                    let action = if asked {
                        "按这篇作文已配对的照片和文字批改"
                    } else {
                        "保留文字识别"
                    };
                    let rest = if truthy(&ctx["writing_unchecked"]) {
                        "；学生没提的这几张作文照片，答完后自动再清点一次"
                    } else {
                        ""
                    };
                    event(
                        db,
                        &iso(),
                        "WARN",
                        &format!("作文原图清点未完成，{action}（{e}）{rest}"),
                        row,
                    )?;
                }
            }
            if !asked {
                units.retain(|u| truthy(&u["draft"]));
                if !units.is_empty() {
                    let types = units
                        .iter()
                        .map(|u| format!("{}（{}）", s(&u["kind"]), s(&u["label"])))
                        .collect::<Vec<_>>()
                        .join("、");
                    let photos = stray
                        .iter()
                        .map(|p| p["image_number"].to_string())
                        .collect::<Vec<_>>()
                        .join("、");
                    event(
                        db,
                        &iso(),
                        "INFO",
                        &format!(
                            "{}：这次的照片里还有{types}，学生没提，没有别的任务看这几张图（图{photos}），一并批改",
                            s(&row["group_name"])
                        ),
                        row,
                    )?;
                }
            }
            let mids = available
                .iter()
                .filter_map(|p| Some((p["image_number"].as_i64()?, p["id"].as_i64()?)))
                .collect::<HashMap<_, _>>();
            for u in &mut units {
                for k in ["prompt", "draft"] {
                    let links = items(&u[k])
                        .iter()
                        .map(|link| {
                            Ok(json!([
                                *mids
                                    .get(&link[0].as_i64().ok_or("作文来源缺少图号")?)
                                    .ok_or("作文来源不在本次照片目录")?,
                                link[1]
                            ]))
                        })
                        .collect::<WorkResult<Vec<_>>>()?;
                    u[format!("source_{k}")] = links.into();
                }
            }
            let paired = essay_history::pair_across(db, row, q, &units, |p, d| {
                if truthy(&st.values["local_intent_enabled"]) {
                    local_intent::same_essay(local, p, d).ok()
                } else {
                    None
                }
            })?;
            if paired != units {
                units = paired;
                writing_followup::rebind(db, row, q, &mut units)?;
                for u in &units {
                    if let Some(prior) = u["paired_from"]["question"].as_i64() {
                        let why = if let Some(photo) = u["paired_from"]["photo"].as_i64() {
                            format!(
                                "{}（{}）的题面在 #{prior} 发过的照片里（消息 {photo}），配上一起批改，不请学生补发",
                                s(&u["kind"]),
                                s(&u["label"])
                            )
                        } else {
                            format!(
                                "这次发来的内容和 #{prior} 的{}（{}）是同一篇，合在一起重新批改",
                                s(&u["kind"]),
                                s(&u["label"])
                            )
                        };
                        event(
                            db,
                            &iso(),
                            "INFO",
                            &format!("{}：{why}", s(&row["group_name"])),
                            row,
                        )?;
                    }
                }
            }
        }
        missing = if asked {
            pics.iter().collect::<Vec<_>>()
        } else {
            stray.clone()
        }
        .into_iter()
        .filter(|p| !source(p) || crate::originals::only_tile(p))
        .map(|p| p["image_number"].to_string())
        .collect();
        if !missing.is_empty() && !has_pending {
            event(
                db,
                &iso(),
                "WARN",
                "作文原图未取全，先用现有材料继续批改，不要求学生重拍",
                row,
            )?;
        }
    }
    if truthy(&st.values["writing_vision"]) && !pics.is_empty() && !has_pending && !study {
        let repaired =
            writing_followup::complete_delivered(db, row, &pics, &units, None, |p, d| {
                if truthy(&st.values["local_intent_enabled"]) {
                    local_intent::same_essay(local, p, d).ok()
                } else {
                    None
                }
            })?;
        if repaired != units && stages.writing_capable(store, st)? {
            units = repaired;
            writing_followup::rebind(db, row, q, &mut units)?;
            event(
                db,
                &iso(),
                "INFO",
                "新找到的作文材料补齐了已发讲解中的缺口，接着实际送达内容和老师补充续答",
                row,
            )?;
        }
    }
    if !units.is_empty() {
        let catalog = items(&q["image_catalog"]);
        units = binding::continuation_versions(&units, catalog, &words);
        units = binding::attach_planning_notes(&units, catalog, &words);
    }
    if !units.is_empty()
        && (units.iter().any(|u| truthy(&u["draft"]))
            || LATIN.find_iter(&words).take(25).count() < 25)
    {
        if !makeup
            && !has_pending
            && !review_requested
            && !words.trim().is_empty()
            && units.len() == 1
            && !truthy(&units[0]["draft"])
            && linked_prompt_followup(q, &ctx, &ts, &units[0])
        {
            units[0]["linked_guidance"] = true.into();
        }
        let planned = binding::units_to_tasks(&mut units, &words, &id.into());
        let other = ts
            .iter()
            .filter(|t| !is_writing(s(&t["type"])))
            .cloned()
            .collect::<Vec<_>>();
        ts = essay_history::supplementary_tasks(q, &other, &units);
        if ts.len() != other.len() {
            event(
                db,
                &iso(),
                "INFO",
                "已发作文补齐原题，本次只续答学生所问的内容",
                row,
            )?;
        }
        ts.extend(planned);
        ctx["writing_units"] = json!(units);
        if let Some(first) = ts.first() {
            verdict["type"] = first["type"].clone()
        }
        verdict["context_missing"] = false.into();
        let count = units.iter().filter(|u| truthy(&u["draft"])).count();
        let requested = COUNT.captures(&words).and_then(|m| {
            m[1].parse::<usize>().ok().or_else(|| {
                "零一二三四五六七八九十"
                    .chars()
                    .position(|c| Some(c) == m[1].replace('两', "二").chars().next())
            })
        });
        let multiple = words.contains("这几篇") && count < 2;
        if !has_pending && (requested.is_some_and(|n| n != count) || multiple) {
            let detail = if missing.is_empty() {
                String::new()
            } else {
                format!("（图片 {} 没拿到原图，没有清点）", missing.join("、"))
            };
            event(
                db,
                &iso(),
                "WARN",
                &format!("提问篇数和原图清点不一致，本次找到 {count} 篇{detail}"),
                row,
            )?;
        }
        if asked
            && missing.is_empty()
            && !unread
            && (ts.is_empty()
                || review_requested && count == 0
                || requested.is_some_and(|n| n > count)
                || multiple)
        {
            let note = binding::missing_draft_request(&units, &words);
            if !note.is_empty() {
                ctx["writing_missing"] = note.into()
            }
        }
        event(
            db,
            &iso(),
            "INFO",
            &format!("清点作文：{} 张图，{count} 篇习作", pics.len()),
            row,
        )?;
    }
    if makeup {
        if !units.iter().any(|u| truthy(&u["draft"])) {
            if db.execute("UPDATE questions SET status='IGNORED',reason='补查作文：没有要批改的习作' WHERE id=? AND status='CLASSIFYING' AND updated_at IS ?",params![id,row["updated_at"].as_f64()])?!=0{
                event(db,&iso(),if unread||!pics.iter().all(source){"WARN"}else{"INFO"},&format!("{}：补查 #{supplement} 漏看的作文照片，没有清点出学生写的习作，不发",s(&row["group_name"])),row)?;
            }
            return Ok(None);
        }
        let covered = ts
            .iter()
            .filter(|t| is_writing(s(&t["type"])) && truthy(&t["unit"]))
            .cloned()
            .collect::<Vec<_>>();
        if !covered.is_empty() {
            ts = covered;
        }
        for (i, t) in ts.iter_mut().enumerate() {
            let head = if i == 0 {
                "（补答：这几张是学生上一条消息里一起发来的作文，上次只讲了别的、漏了。开头先说一句“刚才漏看了这篇，现在补上”，再正常批改。）"
            } else {
                "（补答的另一篇：开头直接说接着讲哪一篇，不要再说“漏看了”。）"
            };
            t["focus"] = format!("{head}{}", s(&t["focus"])).into();
        }
    }
    Ok(Some((ts, ctx)))
}

#[cfg(test)]
mod tests {
    use super::{in_question, linked_prompt_followup};
    use serde_json::{Value, json};

    /// An essay and a reading page in one ticket: when the reading page is found later, the
    /// essay, already corrected, is not corrected again.
    #[test]
    fn fs_ticket_126_a_make_up_does_not_take_up_the_essay_beside_it() {
        let photo = |id: i64, ticket: i64| json!({"id":id,"question_id":ticket,"kind":"image","role":"student","image_number":id});
        let mut q = json!({"id":9,"context_plan":{"photo_makeup_of":3},"image_catalog":[photo(1, 3), photo(2, 9)],
            "parts":[photo(1, 3), {"id":5,"question_id":3,"kind":"text","role":"student","text":"帮我改一下作文，还有29题"}, photo(2, 9)]});
        let (pics, intent) = in_question(&q);
        assert_eq!((pics.len(), intent), (2, true));
        q["context_plan"]["late_original"] = true.into();
        let (pics, intent) = in_question(&q);
        assert_eq!((pics.len(), &pics[0]["id"], intent), (1, &json!(2), false));
    }

    fn case() -> (Value, Value, Vec<Value>, Value) {
        let q = json!({"id":2,"intent":{"category":2},
            "image_catalog":[{"id":3,"question_id":1,"image_number":1,"kind":"image"}],
            "history":[{"id":1,"status":"SENT"}]});
        let ctx = json!({"scope":"specific","source_question_ids":[1]});
        let tasks =
            vec![json!({"type":"读后续写","images":[1],"focus":"人物先反悔一次是不是更自然"})];
        let unit = json!({"kind":"读后续写","label":"同篇续写","draft":[],
            "prompt":[[1,"整页"]],"source_prompt":[[3,"整页"]]});
        (q, ctx, tasks, unit)
    }

    #[test]
    fn fs_ticket_014_linked_followup_needs_a_delivered_prompt_from_the_planned_source() {
        let (q, ctx, tasks, unit) = case();
        assert!(linked_prompt_followup(&q, &ctx, &tasks, &unit));
        let mut human = q.clone();
        human["history"][0]["status"] = "HUMAN".into();
        assert!(linked_prompt_followup(&human, &ctx, &tasks, &unit));

        let mut undelivered = q.clone();
        undelivered["history"][0]["status"] = "READY".into();
        let mut current_photo = q.clone();
        current_photo["image_catalog"][0]["question_id"] = 2.into();
        let mut other_intent = q.clone();
        other_intent["intent"]["category"] = 6.into();
        for q in [undelivered, current_photo, other_intent] {
            assert!(!linked_prompt_followup(&q, &ctx, &tasks, &unit), "{q}");
        }

        let mut unplanned = ctx.clone();
        unplanned["source_question_ids"] = json!([9]);
        let mut broad = ctx.clone();
        broad["scope"] = "all".into();
        for ctx in [unplanned, broad] {
            assert!(!linked_prompt_followup(&q, &ctx, &tasks, &unit), "{ctx}");
        }

        let mut two = tasks.clone();
        two.push(json!({"type":"应用文","focus":"另一篇"}));
        let mut blank = tasks.clone();
        blank[0]["focus"] = "".into();
        let mut kind = tasks.clone();
        kind[0]["type"] = "应用文".into();
        for tasks in [two, blank, kind] {
            assert!(!linked_prompt_followup(&q, &ctx, &tasks, &unit));
        }

        let mut unlinked = unit.clone();
        unlinked["source_prompt"] = json!([]);
        assert!(!linked_prompt_followup(&q, &ctx, &tasks, &unlinked));
    }

    #[test]
    fn fs_ticket_025_linked_guidance_requires_delivery_at_the_time_of_the_followup() {
        let (mut q, ctx, tasks, unit) = case();
        // The historical ticket became SENT later; at the time of asking the new
        // question, no part had been confirmed as delivered yet.
        q["history"][0]["partial"] = true.into();
        q["history"][0]["delivered"] = false.into();
        assert!(!linked_prompt_followup(&q, &ctx, &tasks, &unit));
        q["history"][0]["delivered"] = true.into();
        assert!(linked_prompt_followup(&q, &ctx, &tasks, &unit));
        q["history"][0]["partial"] = false.into();
        q["history"][0]["delivered"] = false.into();
        assert!(linked_prompt_followup(&q, &ctx, &tasks, &unit));
    }
}
