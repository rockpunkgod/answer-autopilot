//! Letter positions are exact evidence for a vocabulary comparison.
use super::{Value, items, s};
use regex::Regex;
use std::sync::LazyLock;

pub(super) fn asked_about_spelling(q: &Value) -> bool {
    let own = items(&q["parts"])
        .iter()
        .rev()
        .filter(|p| {
            p["role"] == "student"
                && p["kind"] == "text"
                && !crate::config::truthy(&p["quoted"])
                && (p["question_id"].is_null() || p["question_id"] == q["id"])
        })
        .map(|p| s(p.get("student_text").unwrap_or(&p["text"])));
    let source = items(&q["intent"]["requested_material"]["student_requests"])
        .iter()
        .rev()
        .map(|p| s(&p["text"]));
    own.chain(source)
        .find_map(|words| {
            let mentions = ["拼写", "怎么拼", "拼法", "字母顺序", "字母位置"]
                .iter()
                .any(|w| words.contains(w));
            mentions.then(|| {
                !["不问拼写", "不用讲拼写", "不讲拼写", "不是问拼写"]
                    .iter()
                    .any(|w| words.contains(w))
            })
        })
        .unwrap_or(false)
}

pub(super) struct Swap<'a> {
    a: &'a str,
    b: &'a str,
    first: usize,
    second: usize,
}
pub(super) fn pair<'a>(q: &'a Value, task: &Value) -> Option<Swap<'a>> {
    if task["type"] != "其他英语问题" {
        return None;
    }
    let words: Vec<_> = items(&q["parts"])
        .iter()
        .filter(|p| {
            p["kind"] == "text"
                && p["role"] == "student"
                && !crate::config::truthy(&p["quoted"])
                && (p["question_id"].is_null() || p["question_id"] == q["id"])
        })
        .map(|p| s(p.get("student_text").unwrap_or(&p["text"])).trim())
        .filter(|w| w.len() > 1 && w.bytes().all(|c| c.is_ascii_alphabetic()))
        .collect();
    let [a, b] = words.as_slice() else {
        return None;
    };
    if a.len() != b.len() {
        return None;
    }
    let (left, right) = (a.to_ascii_lowercase(), b.to_ascii_lowercase());
    let differing: Vec<_> = left
        .bytes()
        .zip(right.bytes())
        .enumerate()
        .filter_map(|(i, (x, y))| (x != y).then_some(i))
        .collect();
    let [i, j] = differing.as_slice() else {
        return None;
    };
    (left.as_bytes()[*i] == right.as_bytes()[*j] && left.as_bytes()[*j] == right.as_bytes()[*i])
        .then_some(Swap {
            a,
            b,
            first: *i,
            second: *j,
        })
}
impl Swap<'_> {
    pub(super) fn fact(&self) -> String {
        let (i, j) = (self.first, self.second);
        let word = self.a.as_bytes();
        format!(
            "{} 和 {} 的字母完全相同，第 {} 位和第 {} 位的 {}、{} 互换了位置。",
            self.a,
            self.b,
            i + 1,
            j + 1,
            char::from(word[i]).to_ascii_lowercase(),
            char::from(word[j]).to_ascii_lowercase()
        )
    }
    pub(super) fn correct(&self, body: &str) -> String {
        static CLAIM: LazyLock<Regex> = LazyLock::new(|| {
            Regex::new(r"(?i)([a-z]+)\s*(?:和|与|跟|、)\s*([a-z]+)\s*(?:在)?(?:拼(?:写|法)(?:上)?)?(?:仅|只|就)?(?:相差|差|相隔)(?:了)?\s*[一1]\s*(?:个)?字母").unwrap()
        });
        let mut out = String::with_capacity(body.len());
        for sentence in body.split_inclusive(['。', '！', '？', '\n']) {
            let matched = CLAIM.captures(sentence).filter(|c| {
                ((c[1].eq_ignore_ascii_case(self.a) && c[2].eq_ignore_ascii_case(self.b))
                    || (c[1].eq_ignore_ascii_case(self.b) && c[2].eq_ignore_ascii_case(self.a)))
                    && !sentence.trim_start().starts_with('>')
                    && !sentence.contains([
                        '“', '”', '‘', '’', '「', '」', '『', '』', '`', '"', '\'', '？', '?',
                    ])
                    && ![
                        "不对",
                        "不正确",
                        "有误",
                        "错了",
                        "误以为",
                        "误认为",
                        "并非",
                        "不是",
                        "别以为",
                        "你说",
                        "你问",
                    ]
                    .iter()
                    .any(|w| sentence.contains(w))
            });
            if let Some(m) = matched {
                let hit = m.get(0).unwrap();
                out.push_str(&sentence[..hit.start()]);
                out.push_str(self.fact().trim_end_matches('。'));
                let tail = &sentence[hit.end()..];
                out.push_str(&tail.replace("各自那个字母", "这两个字母的次序"));
            } else {
                out.push_str(sentence);
            }
        }
        out
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn fs_verify_011_compare_spelling_with_the_students_two_words() {
        let q = json!({"id":1,"parts":[{"kind":"text","role":"student","text":"reserve"},{"kind":"text","role":"student","text":"reverse"},{"kind":"text","role":"student","text":"@老师"}]});
        let task = json!({"type":"其他英语问题"});
        assert!(!asked_about_spelling(&q));
        let mut inherited = q.clone();
        for (request, expected) in [
            ("这些词在考试里怎么用？", false),
            ("想请你讲讲拼写", true),
            ("不用讲拼写，想知道考场里怎么判断词义", false),
        ] {
            inherited["intent"]["requested_material"]["student_requests"] =
                json!([{"text":request}]);
            assert_eq!(asked_about_spelling(&inherited), expected);
        }
        inherited["intent"]["requested_material"]["student_requests"] =
            json!([{"text":"想学拼写"}]);
        inherited["parts"]
            .as_array_mut()
            .unwrap()
            .push(json!({"kind":"text","role":"student","text":"这次不问拼写"}));
        assert!(!asked_about_spelling(&inherited));
        let mut asked = q.clone();
        asked["parts"]
            .as_array_mut()
            .unwrap()
            .push(json!({"kind":"text","role":"student","text":"它们怎么拼？"}));
        assert!(asked_about_spelling(&asked));
        let pair = pair(&q, &task).unwrap();
        assert_eq!(pair.correct("同学，reserve 和 reverse 差一个字母，意思隔得远，分清靠抓各自那个字母。\n\nreserve a seat 是预订座位。"),
            format!("同学，{}，意思隔得远，分清靠抓这两个字母的次序。\n\nreserve a seat 是预订座位。",pair.fact().trim_end_matches('。')));
        assert!(pair.fact().contains("第 3 位和第 6 位的 s、v"));
        for keep in [
            "你说“reserve 和 reverse 只差一个字母”，这句话不对。",
            "你提到「reserve 和 reverse 只差一个字母」，我们逐位核对。",
            "原句是 `reserve 和 reverse 只差一个字母`。",
            "reserve 和 reverse 差一个字母吗？",
            "cat 和 cut 差一个字母。",
            "reserve 和 reverse 都有七个字母。",
        ] {
            assert_eq!(pair.correct(keep), keep)
        }
        let mut ordinary = q.clone();
        ordinary["parts"][1]["text"] = "reserved".into();
        assert!(super::pair(&ordinary, &task).is_none());
        ordinary["parts"][0]["text"] = "trial".into();
        ordinary["parts"][1]["text"] = "trail".into();
        assert!(
            super::pair(&ordinary, &task)
                .unwrap()
                .fact()
                .contains("第 3 位和第 4 位")
        );
    }
}
