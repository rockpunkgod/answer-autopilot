//! Image disclosure and task routing are independent. A reading question
//! can share a sheet with a composition without becoming a writing task.
use super::{WRITING, items, s, truthy, words};
use crate::{planning::is_writing, worker::marking::objective_override};
use answer_vision::writing::same;
use rusqlite::Connection;
use serde_json::Value;
use std::collections::{HashMap, HashSet};

const LINKS: [(&str, &str); 2] = [
    ("id", "question_id"),
    ("crop_source_id", "crop_source_question"),
];

fn fingerprint(path: &str) -> Option<String> {
    for delay in [0, 20, 60] {
        if delay != 0 {
            std::thread::sleep(std::time::Duration::from_millis(delay));
        }
        match answer_vision::checked_papers::fingerprint(path.as_ref()) {
            Ok(digest) => return Some(digest),
            Err(e) if matches!(e.raw_os_error(), Some(32 | 33)) => continue,
            Err(_) => return None,
        }
    }
    None
}

// Preserve only verified SHA-256 values. A file at the original path
// can be replaced between grading, retries and reference lookup.
fn recorded(db: &Connection, id: i64) -> rusqlite::Result<HashSet<String>> {
    db.prepare_cached("SELECT substr(key,-64) FROM kv WHERE key GLOB ?1")?
        .query_map([format!("writing_snapshot:{id}:*")], |r| r.get(0))?
        .collect()
}
fn prior_hashes(db: &Connection, q: &Value) -> rusqlite::Result<HashSet<String>> {
    let mut owners = HashSet::new();
    owners.extend(q["id"].as_i64());
    for p in items(&q["image_catalog"]) {
        for (_, owner) in LINKS {
            owners.extend(p[owner].as_i64());
        }
    }
    let mut seen = HashSet::new();
    for id in owners {
        seen.extend(recorded(db, id)?);
    }
    Ok(seen)
}
// Only a previously fingerprinted, now missing historical path can be
// covered by the saved digest. A locked or newly supplied file must be retried.
fn known_missing_history(db: &Connection, q: &Value, page: &Value) -> bool {
    let (Some(id), Some(current), Some(mid)) = (
        page["question_id"].as_i64(),
        q["id"].as_i64(),
        page["id"].as_i64(),
    ) else {
        return false;
    };
    id < current
        && std::fs::metadata(s(&page["image_path"]))
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        && db
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM kv WHERE key GLOB ?1 AND value=?2)",
                rusqlite::params![format!("writing_snapshot:{id}:*"), mid.to_string()],
                |r| r.get::<_, bool>(0),
            )
            .unwrap_or(false)
}

pub(crate) fn probe_allowed(db: &Connection, id: i64, digest: &str) -> bool {
    db.query_row(
        "SELECT NOT EXISTS(SELECT 1 FROM kv WHERE key=?1)",
        [format!("writing_snapshot:{id}:{digest}")],
        |r| r.get::<_, bool>(0),
    )
    .unwrap_or(false)
}

#[derive(Default)]
pub(crate) struct Scope {
    all: bool,
    failed: HashSet<i64>,
    mixed: HashSet<i64>,
    messages: HashSet<i64>,
    paths: HashSet<String>,
    hashes: HashSet<String>,
    // Only populated for mixed catalogues. A path is not a content identity.
    snapshots: HashMap<String, String>,
    unresolved: bool,
}
fn writing_role(r: &Value) -> bool {
    truthy(&r["writing"])
        || truthy(&r["draft_language_review"])
        || r["part_roles"]
            .as_object()
            .is_some_and(|o| o.values().any(|r| r == "writing" || r["writing"] == true))
}
fn task(t: &Value) -> bool {
    is_writing(s(&t["type"]))
        || truthy(&t["unit"])
        || truthy(&t["writing_sources"])
        || truthy(&t["source_prompt"])
        || truthy(&t["source_draft"])
}
fn prompt(text: &str) -> bool {
    same::prompt_mark("应用文", text)
        || same::prompt_mark("读后续写", text)
        || text.contains("应用文")
        || text.contains("读后续写")
}

// Only project routing and binding metadata from one primary-key lookup.
// In particular, the student's request, OCR, answer and unit excerpts stay in SQLite.
fn history(db: &Connection, id: i64) -> rusqlite::Result<Value> {
    let mut statement = db.prepare_cached(
        "WITH ticket AS MATERIALIZED (
           SELECT kind, NULLIF(plan,'') AS p, NULLIF(context_plan,'') AS c FROM questions WHERE id=?1
         ), tasks(t) AS MATERIALIZED (
           SELECT j.value FROM ticket, json_each(COALESCE(p->'tasks',p)) j
         ), bindings(v, is_unit) AS (
           SELECT j.value, 1 FROM ticket, json_each(c,'$.writing_units') j
           UNION ALL SELECT t->'unit', 1 FROM tasks WHERE json_type(t,'$.unit')='object'
           UNION ALL SELECT t, 0 FROM tasks
         )
         SELECT json_object(
           'kind',kind, 'catalog_ids',c->'catalog_ids',
           'writing_unchecked',c->'writing_unchecked',
           'writing_recheck_photos',c->'writing_recheck_photos',
           'writing_inventory_fallback_ids',c->'writing_inventory_fallback_ids',
           'bindings',(SELECT json_group_array(json_object(
             'unit',is_unit, 'type',v->>'type', 'origin',v->'origin',
             'images',v->'images', 'writing_history',v->'writing_history',
             'paired_question',v->'paired_from'->'question', 'paired_photo',v->'paired_from'->'photo',
             'writing_sources',(SELECT json_group_array(x.value->'id')
                                FROM json_each(v,'$.writing_sources') x WHERE x.type='object'),
             'prompt',(SELECT json_group_array(x.value->0)
                         FROM json_each(v,'$.prompt') x WHERE x.type='array'),
             'draft',(SELECT json_group_array(x.value->0)
                         FROM json_each(v,'$.draft') x WHERE x.type='array'),
             'prompt_excerpt',(SELECT json_group_array(x.value->0)
                         FROM json_each(v,'$.prompt_excerpt') x WHERE x.type='array'),
             'source_prompt',(SELECT json_group_array(x.value->0)
                         FROM json_each(v,'$.source_prompt') x WHERE x.type='array'),
             'source_draft',(SELECT json_group_array(x.value->0)
                         FROM json_each(v,'$.source_draft') x WHERE x.type='array'),
             'source_excerpt',(SELECT json_group_array(x.value->0)
                         FROM json_each(v,'$.source_excerpt') x WHERE x.type='array')
           )) FROM bindings)
         ) FROM ticket",
    )?;
    let data: String = statement.query_row([id], |row| row.get(0))?;
    serde_json::from_str(&data).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
    })
}

impl Scope {
    #[cfg(test)]
    fn new(q: &Value, tasks: &[Value]) -> Self {
        Self::build(None, q, tasks, false, HashSet::new())
    }

    pub(crate) fn with_history(db: &Connection, q: &Value, tasks: &[Value]) -> Self {
        Self::build(Some(db), q, tasks, true, HashSet::new())
    }

    pub(crate) fn has_writing(db: &Connection, q: &Value, tasks: &[Value]) -> bool {
        Self::build(Some(db), q, tasks, false, HashSet::new()).any()
            || !prior_hashes(db, q).is_ok_and(|seen| seen.is_empty())
    }

    pub(crate) fn for_submission(
        db: &Connection,
        q: &Value,
        tasks: &[Value],
        cache_only: bool,
    ) -> Self {
        let Some(id) = q["id"].as_i64() else {
            return Self::with_history(db, q, tasks);
        };
        let Ok(known) = prior_hashes(db, q) else {
            return Self {
                all: true,
                ..Default::default()
            };
        };
        let mut scope = Self::build(Some(db), q, tasks, true, known);
        if !cache_only && !scope.snapshots.is_empty() {
            for p in items(&q["image_catalog"]) {
                if !scope.protects(p) {
                    continue;
                }
                let Some(digest) = scope.snapshot(p) else {
                    continue;
                };
                let owner = p["question_id"].as_i64().unwrap_or(id);
                for ticket in std::iter::once(id).chain((owner != id).then_some(owner)) {
                    if db
                        .execute(
                            "INSERT OR IGNORE INTO kv(key,value) VALUES (?1,?2)",
                            [format!("writing_snapshot:{ticket}:{digest}"), p["id"].to_string()],
                        )
                        .is_err()
                    {
                        scope.unresolved = true;
                        return scope;
                    }
                }
            }
        }
        scope
    }

    fn build(
        db: Option<&Connection>,
        q: &Value,
        tasks: &[Value],
        external: bool,
        known: HashSet<String>,
    ) -> Self {
        let all = truthy(&q["_writing_pending"])
            || is_writing(s(&q["kind"]))
            || writing_role(&q["reading"])
            || writing_role(&q["intent"]["reading"])
            || truthy(&q["context_plan"]["writing_units"])
            || truthy(&q["writing_sources"])
            || tasks.iter().any(task)
            || WRITING.is_match(&words(q));
        let mut scope = Self {
            all,
            ..Default::default()
        };
        let pages = items(&q["image_catalog"]);
        if all {
            if external {
                // Keep an old provider receipt from making a newly recognised
                // writing original eligible for an unrelated health probe.
                for p in pages {
                    let path = s(&p["image_path"]);
                    if !path.is_empty()
                        && (p["question_id"] == q["id"]
                            || prompt(s(&p["text"]))
                            || WRITING.is_match(s(&p["text"]))
                            || tasks.iter().filter(|t| task(t)).any(|t| {
                                items(&t["images"]).contains(&p["image_number"])
                                    || items(&t["writing_sources"]).iter().any(|src| {
                                        p["id"].is_i64() && (src == &p["id"] || src["id"] == p["id"])
                                    })
                            }))
                        && !scope.snapshots.contains_key(path)
                        && let Some(digest) = fingerprint(path)
                    {
                        scope.snapshots.insert(path.to_owned(), digest);
                    }
                }
            }
            return scope;
        }
        scope.pending(&q["context_plan"]);
        scope.pending(q);
        for page in pages {
            let raw = s(&page["text"]);
            if WRITING.is_match(raw) || prompt(raw) {
                scope.add(page);
                if let Some(id) = page["question_id"].as_i64() {
                    scope.mixed.insert(id);
                } else {
                    scope.all = true;
                }
            }
        }
        if scope.all {
            return scope;
        }
        scope.inherit(db, q["id"].as_i64(), pages);
        if external && (scope.any() || !known.is_empty()) {
            // Rebuild the hash set from current bytes. Direct IDs and paths
            // still protect originals even when an old digest was stale.
            scope.hashes = known;
            for page in pages {
                let path = s(&page["image_path"]);
                if !path.is_empty()
                    && !scope.snapshots.contains_key(path)
                    && let Some(digest) = fingerprint(path)
                {
                    scope.snapshots.insert(path.to_owned(), digest);
                }
            }
        }
        // Carry the restriction to crops and aliases in older catalogues.
        // A crop may precede its source, and another record may carry
        // only the crop hash. Reach the same closure in either order.
        loop {
            let size = scope.messages.len() + scope.paths.len() + scope.hashes.len();
            for page in pages {
                if scope.protects(page) {
                    scope.add(page);
                }
            }
            if scope.messages.len() + scope.paths.len() + scope.hashes.len() == size {
                break;
            }
        }
        // If a protected file is busy, another path could still alias it.
        // Continue with the local material and recheck on the next attempt.
        scope.unresolved = external && pages.iter().any(|page| {
            !s(&page["image_path"]).is_empty()
                && scope.protects(page)
                && scope.snapshot(page).is_none()
                && !db.is_some_and(|db| known_missing_history(db, q, page))
        });
        scope
    }

    fn pending(&mut self, ctx: &Value) {
        for field in [
            "writing_unchecked",
            "writing_inventory_fallback_ids",
            "writing_recheck_photos",
        ] {
            self.messages
                .extend(items(&ctx[field]).iter().filter_map(Value::as_i64));
        }
    }

    fn inherit(&mut self, db: Option<&Connection>, current: Option<i64>, pages: &[Value]) {
        let mut owners = HashMap::new();
        let mut batches = HashSet::new();
        for page in pages {
            for (key, owner) in LINKS {
                if let Some(id) = page[owner].as_i64() {
                    batches.insert(id);
                    if let Some(mid) = page[key].as_i64() {
                        owners.insert(mid, id);
                    }
                }
            }
        }
        if let Some(db) = db {
            // Some older crops name only a message. Resolve only those exact IDs.
            let missing: HashSet<_> = pages
                .iter()
                .flat_map(|p| [p["id"].as_i64(), p["crop_source_id"].as_i64()])
                .flatten()
                .filter(|mid| !owners.contains_key(mid))
                .collect();
            for mid in missing {
                match db.query_row("SELECT question_id FROM messages WHERE id=?1", [mid], |r| {
                    r.get::<_, i64>(0)
                }) {
                    Ok(id) => {
                        owners.insert(mid, id);
                        batches.insert(id);
                    }
                    Err(_) => {
                        self.messages.insert(mid);
                    }
                }
            }
            for id in batches {
                if current.is_some_and(|now| id >= now) {
                    continue;
                }
                match history(db, id) {
                    Ok(info) => self.remember(id, &info),
                    Err(_) => {
                        // A missing or corrupt record affects only its own batch.
                        self.failed.insert(id);
                    }
                }
            }
        }
        // Only direct bindings confer batch protection. Later alias expansion
        // protects identical images without pulling in unrelated orders.
        for (&mid, &id) in &owners {
            if self.messages.contains(&mid) {
                self.mixed.insert(id);
            }
        }
        for page in pages {
            for (key, owner) in LINKS {
                if page[owner].as_i64().is_none()
                    && let Some(mid) = page[key].as_i64()
                    && let Some(&id) = owners.get(&mid)
                    && self.inherits(id, page)
                {
                    self.messages.insert(mid);
                }
            }
        }
    }

    fn remember(&mut self, id: i64, info: &Value) {
        self.pending(info);
        if is_writing(s(&info["kind"])) || WRITING.is_match(s(&info["kind"])) {
            self.mixed.insert(id);
        }
        // Image numbers are local to the saved catalogue, never the current one.
        let photo = |n: &Value| {
            let i = usize::try_from(n.as_i64()?).ok()?.checked_sub(1)?;
            items(&info["catalog_ids"]).get(i)?.as_i64()
        };
        for entry in items(&info["bindings"]).iter().filter(|t| task(t)) {
            self.mixed.insert(id);
            self.mixed.extend(entry["origin"].as_i64());
            self.mixed.extend(entry["paired_question"].as_i64());
            self.messages.extend(entry["paired_photo"].as_i64());
            self.mixed.extend(
                items(&entry["writing_history"])
                    .iter()
                    .filter_map(Value::as_i64),
            );
            self.messages.extend(
                items(&entry["writing_sources"])
                    .iter()
                    .filter_map(Value::as_i64),
            );
            self.messages
                .extend(items(&entry["images"]).iter().filter_map(photo));
            for (key, source) in [
                ("prompt", "source_prompt"),
                ("draft", "source_draft"),
                ("prompt_excerpt", "source_excerpt"),
            ] {
                if truthy(&entry[source]) {
                    self.messages
                        .extend(items(&entry[source]).iter().filter_map(Value::as_i64));
                } else {
                    self.messages
                        .extend(items(&entry[key]).iter().filter_map(photo));
                }
            }
        }
    }

    fn add(&mut self, p: &Value) {
        for field in ["id", "crop_source_id"] {
            if let Some(id) = p[field].as_i64() {
                self.messages.insert(id);
            }
        }
        if let Some(path) = p["image_path"].as_str().filter(|p| !p.is_empty()) {
            if let Some(digest) = self.snapshots.get(path) {
                self.hashes.insert(digest.clone());
            }
            self.paths
                .insert(path.replace('/', "\\").to_ascii_lowercase());
        }
        // A stale saved digest must not attach a different objective page
        // to this one when the bytes of both are available.
        if self.snapshot(p).is_none() {
            for field in ["image_sha256", "original_sha256", "sha256"] {
                if let Some(hash) = p[field].as_str().filter(|h| !h.is_empty()) {
                    self.hashes.insert(hash.to_ascii_lowercase());
                }
            }
        }
    }
    fn inherits(&self, id: i64, page: &Value) -> bool {
        let raw = s(&page["text"]);
        self.failed.contains(&id)
            || self.mixed.contains(&id)
                && (!objective_override(raw) || WRITING.is_match(raw) || prompt(raw))
    }

    pub(crate) fn protects(&self, p: &Value) -> bool {
        self.all
            || LINKS.iter().any(|&(key, owner)| {
                p[key]
                    .as_i64()
                    .is_some_and(|mid| self.messages.contains(&mid))
                    || p[owner].as_i64().is_some_and(|id| self.inherits(id, p))
            })
            || !self.paths.is_empty()
                && self
                    .paths
                    .contains(&s(&p["image_path"]).replace('/', "\\").to_ascii_lowercase())
            || !self.hashes.is_empty()
                && match self.snapshot(p) {
                    Some(digest) => self.hashes.contains(digest),
                    None => ["image_sha256", "original_sha256", "sha256"]
                        .iter()
                        .any(|&k| self.hashes.contains(&s(&p[k]).to_ascii_lowercase())),
                }
    }
    pub(crate) fn snapshot(&self, page: &Value) -> Option<&str> {
        self.snapshots.get(s(&page["image_path"])).map(String::as_str)
    }

    /// A mixed page with an unresolved source stays eligible for local OCR.
    /// The actual bytes are checked again when opening a selected original.
    pub(crate) fn searchable(&self, page: &Value) -> bool {
        !self.any()
            || self.snapshot(page).is_some_and(|digest| self.permits_snapshot(page, digest))
    }

    pub(crate) fn permits_snapshot(&self, page: &Value, digest: &str) -> bool {
        !self.any()
            || !self.unresolved
                && !self.protects(page)
                && !self.hashes.contains(digest)
                && self.snapshot(page) == Some(digest)
    }

    pub(crate) fn any(&self) -> bool {
        self.all
            || !self.failed.is_empty()
            || !self.mixed.is_empty()
            || !self.messages.is_empty()
            || !self.paths.is_empty()
            || !self.hashes.is_empty()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn fs_ticket_095_a_new_writing_decision_protects_earlier_editions_and_survives_missing_history()
    {
        let dir = tempfile::tempdir().unwrap();
        let file = |n| dir.path().join(format!("synthetic-{n}.jpg"));
        for n in 1..=3 {
            std::fs::write(file(n), [if n == 3 { 7u8 } else { 3u8 }; 32]).unwrap();
        }
        let digest = fingerprint(file(1).to_str().unwrap()).unwrap();
        let store = crate::store::Store::open(std::path::Path::new(":memory:")).unwrap();
        let db = store.connection();
        db.execute("INSERT INTO questions(id,student,group_name,status,kind)VALUES (5,'s','g','SENT','读后续写')",[]).unwrap();
        let essay = json!({"id":1,"question_id":5,"image_path":file(1),"text":"读后续写"});
        let original = json!({"id":5,"reading":{"writing":true},"image_catalog":[essay]});
        let protected = Scope::for_submission(db, &original, &[], false);
        assert!(protected.any());
        assert!(!probe_allowed(db, 5, &digest));
        let text = "21. Why?\n22. When?\n23. Where?";
        let next = json!({"id":7,"image_catalog":[essay,{"id":2,"question_id":7,"image_path":file(2),"text":text},
                {"id":3,"question_id":7,"image_path":file(3),"text":text}]});
        for missing in [true, false] {
            if missing {
                std::fs::rename(file(1), file(4)).unwrap();
            } else {
                std::fs::write(file(1), [9u8; 32]).unwrap();
            }
            let scope = Scope::for_submission(db, &next, &[], true);
            for (p, allowed) in items(&next["image_catalog"])
                .iter()
                .zip([false, false, true])
            {
                assert_eq!(scope.searchable(p), allowed, "{missing}: {}", p["id"]);
            }
            assert!(recorded(db, 7).unwrap().is_empty());
        }
        let mut unknown = next.clone();
        unknown["image_catalog"][0]["id"] = 10.into();
        unknown["image_catalog"][0]["image_path"] = json!(file(10));
        let scope = Scope::for_submission(db, &unknown, &[], true);
        assert!(!scope.searchable(&unknown["image_catalog"][2]));
    }

    #[test]
    fn fs_ticket_093_verified_mixed_page_stays_private_across_attempts_and_replacement() {
        let dir = tempfile::tempdir().unwrap();
        let original = dir.path().join("source.jpg");
        let alias = dir.path().join("other.jpg");
        let reading = dir.path().join("independent.jpg");
        std::fs::write(&original, b"private").unwrap();
        std::fs::write(&alias, b"private").unwrap();
        std::fs::write(&reading, b"public").unwrap();
        let database = dir.path().join("temporary.db");
        let store = crate::store::Store::open(&database).unwrap();
        let db = store.connection();
        let print = "21. First?\n22. Second?\n23. Last?";
        let q = json!({"id":5,"image_catalog":[{"id":1,"question_id":5,"text":"读后续写","image_path":original},
        {"id":2,"question_id":5,"text":print,"image_path":alias},
        {"id":3,"question_id":5,"text":print,"image_path":reading}]});
        let digest = fingerprint(original.to_str().unwrap()).unwrap();
        let observe = Scope::for_submission(db, &q, &[], true);
        assert!(!observe.searchable(&q["image_catalog"][1]));
        assert!(recorded(db, 5).unwrap().is_empty());
        let admission = Scope::for_submission(db, &q, &[], false);
        assert!(!admission.searchable(&q["image_catalog"][1]));
        assert!(admission.searchable(&q["image_catalog"][2]));
        assert_eq!(recorded(db, 5).unwrap(), HashSet::from([digest.clone()]));
        assert!(!probe_allowed(db, 5, &digest));
        drop(store);
        std::fs::write(&original, b"replaced").unwrap();
        let store = crate::store::Store::open(&database).unwrap();
        let db = store.connection();
        let mut retry = q.clone();
        retry["image_catalog"].as_array_mut().unwrap().remove(0);
        let lookup = Scope::for_submission(db, &retry, &[], false);
        assert!(!lookup.searchable(&retry["image_catalog"][0]));
        assert!(lookup.searchable(&retry["image_catalog"][1]));
        assert!(Scope::has_writing(db, &retry, &[]));
        let latest = Scope::for_submission(db, &q, &[], false);
        assert!(!latest.searchable(&q["image_catalog"][1]));
        assert_eq!(recorded(db, 5).unwrap().len(), 2);
        assert!(recorded(db, 6).unwrap().is_empty());
    }

    #[test]
    fn fs_ticket_080_writing_pages_cover_drafts_history_and_crops() {
        let q = json!({"id":1,"reading":{"writing":false},"image_catalog":[
           {"question_id":1,"id":1,"text":"假定你是校报记者，请写一封信。","image_path":"a.png"},
           {"question_id":1,"id":2,"text":"","image_path":"b.png","original_sha256":"same-content"},
           {"question_id":0,"id":3,"text":"21. What is the headline?"},
           {"question_id":0,"id":4,"text":"21. What is the headline?","crop_source_id":2},
           {"question_id":0,"id":5,"image_path":"A.png"},
           {"question_id":0,"id":6,"image_sha256":"same-content"}
        ]});
        let scope = Scope::new(&q, &[]);
        let flags = items(&q["image_catalog"])
            .iter()
            .map(|p| scope.protects(p))
            .collect::<Vec<_>>();
        assert_eq!(flags, [true, true, false, true, true, true]);
        assert!(scope.any());
        let simple = json!({"reading":{"writing":false},"image_catalog":[{"id":3,"question_id":2,"text":"21. Which word? A. green B. blue"}]});
        assert!(!Scope::new(&simple, &[]).any());
    }
    #[test]
    fn fs_ticket_083_reversed_crops_and_objective_siblings_are_scoped() {
        let mut q = json!({"id":4,"image_catalog":[
            {"question_id":2,"id":1,"crop_source_id":2},
            {"question_id":3,"id":2,"image_sha256":"ABCD"},
            {"question_id":3,"id":3,"image_path":"C:/a/p.png","original_sha256":"abcd"},
            {"question_id":4,"id":4,"image_path":"c:\\A\\P.PNG","text":"56. First\n57. Next\n58. Last\n第四部分 读后续写"},
            {"question_id":4,"id":5,"text":"21. Why did she leave?\n22. When was this?\n23. What happened?"}
        ]});
        for _ in 0..2 {
            let scope = Scope::new(&q, &[]);
            for page in items(&q["image_catalog"]) {
                assert_eq!(scope.protects(page), page["id"] != 5);
            }
            q["image_catalog"].as_array_mut().unwrap().reverse();
        }
    }
    #[test]
    fn fs_ticket_084_history_binds_originals_sources_and_crops() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE questions(id INTEGER PRIMARY KEY,kind TEXT,plan TEXT,context_plan TEXT);
             CREATE TABLE messages(id INTEGER PRIMARY KEY,question_id INTEGER);
             INSERT INTO messages VALUES(11,1);
             INSERT INTO questions VALUES(1,'读后续写',NULL,NULL),(2,'阅读理解',NULL,NULL),
                 (3,'阅读理解',NULL,NULL),(4,'阅读理解',NULL,NULL),(5,'阅读理解',NULL,NULL);",
        )
        .unwrap();
        let ctx = json!({"catalog_ids":[32,31,20],"writing_units":[{
            "origin":2,"source_draft":[[31,"整页"]],"prompt":[[3,"下半"]]
        }]});
        let plan = json!([{"type":"阅读理解","images":[1]},
            {"type":"应用文","writing_sources":[{"id":40,"role":"draft"}]}]);
        db.execute(
            "UPDATE questions SET plan=?1,context_plan=?2 WHERE id=3",
            [plan.to_string(), ctx.to_string()],
        )
        .unwrap();
        let numbered = "21. First 22. Next 23. Last";
        let mut q = json!({"id":9,"image_catalog":[
            {"question_id":9,"id":90,"crop_source_id":51},
            {"question_id":5,"id":51,"image_path":"C:/sample/p.png"},
            {"question_id":5,"id":52,"image_path":"c:\\sample\\P.PNG","sha256":"AB"},
            {"question_id":3,"id":31,"original_sha256":"ab","text":numbered},
            {"question_id":3,"id":32,"text":numbered},
            {"question_id":2,"id":20,"text":numbered},
            {"question_id":2,"id":21,"text":"An unlabelled continuation."},
            {"question_id":4,"id":40,"text":numbered},
            {"question_id":1,"id":10,"text":"Once upon a time."},
            {"question_id":9,"id":91,"crop_source_id":11},
            {"question_id":9,"id":92,"image_number":3},
            {"question_id":5,"id":53}
        ]});
        for _ in 0..2 {
            let scope = Scope::with_history(&db, &q, &[]);
            for p in items(&q["image_catalog"]) {
                let id = p["id"].as_i64().unwrap();
                assert_eq!(scope.protects(p), !matches!(id, 32 | 53 | 92), "{id}");
            }
            q["image_catalog"].as_array_mut().unwrap().reverse();
        }
    }

    #[test]
    fn fs_ticket_085_mixed_siblings_and_history_errors_stay_scoped() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE questions(id INTEGER PRIMARY KEY,kind TEXT,plan TEXT,context_plan TEXT);
             INSERT INTO questions VALUES(1,'阅读理解',NULL,'{'),(2,'阅读理解',NULL,NULL),
                 (8,'应用文',NULL,NULL);",
        )
        .unwrap();
        let q = json!({"id":8,"reading":{"writing":false},"image_catalog":[
            {"question_id":8,"id":80,"text":"21. First 22. Next 23. Last 第四部分 写作"},
            {"question_id":8,"id":81,"text":"The wind blew all night."},
            {"question_id":8,"id":82,"text":""},
            {"question_id":8,"id":83,"text":"21. First 22. Next 23. Last"},
            {"question_id":8,"id":84,"text":"A. red B. blue C. green"},
            {"question_id":8,"image_path":"old.png","text":"An unnumbered draft."},
            {"question_id":1,"id":10,"text":"21. First 22. Next 23. Last"},
            {"question_id":2,"id":20,"text":"Other material"},
            {"question_id":2,"id":21,"crop_source_id":10},
            {"question_id":3,"id":30,"text":"Missing ticket"}
        ]});
        let plain = Scope::new(&q, &[]);
        let scope = Scope::with_history(&db, &q, &[]);
        for p in items(&q["image_catalog"]) {
            let Some(id) = p["id"].as_i64() else {
                assert!(plain.protects(p) && scope.protects(p));
                continue;
            };
            assert_eq!(plain.protects(p), matches!(id, 80..=82), "{id}");
            assert_eq!(
                scope.protects(p),
                matches!(id, 10 | 21 | 30 | 80..=82),
                "{id}"
            );
        }
    }

    #[test]
    fn fs_ticket_081_mixed_task_and_declined_writing_intent_do_not_authorize_uploads() {
        let page = json!({"id":8,"question_id":4,"text":"21. The fox\n22. The tree\n23. The sun\n第四部分 写作"});
        let q = json!({"reading":{"writing":false},"image_catalog":[page]});
        assert!(Scope::new(&q, &[]).protects(&page));
        for evidence in [
            json!({"reading":{"part_roles":{"2":"writing"}}}),
            json!({"intent":{"reading":{"draft_language_review":true}}}),
            json!({"_writing_pending":true}),
            json!({"context_plan":{"writing_units":[{"source_draft":[[8,"整页"]]}]}}),
        ] {
            assert!(Scope::new(&evidence, &[]).protects(&page));
        }
        for t in [
            json!({"type":"应用文"}),
            json!({"writing_sources":[{"id":8}]}),
            json!({"unit":{"prompt":[[2,"上面"]]}}),
        ] {
            assert!(Scope::new(&json!({}), &[json!({"type":"阅读理解"}), t]).protects(&page));
        }
    }
}
