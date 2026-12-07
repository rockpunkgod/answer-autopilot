//! Worker integration checks accept a disposable database and the private replay window class only.
#[cfg(all(windows, feature = "native-ocr"))]
fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    use answer_autopilot::{
        config::Settings,
        cursor::{
            desktop::DesktopWindow, kernel, navigation::NativeNavigation, queue, reader::Reader,
            wecom::Window, writing_followup as follow,
        },
        store::{Store, rows},
    };
    use answer_vision::{detector::PageOcr, writing::same};
    use serde_json::{Value, json};
    use std::{
        io::{BufRead, Write},
        path::Path,
        sync::{
            Arc, Mutex,
            atomic::{AtomicBool, Ordering},
        },
        time::Duration,
    };
    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    let mut ocr = None;
    let mut engine = Reader::default();
    let s = |v: &Value| v.as_str().unwrap_or("").to_owned();
    for line in std::io::stdin().lock().lines() {
        let v: Value = serde_json::from_str(&line?)?;
        let root = Path::new(v["dir"].as_str().unwrap());
        if !root.join("test-owned").is_file() {
            return Err("private home required".into());
        }
        let time = v["epoch"].as_f64().unwrap_or(0.);
        let at = s(&v["at"]);
        let mut st = Settings::load(root);
        if let Some(c) = v["settings"].as_object() {
            st.values.extend(c.clone())
        }
        let mut store = Store::open(&root.join("autopilot.db"))?;
        let db = store.connection_mut();
        let row = rows(db, "SELECT * FROM questions WHERE id=?", [v["id"].as_i64()])?
            .into_iter()
            .next()
            .unwrap_or(Value::Null);
        let ans = match v["op"].as_str().unwrap_or("") {
            "known" => json!(follow::queue_known_repair(
                db,
                &row,
                &serde_json::from_str(&s(&row["context_plan"])).unwrap_or(Value::Null),
                &st,
                &at,
                time
            )?),
            "unchecked" => json!(follow::queue_unchecked(
                db,
                &row,
                &v["wanted"],
                v["acked"].as_f64().unwrap_or(time),
                &at,
                time
            )?),
            "delivered" => json!(follow::delivered_essay(db, &row, &v["unit"])?),
            "same" => {
                let p = rows(
                    db,
                    "SELECT * FROM messages WHERE id=?",
                    [v["prompt"].as_i64()],
                )?
                .pop()
                .unwrap();
                let d = rows(
                    db,
                    "SELECT * FROM messages WHERE id=?",
                    [v["draft"].as_i64()],
                )?
                .pop()
                .unwrap();
                let kind = s(&v["kind"]);
                let prompt = s(&p["text"]);
                let draft = s(&d["text"]);
                let yes = same::same_essay(&kind, &prompt, &draft);
                json!([
                    yes,
                    same::draft_evidence(&kind, &prompt, &d) && yes == Some(true)
                ])
            }
            "paused" => json!(kernel::paused(db, time)?),
            "deadline" => {
                kernel::watch_deadlines(db, &st, time)?;
                Value::Null
            }
            "send_failure" => {
                kernel::send_failed(db, &row, &s(&v["error"]), time)?;
                Value::Null
            }
            "plan" => {
                let names = v["groups"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(s)
                    .collect::<Vec<_>>();
                if let Some(note) = v["note"].as_str() {
                    engine.notify(&s(&v["group"]), note, v["urgent"] == true, time)
                }
                let jobs = engine.ready(db, &st, time, v["on"] == true)?;
                let q = queue::schedule(
                    db,
                    &names,
                    time,
                    st.values["answer_delay_seconds"].as_f64().unwrap_or(0.),
                    true,
                )?;
                json!(kernel::select_job(&jobs, &q.ready, &Default::default()).map(|r| r.0))
            }
            "private_group" => {
                let id = v["handle"].as_i64().ok_or("missing private HWND")?;
                let mut class = [0u16; 255];
                let n = unsafe {
                    windows_sys::Win32::UI::WindowsAndMessaging::GetClassNameW(
                        id as *mut _,
                        class.as_mut_ptr(),
                        255,
                    )
                };
                if n <= 0
                    || String::from_utf16_lossy(&class[..n as usize])
                        != "AnswerRustPrivateMessageReplay"
                {
                    return Err("private window required".into());
                }
                let o = if let Some(ocr) = &ocr {
                    Arc::clone(ocr)
                } else {
                    let val = Arc::new(Mutex::new(PageOcr::open(
                        Path::new(&s(&v["dll"])),
                        Path::new(&s(&v["models"])),
                    )?));
                    ocr = Some(val.clone());
                    val
                };
                let g = s(&v["group"]);
                let mut d = DesktopWindow::new(Window::fixed(id as isize), o, vec![g.clone()]);
                let mut nav = NativeNavigation::new(
                    s(&st.values["read_cursor_mode"]),
                    root.join("empty-cache"),
                    72,
                    Some(root.join("autopilot.db")),
                );
                if st.values["local_intent_enabled"] != false {
                    return Err("offline reader required".into());
                }
                let mut rdr = Reader::default();
                let stop = AtomicBool::new(false);
                for _ in 0..2 {
                    rdr.read_group(db, &mut d, &mut nav, &st, &g, &stop)?;
                }
                json!({"messages":rows(db,"SELECT side,sender,kind,fingerprint,role FROM messages ORDER BY id",[])?, "boundary":store.get(&format!("read_boundary:{g}"))?})
            }
            "paused_run" => {
                let actual = Settings::load(root);
                if store.get("paused")? != Some(json!(true)) {
                    return Err("isolated worker must be paused".into());
                }
                drop(store);
                if actual.values["writing_vision"] != false
                    || actual.values["archive_enabled"] != false
                {
                    return Err("external operations must be disabled".into());
                }
                let z = Arc::new(AtomicBool::new(false));
                let stop = z.clone();
                let timer = std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(650));
                    stop.store(true, Ordering::Release)
                });
                kernel::run(root, z, |_, _, _| {
                    Err("unexpected model tick in a paused worker".into())
                })?;
                timer.join().unwrap();
                json!(root.join("heartbeat").is_file())
            }
            _ => return Err("unknown private operation".into()),
        };
        serde_json::to_writer(&mut out, &ans)?;
        writeln!(out)?;
        out.flush()?;
    }
    Ok(())
}
#[cfg(not(all(windows, feature = "native-ocr")))]
fn main() {
    panic!("requires native-ocr on Windows")
}
