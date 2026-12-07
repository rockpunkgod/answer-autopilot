use super::{BottomEvidence, DesktopWindow, NativeNavigation, lock};
use crate::cursor::{cases::CaseRecorder, chat, ledger, state};
use chrono::{Local, SecondsFormat};
use image::ImageEncoder;
use rusqlite::{Connection, OpenFlags};
use serde_json::json;

impl NativeNavigation {
    /// Diagnostic capture is best-effort. Only the last title-verified chat crop can be stored.
    pub fn record_failure(
        &self,
        d: &DesktopWindow,
        group: &str,
        reason: &str,
        bottom: Option<BottomEvidence>,
    ) {
        let Some(path) = &self.db_path else { return };
        let Some(data) = path.parent() else { return };
        let result = (|| -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
            let observed = Local::now().to_rfc3339_opts(SecondsFormat::Secs, false);
            let mut recorder = CaseRecorder::open(data)?;
            let mut observations = vec![];
            if let Some((name, layout, bitmap)) = &self.last_verified {
                if name == group {
                    let mut png = Vec::new();
                    image::codecs::png::PngEncoder::new_with_quality(
                        &mut png,
                        image::codecs::png::CompressionType::Fast,
                        image::codecs::png::FilterType::Adaptive,
                    )
                    .write_image(
                        bitmap.as_raw(),
                        bitmap.width(),
                        bitmap.height(),
                        image::ExtendedColorType::Rgb8,
                    )?;
                    recorder.remember_page(Some(&png))?;
                    let mut ocr = lock(d)?;
                    let raw = ocr.rows(bitmap, false, false)?;
                    let result = chat::parse_rows(
                        bitmap,
                        layout,
                        &raw,
                        &mut |im| ocr.rows(im, true, false).ok(),
                        None,
                        0,
                    )?;
                    let messages = result
                        .messages
                        .iter()
                        .map(|m| m.record())
                        .collect::<Vec<_>>();
                    observations = state::observations(&messages, &observed, 0);
                }
            }
            let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
            let saved = ledger::kv(&db, &format!("read_boundary:{group}"))?;
            let evidence=bottom.map_or_else(||json!({"confirmed":false}),|e|json!({"confirmed":e.confirmed,"stable":e.stable,"jump_button":e.jump,"gap_px":e.gap,"rounds":e.rounds}));
            recorder.record(group,reason,&json!({"view":observations,"saved":saved,"decision":{"outcome":"abort","ack_text":self.ack_text,"bottom":evidence}}))?;
            Ok(())
        })();
        if let Err(error) = result {
            eprintln!("读位异常记录无法保存（{error}）");
        }
    }
}

impl NativeNavigation {
    /// Keep the first chat screen examined after a send was clicked and could not be confirmed,
    /// with the pending send record, only in the local case folder, so the reason (bubble not
    /// drawn yet, read differently, or not matched) can be told afterwards. Best effort: a
    /// failed save never changes how the send itself is handled.
    pub fn record_unconfirmed_send(&self, group: &str, pending: &serde_json::Value) {
        let Some(data) = self.db_path.as_deref().and_then(std::path::Path::parent) else {
            return;
        };
        let Some((_, bitmap)) = self.after_send.as_ref().filter(|(name, _)| name == group) else {
            return;
        };
        let result = (|| -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
            let mut recorder = CaseRecorder::open(data)?;
            let mut png = Vec::new();
            image::codecs::png::PngEncoder::new_with_quality(
                &mut png,
                image::codecs::png::CompressionType::Fast,
                image::codecs::png::FilterType::Adaptive,
            )
            .write_image(
                bitmap.as_raw(),
                bitmap.width(),
                bitmap.height(),
                image::ExtendedColorType::Rgb8,
            )?;
            recorder.remember_page(Some(&png))?;
            recorder.record(
                group,
                "send_unconfirmed",
                &json!({"note":"发送点击后看到的第一屏","decision":{"outcome":"send_unconfirmed","pending":pending}}),
            )?;
            Ok(())
        })();
        if let Err(error) = result {
            eprintln!("发送未确认记录无法保存（{error}）");
        }
    }
}

/// Group-selection captures kept per group within this long a window.
const NOT_FOUND_WINDOW: std::time::Duration = std::time::Duration::from_secs(3600);
const NOT_FOUND_PER_WINDOW: usize = 3;

impl NativeNavigation {
    /// Keep the sidebar screens of a failed group selection, at most three per group an hour,
    /// only in the local case folder, so the search fallback can be examined offline (AA-052).
    /// Best effort: a failed save never changes how the selection itself ends.
    pub(super) fn record_not_found(
        &mut self,
        group: &str,
        trail: &[(&'static str, String, image::RgbImage)],
        title: &str,
    ) {
        if trail.is_empty() {
            return;
        }
        let now = std::time::Instant::now();
        let recent = self.not_found_cases.entry(group.to_owned()).or_default();
        recent.retain(|t| now.duration_since(*t) < NOT_FOUND_WINDOW);
        if recent.len() >= NOT_FOUND_PER_WINDOW {
            return;
        }
        recent.push(now);
        let Some(data) = self.db_path.as_deref().and_then(std::path::Path::parent) else {
            return;
        };
        let _ = save_not_found(data, group, trail, title);
    }
}
pub(super) fn save_not_found(
    data: &std::path::Path,
    group: &str,
    trail: &[(&'static str, String, image::RgbImage)],
    title: &str,
) -> Result<Option<std::path::PathBuf>, Box<dyn std::error::Error + Send + Sync>> {
    let mut recorder = CaseRecorder::open(data)?;
    for (_, _, im) in trail {
        let mut png = Vec::new();
        let ok = image::codecs::png::PngEncoder::new_with_quality(
            &mut png,
            image::codecs::png::CompressionType::Fast,
            image::codecs::png::FilterType::Adaptive,
        )
        .write_image(
            im.as_raw(),
            im.width(),
            im.height(),
            image::ExtendedColorType::Rgb8,
        )
        .is_ok();
        recorder.remember_page(ok.then_some(&png))?;
    }
    let pages = trail
        .iter()
        .map(|(step, read, _)| json!({"step":step,"title":read}))
        .collect::<Vec<_>>();
    Ok(recorder.record(
        group,
        "group_not_found",
        &json!({"note":format!("标题读到“{title}”"),"pages":pages}),
    )?)
}

#[cfg(test)]
mod not_found_tests {
    use super::*;

    #[test]
    fn fs_read_026_group_not_found_keeps_its_sidebar_screens_three_times_an_hour() {
        // AA-052: the search fallback for a group pushed off the visible sidebar failed without
        // leaving any screen to examine.
        let data = tempfile::tempdir().unwrap();
        let mut nav = NativeNavigation::new(
            "default".into(),
            data.path().join("originals"),
            72,
            Some(data.path().join("autopilot.db")),
        );
        let screen = |shade: u8| image::RgbImage::from_pixel(60, 120, image::Rgb([shade; 3]));
        let trail = vec![
            ("start", "27SEnglish答疑3群".to_owned(), screen(200)),
            ("search", "27SEnglish答疑3群".to_owned(), screen(150)),
        ];
        for _ in 0..5 {
            nav.record_not_found("2群", &trail, "27SEnglish答疑3群");
        }
        let cases = std::fs::read_dir(data.path().join("cursor-cases"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect::<Vec<_>>();
        assert_eq!(cases.len(), 3, "three per group an hour");
        let case = CaseRecorder::load(&cases[0]).unwrap();
        assert_eq!(case["kind"], "group_not_found");
        assert_eq!(case["pages"][1]["step"], "search");
        assert_eq!(case["pages"][1]["title"], "27SEnglish答疑3群");
        let saved = image::open(cases[0].join("frames/01.png"))
            .unwrap()
            .to_rgb8();
        assert_eq!(saved, trail[1].2);
        // Another group has its own allowance; an empty trail saves nothing.
        nav.record_not_found("1群", &[], "x");
        nav.record_not_found("1群", &trail, "x");
        assert_eq!(
            std::fs::read_dir(data.path().join("cursor-cases"))
                .unwrap()
                .count(),
            4
        );
    }
    #[test]
    fn fs_delivery_016_unconfirmed_send_keeps_its_first_screen_and_pending_record() {
        // AA-064: sends that could not be confirmed in their own turn left nothing to examine.
        let data = tempfile::tempdir().unwrap();
        let mut nav = NativeNavigation::new(
            "default".into(),
            data.path().join("originals"),
            72,
            Some(data.path().join("autopilot.db")),
        );
        let folder = data.path().join("cursor-cases");
        let saved = || std::fs::read_dir(&folder).map_or(0, |d| d.count());
        let pending = serde_json::json!({"kind":"answer","index":2,"text":"合成：第三段讲解"});
        // Nothing was examined after a click yet: nothing to save.
        nav.record_unconfirmed_send("1群", &pending);
        assert_eq!(saved(), 0);
        let screen = std::sync::Arc::new(image::RgbImage::from_pixel(60, 120, image::Rgb([90; 3])));
        nav.after_send = Some(("1群".to_owned(), screen.clone()));
        // The screen belongs to another group's send.
        nav.record_unconfirmed_send("2群", &pending);
        assert_eq!(saved(), 0);
        nav.record_unconfirmed_send("1群", &pending);
        let cases = std::fs::read_dir(&folder)
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect::<Vec<_>>();
        assert_eq!(cases.len(), 1);
        let case = CaseRecorder::load(&cases[0]).unwrap();
        assert_eq!(case["kind"], "send_unconfirmed");
        assert_eq!(case["group"], "1群");
        assert_eq!(case["decision"]["pending"], pending);
        let frame = image::open(cases[0].join("frames/00.png"))
            .unwrap()
            .to_rgb8();
        assert_eq!(frame, *screen);
        // The next click starts afresh: the screen of the earlier send is not saved for it.
        use crate::cursor::desktop::Navigation;
        nav.clicked();
        nav.record_unconfirmed_send("1群", &pending);
        assert_eq!(saved(), 1);
    }
}
