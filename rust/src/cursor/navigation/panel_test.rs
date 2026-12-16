use super::*;
use crate::cursor::{chat::ChatMessage, controls::Rect, fingerprint::text_key};
use serde_json::json;

#[test]
fn fs_read_134_only_slow_initial_intake_can_give_delivery_a_turn() {
    let mut checked = 0;
    let mut pending = || {
        checked += 1;
        Ok(true)
    };
    let mut due: Option<&mut dyn FnMut() -> Result<bool>> = Some(&mut pending);
    assert!(!yield_initial_read(true, true, 2, &mut due).unwrap());
    assert!(!yield_initial_read(false, false, 2, &mut due).unwrap());
    assert!(!yield_initial_read(false, true, 25, &mut due).unwrap());
    let rounds = (1..=25)
        .find(|&round| yield_initial_read(false, true, round, &mut due).unwrap());
    assert_eq!(rounds, Some(2));
    assert_eq!(checked, 1);
    for round in 1..=25 {
        assert!(!yield_initial_read(false, true, round, &mut None).unwrap());
        assert!(!yield_initial_read(false, true, round, &mut Some(&mut || Ok(false))).unwrap());
    }
}

#[test]
fn fs_delivery_064_recall_notice_under_the_last_bubble_is_the_bottom_row() {
    // AA-181: a recall notice under the last bubble is the bottom row. Measured
    // from the bubble above it, the gap was over 60 and every send waited.
    let row = |side, kind, text: &str, y| ChatMessage {
        side,
        kind,
        sender: if side == "left" { "乙".into() } else { String::new() },
        sender_cut: false,
        cut: false,
        bounds: [35, y, 360, y + 30],
        text: text.into(),
        fingerprint: text_key(text),
        extra: json!({}),
        thumb: None,
    };
    let mut chat = ParsedChat {
        chat: Rect {
            left: 0,
            top: 0,
            right: 400,
            bottom: 270,
        },
        messages: vec![
            row("left", "text", "请问这个选项的原因", 100),
            row("right", "text", "＠乙 收到", 160),
            row("center", "text", "你撤回了一条消息", 200),
        ],
        jump: false,
        unread_above: None,
    };
    assert_eq!(chat.bottom_gap(270, 1.), Some(40));
    chat.messages.pop();
    assert_eq!(chat.bottom_gap(270, 1.), Some(80));
    // A name row alone never stands for the bottom.
    chat.messages.push(row("left", "name", "乙", 230));
    assert_eq!(chat.bottom_gap(270, 1.), Some(80));
}

struct Replay(ParsedChat);

impl Pages for Replay {
    fn page(&mut self, index: usize) -> Result<Option<ChatPage>> {
        Ok((index == 0).then(|| self.0.receipt_page()))
    }

    fn content_shift(&mut self, _: usize, _: usize) -> Result<Option<i32>> {
        Ok(None)
    }
}

#[test]
fn fs_delivery_028_empty_panel_measures_bottom_but_does_not_hide_short_ack() {
    const BODY: &str = "＠乙 收到";
    let store = crate::store::Store::open(std::path::Path::new(":memory:")).unwrap();
    let db = store.connection();
    let row = |side, kind, sender: &str, text: &str, y| ChatMessage {
        side,
        kind,
        sender: sender.into(),
        sender_cut: false,
        cut: false,
        bounds: [35, y, 360, y + 30],
        text: text.into(),
        fingerprint: text_key(text),
        extra: json!({}),
        thumb: None,
    };
    let panel = row("center", "empty_code_panel", "", "1", 200);
    let question = row("left", "text", "乙", "请问这个选项的原因", 140);
    let mut source = Replay(ParsedChat {
        chat: Rect {
            left: 0,
            top: 0,
            right: 400,
            bottom: 270,
        },
        messages: vec![
            row("right", "text", "", "这是之前的完整讲解和具体步骤", 50),
            row("center", "text", "", "08:29", 95),
            question,
            panel,
        ],
        jump: false,
        unread_above: None,
    });
    assert_eq!(source.0.bottom_gap(270, 1.), Some(40));
    let page = source.0.receipt_page();
    assert_eq!(page.rows.len(), 3);
    assert_eq!(page.rows[1]["text"], "08:29");
    let before = receipts::capture_boundary(db, "练习群", &page).unwrap();
    let intent = json!({"kind":"ack","phase":"submitting","text":BODY,"at":1700000000.0,
        "reader_after_id":0,"before":before});
    db.execute("INSERT INTO questions(id,group_name,student,status,ack_state) VALUES(1,'练习群','乙','READY','DUE')",[]).unwrap();
    db.execute(
        "INSERT INTO kv(key,value) VALUES('delivery_pending:1',?)",
        [intent.to_string()],
    )
    .unwrap();
    let find = |source: &mut Replay| {
        receipts::find_sent(db, "练习群", source, BODY, 12)
            .unwrap()
            .receipt
    };
    assert_eq!(find(&mut source), None);
    source.0.messages[2].sender = "已".into();
    let ack = row("right", "text", "", BODY, 240);
    source.0.messages.push(ack.clone());
    assert_eq!(find(&mut source), Some(true));
    for real in [
        row("left", "text", "乙", "1", 225),
        row("center", "text", "", "08:30", 225),
        ack.clone(),
    ] {
        source.0.messages.insert(4, real);
        assert_eq!(find(&mut source), None);
        source.0.messages.remove(4);
    }
    source.0.messages.last_mut().unwrap().cut = true;
    assert_eq!(find(&mut source), None);
}
