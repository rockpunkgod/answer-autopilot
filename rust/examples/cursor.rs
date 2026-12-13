//! Offline adapter for receipt, fingerprint, and cursor replay on a disposable DB copy.
use answer_autopilot::cursor::{
    fingerprint as f, journal as j,
    ledger::{self, Receipt},
    locator, queue,
};
use rusqlite::{Connection, TransactionBehavior};
use serde_json::{Value, json};
use std::io::{self, BufRead, Write};
use std::path::Path;

fn run(db: &mut Connection, v: &Value) -> Result<Value, Box<dyn std::error::Error>> {
    let s = |k: &str| v[k].as_str().unwrap_or_default();
    let a = s("a");
    let b = s("b");
    Ok(match s("op") {
        "state" => answer_autopilot::cursor::state::from_dict(&v["state"]),
        "legacy" => answer_autopilot::cursor::state::from_legacy(
            &v["saved"],
            v["tail"].as_array().map(Vec::as_slice).unwrap_or_default(),
        ),
        "captured" => answer_autopilot::cursor::state::captured(
            v["view"].as_array().unwrap(),
            s("now"),
            v["ledger"].as_array().unwrap(),
        ),
        "schedule" | "next_job" | "next_due" | "yielded" => {
            let groups: Vec<String> =
                serde_json::from_value(v.get("groups").cloned().unwrap_or_else(|| json!([])))?;
            let now = v["epoch"].as_f64().ok_or("epoch")?;
            let delay = v["delay"].as_f64().unwrap_or(300.0);
            match s("op") {
                "schedule" => {
                    let out = queue::schedule(db, &groups, now, delay, v["summary"] == true)?;
                    json!([out.ready, out.due])
                }
                "next_due" => json!(queue::next_due(db, &groups, now, delay)?),
                "next_job" => json!(queue::next_job(db, &groups, now, delay)?),
                _ => {
                    queue::yielded(db, s("group"), v["interval"].as_f64().unwrap_or(0.0), now)?;
                    Value::Null
                }
            }
        }
        "prepare" => {
            let frozen: Option<Vec<String>> = serde_json::from_value(v["freeze"].clone())?;
            json!(j::prepare(
                db,
                &v["row"],
                &j::Intent {
                    kind: s("kind"),
                    text: s("text"),
                    before: &v["before"],
                    posted: v["posted"] == true,
                    retry_draft: v["retry_draft"].as_str(),
                    freeze: frozen.as_deref(),
                    epoch: v["epoch"].as_f64().ok_or("epoch")?,
                    iso: s("at")
                }
            )?)
        }
        "typed" | "submitting" => {
            let stage = if s("op") == "typed" {
                j::Advance::Typed
            } else {
                j::Advance::Submitting(v["draft_digest"].as_str().map(str::to_owned))
            };
            match j::advance(db, v["q"].as_i64().ok_or("q")?, &v["pending"], stage)? {
                j::AdvanceResult::Updated(pending) => pending,
                j::AdvanceResult::Withdrawn(status) => json!({"withdrawn":status}),
            }
        }
        "confirm" => {
            let pending = &v["pending"];
            if !matches!(pending["kind"].as_str(), Some("answer" | "ack"))
                || pending["text"].as_str().is_none_or(str::is_empty)
                || pending["index"].as_u64().is_none()
            {
                return Err("confirm requires the pending checkpoint returned by prepare or submitting".into());
            }
            json!(format!(
                "{:?}",
                j::confirm_at(
                    db,
                    &v["row"],
                    pending,
                    v["clicked"].as_bool().unwrap_or(false),
                    s("at"),
                    v["epoch"].as_f64().ok_or("epoch")?
                )?
            ))
        }
        "settle" => json!(format!(
            "{:?}",
            j::settle(
                db,
                v["q"].as_i64().ok_or("q")?,
                &v["pending"],
                v["observed"].as_bool(),
                v["reader"] == true,
                v["epoch"].as_f64().ok_or("epoch")?
            )?
        )),
        "timestamp" => json!(ledger::event_timestamp_value(&v["value"])),
        "keys" => json!([f::text_key(a), f::norm_name(a), f::plain(a)]),
        "pair" => json!([
            f::similar(a, b),
            f::shared_run(a, b),
            f::hamming(a, b),
            f::covered(a, b),
            f::covers(a, b),
            f::quote_variant(a, b, 0.8, 0.88),
            f::same(&v["first"], &v["second"], 0.8, 0.88),
            f::receipt_match(&v["first"], b),
            f::ledger_covers(&v["first"], &v["entry"])
        ]),
        "locate" => locator::locate(
            v["view"].as_array().ok_or("view")?,
            &v["state"],
            v["ledger"].as_array().ok_or("ledger")?,
            s("ack"),
            v["bottom"].as_bool().unwrap_or(true),
            s("now"),
            v["hours"].as_f64().unwrap_or(3.0),
        ),
        "clocks" => {
            let mut rows = v["view"].as_array().ok_or("view")?.clone();
            locator::annotate_clocks(&mut rows, s("now"));
            json!(rows)
        }
        "clock" => json!(locator::clock_time(a, b)),
        "answers" => {
            let ids: Option<Vec<i64>> = serde_json::from_value(v["ids"].clone())?;
            json!(ledger::answers_before_value(
                db,
                s("group"),
                &v["until"],
                ids.as_deref(),
                v["through"].as_i64()
            )?)
        }
        "recent" => json!(ledger::recent(
            db,
            s("group"),
            v["n"].as_i64().unwrap_or(60)
        )?),
        "append" => {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let id = ledger::append_at(
                &tx,
                &Receipt {
                    group: s("group"),
                    text: s("text"),
                    question_id: v["question_id"].as_i64(),
                    index: v["index"].as_i64(),
                    kind: s("kind"),
                },
                s("at"),
            )?;
            if v["rollback"] == true {
                tx.rollback()?;
            } else {
                tx.commit()?;
            }
            json!(id)
        }
        _ => return Err("unknown operation".into()),
    })
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let arg = std::env::args()
        .nth(1)
        .ok_or("path to disposable database copy required")?;
    let path = Path::new(&arg);
    let mut db = Connection::open(path)?;
    let mut out = io::BufWriter::new(io::stdout().lock());
    for line in io::stdin().lock().lines() {
        let input: Value = serde_json::from_str(&line?)?;
        if input["op"] == "reopen" {
            drop(db);
            db = Connection::open(path)?;
            writeln!(out, "null")?;
        } else {
            serde_json::to_writer(&mut out, &run(&mut db, &input)?)?;
            out.write_all(b"\n")?;
        }
        out.flush()?;
    }
    Ok(())
}
