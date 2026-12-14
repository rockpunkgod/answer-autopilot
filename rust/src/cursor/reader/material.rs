use super::*;
use crate::local_intent::{Ollama, teacher_ack};
use answer_vision::{paper, photos};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
};
pub(super) struct NativeMaterial<'a> {
    pub desktop: &'a DesktopWindow,
    pub nav: &'a mut NativeNavigation,
    pub g: &'a str,
    pub st: &'a Settings,
    pub source: &'a [Bubble],
    pub model: Option<Ollama>,
    pub evidence: Option<(&'a Screen, Option<cases::CaseRecorder>)>,
}
impl reader_data::Material for NativeMaterial<'_> {
    fn photo(&mut self, db: &Connection, index: usize) -> Result<(String, Option<String>)> {
        let Some(im) = self.source.get(index).and_then(|m| m.thumb.as_ref()) else {
            return Ok((String::new(), None));
        };
        let source = self.nav.matcher.find_original(
            im,
            &self.nav.cache_root,
            Local::now(),
            self.nav.lookback_hours,
        );
        let path = source
            .as_deref()
            .map(|p| photo_intake::retain_photo(db, self.g, p, &self.st.home))
            .transpose()?
            .flatten();
        if path.is_some() {
            self.nav.photo_progress("", true);
        }
        let mut ocr = self
            .desktop
            .ocr
            .lock()
            .map_err(|_| Error::Navigation("本地识图线程已退出".into()))?;
        let result = if let Some(path) = &path {
            paper::original_text(&mut ocr, path)
        } else {
            let (w, h) = (im.width(), im.height());
            let pixels = photos::resize_pixels(
                im.as_raw(),
                w as usize,
                h as usize,
                3,
                (3 * w) as usize,
                (3 * h) as usize,
            );
            let enlarged = image::RgbImage::from_raw(w * 3, h * 3, pixels)
                .ok_or_else(|| Error::Navigation("图片缩略图无法读取".into()))?;
            paper::photo_text(&mut ocr, &enlarged, 2200)
        };
        drop(ocr);
        let text = match result {
            Ok(v) => v,
            Err(e) => {
                notice(
                    db,
                    self.g,
                    None,
                    &now(),
                    "WARN",
                    &format!(
                        "{}：收到的图片暂时未能识别文字，保留图片并继续处理（{e}）",
                        self.g
                    ),
                )?;
                String::new()
            }
        };
        self.nav.photo_progress(&text, false);
        Ok((text, path.map(|p| p.to_string_lossy().into_owned())))
    }
    fn save_thumb(&mut self, index: usize, id: i64) {
        let Some(im) = self.source.get(index).and_then(|m| m.thumb.as_ref()) else {
            return;
        };
        let root = self.st.home.join("thumbs");
        if fs::create_dir_all(&root).is_ok() {
            let _ = im.save(root.join(format!("{id}.png")));
        }
    }
    fn unattributed(&mut self, index: usize, mid: i64) {
        self.evidence_case(index, mid, "unattributed_sender");
    }
    fn unread_nickname(&mut self, index: usize, mid: i64) {
        self.evidence_case(index, mid, "unread_nickname");
    }
    fn teacher_ack(&mut self, text: &str) -> Option<bool> {
        if self.model.is_none() {
            self.model = Ollama::new(self.st).ok()
        }
        self.model
            .as_ref()
            .and_then(|model| teacher_ack(model, text).ok())
    }
}
impl NativeMaterial<'_> {
    // Keep the frame that shows message `mid`, as a reader case of this kind.
    fn evidence_case(&mut self, index: usize, mid: i64, kind: &str) {
        let row = &self.source[index];
        let Some((latest, older)) = &mut self.evidence else {
            return;
        };
        let Ok(mut case) = cases::CaseRecorder::open(&self.st.home) else {
            return;
        };
        if row.page == 0 {
            if !snapshot(&mut case, latest) {
                return;
            }
        } else if let Some(png) = row
            .evidence_page
            .and_then(|i| older.as_mut()?.page_bytes(i).ok()?)
        {
            if case.remember_page(Some(&png)).is_err() {
                return;
            }
        } else {
            return;
        }
        let detail = json!({"view":[row.record()], "decision":{"message_id":mid}});
        let _ = case.record(self.g, kind, &detail);
    }
}
fn witness(m: &Bubble, r: &Value) -> bool {
    m.side == s(r, "side")
        && m.kind == s(r, "kind")
        && !m.fingerprint.is_empty()
        && m.fingerprint == s(r, "fingerprint")
        && (m.side != "left"
            || !m.name().is_empty()
                && !m.name_cut()
                && !s(r, "sender").is_empty()
                && fingerprint::norm_name(m.name()) == fingerprint::norm_name(s(r, "sender")))
}
pub(super) fn recover(
    db: &mut Connection,
    g: &str,
    view: &[Bubble],
    st: &Settings,
    at: &str,
    epoch: f64,
) -> Result<BTreeSet<(usize, usize)>> {
    let mut rows = crate::store::rows(
        db,
        "SELECT id,side,kind,sender,fingerprint,role,question_id FROM screen_messages WHERE group_name=? AND side!='center' AND role NOT IN ('context','record','recalled') ORDER BY id DESC LIMIT 100",
        [g],
    )?;
    rows.reverse();
    let view = view
        .iter()
        .filter(|v| v.side != "center")
        .collect::<Vec<_>>();
    let mut proposed: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for i in 1..rows.len().saturating_sub(1) {
        let r = &rows[i];
        if r["kind"] != "image" || r["role"] != "unattributed" {
            continue;
        }
        let pre = &rows[i - 1];
        let after = &rows[i + 1];
        if [
            s(r, "fingerprint"),
            s(pre, "fingerprint"),
            s(after, "fingerprint"),
        ]
        .into_iter()
        .collect::<BTreeSet<_>>()
        .len()
            != 3
        {
            continue;
        }
        let mut hits = vec![];
        let mut thumb = None;
        for j in 1..view.len().saturating_sub(1) {
            let m = view[j];
            if m.side != "left"
                || m.kind != "image"
                || m.name().is_empty()
                || m.name_cut()
                || !witness(view[j - 1], pre)
                || !witness(view[j + 1], after)
            {
                continue;
            }
            if m.fingerprint != s(r, "fingerprint") {
                if thumb.is_none() {
                    thumb =
                        photos::load(&st.home.join("thumbs").join(format!("{}.png", r["id"]))).ok()
                }
                if !thumb
                    .as_ref()
                    .zip(m.thumb.as_ref())
                    .is_some_and(|(a, b)| photos::same_picture(a, b))
                {
                    continue;
                }
            }
            hits.push(j)
        }
        if hits.len() == 1 {
            proposed.entry(hits[0]).or_default().push(i)
        }
    }
    let mut recovered = BTreeSet::new();
    for (j, hits) in proposed {
        if hits.len() != 1 {
            continue;
        }
        let i = hits[0];
        let m = view[j];
        let sender = roles::canonical(db, g, m.name(), false)?;
        let staff = roles::is_staff(st, &sender);
        let ids = [&rows[i - 1], &rows[i + 1]]
            .iter()
            .filter(|r| fingerprint::norm_name(s(r, "sender")) == fingerprint::norm_name(&sender))
            .filter_map(|r| r["question_id"].as_i64())
            .collect::<BTreeSet<_>>();
        if !staff && ids.len() != 1 {
            continue;
        }
        let qid = if staff { None } else { ids.first().copied() };
        let tx = db.transaction()?;
        let question = crate::store::rows(&tx, "SELECT * FROM questions WHERE id=?", [qid])?
            .into_iter()
            .next();
        if !staff
            && !question.as_ref().is_some_and(|r| {
                r["group_name"] == g && r["student"] == sender && roles::open(s(r, "status"))
            })
        {
            continue;
        }
        let id = rows[i]["id"].as_i64().unwrap_or_default();
        if tx.execute("UPDATE messages SET sender=?,role=?,question_id=?,fingerprint=? WHERE id=? AND role='unattributed'",params![sender,if staff{"staff"}else{"student"},qid,m.fingerprint,id])?==0{continue}
        if let Some(q) = question {
            reader_data::recollect(&tx, g, &q, at, epoch)?;
        }
        notice(
            &tx,
            g,
            qid,
            at,
            "INFO",
            &format!("{g}：消息 {id} 已通过再次读取同一图片和发送者恢复归属"),
        )?;
        tx.commit()?;
        recovered.insert(m.id());
    }
    Ok(recovered)
}
