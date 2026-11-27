//! English text to the phonemes Kokoro reads (misaki's American English alphabet), using
//! misaki's pronunciation dictionaries, with rules for numbers, word endings, acronyms and
//! compounds, and a rough spelling-based guess for anything left.

use std::collections::HashMap;
use std::path::Path;

use anyhow::Context;

pub struct Phonemizer {
    words: HashMap<String, String>,
}

/// Where misaki's dictionaries come from.
pub const DICTIONARIES: [(&str, &str); 2] = [
    ("us_gold.json", "https://raw.githubusercontent.com/hexgrad/misaki/main/misaki/data/us_gold.json"),
    ("us_silver.json", "https://raw.githubusercontent.com/hexgrad/misaki/main/misaki/data/us_silver.json"),
];

const VOWELS: &str = "AIOQWYaiuæɐɑɒɔəɘɚɛɜɝɞɪʊʌᵊɨɵʉ";

impl Phonemizer {
    /// The dictionaries in `dir` (gold entries win over silver ones).
    pub fn load(dir: &Path) -> anyhow::Result<Self> {
        let mut words = HashMap::new();
        for (name, _) in DICTIONARIES.iter().rev() {
            let text = std::fs::read_to_string(dir.join(name)).with_context(|| format!("reading {name}"))?;
            let map: HashMap<String, serde_json::Value> = serde_json::from_str(&text).with_context(|| format!("reading {name}"))?;
            for (word, v) in map {
                let p = match &v {
                    serde_json::Value::String(p) => Some(p.clone()),
                    serde_json::Value::Object(tags) => tags.get("DEFAULT").and_then(|d| d.as_str()).map(str::to_string),
                    _ => None,
                };
                if let Some(p) = p {
                    words.insert(word, p);
                }
            }
        }
        Ok(Phonemizer { words })
    }

    #[cfg(test)]
    fn with(words: &[(&str, &str)]) -> Self {
        Phonemizer { words: words.iter().map(|(w, p)| (w.to_string(), p.to_string())).collect() }
    }

    /// Phonemes for `text`, with spaces between words and its punctuation kept.
    pub fn phonemes(&self, text: &str) -> String {
        let tokens = tokenize(&normalize(text));
        let mut out = String::new();
        for (i, t) in tokens.iter().enumerate() {
            match t {
                Token::Word(w) => {
                    let next = tokens[i + 1..].iter().find_map(|t| match t {
                        Token::Word(w) => Some(w.as_str()),
                        Token::Punct(_) => None,
                    });
                    if !out.is_empty() && !out.ends_with(' ') && !out.ends_with(['(', '“', '"']) {
                        out.push(' ');
                    }
                    out.push_str(&self.word(w, next));
                }
                Token::Punct(p) => {
                    if matches!(p, '(' | '“') && !out.is_empty() && !out.ends_with(' ') {
                        out.push(' ');
                    }
                    out.push(*p);
                }
            }
        }
        out.trim().to_string()
    }

    fn word(&self, w: &str, next: Option<&str>) -> String {
        let starts_vowel = next.is_some_and(|n| n.chars().next().is_some_and(|c| "aeiouAEIOU".contains(c)));
        match w {
            "a" | "A" if next.is_some() => return "ɐ".into(),
            "the" | "The" | "THE" => return if starts_vowel { "ði" } else { "ðə" }.into(),
            "to" | "To" => return if starts_vowel { "tʊ" } else { "tə" }.into(),
            "I" => return "ˈI".into(),
            _ => {}
        }
        self.lookup(w).unwrap_or_else(|| guess(w))
    }

    /// From the dictionaries, directly or by taking the word apart.
    fn lookup(&self, w: &str) -> Option<String> {
        if let Some(p) = self.exact(w) {
            return Some(p);
        }
        // Possessives.
        for suffix in ["'s", "’s"] {
            if let Some(stem) = w.strip_suffix(suffix)
                && let Some(p) = self.lookup(stem)
            {
                return Some(add_s(&p));
            }
        }
        if let Some(stem) = w.strip_suffix('\'')
            && let Some(p) = self.lookup(stem)
        {
            return Some(p);
        }
        // Hyphenated words, part by part.
        if w.contains('-') {
            let parts: Option<Vec<String>> = w.split('-').filter(|p| !p.is_empty()).map(|p| self.lookup(p).or_else(|| Some(guess(p)))).collect();
            return parts.map(|p| p.join(" "));
        }
        // Acronyms are spelled out.
        if w.len() <= 5 && w.len() > 1 && w.chars().all(|c| c.is_ascii_uppercase()) {
            return Some(spell(w));
        }
        let lower = w.to_lowercase();
        // Endings: -s, -es, -ies, -ed, -ing, -ly.
        type Ending<'a> = (&'a str, &'a [&'a str], fn(&str) -> String);
        let tries: [Ending; 6] = [
            ("ies", &["y"], add_s),
            ("es", &["", "e"], add_s),
            ("s", &[""], add_s),
            ("ed", &["", "e"], add_ed),
            ("ing", &["", "e"], |p| format!("{p}ɪŋ")),
            ("ly", &["", "le"], |p| format!("{p}li")),
        ];
        for (suffix, stems, add) in tries {
            let Some(stem) = lower.strip_suffix(suffix) else { continue };
            if stem.len() < 2 {
                continue;
            }
            for extra in stems.iter() {
                if let Some(p) = self.exact(&format!("{stem}{extra}")) {
                    return Some(add(&p));
                }
            }
            // "stopped", "running": a doubled last letter.
            let b = stem.as_bytes();
            if b.len() > 2 && b[b.len() - 1] == b[b.len() - 2] && let Some(p) = self.exact(&stem[..stem.len() - 1]) {
                return Some(add(&p));
            }
        }
        // Compounds: "thunderbolt" as "thunder" + "bolt".
        let chars: Vec<char> = lower.chars().collect();
        if chars.len() >= 6 {
            for cut in (3..=chars.len() - 3).rev() {
                let (a, b): (String, String) = (chars[..cut].iter().collect(), chars[cut..].iter().collect());
                if let (Some(pa), Some(pb)) = (self.exact(&a), self.exact(&b)) {
                    return Some(format!("{pa}{}", demote(&pb)));
                }
            }
        }
        None
    }

    /// The dictionaries as they are, then lowercased, then capitalized.
    fn exact(&self, w: &str) -> Option<String> {
        if let Some(p) = self.words.get(w) {
            return Some(p.clone());
        }
        let lower = w.to_lowercase();
        if let Some(p) = self.words.get(&lower) {
            return Some(p.clone());
        }
        let mut cap = lower.chars();
        let cap: String = cap.next().map(|c| c.to_uppercase().chain(cap).collect()).unwrap_or_default();
        self.words.get(&cap).cloned()
    }
}

/// Primary stress to secondary (the second half of a compound).
fn demote(p: &str) -> String {
    p.replace('ˈ', "ˌ")
}

/// "cats" /s/, "dogs" /z/, "buses" /ɪz/.
fn add_s(p: &str) -> String {
    match p.chars().last() {
        Some('p' | 't' | 'k' | 'f' | 'θ') => format!("{p}s"),
        Some('s' | 'z' | 'ʃ' | 'ʒ' | 'ʧ' | 'ʤ') => format!("{p}ᵻz"),
        _ => format!("{p}z"),
    }
}

/// "walked" /t/, "played" /d/, "wanted" /ɪd/.
fn add_ed(p: &str) -> String {
    match p.chars().last() {
        Some('t' | 'd') => format!("{p}ᵻd"),
        Some('p' | 'k' | 'f' | 'θ' | 's' | 'ʃ' | 'ʧ') => format!("{p}t"),
        _ => format!("{p}d"),
    }
}

/// Letter by letter, the last one stressed: "GPU" → ʤˌipˌijˈu.
fn spell(w: &str) -> String {
    let letters: Vec<&str> = w.chars().filter_map(|c| letter(c.to_ascii_uppercase())).collect();
    let n = letters.len();
    letters.iter().enumerate().map(|(i, l)| if i + 1 < n { demote(l) } else { l.to_string() }).collect()
}

fn letter(c: char) -> Option<&'static str> {
    Some(match c {
        'A' => "ˈA",
        'B' => "bˈi",
        'C' => "sˈi",
        'D' => "dˈi",
        'E' => "ˈi",
        'F' => "ˈɛf",
        'G' => "ʤˈi",
        'H' => "ˈAʧ",
        'I' => "ˈI",
        'J' => "ʤˈA",
        'K' => "kˈA",
        'L' => "ˈɛl",
        'M' => "ˈɛm",
        'N' => "ˈɛn",
        'O' => "ˈO",
        'P' => "pˈi",
        'Q' => "kjˈu",
        'R' => "ˈɑɹ",
        'S' => "ˈɛs",
        'T' => "tˈi",
        'U' => "jˈu",
        'V' => "vˈi",
        'W' => "dˈʌbᵊljˌu",
        'X' => "ˈɛks",
        'Y' => "wˈI",
        'Z' => "zˈi",
        _ => return None,
    })
}

/// A word nothing knows: short ones are spelled out, longer ones sounded out from their letters.
fn guess(w: &str) -> String {
    let lower = w.to_lowercase();
    if lower.chars().count() <= 3 || !lower.chars().any(|c| "aeiouy".contains(c)) {
        return spell(&w.to_uppercase());
    }
    const RULES: [(&str, &str); 31] = [
        ("tion", "ʃən"),
        ("sion", "ʒən"),
        ("ough", "O"),
        ("igh", "I"),
        ("tch", "ʧ"),
        ("ph", "f"),
        ("th", "θ"),
        ("sh", "ʃ"),
        ("ch", "ʧ"),
        ("ck", "k"),
        ("ng", "ŋ"),
        ("qu", "kw"),
        ("wh", "w"),
        ("ee", "i"),
        ("ea", "i"),
        ("oo", "u"),
        ("ou", "W"),
        ("ow", "O"),
        ("ai", "A"),
        ("ay", "A"),
        ("oa", "O"),
        ("oi", "Y"),
        ("oy", "Y"),
        ("au", "ɔ"),
        ("aw", "ɔ"),
        ("er", "ɚ"),
        ("ar", "ɑɹ"),
        ("or", "ɔɹ"),
        ("ir", "ɜɹ"),
        ("ur", "ɜɹ"),
        ("ew", "u"),
    ];
    let mut out = String::new();
    let mut rest = lower.as_str();
    while !rest.is_empty() {
        if let Some((g, p)) = RULES.iter().find(|(g, _)| rest.starts_with(g)) {
            out.push_str(p);
            rest = &rest[g.len()..];
            continue;
        }
        let c = rest.chars().next().expect("not empty");
        let last = rest.len() == c.len_utf8();
        out.push_str(match c {
            'a' => "æ",
            'e' if last => "",
            'e' => "ɛ",
            'i' => "ɪ",
            'o' => "ɑ",
            'u' => "ʌ",
            'y' if last => "i",
            'y' if out.is_empty() => "j",
            'y' => "ɪ",
            'c' => "k",
            'g' => "ɡ",
            'j' => "ʤ",
            'x' => "ks",
            'r' => "ɹ",
            'q' => "k",
            c if c.is_ascii_alphabetic() => &rest[..1],
            _ => "",
        });
        rest = &rest[c.len_utf8()..];
    }
    // Stress the first vowel.
    match out.char_indices().find(|(_, c)| VOWELS.contains(*c)) {
        Some((i, _)) => format!("{}ˈ{}", &out[..i], &out[i..]),
        None => out,
    }
}

enum Token {
    Word(String),
    Punct(char),
}

fn tokenize(text: &str) -> Vec<Token> {
    let mut out = Vec::new();
    let mut word = String::new();
    let flush = |word: &mut String, out: &mut Vec<Token>| {
        let w = word.trim_matches(|c| c == '-' || c == '\'');
        if !w.is_empty() {
            out.push(Token::Word(w.to_string()));
        }
        word.clear();
    };
    for c in text.chars() {
        if c.is_alphanumeric() || c == '\'' || c == '’' || (c == '-' && !word.is_empty()) {
            word.push(if c == '’' { '\'' } else { c });
        } else {
            flush(&mut word, &mut out);
            match c {
                '.' | ',' | '!' | '?' | ';' | ':' | '—' | '…' | '(' | ')' | '"' | '“' | '”' => out.push(Token::Punct(c)),
                '–' => out.push(Token::Punct('—')),
                _ => {}
            }
        }
    }
    flush(&mut word, &mut out);
    out
}

/// Numbers, symbols and links as words.
fn normalize(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 16);
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        // Links aren't read out.
        if text_at(&chars, i, "http://") || text_at(&chars, i, "https://") {
            while i < chars.len() && !chars[i].is_whitespace() {
                i += 1;
            }
            out.push_str(" a link ");
            continue;
        }
        if c.is_ascii_digit() || (c == '$' && chars.get(i + 1).is_some_and(char::is_ascii_digit)) {
            let dollars = c == '$';
            if dollars {
                i += 1;
            }
            let start = i;
            while i < chars.len() && (chars[i].is_ascii_digit() || (chars[i] == ',' && chars.get(i + 1).is_some_and(char::is_ascii_digit))) {
                i += 1;
            }
            let whole: String = chars[start..i].iter().filter(|c| **c != ',').collect();
            // A time: 11:30.
            if chars.get(i) == Some(&':') && chars.get(i + 1).is_some_and(char::is_ascii_digit) && chars.get(i + 2).is_some_and(char::is_ascii_digit) {
                let minutes: u64 = chars[i + 1..i + 3].iter().collect::<String>().parse().unwrap_or(0);
                i += 3;
                out.push(' ');
                out.push_str(&number(whole.parse().unwrap_or(0)));
                if minutes > 0 {
                    out.push(' ');
                    if minutes < 10 {
                        out.push_str("oh ");
                    }
                    out.push_str(&number(minutes));
                }
                out.push(' ');
                continue;
            }
            let mut spoken = match whole.parse::<u64>() {
                Ok(n) if whole.len() == 4 && (1100..2100).contains(&n) && !dollars => year(n),
                Ok(n) => number(n),
                Err(_) => whole.chars().map(|d| number(d.to_digit(10).unwrap_or(0) as u64)).collect::<Vec<_>>().join(" "),
            };
            // Decimals: 12.5 → twelve point five.
            if chars.get(i) == Some(&'.') && chars.get(i + 1).is_some_and(char::is_ascii_digit) {
                i += 1;
                spoken.push_str(" point");
                while i < chars.len() && chars[i].is_ascii_digit() {
                    spoken.push(' ');
                    spoken.push_str(&number(chars[i].to_digit(10).unwrap_or(0) as u64));
                    i += 1;
                }
            }
            // Ordinals: 1st, 22nd.
            let rest: String = chars[i..chars.len().min(i + 2)].iter().collect::<String>().to_lowercase();
            if ["st", "nd", "rd", "th"].contains(&rest.as_str()) && !chars.get(i + 2).is_some_and(|c| c.is_alphabetic()) {
                spoken = ordinal(&spoken);
                i += 2;
            }
            out.push(' ');
            out.push_str(&spoken);
            if dollars {
                out.push_str(if whole == "1" { " dollar" } else { " dollars" });
            }
            out.push(' ');
            continue;
        }
        match c {
            '%' => out.push_str(" percent "),
            '&' => out.push_str(" and "),
            '+' => out.push_str(" plus "),
            '=' => out.push_str(" equals "),
            '@' => out.push_str(" at "),
            '°' => out.push_str(" degrees "),
            '/' => out.push(' '),
            '_' | '*' | '#' | '`' | '~' | '|' | '<' | '>' | '[' | ']' | '{' | '}' => out.push(' '),
            c => out.push(c),
        }
        i += 1;
    }
    out
}

fn text_at(chars: &[char], i: usize, s: &str) -> bool {
    s.chars().enumerate().all(|(k, c)| chars.get(i + k).is_some_and(|x| x.eq_ignore_ascii_case(&c)))
}

const ONES: [&str; 20] = [
    "zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten", "eleven", "twelve", "thirteen", "fourteen",
    "fifteen", "sixteen", "seventeen", "eighteen", "nineteen",
];
const TENS: [&str; 10] = ["", "", "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety"];

fn number(n: u64) -> String {
    if n < 20 {
        return ONES[n as usize].into();
    }
    if n < 100 {
        let t = TENS[(n / 10) as usize];
        return if n.is_multiple_of(10) { t.into() } else { format!("{t} {}", ONES[(n % 10) as usize]) };
    }
    if n < 1000 {
        let rest = n % 100;
        let head = format!("{} hundred", ONES[(n / 100) as usize]);
        return if rest == 0 { head } else { format!("{head} {}", number(rest)) };
    }
    for (size, name) in [(1_000_000_000_000u64, "trillion"), (1_000_000_000, "billion"), (1_000_000, "million"), (1_000, "thousand")] {
        if n >= size {
            let rest = n % size;
            let head = format!("{} {name}", number(n / size));
            return if rest == 0 { head } else { format!("{head} {}", number(rest)) };
        }
    }
    unreachable!()
}

/// 1999 → nineteen ninety-nine, 2005 → two thousand five, 2026 → twenty twenty-six.
fn year(n: u64) -> String {
    let (hi, lo) = (n / 100, n % 100);
    if (2000..2010).contains(&n) || (lo == 0 && hi % 10 == 0) {
        return number(n);
    }
    match lo {
        0 => format!("{} hundred", number(hi)),
        1..=9 => format!("{} oh {}", number(hi), number(lo)),
        _ => format!("{} {}", number(hi), number(lo)),
    }
}

fn ordinal(spoken: &str) -> String {
    let (head, last) = spoken.rsplit_once(' ').map_or(("", spoken), |(h, l)| (h, l));
    let last = match last {
        "one" => "first".to_string(),
        "two" => "second".to_string(),
        "three" => "third".to_string(),
        "five" => "fifth".to_string(),
        "eight" => "eighth".to_string(),
        "nine" => "ninth".to_string(),
        "twelve" => "twelfth".to_string(),
        l if l.ends_with('y') => format!("{}ieth", &l[..l.len() - 1]),
        l => format!("{l}th"),
    };
    if head.is_empty() { last } else { format!("{head} {last}") }
}

/// Sentences, for speaking one at a time (long ones split at commas), each at most `max` chars.
pub fn sentences(text: &str, max: usize) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let chars: Vec<char> = text.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        cur.push(c);
        let next = chars.get(i + 1);
        let end = matches!(c, '.' | '!' | '?' | '…') && next.is_none_or(|n| n.is_whitespace());
        let soft = matches!(c, ',' | ';' | ':' | '—') && cur.chars().count() > max / 2;
        if end || soft || cur.chars().count() >= max {
            let s = cur.trim();
            if !s.is_empty() {
                out.push(s.to_string());
            }
            cur.clear();
        }
    }
    let s = cur.trim();
    if !s.is_empty() {
        out.push(s.to_string());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn g2p() -> Phonemizer {
        Phonemizer::with(&[
            ("hello", "həlˈO"),
            ("thunder", "θˈʌndəɹ"),
            ("bolt", "bˈOlt"),
            ("memory", "mˈɛməɹi"),
            ("walk", "wˈɔk"),
            ("want", "wˈɑnt"),
            ("stop", "stˈɑp"),
            ("dog", "dˈɔɡ"),
            ("eleven", "əlˈɛvᵊn"),
            ("is", "ˈɪz"),
            ("at", "æt"),
            ("percent", "pəɹsˈɛnt"),
            ("forty", "fˈɔɹɾi"),
            ("one", "wˈʌn"),
            ("claude", "klˈɔd"),
        ])
    }

    #[test]
    fn words_endings_and_compounds() {
        let g = g2p();
        assert_eq!(g.phonemes("Hello, Claude!"), "həlˈO, klˈɔd!");
        assert_eq!(g.phonemes("Thunderbolt"), "θˈʌndəɹbˌOlt");
        assert_eq!(g.phonemes("walked dogs wanted stopped"), "wˈɔkt dˈɔɡz wˈɑntᵻd stˈɑpt");
        assert_eq!(g.phonemes("the dog"), "ðə dˈɔɡ");
        assert_eq!(g.phonemes("GPU"), "ʤˌipˌijˈu");
    }

    #[test]
    fn numbers_read_as_words() {
        assert_eq!(normalize("at 11:30").split_whitespace().collect::<Vec<_>>(), ["at", "eleven", "thirty"]);
        assert_eq!(normalize("41%").split_whitespace().collect::<Vec<_>>(), ["forty", "one", "percent"]);
        assert_eq!(normalize("12.5").split_whitespace().collect::<Vec<_>>(), ["twelve", "point", "five"]);
        let words = |t: &str| normalize(t).split_whitespace().collect::<Vec<_>>().join(" ");
        assert_eq!(words("1,234,567"), "one million two hundred thirty four thousand five hundred sixty seven");
        assert_eq!(words("in 2026"), "in twenty twenty six");
        assert_eq!(words("the 22nd"), "the twenty second");
        assert_eq!(words("$5"), "five dollars");
        assert_eq!(g2p().phonemes("41%"), "fˈɔɹɾi wˈʌn pəɹsˈɛnt");
    }

    #[test]
    fn unknown_words_are_guessed() {
        assert_eq!(guess("zork"), "zˈɔɹk");
        assert_eq!(guess("xyz"), "ˌɛkswˌIzˈi");
    }

    #[test]
    fn sentences_split_for_speaking() {
        assert_eq!(sentences("Hi there. How are you? Fine!", 200), ["Hi there.", "How are you?", "Fine!"]);
        assert_eq!(sentences("Version 1.5 is out.", 200), ["Version 1.5 is out."]);
    }
}
