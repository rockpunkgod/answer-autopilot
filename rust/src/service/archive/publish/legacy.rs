//! Recovery of files staged by versions without a persistent archive journal.
//! Reconstruct the exact CSV increment against the last commit and the local
//! orders, then sanitize the verified files before allowing the first commit.
use super::*;

struct Recovery {
    base: String,
    ids: Vec<i64>,
    files: BTreeMap<String, Value>,
    replacements: BTreeMap<String, Value>,
}

pub(crate) fn resume(repo: &Path, db: &Connection, cfg: &Settings) -> Result<(), String> {
    if kv(db, PENDING).map_err(err)?.is_some() {
        return Ok(());
    }
    let Some(mut plan) = inspect(repo, db, cfg)? else {
        return Ok(());
    };
    can_extend(repo, db, cfg)?;
    let mut temps = Vec::new();
    for (name, contents) in &plan.replacements {
        let path = checked(repo, name)?;
        let file = tempfile::Builder::new()
            .prefix(".aa-batch-")
            .tempfile_in(path.parent().ok_or(CONFLICT)?)
            .map_err(err)?
            .into_temp_path();
        if let Some(text) = contents.as_str() {
            write(&file, text)?;
        } else {
            write_json(&file, contents)?;
        }
        let meta = plan.files.get_mut(name).ok_or(CONFLICT)?;
        meta["old"] = meta["hash"].clone();
        meta["temp"] = json!(file.file_name().and_then(|s| s.to_str()).ok_or(CONFLICT)?);
        meta["hash"] = json!(digest(&file)?);
        temps.push(file);
    }
    record(repo, db, cfg, &plan.ids, &plan.base, &plan.files)?;
    for t in temps {
        t.keep().map_err(err)?;
    }
    Ok(())
}

// Only adopt the generated summary when rebuilding it reproduces every byte
// (apart from native newlines), with every recent ID linked exactly once.
fn generated_summary(text: &str, rows: &[Vec<String>]) -> Option<()> {
    let mut links = BTreeMap::new();
    for row in rows {
        let n: i64 = row.get(1)?.parse().ok()?;
        if links.insert(n, row.get(10)?.clone()).is_some() {
            return None;
        }
    }
    let total = links.len().min(400);
    let mut expected: BTreeSet<_> = links.keys().rev().take(total).copied().collect();
    let mut groups = vec![];
    let text = text.replace("\r\n", "\n");
    for block in text.split("\n## ").skip(1) {
        let (title, details) = block.split_once('\n')?;
        let (_, title) = title.split_once(". ")?;
        let (pain, _) = title.rsplit_once('（')?;
        if pain.trim().is_empty()
            || pain.chars().count() > 160
            || pain.contains(['@', '＠', '<', '>', '[', ']', '\r'])
        {
            return None;
        }
        let body = details.trim().strip_prefix("涉及：")?;
        let mut ids = vec![];
        for token in body.split("、") {
            let n: i64 = token.strip_prefix("[#")?.split_once("](")?.0.parse().ok()?;
            if !expected.remove(&n) {
                return None;
            }
            ids.push(n);
        }
        groups.push(json!({"pain":pain,"ids":ids,"count":ids.len()}));
    }
    (total > 0 && expected.is_empty() && render::summary(&groups, &links, total) == text)
        .then_some(())
}

fn csv_records(bytes: &[u8]) -> Result<Vec<Vec<String>>, String> {
    let mut reader = csv::Reader::from_reader(bytes);
    if reader
        .headers()
        .map_err(err)?
        .iter()
        .ne(strings(&SPEC, "CSV_HEADER"))
    {
        return Err(CONFLICT.into());
    }
    reader.deserialize().collect::<Result<_, _>>().map_err(err)
}
fn valid_fields(v: &Value, allowed: &[&str]) -> bool {
    v.as_object()
        .is_some_and(|o| o.keys().all(|k| allowed.contains(&k.as_str())))
}
fn verify_text(repo: &Path, name: &str, text: &str) -> Result<(), String> {
    if fs::read_to_string(checked(repo, name)?)
        .map_err(err)?
        .replace("\r\n", "\n")
        != text
    {
        return Err(CONFLICT.into());
    }
    Ok(())
}

fn inspect(repo: &Path, db: &Connection, cfg: &Settings) -> Result<Option<Recovery>, String> {
    let cached = staged(repo)?;
    if !cached.contains("index.json") && !cached.contains("pain-points.csv") {
        return Ok(None);
    }
    if !cached.contains("index.json")
        || !cached.contains("pain-points.csv")
        || truthy(&cfg.values["archive_include_images"])
    {
        return Err(CONFLICT.into());
    }
    let base = head(repo)?;
    let names_pattern = known_names(db, cfg)?;
    let pattern = names_pattern.as_ref();
    let staged_before = index_ids(repo)?;
    let unstaged = changed(repo)?;
    let mut replacements = BTreeMap::new();
    let mut updated_keys = BTreeMap::new();
    let tree = if base.is_empty() {
        BTreeSet::new()
    } else {
        names(repo, &["ls-tree", "-r", "-z", "--name-only", "HEAD"])?
    };
    let original = |name: &str| git(repo, &["show", &format!("HEAD:{name}")], true);
    let prior = if tree.contains("pain-points.csv") {
        csv_records(original("pain-points.csv")?.as_bytes())?
    } else {
        vec![]
    };
    let current = csv_records(&fs::read(checked(repo, "pain-points.csv")?).map_err(err)?)?;
    let pending = current
        .strip_prefix(&prior[..])
        .filter(|r| !r.is_empty())
        .ok_or(CONFLICT)?;
    let number = |r: &Vec<String>| r.get(1).and_then(|s| s.parse::<i64>().ok()).ok_or(CONFLICT);
    let done = prior
        .iter()
        .map(number)
        .collect::<Result<BTreeSet<_>, _>>()?;
    let mut expected: BTreeMap<_, _> = collect(db, 0, Some(&done), 500)?
        .into_iter()
        .map(|v| (id(&v), v))
        .collect();
    let mut index: Value = if tree.contains("index.json") {
        serde_json::from_str(&original("index.json")?).map_err(err)?
    } else {
        json!({})
    };
    let mut items = list(&index, "items").to_vec();
    let previous_len = items.len();
    let mut ids = vec![];
    let mut paths = BTreeSet::from([
        "index.json".to_owned(),
        "pain-points.csv".to_owned(),
        "README.md".to_owned(),
    ]);
    let mut dates = BTreeSet::new();
    for row in pending {
        let n = number(row)?;
        let mut e = expected.remove(&n).ok_or(CONFLICT)?;
        let day = limit(s(&e, "created_at"), 10);
        let who = alias(cfg, &e);
        // A journal can also have been lost after redaction but before commit.
        let mut clean = e.clone();
        if truthy(&cfg.values["archive_anonymize"]) {
            anonymize_content(&mut clean, pattern);
        }
        let key = material::problem_key(&e);
        let pos = if let Some(pos) = material::duplicate(&items, &key) {
            pos
        } else {
            let relative = format!(
                "{day}/{}/q{n}-{}.md",
                safe(s(&e, "group")),
                safe(s(&e, "kind"))
            );
            items.push(json!({"key":key,"file":relative,"first_id":n}));
            items.len() - 1
        };
        let name = s(&items[pos], "file").to_owned();
        let side_name = format!("{}.json", name.strip_suffix(".md").ok_or(CONFLICT)?);
        let side = read(&checked(repo, &side_name)?);
        let occ = list(&side, "occurrences");
        let position = occ.iter().position(|o| id(o) == n).ok_or(CONFLICT)?;
        let o = &occ[position];
        let first = &side["entry"];
        if !valid_fields(&side, &["entry", "occurrences", "merged"])
            || !valid_fields(
                o,
                &[
                    "id", "date", "group", "who", "targets", "asked", "summary", "pain",
                ],
            )
            || !valid_fields(
                &o["pain"],
                &[
                    "pain_point",
                    "knowledge_points",
                    "error_types",
                    "evidence_quote",
                    "advice",
                ],
            )
            || list(&side, "merged")
                .iter()
                .any(|m| !valid_fields(m, &["pain", "ids", "count"]))
        {
            return Err(CONFLICT.into());
        }
        if o["asked"] == clean["asked"] && o["summary"] == clean["summary"] {
            e["asked"] = clean["asked"].clone();
            e["summary"] = clean["summary"].clone();
        }
        if !DAY.is_match(&day)
            || s(o, "date") != day
            || s(o, "who") != who
            || ["group", "targets", "asked", "summary"]
                .iter()
                .any(|k| o[*k] != e[*k])
            || !cached.contains(&name)
            || !cached.contains(&side_name)
            || first["student"] != occ[0]["who"]
            || id(first) != id(&occ[0])
            || items[pos]["first_id"] != id(first)
            || *row
                != csv_row(
                    &e,
                    day.clone(),
                    who.clone(),
                    &o["pain"],
                    name.clone(),
                    position + 1,
                )
        {
            return Err(CONFLICT.into());
        }
        if id(first) == n {
            let mut copy = e;
            copy.as_object_mut().unwrap().shift_remove("images");
            copy["student"] = json!(who);
            if &copy != first {
                if !truthy(&cfg.values["archive_anonymize"]) {
                    return Err(CONFLICT.into());
                }
                anonymize_content(&mut copy, pattern);
                if &copy != first {
                    return Err(CONFLICT.into());
                }
            }
            items[pos]["key"] = json!(material::problem_key(first));
        }
        let previous_len_for_page = if pos < previous_len {
            if !tree.contains(&side_name) {
                return Err(CONFLICT.into());
            }
            let previous: Value = serde_json::from_str(&original(&side_name)?).map_err(err)?;
            let history = list(&previous, "occurrences");
            if previous["entry"] != *first || !occ.starts_with(history) {
                return Err(CONFLICT.into());
            }
            history.len()
        } else {
            0
        };
        // A valid order from a different page cannot authorize a duplicated
        // occurrence or extra text on this page.
        let added = pending
            .iter()
            .filter(|r| r.get(10) == Some(&name))
            .map(number)
            .collect::<Result<Vec<_>, _>>()?;
        if occ[previous_len_for_page..].iter().map(id).ne(added) {
            return Err(CONFLICT.into());
        }
        verify_text(
            repo,
            &name,
            &render::question(first, &occ[0]["pain"], &who, &[], &side),
        )?;
        if truthy(&cfg.values["archive_anonymize"]) {
            let mut updated = side.clone();
            // Do not change an older, previously committed entry on a merged page.
            if pos >= previous_len {
                anonymize_content(&mut updated["entry"], pattern);
                updated_keys.insert(pos, material::problem_key(&updated["entry"]));
            }
            if let Some(entries) = updated["occurrences"].as_array_mut() {
                for item in entries.iter_mut().filter(|v| !done.contains(&id(v))) {
                    anonymize_content(item, pattern);
                    let mut pain = item["pain"].clone();
                    redact(&mut pain, pattern);
                    if pain != item["pain"] {
                        // CSV and daily views also carry these fields.
                        return Err(CONFLICT.into());
                    }
                }
            }
            redact(&mut updated["merged"], pattern);
            if updated != side {
                let rendered = render::question(
                    &updated["entry"],
                    &updated["occurrences"][0]["pain"],
                    &who,
                    &[],
                    &updated,
                );
                replacements.insert(name.clone(), Value::String(rendered));
                replacements.insert(side_name.clone(), updated);
            }
        }
        items[pos]["count"] = json!(occ.len());
        paths.extend([name, side_name]);
        dates.insert(day);
        ids.push(n);
    }
    index["items"] = json!(items);
    if read(&checked(repo, "index.json")?) != index {
        return Err(CONFLICT.into());
    }
    let mut sanitized = index.clone();
    for (pos, key) in updated_keys {
        sanitized["items"][pos]["key"] = json!(key);
    }
    if index != sanitized {
        replacements.insert("index.json".to_owned(), sanitized);
    }
    verify_text(repo, "README.md", &landing(repo)?)?;
    for day in dates {
        let path = format!("{day}/README.md");
        verify_text(repo, &path, &render::day(&day, &current))?;
        paths.insert(path);
    }
    let summary = "痛点汇总.md";
    if cached.contains(summary)
        && !unstaged.contains(summary)
        && let Ok(text) = fs::read_to_string(checked(repo, summary)?)
        && !text
            .lines()
            .filter(|l| l.starts_with("## "))
            .any(|l| pattern.is_some_and(|re| re.is_match(l)))
        && generated_summary(&text, &current).is_some()
    {
        paths.insert(summary.into());
    }
    if !unstaged.is_disjoint(&paths) || head(repo)? != base {
        return Err(CONFLICT.into());
    }
    let mut files = BTreeMap::new();
    for name in paths {
        let hash = digest(&checked(repo, &name)?)?;
        let staged_id = staged_before.get(&name).ok_or(CONFLICT)?;
        files.insert(name, json!({"hash":hash,"index":staged_id}));
    }
    if index_ids(repo)? != staged_before || changed(repo)?.iter().any(|p| files.contains_key(p)) {
        return Err(CONFLICT.into());
    }
    Ok(Some(Recovery {
        base,
        ids,
        files,
        replacements,
    }))
}

#[test]
fn fs_infra_066_summary_requires_exact_links_membership_and_template() {
    let links = BTreeMap::from([(11, "a.md".to_owned()), (14, "b.md".to_owned())]);
    let rows: Vec<_> = links
        .iter()
        .map(|(n, p)| {
            let mut r = vec![String::new(); 11];
            r[1] = n.to_string();
            r[10] = p.to_owned();
            r
        })
        .collect();
    let summary = render::summary(
        &[json!({"ids":[11,14],"count":2,"pain":"合成语法"})],
        &links,
        2,
    );
    assert!(generated_summary(&summary, &rows).is_some());
    for changed in [
        summary.replace("a.md", "notes.md"),
        summary.replace("#14", "#11"),
        summary.replace("合成语法", "＠合成老师"),
        summary.replace("（2 次）", "（3 次）"),
        format!("{summary}\n手工补注"),
    ] {
        assert!(generated_summary(&changed, &rows).is_none());
    }
}
