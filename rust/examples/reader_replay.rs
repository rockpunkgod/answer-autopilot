//! Compare native reading decisions in private SQLite copies. No window object, network provider or send operation.
#[cfg(all(windows, feature = "native-ocr"))]
mod replay {
    use answer_autopilot::{
        config::Settings,
        cursor::{
            cases::CaseRecorder,
            chat::ChatMessage,
            delivery::Result,
            documents,
            navigation::BottomEvidence,
            read_anchor,
            reader::{
                self,
                history::{self, History, Older},
                sequence::{Bubble, records, wrap},
            },
            reader_data::{self, Material},
            reader_roles,
        },
        store::Store,
    };
    use rusqlite::Connection;
    use serde_json::{Value, json};
    use std::{
        collections::HashMap,
        io::{BufRead, Write},
        path::Path,
    };
    type Any = Box<dyn std::error::Error + Send + Sync>;
    fn s<'a>(v: &'a Value, k: &str) -> &'a str {
        v[k].as_str().unwrap_or_default()
    }
    fn list(v: &Value) -> &[Value] {
        v.as_array().map(Vec::as_slice).unwrap_or_default()
    }
    fn tag(v: &str) -> &'static str {
        match v {
            "left" => "left",
            "right" => "right",
            "center" => "center",
            "text" => "text",
            "image" => "image",
            "record" => "record",
            "name" => "name",
            "other" => "other",
            _ => "",
        }
    }
    fn bubbles(v: &Value, page: usize) -> Vec<Bubble> {
        wrap(
            list(v)
                .iter()
                .map(|q| {
                    let y = q["y"].as_i64().unwrap_or(0) as i32;
                    let bounds =
                        serde_json::from_value(q["box"].clone()).unwrap_or([0, y, 100, y + 22]);
                    ChatMessage {
                        side: tag(s(q, "side")),
                        kind: tag(s(q, "kind")),
                        text: s(q, "text").into(),
                        sender: s(q, "sender").into(),
                        fingerprint: s(q, "fingerprint").into(),
                        bounds,
                        cut: q["cut"] == true,
                        sender_cut: q["sender_cut"] == true,
                        extra: q.get("extra").cloned().unwrap_or_else(|| json!({})),
                        thumb: q["thumb"]
                            .as_str()
                            .and_then(|v| answer_vision::photos::load(Path::new(v)).ok()),
                    }
                })
                .collect(),
            page,
        )
    }
    struct Frames<'a> {
        pages: &'a [Value],
        i: usize,
        at: &'a str,
        edge: Option<image::RgbImage>,
    }
    impl History for Frames<'_> {
        fn next(&mut self) -> Result<Option<Older>> {
            if let Some(v) = self.pages.get(self.i) {
                self.i += 1;
                Ok(Some(Older {
                    rows: bubbles(&v["rows"], self.i),
                    shift: v["shift"].as_i64().map(|v| v as i32),
                    apart: v["apart"] == true,
                    at: self.at.into(),
                }))
            } else {
                Ok(None)
            }
        }
        fn restore(&mut self) -> Result<()> {
            self.i = 0;
            Ok(())
        }
        fn clip(&mut self) -> Result<Option<image::RgbImage>> {
            Ok(self.edge.clone())
        }
        fn cases(&mut self) -> Option<&mut CaseRecorder> {
            None
        }
    }
    struct Source<'a>(&'a [Value]);
    impl Material for Source<'_> {
        fn photo(&mut self, _: &Connection, i: usize) -> Result<(String, Option<String>)> {
            let m = &self.0[i];
            Ok((
                s(m, "text").to_owned(),
                m["image_path"].as_str().map(str::to_owned),
            ))
        }
        fn save_thumb(&mut self, _: usize, _: i64) {}
        fn teacher_ack(&mut self, _: &str) -> Option<bool> {
            None
        }
    }
    pub fn run() -> std::result::Result<(), Any> {
        let mut out = std::io::BufWriter::new(std::io::stdout().lock());
        let mut memories = HashMap::new();
        for line in std::io::stdin().lock().lines() {
            let v: Value = serde_json::from_str(&line?)?;
            let mut changes = read_anchor::Changes::default();
            let at = s(&v, "at");
            let g = s(&v, "group");
            let when = v["epoch"].as_f64().unwrap_or(0.);
            let view = list(&v["view"]);
            let answer = match s(&v, "op") {
                "documents" => {
                    let p = Path::new(s(&v, "cache"));
                    let info = documents::card(s(&v, "card"));
                    let path = info.as_ref().and_then(|i| documents::find(p, i, when));
                    let text = info.as_ref().map(|i| documents::message_text(i, p, when));
                    json!({"info":info,"file":path.map(|p|p.to_string_lossy().into_owned()),"text":text,"unresolved":text.and_then(|t|documents::unresolved(&t))})
                }
                "anchor" => {
                    let a = read_anchor::anchor(
                        view,
                        list(&v["tail"]),
                        at,
                        s(&v, "ack"),
                        v["single"] == true,
                        v["context"] == true,
                        &mut changes,
                    );
                    json!([a, changes.recalled, changes.reloaded])
                }
                "join" => {
                    let prior = bubbles(&v["newer"], 0);
                    let old = bubbles(&v["older"], 1);
                    let shift = v["shift"].as_i64().map(|v| v as i32);
                    let a = if v["fresh"] == true {
                        reader::sequence::fresh_join(old, &prior, &prior, shift)
                    } else {
                        Some(reader::sequence::join(old, &prior, shift))
                    };
                    json!([a.map(|x| records(&x)), records(&prior)])
                }
                cmd => {
                    let root = Path::new(s(&v, "dir"));
                    if !root.join("test-owned").is_file() {
                        return Err("private database required".into());
                    }
                    let mut store = Store::open(&root.join("rust.db"))?;
                    let db = store.connection_mut();
                    let mut st = Settings::load(root);
                    if let Some(config) = v["settings"].as_object() {
                        st.values.extend(config.clone())
                    }
                    let memory = memories
                        .entry(root.to_path_buf())
                        .or_insert_with(reader_roles::TeacherMemory::default);
                    match cmd {
                        "view" => {
                            let r = bubbles(&v["view"], 0);
                            let group = v["group_state"].clone();
                            let latest = history::Request {
                                st: &st,
                                group: g,
                                latest: &r,
                                at,
                                epoch: when,
                                expected: v["expected"].as_u64().unwrap_or(0) as usize,
                                signature: s(&v, "signature"),
                                bottom: BottomEvidence {
                                    stable: true,
                                    confirmed: v["bottom"] == true,
                                    jump: false,
                                    gap: Some(20),
                                    rounds: 1,
                                },
                                saved: &v["saved"],
                                previous: v["previous"].as_u64().unwrap_or(0) as u8,
                                group_state: &group,
                            };
                            let mut frames = Frames {
                                pages: list(&v["older"]),
                                i: 0,
                                at,
                                edge: v["edge"]
                                    .as_str()
                                    .and_then(|p| answer_vision::photos::load(Path::new(p)).ok()),
                            };
                            match history::view(db, &latest, &mut frames, &mut changes) {
                                Ok((rows, first)) => json!({"first":first,"rows":records(&rows)}),
                                Err(e) => json!({"error":e.to_string()}),
                            }
                        }
                        "ingest" => {
                            let mut src = Source(view);
                            let replay = reader_data::ingest(
                                db,
                                memory,
                                &st,
                                g,
                                view,
                                v["first"] == true,
                                at,
                                when,
                                &mut src,
                                &mut changes,
                            )?;
                            json!(replay)
                        }
                        "canonical" => {
                            let mut result = vec![];
                            for x in list(&v["names"]) {
                                result.push(reader_roles::canonical(
                                    db,
                                    g,
                                    x[0].as_str().unwrap_or(""),
                                    x[1] == true,
                                )?)
                            }
                            json!(result)
                        }
                        "teacher" => json!(memory.reply(
                            db,
                            g,
                            s(&v, "text"),
                            &v["quote"],
                            v["ack"].as_bool(),
                            when,
                            at
                        )?),
                        "reset" => {
                            reader_data::reset(db, g, view, &v["request"], at)?;
                            Value::Null
                        }
                        "recalled" => {
                            changes.recalled = serde_json::from_value(v["recalled"].clone())?;
                            changes.reloaded = serde_json::from_value(v["reloaded"].clone())?;
                            reader_data::apply_changes(db, g, &changes, at, when)?;
                            Value::Null
                        }
                        "schedule" => {
                            let mut engine = reader::Reader::default();
                            let mut runs = vec![];
                            for step in list(&v["steps"]) {
                                if let Some(n) = step["unread"].as_u64() {
                                    reader::Reader::note_unread(db, g, n as u32, when)?
                                }
                                let t = step["time"].as_f64().unwrap_or(when);
                                if let Some(note) = step["note"].as_str() {
                                    engine.notify(g, note, step["urgent"] == true, t)
                                }
                                runs.push(
                                    engine
                                        .ready(db, &st, t)?
                                        .into_iter()
                                        .map(|j| (j.name, j.priority))
                                        .collect::<Vec<_>>(),
                                )
                            }
                            json!(runs)
                        }
                        _ => return Err("unexpected reading replay operation".into()),
                    }
                }
            };
            serde_json::to_writer(&mut out, &answer)?;
            writeln!(out)?;
            out.flush()?;
        }
        Ok(())
    }
}
#[cfg(all(windows, feature = "native-ocr"))]
fn main() -> std::result::Result<(), Box<dyn std::error::Error + Send + Sync>> {
    replay::run()
}
#[cfg(not(all(windows, feature = "native-ocr")))]
fn main() {
    panic!("requires native-ocr on Windows")
}
