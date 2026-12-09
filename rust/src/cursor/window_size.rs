//! Window geometry notices share one rate limit across groups and reader processes.
use super::{delivery::Result, ledger, reader_roles::notice};
use rusqlite::{Connection, Transaction, TransactionBehavior};
use serde_json::{Value, json};

const KEY: &str = "chat_window_size";
const REMINDER_SECONDS: f64 = 3600.;

fn due(previous: &Value, small: bool, now: f64) -> bool {
    let was_small = previous["small"] == true;
    if small {
        !was_small
            || previous["warned_at"]
                .as_f64()
                .is_none_or(|at| now - at >= REMINDER_SECONDS)
    } else {
        was_small
    }
}

pub fn observe(
    db: &Connection,
    size: (u32, u32),
    minimum: (u32, u32),
    at: &str,
    now: f64,
) -> Result<()> {
    let (width, height) = size;
    let small = width < minimum.0 || height < minimum.1;
    if !due(&ledger::kv(db, KEY)?.unwrap_or_default(), small, now) {
        return Ok(());
    }
    // Recheck under the write lock; multiple group readers can observe the same window.
    let tx = Transaction::new_unchecked(db, TransactionBehavior::Immediate)?;
    if due(&ledger::kv(&tx, KEY)?.unwrap_or_default(), small, now) {
        if small {
            notice(
                &tx,
                "",
                None,
                at,
                "WARN",
                &format!(
                    "企业微信窗口太小（聊天区 {width}×{height}），长消息会读不全，请把窗口最大化"
                ),
            )?;
        } else {
            notice(
                &tx,
                "",
                None,
                at,
                "INFO",
                &format!("企业微信窗口尺寸已恢复（聊天区 {width}×{height}）"),
            )?;
        }
        ledger::put(&tx, KEY, &json!({"small":small,"warned_at":now}))?;
    }
    tx.commit()?;
    Ok(())
}
