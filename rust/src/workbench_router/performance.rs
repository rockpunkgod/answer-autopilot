//! Performance checks are an operator pause, independent of the phone lease.
//! Keep the original pause state across refreshes and worker restarts.
use super::{Result, Runtime, bad, event, put};
use crate::{config::truthy, cursor::ledger::kv};
use rusqlite::{Connection, Transaction, TransactionBehavior};
use serde_json::{Value, json};

pub(crate) const KEY: &str = "performance_check";
pub(crate) const ACTIVITY: &str = "绩效核对中，企微窗口已让出";
pub(crate) const EPOCH: &str = "window:interruption";

// A quick take and release may both happen while the reader waits for OCR.
pub(super) fn interrupt(tx: &Transaction<'_>) -> rusqlite::Result<u64> {
    let next = kv(tx, EPOCH)?
        .and_then(|v| v.as_u64())
        .unwrap_or_default()
        .wrapping_add(1);
    put(tx, EPOCH, &json!(next))?;
    Ok(next)
}

pub(super) fn check(db: &mut Connection, body: &Value, rt: &Runtime) -> Result<()> {
    let enabled = body["enabled"]
        .as_bool()
        .ok_or_else(|| bad("请明确进入或结束绩效核对"))?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let current = kv(&tx, KEY)?;
    if current.is_some() == enabled {
        return Ok(());
    }
    let message = if let Some(prev) = current {
        if body["id"] != prev["id"] {
            return Err(bad("绩效核对已更新，请刷新后再结束"));
        }
        let was_paused = prev["was_paused"]
            .as_bool()
            .ok_or_else(|| bad("核对前的暂停状态无法读取"))?;
        put(&tx, "paused", &json!(was_paused))?;
        tx.execute("DELETE FROM kv WHERE key=?", [KEY])?;
        if was_paused {
            "已结束绩效核对，保留原来的暂停状态"
        } else {
            "已结束绩效核对，恢复自动调度"
        }
    } else {
        let prior = kv(&tx, "paused")?.as_ref().is_some_and(truthy);
        let id = interrupt(&tx)?;
        put(
            &tx,
            KEY,
            &json!({"id":id,"was_paused":prior,"started_at":super::stamp(rt)}),
        )?;
        put(&tx, "paused", &json!(true))?;
        "已进入绩效核对，当前操作收尾后暂停自动处理"
    };
    event(&tx, rt, message, None, None)?;
    tx.commit()?;
    Ok(())
}

pub fn manual(db: &mut Connection, paused: bool, rt: Option<&Runtime>) -> Result<()> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if kv(&tx, KEY)?.is_some() {
        return Err(bad("请先在工作台结束绩效核对"));
    }
    if paused {
        interrupt(&tx)?;
    }
    put(&tx, "paused", &json!(paused))?;
    if let Some(rt) = rt {
        event(
            &tx,
            rt,
            if paused {
                "已暂停全部"
            } else {
                "已恢复运行"
            },
            None,
            None,
        )?;
    }
    tx.commit()?;
    Ok(())
}
