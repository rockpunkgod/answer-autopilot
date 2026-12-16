//! A student's “this question” belongs to the preceding photos in that student's turn.
use super::*;
use crate::intake_text::{quoted_text, teacher_reminder};
use answer_vision::{detector::PageOcr, localized_print::Recheck};
use std::{collections::BTreeMap, path::Path};

#[derive(Clone, Copy, PartialEq)]
enum Ink {
    Either,
    Red,
    Black,
}

static POINTER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"^(?:老师)?(?:还有|再|请|麻烦|帮我|看下|看一下|讲讲|讲一下)*(?:这(?:一?[道个]|一)?题|这道小题)(?:也|怎么做|怎么选|怎么理解|怎么定位|怎么快速定位|怎么写|怎么讲|帮我看一下|不会|呢)?$"
).unwrap()
});
static CIRCLE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"^(?:老师)?(?:还有|请|麻烦|帮我|看下|看一下|讲讲|讲一下)*(?:我)?(?P<ink>红|黑)?(?:笔|色)?圈(?:出来|出|起来|住)?的(?:这(?:一?道|一)?)?题(?:目)?(?:怎么(?:快速)?(?:定位|做|选|理解|解)|怎么讲|为什么|呢)?$"
).unwrap()
});
fn pointer(words: &str) -> Option<Ink> {
    let compact: String = words
        .chars()
        .filter(|c| !c.is_whitespace() && !"，,。！？!?".contains(*c))
        .collect();
    if POINTER.is_match(&compact) || crate::choice_location::generic_pointer(words.trim()) {
        return Some(Ink::Either);
    }
    let m = CIRCLE.captures(&compact)?;
    Some(match m.name("ink").map(|c| c.as_str()) {
        Some("红") => Ink::Red,
        Some("黑") => Ink::Black,
        _ => Ink::Either,
    })
}
struct Group<'a> {
    id: i64,
    words: &'a str,
    pages: Vec<&'a Value>,
    ink: Option<Ink>,
    numbers: BTreeSet<u32>,
}
fn groups(q: &Value) -> Vec<Group<'_>> {
    photo_groups(q).into_iter().filter(|g| g.ink.is_some()
        || !g.numbers.is_empty() && g.words.contains(['题', '空'])).collect()
}
fn photo_groups(q: &Value) -> Vec<Group<'_>> {
    let catalog = items(&q["image_catalog"]);
    let mut pages = Vec::new();
    let mut complete = true;
    let mut out = Vec::new();
    for p in items(&q["parts"]) {
        if !(p["role"].is_null() || p["role"] == "student")
            || !p["question_id"].is_null() && p["question_id"] != q["id"]
        {
            pages.clear();
            complete = true;
            continue;
        }
        if crate::intake_text::sticker_image(p) {
            continue;
        }
        if p["kind"] == "image" {
            if let Some(page) = catalog.iter().find(|v| {
                !p["id"].is_null()
                    && v["id"] == p["id"]
                    && v["question_id"] == q["id"]
                    && v["image_number"].as_i64().is_some_and(|n| n > 0)
            }) {
                pages.push(page);
            } else {
                complete = false;
            }
            continue;
        }
        let words = s(p.get("student_text").unwrap_or(&p["text"]));
        if p["kind"] == "text" && teacher_reminder(words) {
            continue;
        }
        let batch = std::mem::take(&mut pages);
        if !std::mem::replace(&mut complete, true)
            || batch.is_empty()
            || p["kind"] != "text"
            || truthy(&p["quoted"])
            || !matches!(p["quote"].as_str(), None | Some("" | "{}"))
            || p["quote"].as_object().is_some_and(|o| !o.is_empty())
            || quoted_text(s(&p["text"])).unwrap_or(true)
        {
            continue;
        }
        let Some(id) = p["id"].as_i64() else { continue };
        let ink = pointer(words);
        let mut numbers = named(words).unwrap_or_default();
        if let Ok(skipped) = crate::intake_text::settled_numbers(words) {
            numbers.retain(|n| !skipped.contains(n));
        }
        if !words.trim().is_empty() {
            out.push(Group {
                id,
                words,
                pages: batch,
                ink,
                numbers,
            });
        }
    }
    out
}

pub(crate) mod requests;

pub(super) struct Point<'a> {
    group: Group<'a>,
    number: u32,
    page: i64,
    circled: bool,
}
impl Point<'_> {
    pub(super) fn note(&self) -> String {
        let basis = if self.circled {
            "圈住的印刷题号"
        } else {
            "近照中唯一完整的印刷题号"
        };
        format!(
            "学生原话“{}”紧接这组原图。图{}{basis}是第{}题。其余提问仍按各自原图处理。",
            self.group.words, self.page, self.number,
        )
    }
}

#[derive(Default)]
pub(super) struct Scan<'a> {
    pub(super) points: Vec<Point<'a>>,
    ambiguous: BTreeSet<i64>,
}

fn printed(group: &Group<'_>) -> BTreeMap<u32, BTreeSet<&'static str>> {
    let mut found = BTreeMap::<u32, BTreeSet<&str>>::new();
    for page in &group.pages {
        for (n, rows) in crate::service::question_review::printed(s(&page["text"])) {
            if let Ok(n) = u32::try_from(n) {
                found
                    .entry(n)
                    .or_default()
                    .extend(rows.into_iter().map(|(kind, _)| kind));
            }
        }
    }
    found
}

fn close_up(group: &Group<'_>, found: &BTreeMap<u32, BTreeSet<&str>>) -> Option<(i64, u32)> {
    static LABEL: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?:^|[^A-Za-z])(?:\[([A-D])\]|([A-D])[.．、)])\s*[A-Za-z]").unwrap()
    });
    let [page] = group.pages.as_slice() else {
        return None;
    };
    let (&n, kinds) = found.first_key_value()?;
    let text = s(&page["text"]);
    if found.len() != 1 || !kinds.contains("阅读理解") || text.matches(['?', '？']).count() != 1
    {
        return None;
    }
    let (stem, options) = text.split_once(['?', '？'])?;
    let labels = LABEL
        .captures_iter(options)
        .filter_map(|m| m.get(1).or_else(|| m.get(2)))
        .map(|m| m.as_str())
        .collect::<Vec<_>>();
    (!LABEL.is_match(stem) && labels == ["A", "B", "C", "D"])
        .then_some((page["image_number"].as_i64()?, n))
}

fn resolve<'a>(
    q: &'a Value,
    mut read: impl FnMut(&Value, Ink) -> Option<BTreeSet<u32>>,
) -> Scan<'a> {
    let mut out = Scan::default();
    for group in groups(q) {
        let Some(ink) = group.ink else { continue };
        let marks = group
            .pages
            .iter()
            .map(|p| Some((p["image_number"].as_i64()?, read(p, ink)?)))
            .collect::<Option<Vec<_>>>();
        let Some(marks) = marks else { continue };
        let hits: Vec<_> = marks
            .into_iter()
            .flat_map(|(p, ns)| ns.into_iter().map(move |n| (p, n)))
            .collect();
        if let [(page, number)] = hits.as_slice() {
            out.points.push(Point {
                group,
                page: *page,
                number: *number,
                circled: true,
            });
        } else {
            let found = printed(&group);
            if hits.is_empty()
                && let Some((page, number)) = close_up(&group, &found)
            {
                out.points.push(Point {
                    group,
                    number,
                    page,
                    circled: false,
                });
            } else if found.len() >= 2 && (hits.is_empty() || singular(group.words)) {
                out.ambiguous.insert(group.id);
            }
        }
    }
    out
}
fn singular(words: &str) -> bool {
    words.contains("这一题")
        || words.contains("这道")
        || words.contains("这题")
        || words.contains("这个题")
}
pub(super) fn has_pointer(q: &Value) -> bool {
    items(&q["parts"]).iter().any(|p| {
        p["kind"] == "text" && pointer(s(p.get("student_text").unwrap_or(&p["text"]))).is_some()
    })
}
pub(super) fn read<'a>(q: &'a Value, ocr: &mut PageOcr) -> Scan<'a> {
    resolve(q, |p, ink| {
        let source = Recheck::open(ocr, Path::new(p["image_path"].as_str()?)).ok()?;
        let mut ns = BTreeSet::new();
        if ink != Ink::Red {
            ns.extend(source.circled_question_numbers(false, ocr).ok()?);
        }
        if ink != Ink::Black {
            ns.extend(source.circled_question_numbers(true, ocr).ok()?);
        }
        Some(ns)
    })
}
pub(super) fn add_notes(q: &Value, scan: &Scan<'_>, material: &mut String) {
    for group in groups(q).into_iter().filter(|g| g.ink.is_some()) {
        material.push('\n');
        if let Some(p) = scan.points.iter().find(|p| p.group.id == group.id) {
            material.push_str(&p.note());
        } else {
            let pages = group
                .pages
                .iter()
                .map(|p| p["image_number"].to_string())
                .collect::<Vec<_>>()
                .join("、");
            material.push_str(&format!("学生原话“{}”指向图{pages}。本地未能唯一定位题号。请结合该组的近照、印刷题干和学生原话核对；仍有歧义时只询问指的是哪道题，其余已点名的题照常处理。",group.words));
        }
    }
}
fn images(pages: &[&Value]) -> BTreeSet<i64> {
    pages
        .iter()
        .filter_map(|p| p["image_number"].as_i64())
        .collect()
}
fn task_images(t: &Value) -> BTreeSet<i64> {
    items(&t["images"])
        .iter()
        .filter_map(Value::as_i64)
        .collect()
}
// A guessed “all questions” cannot override a full batch of explicit, individually located requests.
pub(super) fn individual_requests(q: &Value, points: &[Point<'_>]) -> bool {
    scoped_requests(q, points, &BTreeSet::new())
}

fn scoped_requests(q: &Value, points: &[Point<'_>], ambiguous: &BTreeSet<i64>) -> bool {
    if points.is_empty() && ambiguous.is_empty() {
        return false;
    }
    let groups = groups(q);
    let mut seen = BTreeSet::new();
    for g in groups {
        if g.ink.is_some()
            && !ambiguous.contains(&g.id)
            && !points.iter().any(|p| p.group.id == g.id)
        {
            return false;
        }
        if [
            "所有",
            "全部",
            "整篇",
            "其余",
            "剩下",
            "其他题",
            "其它题",
            "错的题",
            "错题",
            "每道",
            "每一题",
            "都讲",
            "都做",
            "都看",
            "讲完",
            "作文",
            "续写",
        ]
        .iter()
        .any(|w| g.words.contains(w))
        {
            return false;
        }
        seen.insert(g.id);
        for page in g.pages {
            if let Some(id) = page["id"].as_i64() {
                seen.insert(id);
            }
        }
    }
    items(&q["parts"])
        .iter()
        .filter(|p| p["role"].is_null() || p["role"] == "student")
        .all(|p| {
            let text = s(p.get("student_text").unwrap_or(&p["text"]));
            p["id"].as_i64().is_some_and(|i| seen.contains(&i))
                || p["kind"] == "text"
                    && (teacher_reminder(text) || crate::intake_text::bare_ack(text))
        })
}

impl Scan<'_> {
    pub(super) fn needs_number(&self, q: &Value) -> bool {
        !self.ambiguous.is_empty() && scoped_requests(q, &self.points, &self.ambiguous)
    }

    pub(super) fn clarify(
        &self,
        q: &Value,
        tasks: &mut Vec<Value>,
        kind: &str,
        skipped: &BTreeSet<u32>,
    ) {
        let mut prepared = Vec::new();
        let mut pending = Vec::new();
        let groups = groups(q);
        let request_ids: Vec<_> = groups.iter().map(|p| p.id).collect();
        for group in groups {
            let pages = images(&group.pages);
            if self.ambiguous.contains(&group.id) {
                pending.push(
                    json!({"type":"其他英语问题","targets":"题号待确认","images":pages,
                                    "request_ids":[group.id],"clarify_photo_number":true}),
                );
                continue;
            }
            let point = self.points.iter().find(|p| p.group.id == group.id);
            let wanted = point.map_or_else(|| group.numbers.clone(), |p| [p.number].into());
            let found = printed(&group);
            let mut by_kind = BTreeMap::<&str, BTreeSet<u32>>::new();
            for number in wanted.into_iter().filter(|n| !skipped.contains(n)) {
                let chosen = tasks.iter().find(|t| {
                    let selected = task_images(t);
                    !selected.is_empty()
                        && selected.is_subset(&pages)
                        && is_objective(s(&t["type"]))
                        && named(s(&t["targets"])).is_ok_and(|ns| ns.contains(&number))
                });
                let typ = found
                    .get(&number)
                    .and_then(|kinds| kinds.first().filter(|_| kinds.len() == 1))
                    .copied()
                    .or_else(|| chosen.map(|t| s(&t["type"])))
                    .unwrap_or(if is_objective(kind) {
                        kind
                    } else {
                        "其他英语问题"
                    });
                by_kind.entry(typ).or_default().insert(number);
            }
            for (typ, numbers) in by_kind {
                let others: Vec<_> = request_ids.iter().filter(|&&id| id != group.id).collect();
                let focus = point.map_or_else(|| group.words.to_owned(), Point::note);
                let mut task = tasks
                    .iter()
                    .find(|task| {
                        task["type"] == typ
                            && task_images(task) == pages
                            && named(s(&task["targets"])).is_ok_and(|ns| ns == numbers)
                    })
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                task["type"] = typ.into();
                task["targets"] = targets(&numbers).into();
                task["images"] = json!(pages);
                task["focus"] = focus.into();
                task["request_ids"] = json!([group.id]);
                task["other_photo_request_ids"] = json!(others);
                prepared.push(task);
            }
        }
        prepared.extend(pending);
        *tasks = prepared;
    }
}
pub(super) fn bind(
    q: &Value,
    points: &[Point<'_>],
    skipped: &BTreeSet<u32>,
    tasks: &mut Vec<Value>,
    kind: &str,
) -> bool {
    if points.is_empty() {
        return false;
    }
    let all_groups = groups(q);
    let individual = individual_requests(q, points);
    let mut applied = Vec::new();
    for p in points.iter().filter(|p| !skipped.contains(&p.number)) {
        let pages = images(&p.group.pages);
        let homes: Vec<_> = tasks
            .iter()
            .enumerate()
            .filter(|(_, t)| {
                let selected = task_images(t);
                selected.contains(&p.page)
                    && selected.is_subset(&pages)
                    && !is_writing(s(&t["type"]))
            })
            .map(|(i, _)| i)
            .collect();
        if homes.len() > 1 && !individual {
            continue;
        }
        let first = homes
            .iter()
            .copied()
            .find(|&i| {
                named(s(&tasks[i]["targets"])).unwrap_or_default() == BTreeSet::from([p.number])
            })
            .or_else(|| homes.first().copied());
        let i = if let Some(i) = first {
            i
        } else {
            // A single unassigned task can represent this photo batch only if it is the sole material.
            let sole = all_groups.len() == 1 && items(&q["image_catalog"]).len() == pages.len();
            if sole
                && tasks.len() == 1
                && task_images(&tasks[0]).is_empty()
                && !is_writing(s(&tasks[0]["type"]))
            {
                0
            } else {
                let objective = if kind == "阅读理解"
                    && p.group.pages.iter().any(|page| {
                        crate::service::question_review::printed(s(&page["text"]))
                            .values()
                            .flatten()
                            .any(|(k, _)| *k == "阅读理解")
                    }) {
                    "阅读理解"
                } else {
                    "其他英语问题"
                };
                tasks.push(json!({"type":objective,"material":format!("图{}圈出的原题",p.page)}));
                tasks.len() - 1
            }
        };
        let t = &mut tasks[i];
        let existing = s(&t["targets"]);
        if !individual && !existing.is_empty() {
            let mut numbers = named(existing).unwrap_or_default();
            if !numbers.is_empty() {
                numbers.insert(p.number);
                t["targets"] = targets(&numbers).into();
            }
            t["focus"] = format!("{} {}", s(&t["focus"]), p.note()).trim().into();
        } else {
            if existing != p.number.to_string() {
                t["material"] = format!("图{}圈出的第{}题", p.page, p.number).into();
            }
            t["targets"] = p.number.to_string().into();
            t["focus"] = p.note().into();
        }
        t["images"] = json!(pages);
        t["request_ids"] = json!([p.group.id]);
        if individual {
            for other in homes.into_iter().rev().filter(|other| *other != i) {
                tasks.remove(other);
            }
        }
        applied.push(p);
    }
    if applied.is_empty() {
        return false;
    }
    if tasks.len() > 1 && individual {
        tasks.retain_mut(|t| {
            let original = named(s(&t["targets"])).unwrap_or_default();
            let selected = task_images(t);
            if original.is_empty() || selected.is_empty() || is_writing(s(&t["type"])) {
                return true;
            }
            let mut keep = original.clone();
            for p in &applied {
                if !original.contains(&p.number)
                    || items(&t["request_ids"]).contains(&json!(p.group.id))
                {
                    continue;
                }
                let another_request = all_groups.iter().any(|g| {
                    !selected.is_disjoint(&images(&g.pages))
                        && (g.numbers.contains(&p.number)
                            || points.iter().any(|other| {
                                other.group.id != p.group.id
                                    && other.group.id == g.id
                                    && other.number == p.number
                            }))
                });
                if !another_request {
                    keep.remove(&p.number);
                }
            }
            if keep == original {
                true
            } else if keep.is_empty() {
                false
            } else {
                t["targets"] = targets(&keep).into();
                true
            }
        });
    }
    if tasks.len() > 1 {
        // Global instructions stay visible. Omit only requests positively bound to a different task.
        let homes: Vec<_> = all_groups
            .iter()
            .filter_map(|g| {
                let pages = images(&g.pages);
                let mut owners = tasks.iter().enumerate().filter(|(_, t)| {
                    let selected = task_images(t);
                    !selected.is_empty()
                        && selected.is_subset(&pages)
                        && (items(&t["request_ids"]).contains(&json!(g.id))
                            || !g.numbers.is_empty()
                                && g.numbers
                                    .is_subset(&named(s(&t["targets"])).unwrap_or_default()))
                });
                let (i, _) = owners.next()?;
                owners.next().is_none().then_some((g.id, i))
            })
            .collect();
        for (i, t) in tasks.iter_mut().enumerate() {
            if !homes.iter().any(|(_, owner)| *owner == i) {
                continue;
            }
            let others: Vec<_> = homes
                .iter()
                .filter(|(_, owner)| *owner != i)
                .map(|(id, _)| *id)
                .collect();
            if !others.is_empty() {
                t["other_photo_request_ids"] = json!(others);
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::brain::turns::{current_words, selected};

    fn ticket() -> Value {
        let mut parts = vec![];
        let mut catalog = vec![];
        for (g, words) in ["请讲第14题", "第17题怎么定位", "还有这一题"]
            .iter()
            .enumerate()
        {
            for i in 0..2 {
                let photo = json!({"id":10*g+i+1,"question_id":1,"kind":"image","role":"student","image_number":2*g+i+1,"text":"Reading page"});
                catalog.push(photo.clone());
                parts.push(photo);
            }
            parts.push(
                json!({"id":10*g+3,"question_id":1,"kind":"text","role":"student","text":words}),
            );
        }
        parts.push(
            json!({"id":24,"question_id":1,"kind":"text","role":"student","text":"@值班老师"}),
        );
        json!({"id":1,"parts":parts,"image_catalog":catalog})
    }
    fn task(numbers: &str, pages: &[i64]) -> Value {
        json!({"type":"阅读理解","targets":numbers,"images":pages,"focus":""})
    }

    // AA-180: ticket 835 sent "老师是倒数第一个空", a "福" sticker and "09的". The sticker made
    // a photo group of its own, and planning added a whole-page task for it.
    #[test]
    fn fs_ticket_113_a_sticker_is_not_a_photo_to_plan() {
        let sticker = json!({"id":2,"question_id":1,"kind":"image","role":"student","image_number":1,"text":"福"});
        let q = json!({"id":1,"parts":[
            {"id":1,"question_id":1,"kind":"text","role":"student","text":"老师是倒数第一个空"},
            sticker,
            {"id":3,"question_id":1,"kind":"text","role":"student","text":"09的"}],
            "image_catalog":[sticker]});
        assert!(photo_groups(&q).is_empty());
        assert!(crate::intake_text::sticker_image(&sticker));
        // A photo of work, saved or carrying text, is still a photo.
        let mut photo = sticker.clone();
        photo["image_path"] = "synthetic-page.png".into();
        assert!(!crate::intake_text::sticker_image(&photo));
        photo["image_path"] = json!(null);
        photo["text"] = "Reading page 3".into();
        assert!(!crate::intake_text::sticker_image(&photo));
        let mut with_photo = q.clone();
        with_photo["parts"][1] = photo.clone();
        with_photo["image_catalog"] = json!([photo]);
        assert_eq!(photo_groups(&with_photo).len(), 1);
    }
    #[test]
    fn fs_vision_008_bind_circled_request_and_scope_model_material() {
        let q = ticket();
        let points = resolve(&q, |p, _| {
            Some(if p["image_number"] == 6 {
                BTreeSet::from([12])
            } else {
                BTreeSet::new()
            })
        })
        .points;
        assert!(individual_requests(&q, &points));
        for mut tasks in [
            vec![task("14", &[1, 2]), task("17", &[3, 4])],
            vec![
                task("14", &[1, 2]),
                task("12,17", &[3, 4]),
                task("12,13", &[5, 6]),
            ],
            vec![
                task("14", &[1, 2]),
                task("17", &[3, 4]),
                task("13", &[5, 6]),
                task("12", &[5, 6]),
            ],
        ] {
            assert!(bind(&q, &points, &BTreeSet::new(), &mut tasks, "阅读理解"));
            assert_eq!(
                tasks.iter().map(|t| s(&t["targets"])).collect::<Vec<_>>(),
                ["14", "17", "12"]
            );
            let t = &tasks[2];
            assert_eq!(
                (t["images"].clone(), t["request_ids"].clone()),
                (json!([5, 6]), json!([23]))
            );
            let message = current_words(&q, t, &selected(&q, t), false, 3);
            assert!(message.contains("还有这一题"));
            assert!(
                !message.contains("第17题")
                    && !message.contains("第14题")
                    && !message.contains("@值班老师")
            );
            let other = current_words(&q, &tasks[1], &selected(&q, &tasks[1]), false, 3);
            assert!(other.contains("第17题") && !other.contains("还有这一题"));
        }
        let mut same = q.clone();
        same["parts"][5]["text"] = "第12题怎么定位".into();
        let same_points = resolve(&same, |p, _| {
            Some(if p["image_number"] == 6 {
                BTreeSet::from([12])
            } else {
                BTreeSet::new()
            })
        })
        .points;
        let mut tasks = vec![
            task("14", &[1, 2]),
            task("12", &[3, 4]),
            task("10", &[5, 6]),
        ];
        bind(
            &same,
            &same_points,
            &BTreeSet::new(),
            &mut tasks,
            "阅读理解",
        );
        assert_eq!(tasks.iter().filter(|t| t["targets"] == "12").count(), 2);
    }
    #[test]
    fn respect_ink_ambiguity_global_requests_and_withdrawal() {
        let mut q = ticket();
        q["parts"][8]["text"] = "老师红笔圈出来的题怎么快速定位?".into();
        assert!(
            resolve(&q, |_, ink| {
                assert!(ink == Ink::Red);
                Some(BTreeSet::from([11]))
            })
            .points
            .is_empty()
        );
        assert!(
            resolve(&q, |p, _| if p["image_number"] == 5 {
                None
            } else {
                Some(BTreeSet::from([11]))
            })
            .points
            .is_empty()
        );
        let points = resolve(&q, |p, _| {
            Some(if p["image_number"] == 6 {
                BTreeSet::from([11])
            } else {
                BTreeSet::new()
            })
        })
        .points;
        let mut tasks = vec![task("16", &[5, 6])];
        assert!(!bind(
            &q,
            &points,
            &BTreeSet::from([11]),
            &mut tasks,
            "阅读理解"
        ));
        q["parts"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":25,"kind":"text","role":"student","text":"第16题也讲一下"}));
        let points = resolve(&q, |p, _| {
            Some(if p["image_number"] == 6 {
                BTreeSet::from([11])
            } else {
                BTreeSet::new()
            })
        })
        .points;
        assert!(!individual_requests(&q, &points));
        bind(&q, &points, &BTreeSet::new(), &mut tasks, "阅读理解");
        assert_eq!(tasks[0]["targets"], "11,16");
        q["parts"][8]["quoted"] = json!({"text":"另一份卷子"});
        assert!(
            resolve(&q, |_, _| panic!(
                "quoted request must not scan local pages"
            ))
            .points
            .is_empty()
        );
    }

    #[test]
    fn fs_ticket_013_unresolved_singular_pointer_keeps_other_requested_tasks() {
        let mut q = ticket();
        q["image_catalog"][5]["text"] =
            "22. What can we learn about the result?\n23. Which choice fits the text?".into();
        let scan = resolve(&q, |_, _| Some(BTreeSet::new()));
        assert!(scan.needs_number(&q));
        for mut guesses in [
            vec![task("全部", &[1, 2, 3, 4, 5, 6])],
            vec![task("23", &[5, 6])],
        ] {
            scan.clarify(&q, &mut guesses, "阅读理解", &BTreeSet::new());
            assert_eq!(
                guesses.iter().map(|t| s(&t["targets"])).collect::<Vec<_>>(),
                ["14", "17", "题号待确认"]
            );
            assert_eq!(guesses[0]["images"], json!([1, 2]));
            assert_eq!(guesses[1]["images"], json!([3, 4]));
            assert_eq!(guesses[2]["images"], json!([5, 6]));
            #[cfg(windows)]
            assert_eq!(
                crate::answer_flow::execute::photo_number_request(&guesses[2]).as_deref(),
                Some("图片 5、6 里有几道题。你指的是第几题？")
            );
        }
        for words in [
            "全部都讲",
            "另外帮我改作文",
            "第五和第六图的23题我也问",
            "圈出来的几道题都讲",
        ] {
            let mut other = q.clone();
            other["parts"]
                .as_array_mut()
                .unwrap()
                .push(json!({"id":25,"role":"student","kind":"text","text":words}));
            let scan = resolve(&other, |_, _| Some(BTreeSet::new()));
            assert!(!scan.needs_number(&other));
        }
    }

    #[test]
    fn a_single_complete_close_up_has_a_reliable_number_without_a_circle() {
        let text = "22. What can we learn about the result?\nA. It was new.\nB. It was useful.\nC. It was clear.\nD. It was old.";
        let p = json!({"id":1,"question_id":1,"kind":"image","role":"student","image_number":1,"text":text});
        let q = json!({"id":1,"parts":[p,{"id":2,"kind":"text","role":"student","text":"这道题"}],"image_catalog":[p]});
        let scan = resolve(&q, |_, _| Some(BTreeSet::new()));
        assert!(!scan.needs_number(&q));
        assert!(!scan.points[0].circled);
        assert_eq!(scan.points[0].number, 22);
        let mut cropped = q.clone();
        cropped["image_catalog"][0]["text"] =
            format!("{text}\nWhat is the overall purpose?").into();
        let scan = resolve(&cropped, |_, _| Some(BTreeSet::new()));
        assert!(scan.points.is_empty());
    }
}
