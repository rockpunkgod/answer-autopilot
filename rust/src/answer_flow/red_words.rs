//! The red word beside a grammar blank. The photo reader returns whatever it can
//! make of the handwriting: half words, a word from the next blank, or only the
//! letters that were changed. Such a reading may question our answer only when
//! it could fill the blank by itself (AA-192).
use std::collections::BTreeSet;

/// Words that fill a blank printed without a hint.
const FUNCTION: &str = "a an the and but or nor so yet for as if because though although while when where whenever wherever which who whom whose what whatever whoever whichever that whether how why until unless since before after once to of in on at by with from into about against between through during without within under over off out up down upon across among along behind beyond beside besides despite towards toward it he she they him them his her hers its their theirs our ours your yours my mine us we you me this these those there one ones another other others each every both either neither such than like itself himself herself themselves ourselves myself yourself";
/// Words that may stand around the changed form of a hint.
const AROUND: &str = "to be been being is are was were am has have had having will would can could may might should must do does did not more most the a an";
const ENDINGS: &str = "s es ies d ed ied ing er ers or ors est ly ily ment ments ion ions tion ation ations ition sion ssion ive al ful fully ness ity ability able ible ance ence ant ent ous ious less ship hood th t n en y al ally ist ism ure dom ate ify ize";

fn known(list: &str, word: &str) -> bool {
    list.split(' ').any(|w| w == word)
}

/// Whether `word` is a form of `hint`, judged by the shared beginning and a real ending.
fn inflected(word: &str, hint: &str) -> bool {
    if word == hint {
        return true;
    }
    let shared = word.bytes().zip(hint.bytes()).take_while(|(a, b)| a == b).count();
    if shared < 3 || shared + 3 < hint.len() {
        return false;
    }
    let b = word.as_bytes();
    // stop, stopped, stopping
    let doubled = shared == hint.len()
        && b.get(shared) == b.get(shared - 1)
        && matches!(word.get(shared + 1..), Some("ed" | "ing" | "er"));
    doubled
        || (shared.saturating_sub(1).max(3)..=shared).rev().any(|at| match &word[at..] {
            // "deliverd" lost a letter; only a hint ending in e takes a bare d.
            "" => hint.len() - at <= 1,
            "d" | "r" | "st" => at == hint.len() && hint.ends_with('e'),
            ending => known(ENDINGS, ending),
        })
}

pub fn fill(correction: &str, hint: &str) -> Option<String> {
    let text = correction.trim().trim_matches(['.', '。', ',', '，']).to_lowercase().replace('’', "'");
    let words: Vec<_> = text.split_whitespace().collect();
    if words.is_empty() || words.len() > 4 || !words.iter().all(|w| w.bytes().all(|b| b.is_ascii_lowercase() || matches!(b, b'\'' | b'-'))) {
        return None;
    }
    let hints: BTreeSet<_> = hint
        .to_lowercase()
        .split(|c: char| !c.is_ascii_alphabetic())
        .filter(|w| w.len() > 1)
        .map(str::to_owned)
        .collect();
    let fits = if hints.is_empty() {
        words.len() == 1 && known(FUNCTION, words[0])
    } else {
        let formed = |w: &&str| hints.iter().any(|h| inflected(w, h));
        words.iter().any(|w| formed(&w)) && words.iter().all(|w| formed(&w) || known(AROUND, w))
    };
    fits.then(|| words.join(" "))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fs_verify_039_only_a_red_word_that_fills_the_blank_questions_the_answer() {
        for (red, hint, fills) in [
            ("and", "", "and"),
            ("The", "", "the"),
            ("how", "", "how"),
            ("innovative", "innovate", "innovative"),
            ("permission", "permit", "permission"),
            ("delivered", "deliver", "delivered"),
            ("memorable", "memory", "memorable"),
            ("to finish", "finish", "to finish"),
            ("being pushed", "push", "being pushed"),
            ("had expected", "expect", "had expected"),
            ("stopped", "stop", "stopped"),
            ("largely", "large", "largely"),
            ("moved", "move", "moved"),
            ("studies", "study", "studies"),
        ] {
            assert_eq!(fill(red, hint).as_deref(), Some(fills), "{red} ({hint})");
        }
        // Real readings of handwriting that say nothing about the whole blank.
        for (red, hint) in [
            ("hwv", ""), ("gwd", ""), ("Par", "compare"), ("th", ""), ("eight", ""), ("lt", ""),
            ("had", "found"), ("had", "see"), ("being", "believe"), ("Which", "deliver"), ("without", "high"),
            ("Laraev", "large"), ("write", "shine"), ("deliverd", "deliver"), ("ha left to ve", "leave"),
            ("and rent", ""), ("dots directional", ""), ("不是", ""), ("", ""), ("?", ""),
        ] {
            assert_eq!(fill(red, hint), None, "{red} ({hint})");
        }
    }
}
