use fancy_regex::Regex as Fancy;
use regex::Regex;
use std::collections::BTreeSet;
use std::sync::LazyLock;

static MENTION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[@＠][^\s\x1c-\x1f]+").unwrap());
static TEACHER_MENTIONS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\A(?:[@＠][\p{L}\p{N}_·-]{0,40}(?:老师|助教)[\s\x1c-\x1f]*)+\z").unwrap()
});
pub fn teacher_reminder(text: &str) -> bool {
    let text = text.trim();
    TEACHER_MENTIONS.is_match(text)
        && text.split(['@', '＠']).skip(1).all(|name| {
            let name = name
                .trim_end_matches(|c: char| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c));
            if let Some(stem) = name.strip_suffix("助教") {
                !stem.contains("老师") && !stem.contains("助教")
            } else {
                !name.strip_suffix("老师").unwrap_or(name).contains("老师")
            }
        })
}
static FILLER: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"老师|同学|您|你|呀|啊|啦|呢|哒|哈+|~|～").unwrap());
static THANKS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
    r"\A(?:嗯+|恩+|哦+|噢+|喔+|好+|好滴|好嘞|好吧|行|可以|收到|明白|懂|知道|了解|谢+|感谢|多谢|辛苦|ok(?:ay)?|ok+|嗯呢|是的?|对|thanks?|thankyou|thx|了|的)+\z").unwrap()
});
static ARABIC: LazyLock<Fancy> = LazyLock::new(|| {
    Fancy::new(
    r#"(?<![\d./:：])(\d{1,3})(?:[\s\x1c-\x1f]*[-~—–到至][\s\x1c-\x1f]*(\d{1,3}))?(?![\d./:：%"”″]|[\s\x1c-\x1f]*[分道篇处张页点年月日人秒])"#).unwrap()
});
static CHINESE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"第([一二三四五六七八九十]{1,4})[\s\x1c-\x1f]*[题空]").unwrap());
static QUOTE: LazyLock<Fancy> = LazyLock::new(|| {
    Fancy::new(r"\A[\s\x1c-\x1f]*([^\s\x1c-\x1f()（）:：]{1,30})[(（]\1[)）][\s\x1c-\x1f]*[:：]")
        .unwrap()
});
static DECIMAL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\A\d\z").unwrap());

pub fn bare_ack(text: &str) -> bool {
    if text.contains(['?', '？', '吗', '不', '没']) {
        return false;
    }
    let lower = MENTION
        .replace_all(text, "")
        .replace("[表情]", "好")
        .to_lowercase();
    // Python's Unicode word characters excluding '_' are letters and numbers.
    // Rust char::is_alphabetic includes some combining marks, so use categories.
    static OTHER: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[^\p{L}\p{N}]+").unwrap());
    let words = OTHER.replace_all(&lower, "");
    THANKS.is_match(&FILLER.replace_all(&words, ""))
}

/// Recognize a complete numbered acknowledgment in the student's own words. Allow a
/// short account of reading too few lines or missing information before the acknowledgment.
/// Additional clauses remain for the normal intent classifier to interpret.
pub fn thanks_after_understanding(reading: &serde_json::Value, words: &str) -> bool {
    static CLOSING: LazyLock<Regex> = LazyLock::new(|| {
        let acknowledgment = concat!(
            r"(?:第\s*)?[\d一二三四五六七八九十]+(?:\s*[空题])?",
            r"(?:\s*[、和与及]\s*(?:第\s*)?[\d一二三四五六七八九十]+(?:\s*[空题])?)*[，,\s]*",
            r"(?:我?(?:当时|刚才|之前)?只看了?(?:前|后|最后)(?:面)?[一二两三四五六七八九十\d]+句了?[，,\s]*)?",
            r"(?:(?:确实)?(?:落下|漏掉|忽略)了?(?:不少|一些)?(?:对应的)?(?:内容|信息|线索)[，,\s]*)?",
            r"我?(?:现在|已经|这下)?(?:都|完全)?(?:看|听|弄)?(?:懂|明白|理解|清楚|会)了[呀啊啦]?"
        );
        let thanks = r"(?:非常)?(?:谢谢|感谢|多谢|谢啦|谢了|thanks?|thank\s+you|thx)(?:老师|您)?";
        let gap = r"[，,、。.!！\s]*";
        let end = r"(?:[，,、。.!！~～\s]|\[表情\]|🙏[🏻-🏿]?|😊|\n\s*好的)*";
        Regex::new(&format!(
            r"(?i)\A\s*(?:{acknowledgment}{gap}{thanks}|{thanks}{gap}{acknowledgment}){end}\z"
        ))
        .unwrap()
    });
    let (Some(candidates), Some(skip), Some(explain)) = (
        reading["candidates"].as_array(),
        reading["skip"].as_array(),
        reading["explain"].as_array(),
    ) else {
        return false;
    };
    !candidates.is_empty()
        && explain.is_empty()
        && candidates.iter().all(|n| skip.contains(n))
        && reading["confirms"].is_null()
        && reading["part_roles"]
            .as_object()
            .is_none_or(|roles| roles.values().all(|role| role == "other"))
        && [
            "find_wrong",
            "asks_meaning",
            "resend",
            "writing",
            "material_study_only",
        ]
        .iter()
        .all(|k| reading[*k] != true)
        && CLOSING.is_match(words)
}

pub(crate) fn declines_explanation(words: &str) -> bool {
    static DECLINE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?:不用(?:再)?讲|不必讲|不需要讲|算了|(?:^|[\s，,。！!]|我|已经|学|都)会了)")
            .unwrap()
    });
    DECLINE.is_match(words)
}

/// A sticker or emoji image rather than a photo of work: no saved original and at most three
/// letters or digits read from it (a "福" sticker). It neither turns a follow-up into a new
/// question nor needs a task of its own (AA-180; the same test as the worker's sticker check).
pub fn sticker_image(p: &serde_json::Value) -> bool {
    p["kind"] == "image"
        && p["image_path"].as_str().unwrap_or_default().is_empty()
        && p["text"]
            .as_str()
            .unwrap_or_default()
            .chars()
            .filter(|c| c.is_alphanumeric())
            .nth(3)
            .is_none()
}

pub(crate) fn explicit_request(words: &str, previous: Option<&serde_json::Value>) -> bool {
    static POINT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:老师[，,\s]*)?(?:还有|也看看|再看看)?这(?:一)?(?:道|个)?题[。！!呀呢\s]*$")
            .unwrap()
    });
    let original = || {
        previous.is_some_and(|p| {
            p["kind"] == "image"
                && p["image_path"]
                    .as_str()
                    .is_some_and(|path| std::path::Path::new(path).is_file())
        })
    };
    if POINT.is_match(words.trim()) {
        return original();
    }
    static HOW: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"怎么|如何|为何|咋(?:做|选|填|讲)").unwrap());
    let inquiry = crate::local_intent::direct_question(words) || HOW.is_match(words);
    if bare_ack(words)
        || !inquiry
            && ["不用", "不要", "不需要", "已经懂了"]
                .iter()
                .any(|s| words.contains(s))
    {
        return false;
    }
    let asks = [
        "讲一下",
        "请讲",
        "帮我讲",
        "帮忙讲",
        "讲解",
        "帮我看",
        "帮忙看",
        "改一下",
        "批改",
        "检查一下",
    ]
    .iter()
    .any(|phrase| words.contains(phrase));
    let exercise = [
        "题", "空", "句", "选", "段", "词", "篇", "作文", "翻译", "语法", "讲解", "批改",
    ]
    .iter()
    .any(|term| words.contains(term));
    (asks || inquiry) && (exercise || asks && original())
}

fn decimal(ch: char) -> u32 {
    if let Some(n) = ch.to_digit(10) {
        return n;
    }
    // Unicode decimal digits are assigned in consecutive groups of ten.
    let mut first = u32::from(ch);
    while let Some(prev) = first.checked_sub(1).and_then(char::from_u32) {
        if !DECIMAL.is_match(prev.encode_utf8(&mut [0; 4])) {
            break;
        }
        first -= 1;
    }
    (u32::from(ch) - first) % 10
}

fn numeric(text: &str) -> u32 {
    text.chars().fold(0, |a, ch| a * 10 + decimal(ch))
}

fn chinese(text: &str) -> Option<u32> {
    fn digit(s: &str) -> Option<u32> {
        if s.chars().count() != 1 {
            return None;
        }
        "一二三四五六七八九"
            .chars()
            .position(|c| s.starts_with(c))
            .map(|i| i as u32 + 1)
    }
    if let Some((tens, ones)) = text.split_once('十') {
        Some(digit(tens).unwrap_or(1) * 10 + digit(ones).unwrap_or(0))
    } else {
        digit(text)
    }
}

pub fn question_numbers(text: &str) -> Result<BTreeSet<u32>, fancy_regex::Error> {
    let mut numbers = BTreeSet::new();
    for capture in ARABIC.captures_iter(text) {
        let capture = capture?;
        let start = numeric(&capture[1]);
        let end = capture.get(2).map_or(start, |m| numeric(m.as_str()));
        numbers.insert(start);
        if end >= start && end - start <= 20 {
            numbers.extend(start..=end);
        }
    }
    for capture in CHINESE.captures_iter(text) {
        if let Some(n) = chinese(&capture[1]) {
            numbers.insert(n);
        }
    }
    bare_chinese_numbers(text, &mut numbers);
    Ok(numbers)
}

fn bare_chinese_numbers(text: &str, numbers: &mut BTreeSet<u32>) {
    static TOKEN: LazyLock<Regex> =
        LazyLock::new(|| Regex::new("[零一二三四五六七八九十]+").unwrap());
    static LIST: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(&format!(
            r"{0}(?:\s*(?:(?:[、，,]\s*)?(?:还有|和|及)|[、，,到至-])\s*{0})*",
            TOKEN.as_str()
        ))
        .unwrap()
    });
    static REQUEST: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?:讲(?:讲|一下|解)?|看看|看一下|解释|说说)\s*$").unwrap());
    static TENS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new("^[一二三四五六七八九]?十[一二三四五六七八九]?$").unwrap());
    for span in LIST.find_iter(text) {
        let list = span.as_str();
        let suffix = text[span.end()..].trim_start();
        if suffix.starts_with(|c| "篇张道个页分段遍次点句行年月日天人".contains(c))
            || !(REQUEST.is_match(&text[..span.start()]) || TOKEN.find_iter(list).nth(1).is_some())
        {
            continue;
        }
        let mut previous = None;
        let mut end = 0;
        for token in TOKEN.find_iter(list) {
            let word = token.as_str();
            let mut values = Vec::new();
            if TENS.is_match(word) {
                values.extend(chinese(word));
            } else if !word.contains('十')
                && word != "一一"
                && word.chars().count().is_multiple_of(2)
            {
                let mut digits = word
                    .chars()
                    .map(|c| "零一二三四五六七八九".chars().position(|d| d == c).unwrap() as u32);
                while let (Some(tens), Some(ones)) = (digits.next(), digits.next()) {
                    values.push(tens * 10 + ones);
                }
            }
            values.retain(|n| (1..=80).contains(n));
            if matches!(list[end..token.start()].trim(), "到" | "至" | "-")
                && let (Some(start), [last]) = (previous, values.as_slice())
            {
                numbers.extend(start..=*last);
            }
            previous = values.last().copied();
            numbers.extend(values);
            end = token.end();
        }
    }
}

pub fn quoted_text(text: &str) -> Result<bool, fancy_regex::Error> {
    QUOTE.is_match(text)
}

pub fn settled_numbers(text: &str) -> Result<BTreeSet<u32>, fancy_regex::Error> {
    let mut numbers = BTreeSet::new();
    for sentence in text.split(['。', '！', '!', '？', '?', '；', ';', '\n']) {
        if ["明白了", "懂了", "会了", "不用讲", "不用看", "没问题了"]
            .iter()
            .any(|s| sentence.contains(*s))
            && !["为什么", "为啥", "怎么", "吗", "不懂", "没懂"]
                .iter()
                .any(|s| sentence.contains(*s))
        {
            numbers.extend(question_numbers(sentence)?);
        }
    }
    Ok(numbers)
}
