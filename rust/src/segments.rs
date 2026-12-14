//! Outbound message formatting shared by generation, editing, and delivery.
use regex::Regex;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

pub(crate) mod summary;
pub use summary::summary_items;

pub const ESSAY_START: &str = "【范文开始】";
pub const ESSAY_END: &str = "【范文结束】";
const SUMMARY_MARKER: &str = "【汇总】";
const SENTENCE_ENDS: &str = "。！？!?";
const CLOSING_QUOTES: &str = "”’」』）)";

// Python also treats the four ASCII information separators as whitespace.
fn whitespace(ch: char) -> bool {
    ch.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&ch)
}

fn trim(text: &str) -> &str {
    text.trim_matches(whitespace)
}

fn compile(source: &str) -> Regex {
    Regex::new(source).expect("invalid segment pattern")
}

static ANSWER_LIST: LazyLock<Regex> = LazyLock::new(|| {
    // An isolated choice letter is also a valid one-word answer. When a letter
    // precedes another word it must be separated from it by whitespace or a dot.
    compile(concat!(
        r"^[\s\x1c-\x1f(（]*(?:第?[\s\x1c-\x1f]*\d{1,3}[\s\x1c-\x1f]*(?:空|题|小题)?[\s\x1c-\x1f]*[是选填为:：.、\s\x1c-\x1f]*",
        r"(?:待定|(?:[A-G][\s\x1c-\x1f]*[.．][\s\x1c-\x1f]*|[A-G][\s\x1c-\x1f]+)?",
        r"(?:[A-Za-z][A-Za-z'’\-]*(?:[\s\x1c-\x1f]+[A-Za-z][A-Za-z'’\-]*){0,3})?)",
        r"[\s\x1c-\x1f，,；;。.、)）]*)+$"
    ))
});
static SUMMARY_START: LazyLock<Regex> =
    LazyLock::new(|| compile(r"按原?题号汇总|答案汇总|最后汇总|汇总一下|汇总如下"));

pub fn split_summary(text: &str) -> (&str, &str) {
    let text = trim(text);
    if let Some((head, tail)) = text.rsplit_once(SUMMARY_MARKER) {
        return (head.trim_end_matches(whitespace), trim(tail));
    }
    if let Some((head, tail)) = text.rsplit_once('\n')
        && ANSWER_LIST.is_match(trim(tail))
    {
        return (head.trim_end_matches(whitespace), trim(tail));
    }
    if let Some(marker) = SUMMARY_START.find_iter(text).last()
        && text[marker.start()..].chars().count() <= 400.max(text.chars().count() / 3)
    {
        let boundary = text[..marker.start()]
            .rmatch_indices(['\n', '。', '？', '！'])
            .next()
            .map_or(0, |(i, s)| i + s.len());
        return (
            text[..boundary].trim_end_matches(whitespace),
            trim(&text[boundary..]),
        );
    }
    (text, "")
}

static UNCLEAR: LazyLock<Regex> =
    LazyLock::new(|| compile(r"(?m)^[\s\x1c-\x1f]*【看不清】[\s\x1c-\x1f]*(.*)$"));
static BLANK_NUMBER: LazyLock<Regex> = LazyLock::new(|| compile(r"\d{1,3}"));

pub fn split_unclear(text: &str) -> (String, Vec<String>) {
    let mut numbers = Vec::new();
    for capture in UNCLEAR.captures_iter(text) {
        // Duplicates on the same marker line are present in the original list.
        let new: Vec<_> = BLANK_NUMBER
            .find_iter(&capture[1])
            .map(|m| m.as_str().to_owned())
            .filter(|n| !numbers.contains(n))
            .collect();
        numbers.extend(new);
    }
    (trim(&UNCLEAR.replace_all(text, "")).to_owned(), numbers)
}

pub struct UnclearPart {
    pub material: String,
    pub numbers: Vec<String>,
    pub reasons: HashMap<String, String>,
    pub unit: String,
}

static DECIMAL_DIGIT: LazyLock<Regex> = LazyLock::new(|| compile(r"^\d$"));

fn integer_key(number: &str) -> Result<(usize, String), &'static str> {
    // The model reports Unicode decimal digits and the original uses Python int().
    let mut digits = String::new();
    for ch in trim(number).trim_start_matches('+').chars() {
        if ch.is_ascii_digit() {
            digits.push(ch);
        } else if DECIMAL_DIGIT.is_match(ch.encode_utf8(&mut [0; 4])) {
            let mut code = ch as u32 - 1;
            while char::from_u32(code)
                .is_some_and(|c| DECIMAL_DIGIT.is_match(c.encode_utf8(&mut [0; 4])))
            {
                code -= 1;
            }
            digits.push(char::from(b'0' + ((ch as u32 - code - 1) % 10) as u8));
        } else {
            return Err("空号必须是十进制整数");
        }
    }
    if digits.is_empty() {
        return Err("空号必须是十进制整数");
    }
    let value = digits.trim_start_matches('0').to_owned();
    Ok((value.len(), value))
}

pub fn unclear_request(template: &str, parts: &[UnclearPart]) -> Result<String, &'static str> {
    if trim(template).is_empty() {
        return Ok(String::new());
    }
    let mut labels = Vec::new();
    let mut descriptions = Vec::new();
    let mut answer_sheet = Vec::new();
    for part in parts {
        let mut groups: Vec<(&str, Vec<&String>)> = Vec::new();
        for number in &part.numbers {
            if let Some(reason) = part.reasons.get(number).filter(|s| !s.is_empty()) {
                if let Some((_, numbers)) = groups.iter_mut().find(|(r, _)| r == reason) {
                    if !numbers.contains(&number) {
                        numbers.push(number);
                    }
                } else {
                    groups.push((reason, vec![number]));
                }
            }
        }
        for (location, numbers) in groups {
            let mut ordered = numbers
                .into_iter()
                .map(|n| integer_key(n).map(|key| (key, n.as_str())))
                .collect::<Result<Vec<_>, _>>()?;
            ordered.sort_by(|a, b| a.0.cmp(&b.0));
            let numbers = ordered
                .iter()
                .map(|(_, n)| *n)
                .collect::<Vec<_>>()
                .join("、");
            let material = if part.material.is_empty() {
                String::new()
            } else {
                format!("《{}》", part.material)
            };
            let label = format!("{material}第{numbers}{}", part.unit);
            if location == "只有答题卡" {
                if !answer_sheet.contains(&label) {
                    answer_sheet.push(label);
                }
            } else {
                let note = format!("{label}的{location}");
                if !descriptions.contains(&note) {
                    descriptions.push(note);
                    labels.push(label);
                }
            }
        }
    }
    let mut messages = Vec::new();
    if !descriptions.is_empty() {
        let locations = descriptions.join("，");
        let labels = labels.join("、");
        let line = template
            .replace("{空号}", &labels)
            .replace("{blanks}", &labels);
        if line.contains("{看不清处}") {
            messages.push(trim(&line.replace("{看不清处}", &locations)).to_owned());
        } else {
            messages.push(format!("{locations}。{}", trim(&line)));
        }
    }
    if !answer_sheet.is_empty() {
        messages.push(format!(
            "{}我看到答题卡上的答案了。能把有这几道原题的那一页发我一下吗？",
            answer_sheet.join("、")
        ));
    }
    Ok(messages.join("\n\n"))
}

static RETAKE: LazyLock<Regex> = LazyLock::new(|| {
    compile(concat!(
        r"^(?:(?:麻烦|请|你把|你再|你能|你可以|能不能|能把|能再|可以|方便的话|最好|把)[^，。！？；\n]{0,54})?",
        r"(?:补拍|重拍|重新拍|再拍|拍清(?:楚|晰)|拍全|拍一下|拍一张|再发.{0,8}清晰|发.{0,6}清晰[的版])"
    ))
});
static NO_RETAKE: LazyLock<Regex> =
    LazyLock::new(|| compile(r"(?:不用|无需|不必|不用再|不要|不需要).{0,8}拍"));
static RETAKE_DETAIL: LazyLock<Regex> = LazyLock::new(|| {
    compile(
        r"拍全|拍清楚|各带一句|选项一起带|^(?:最好|特别是每个空|收到后我|我.{0,10}(?:接着|再给你|就能))",
    )
});

pub fn without_retake_requests(text: &str) -> String {
    let mut output = String::new();
    let mut in_essay = false;
    for sentence in text.split_inclusive(['。', '！', '？', '；', '\n']) {
        in_essay |= sentence.contains(ESSAY_START);
        if in_essay {
            output.push_str(sentence);
            in_essay = !sentence.contains(ESSAY_END);
            continue;
        }
        let mut kept = Vec::new();
        let mut removed = false;
        for clause in sentence.split('，') {
            let words = trim(clause);
            if RETAKE.is_match(words) && !NO_RETAKE.is_match(words) {
                removed = true;
            } else if !removed || !RETAKE_DETAIL.is_match(words) {
                kept.push(clause);
            }
        }
        if !removed {
            output.push_str(sentence);
        } else {
            let remaining = kept.join("，");
            let remaining = remaining.trim_end_matches(whitespace);
            if !remaining.is_empty() {
                output.push_str(remaining);
                if !remaining.ends_with(['。', '！', '？', '；']) {
                    output.push('。');
                }
            }
        }
    }
    trim(&output).to_owned()
}

fn sentence_ends(text: &str) -> impl Iterator<Item = usize> + '_ {
    text.char_indices().filter_map(|(i, ch)| {
        let end = i + ch.len_utf8();
        (SENTENCE_ENDS.contains(ch)
            && !text[end..].starts_with(|c: char| CLOSING_QUOTES.contains(c)))
        .then_some(end)
    })
}

pub fn segments(text: &str, limit: i64) -> Vec<String> {
    let limit = usize::try_from(limit).unwrap_or(0);
    let mut pieces = Vec::new();
    for paragraph in trim(text).split('\n').map(trim).filter(|p| !p.is_empty()) {
        if paragraph.chars().count() <= limit {
            pieces.push(paragraph.to_owned());
            continue;
        }
        let mut from = 0;
        let mut previous = 0;
        let mut count = 0;
        for end in sentence_ends(paragraph).chain(std::iter::once(paragraph.len())) {
            let chars = paragraph[previous..end].chars().count();
            if chars == 0 {
                continue;
            }
            if count > 0 && count + chars > limit {
                pieces.push(paragraph[from..previous].to_owned());
                from = previous;
                count = 0;
            }
            count += chars;
            previous = end;
        }
        if from < paragraph.len() {
            pieces.push(paragraph[from..].to_owned());
        }
    }
    pieces
}

pub type WritingBlock = (bool, String);

pub fn writing_blocks(body: &str) -> Vec<WritingBlock> {
    writing_blocks_with(body, |text| text)
}

/// Clean a whole feedback section before turning its paragraphs into messages,
/// so quoted examples spanning multiple lines keep their quotation context.
pub fn writing_feedback_blocks(body: &str) -> Vec<WritingBlock> {
    writing_blocks_with(body, |text| humanize_writing(&text))
}

fn writing_blocks_with(body: &str, feedback: impl Fn(String) -> String) -> Vec<WritingBlock> {
    let mut blocks = Vec::new();
    for (i, mut part) in body.split(ESSAY_START).enumerate() {
        if i > 0 {
            let (essay, rest) = part.split_once(ESSAY_END).unwrap_or((part, ""));
            if !trim(essay).is_empty() {
                blocks.push((true, trim(essay).to_owned()));
            }
            part = rest;
        }
        let prose = feedback(part.replace(ESSAY_END, ""));
        for line in prose
            .split('\n')
            .map(trim)
            .filter(|p| !p.is_empty())
        {
            blocks.push((false, line.to_owned()));
        }
    }
    blocks
}

/// The answer model is told to address the student first and sometimes writes the
/// address itself ("＠Name …", "Name，…", "Name同学，…"). The first message gets the
/// reply prefix as well, so drop the model's own copy of that address. The name is
/// matched exactly and only at the start; nothing is dropped from essays.
fn without_own_address<'a>(block: &'a str, prefix: &str) -> &'a str {
    let Some(name) = trim(prefix)
        .strip_prefix(['@', '＠'])
        .filter(|s| !s.is_empty())
    else {
        let text = without_other_name(trim(block), "");
        return if text.len() == trim(block).len() {
            block
        } else {
            text
        };
    };
    let short = name.chars().count() == 1
        || name
            .chars()
            .all(|c| DECIMAL_DIGIT.is_match(c.encode_utf8(&mut [0; 4])));
    let separator = |rest: &str| {
        rest.is_empty()
            || rest.starts_with(whitespace)
            || rest.starts_with(['，', ',', '：', ':', '。', '!', '！', '?', '？'])
    };
    let classmate = |rest: &str| rest.strip_prefix("同学").is_some_and(separator);
    let words = |r: &str| r.chars().any(char::is_alphanumeric);
    let original = trim(block);
    let mut text = original;
    loop {
        let rest = text
            .strip_prefix(['@', '＠'])
            .and_then(|t| t.strip_prefix(name));
        // Only an address with words after it is dropped; "＠Name，" alone stays.
        match rest.filter(|r| classmate(r.trim_start_matches(whitespace)) || !short && separator(r))
        {
            Some(rest) if words(rest) => {
                // "＠Name，…" leaves no dangling "，" after the reply prefix.
                let rest = rest.trim_start_matches(whitespace);
                text = rest
                    .strip_prefix(['，', ',', '：', ':'])
                    .unwrap_or(rest)
                    .trim_start_matches(whitespace);
            }
            _ => break,
        }
    }
    if let Some(rest) = text
        .strip_prefix(name)
        .map(|r| r.trim_start_matches(whitespace))
    {
        // "1，2 两题…" from a student called "1" is content, not an address.
        if classmate(rest) {
            text = rest;
        } else if !short
            && let Some(after) = rest.strip_prefix(['，', ',', '：', ':'])
            && words(after)
        {
            text = after.trim_start_matches(whitespace);
        }
    }
    let text = without_other_name(text, name);
    if text.len() == original.len() {
        block
    } else {
        text
    }
}

/// Any other name at the start is not the student's to use (AA-173): the model copied
/// the real name from the paper ("某某同学，…") or made one up from the nickname ("乙丙，…"
/// for 丙丙). Keep "同学" and drop the name; a bare made-up name goes with its comma.
fn without_other_name<'a>(text: &'a str, name: &str) -> &'a str {
    static CLASSMATE: LazyLock<Regex> =
        LazyLock::new(|| compile(r"^([\p{Han}A-Za-z·]{1,6}?)同学[，,：:！!？?。\s]"));
    static BARE: LazyLock<Regex> = LazyLock::new(|| compile(r"^(\p{Han}{2,3})[，,][ \t]*"));
    // Words that begin ordinary sentences ("你说得对，", "可以，") rather than names.
    const PLAIN: &str = "的了是在有不没这那你我他她它们题选对错可会能要就都也还很吧呢吗啊和与或及但先再说看讲篇段句词空第每";
    if let Some(c) = CLASSMATE.captures(text)
        && &c[1] != name
    {
        return &text[c.get(1).unwrap().end()..];
    }
    if name.chars().count() >= 2
        && let Some(c) = BARE.captures(text)
        && &c[1] != name
        && !c[1].contains("同学")
        && c[1].chars().any(|ch| name.contains(ch))
        && !c[1].chars().any(|ch| PLAIN.contains(ch))
    {
        let rest = &text[c.get(0).unwrap().end()..];
        if rest.chars().any(char::is_alphanumeric) {
            return rest;
        }
    }
    text
}

pub fn freeze_messages(
    blocks: &[WritingBlock],
    prefix: &str,
    limit: i64,
) -> Result<Vec<String>, &'static str> {
    freeze_messages_with_address_policy(blocks, prefix, limit, true)
}

/// Reproduce a pre-AA-065 freeze only when validating an edit to a delivery
/// already frozen by an older version. The caller must verify its fixed text.
pub(crate) fn freeze_messages_preserving_address(
    blocks: &[WritingBlock],
    prefix: &str,
    limit: i64,
) -> Result<Vec<String>, &'static str> {
    freeze_messages_with_address_policy(blocks, prefix, limit, false)
}

fn freeze_messages_with_address_policy(
    blocks: &[WritingBlock],
    prefix: &str,
    limit: i64,
    clean_address: bool,
) -> Result<Vec<String>, &'static str> {
    let limit = usize::try_from(limit)
        .ok()
        .filter(|n| *n > 0)
        .ok_or("单条消息字数上限必须大于零")?;
    let mut result = Vec::new();
    let parts = blocks.iter().flat_map(|(essay, block)| {
        let whole = (*essay).then_some(block.as_str());
        let paragraphs = (!*essay).then(|| block.lines().map(trim).filter(|p| !p.is_empty()));
        whole
            .into_iter()
            .chain(paragraphs.into_iter().flatten())
            .map(move |text| (*essay, text))
    });
    for (essay, block) in parts {
        let prefixed;
        let mut text = if result.is_empty() {
            let block = if essay || !clean_address {
                block
            } else {
                without_own_address(block, prefix)
            };
            prefixed = format!("{prefix}{block}");
            prefixed.as_str()
        } else {
            block
        };
        while let Some((end, _)) = text.char_indices().nth(limit) {
            let piece = &text[..end];
            let cut = piece
                .rfind('\n')
                .map(|i| i + 1)
                .or_else(|| {
                    if essay {
                        None
                    } else {
                        sentence_ends(piece).last()
                    }
                })
                .or_else(|| piece.rfind(' ').map(|i| i + 1))
                .unwrap_or(end);
            result.push(text[..cut].to_owned());
            text = &text[cut..];
        }
        if !text.is_empty() {
            result.push(text.to_owned());
        }
    }
    Ok(result)
}

pub fn answer_messages(row: &Value, limit: i64) -> Result<Value, serde_json::Error> {
    let answer = row["answer"].as_str().unwrap_or_default();
    if !answer.is_empty()
        && let Some(frozen) = row["answer_messages"].as_str().filter(|s| !s.is_empty())
    {
        return serde_json::from_str(frozen);
    }
    Ok(serde_json::json!(segments(answer, limit)))
}

static MACHINE: LazyLock<Regex> = LazyLock::new(|| {
    compile(concat!(
        r"OCR|识别(?:文字|结果|错位|出来的|成了|有误|不准)|照片识别|文字识别|去手写|看图判对错|U2|",
        r"批改记录|图片目录|材料里|材料中|程序|识别出来错位|按识别"
    ))
});
static IMAGE_LABEL: LazyLock<Regex> = LazyLock::new(|| compile(r"图片[\s\x1c-\x1f]*(\d{1,2})"));
static LEFTOVER: LazyLock<Regex> =
    LazyLock::new(|| compile(r"【(?:看不清|汇总|范文开始|范文结束)[^】]*】[^\n]*"));
static TERMS: LazyLock<Regex> = LazyLock::new(|| compile(r"[A-Za-z]+|\d+"));
static SYSTEM_TERMS: LazyLock<Regex> = LazyLock::new(|| compile(r"OCR|U2"));
// Where the printed lead-in stops and the handwriting starts is checked before marking. A
// sentence that only recites that boundary to the student reads like a machine's notes.
static SHEET_BOUNDARY: LazyLock<Regex> = LazyLock::new(|| {
    // Match an exact boundary-only construction with English excerpts, not an
    // arbitrary sentence that happens to mention printing and handwriting.
    const EXCERPT: &str = r#"[“‘"']?[A-Za-z][A-Za-z0-9 .'’…-]*[”’"']?"#;
    let clause = format!(r"(?:答题纸上|卷面上)?\s*(?:第[一二12]段的?)?\s*印刷(?:引句|首句|部分|正文|开头|内容)?[ \t]*(?:到|至)[ \t]*{EXCERPT}[ \t]*(?:为止|结束)[，,][ \t]*(?:你|学生)?的?(?:续写)?手写(?:正文|部分|内容)?[ \t]*从[ \t]*{EXCERPT}[ \t]*(?:起笔|开始|起)");
    compile(&format!(
        r"^(?:{clause})(?:[；;，,][ \t]*{clause})*[ \t]*。?$"
    ))
});

fn without_sheet_boundary(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut quotes = Vec::new();
    for line in text.split_inclusive('\n') {
        let body = line.strip_suffix('\n').unwrap_or(line);
        let mut start = 0;
        for end in sentence_ends(body).chain(std::iter::once(body.len())) {
            let sentence = &body[start..end];
            if !quotes.is_empty() || !SHEET_BOUNDARY.is_match(trim(sentence)) {
                out.push_str(sentence);
            }
            // A boundary sentence quoted as part of a longer example is not the
            // teacher's own recap, even if there is another sentence after it.
            for ch in sentence.chars() {
                if quotes.last() == Some(&ch) {
                    quotes.pop();
                } else if let Some(close) = match ch {
                    '“' => Some('”'),
                    '‘' => Some('’'),
                    '「' => Some('」'),
                    '『' => Some('』'),
                    '"' | '`' => Some(ch),
                    _ => None,
                } {
                    quotes.push(close);
                }
            }
            start = end;
        }
        if body.len() != line.len() {
            out.push('\n');
        }
    }
    out
}

/// Only writing feedback, never a sample essay or an unrelated objective answer.
pub fn humanize_writing(text: &str) -> String {
    trim(&without_sheet_boundary(&humanize(text, None))).to_owned()
}

pub fn machine_sentences(text: &str) -> Vec<&str> {
    text.split_inclusive(|c: char| SENTENCE_ENDS.contains(c))
        .filter(|s| MACHINE.is_match(s))
        .collect()
}

pub type SentenceRewriter<'a> = dyn FnMut(&str) -> Option<String> + 'a;

pub fn humanize(text: &str, rewrite: Option<&mut SentenceRewriter<'_>>) -> String {
    let labels = IMAGE_LABEL.replace_all(text, "第${1}张图");
    let original = trim(&LEFTOVER.replace_all(&labels, "")).to_owned();
    let Some(rewrite) = rewrite else {
        return original;
    };
    let mut result = original.clone();
    for sentence in machine_sentences(&original) {
        let Some(new) = rewrite(sentence) else {
            continue;
        };
        let new = trim(&new);
        if new.is_empty()
            || MACHINE.is_match(new)
            || new.chars().count() * 2 > sentence.chars().count() * 3
        {
            continue;
        }
        let technical: HashSet<_> = SYSTEM_TERMS
            .find_iter(sentence)
            .map(|m| m.as_str())
            .collect();
        let replacement: HashSet<_> = TERMS.find_iter(new).map(|m| m.as_str()).collect();
        if TERMS
            .find_iter(sentence)
            .all(|m| technical.contains(m.as_str()) || replacement.contains(m.as_str()))
        {
            result = result.replace(sentence, new);
        }
    }
    result
}
