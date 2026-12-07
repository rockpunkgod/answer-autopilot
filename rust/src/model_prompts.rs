//! Static model instructions and exact order of the evidence already in a question.
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};

pub const CLASSIFY: &str = include_str!("../resources/classify.txt");
static ANSWER: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../resources/answer.json"))
        .expect("invalid bundled answer instructions")
});

pub struct AnswerPrompts {
    course: PathBuf,
    bundle: PathBuf,
    skills: HashMap<String, String>,
}

fn read_text(path: &Path) -> io::Result<String> {
    std::fs::read_to_string(path).map(|s| s.replace("\r\n", "\n").replace('\r', "\n"))
}

impl AnswerPrompts {
    pub fn new(course: PathBuf, bundle: PathBuf) -> Self {
        Self {
            course,
            bundle,
            skills: HashMap::new(),
        }
    }

    fn skills(&mut self, kind: &str) -> io::Result<&str> {
        if !self.skills.contains_key(kind) {
            let key = ANSWER["aliases"][kind].as_str().unwrap_or(kind);
            let files = ANSWER["files"][key]
                .as_array()
                .or_else(|| ANSWER["files"]["其他英语问题"].as_array())
                .unwrap();
            let mut parts = Vec::new();
            for relative in files.iter().filter_map(Value::as_str) {
                for root in [&self.course, &self.bundle.join("skills")] {
                    match read_text(&root.join(relative)) {
                        Ok(text) => {
                            parts.push(format!("--- {relative} ---\n{text}"));
                            break;
                        }
                        Err(e) if e.kind() == io::ErrorKind::InvalidData => return Err(e),
                        Err(_) => continue,
                    }
                }
            }
            let text = if parts.is_empty() {
                "（课程 Skill 文件不可用，按高考英语常规讲法回答。）".to_owned()
            } else {
                parts.join("\n\n")
            };
            self.skills.insert(kind.to_owned(), text);
        }
        Ok(&self.skills[kind])
    }

    pub fn answer_system(&mut self, kind: &str, custom: &str) -> io::Result<String> {
        let spec = if custom.trim().is_empty() {
            match read_text(&self.bundle.join("answer_spec.md")) {
                Ok(text)=>text,
                Err(e) if e.kind()==io::ErrorKind::InvalidData=>return Err(e),
                Err(_)=>"最后必须单独一段，以【汇总】开头，按原题号给出答案；没有题号答案时写【汇总】无。".into()
            }
        } else {
            custom.trim().to_owned()
        };
        let template = ANSWER["preamble"].as_str().unwrap();
        let (start, remainder) = template.split_once("{spec}").unwrap();
        let (middle, end) = remainder.split_once("{skills}").unwrap();
        let files = self.skills(kind)?;
        let tail = ANSWER["tail"][kind].as_str().unwrap_or("");
        let mut system = format!("{start}{spec}{middle}{files}{end}{tail}");
        if crate::planning::is_writing(kind) {
            system.push_str("\n回复学生时不出现“第N张图”等内部图片编号。批改手写习作时，如附有习作照片，以照片为准，识别文字只作辅助。学生划掉的词不算正文。人眼能读清的字按原字读，不说字迹像别的词，也不把识别差异当成拼写错误。卷面印刷段首句和题目给定的句子不改，只评学生最终保留的手写正文。");
        }
        Ok(system)
    }
}

type Fingerprint = [u8; 32];
struct Previous {
    owner: Option<String>,
    ticket: i64,
    order: Vec<Fingerprint>,
}

#[derive(Default)]
pub struct PlanningOrder {
    recent: Mutex<VecDeque<Previous>>,
}

impl PlanningOrder {
    pub fn order(
        &self,
        student: Option<&str>,
        ticket: i64,
        batches: BTreeMap<i64, Vec<String>>,
    ) -> Vec<String> {
        let mut keys = Vec::new();
        let mut chunks: HashMap<Fingerprint, (i64, Vec<String>)> = HashMap::new();
        for (&qid, blocks) in &batches {
            for block in blocks {
                let key: Fingerprint = Sha256::digest(block.as_bytes()).into();
                let entry = chunks.entry(key).or_insert_with(|| {
                    keys.push(key);
                    (qid, Vec::new())
                });
                entry.0 = qid;
                entry.1.push(block.to_owned());
            }
        }
        let mut recent = self.recent.lock().unwrap_or_else(|e| e.into_inner());
        let mut best = None;
        let mut longest = 0;
        for prev in recent.iter().rev() {
            if prev.owner.as_deref() != student
                || (prev.ticket != ticket && !batches.contains_key(&prev.ticket))
            {
                continue;
            }
            let mut length = 0;
            for key in &prev.order {
                let Some((_, copies)) = chunks.get(key) else {
                    break;
                };
                length += copies[0].chars().count();
            }
            if length > longest {
                longest = length;
                best = Some(prev);
            }
        }
        let order = if let Some(prev) = best {
            let mut used = HashSet::new();
            prev.order
                .iter()
                .chain(keys.iter())
                .copied()
                .filter(|k| chunks.contains_key(k) && used.insert(*k))
                .collect()
        } else {
            keys.sort_by_key(|key| std::cmp::Reverse(chunks[key].0));
            keys
        };
        if recent.len() == 256 {
            recent.pop_front();
        }
        recent.push_back(Previous {
            owner: student.map(str::to_owned),
            ticket,
            order: order.clone(),
        });
        drop(recent);
        order
            .into_iter()
            .flat_map(|key| chunks.remove(&key).unwrap().1)
            .collect()
    }
}
