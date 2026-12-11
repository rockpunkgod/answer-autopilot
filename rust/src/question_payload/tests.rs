//! Text-only tickets need no native OCR session. In unit tests, acquire the
//! real session only when the payload builder actually requests image grading.
pub use ::answer_vision::photo_fragments;

pub mod detector {
    use ::answer_vision::detector::PageOcr as NativeOcr;

    pub trait GradingOcr {
        fn engine(&mut self) -> &mut NativeOcr;
    }
    pub type PageOcr = dyn GradingOcr;

    impl GradingOcr for NativeOcr {
        fn engine(&mut self) -> &mut NativeOcr {
            self
        }
    }

    impl GradingOcr for std::cell::LazyCell<NativeOcr> {
        fn engine(&mut self) -> &mut NativeOcr {
            self
        }
    }
}

pub mod checked_papers {
    use super::detector::PageOcr;
    pub use ::answer_vision::checked_papers::{page_digest, restore_option_labels};
    use serde_json::Value;

    pub fn restore_grading(
        ocr: &mut PageOcr,
        bank: &Value,
        cloze: &Value,
        grading: &Value,
        catalog: &[Value],
    ) -> Value {
        ::answer_vision::checked_papers::restore_grading(
            ocr.engine(),
            bank,
            cloze,
            grading,
            catalog,
        )
    }
}

#[test]
fn fs_read_052_payload_addresses_the_blank_student_as_a_classmate() {
    use super::*;

    let home = tempfile::tempdir().unwrap();
    let settings = Settings::load(home.path());
    let store = Store::open(Path::new(":memory:")).unwrap();
    let mut ocr: std::cell::LazyCell<::answer_vision::detector::PageOcr> =
        std::cell::LazyCell::new(|| panic!("text-only ticket requested OCR"));
    let blank = crate::cursor::fingerprint::blank_sender(b"synthetic student avatar");
    for (name, expected) in [(blank.as_str(), "同学"), ("学生甲", "学生甲")] {
        let row = json!({"id":1,"group_name":"合成练习群","student":name});
        let payload = question_payload(
            &store,
            &row,
            &settings,
            home.path(),
            &mut ocr,
            &Value::Null,
            &Value::Null,
        )
        .unwrap();
        assert_eq!(payload["student"], expected);
    }
}
