//! English cardinal and ordinal numbers, a port of the `num2words` package's
//! `lang_EN` (checked against it by `tests/data/num2words.json`).

#[derive(Clone, Debug)]
enum Node {
    Pair(String, u128),
    List(Vec<Node>),
}

const HIGH: [(u32, &str); 21] = [
    (63, "vigintillion"),
    (60, "novemdecillion"),
    (57, "octodecillion"),
    (54, "septendecillion"),
    (51, "sexdecillion"),
    (48, "quindecillion"),
    (45, "quattuordecillion"),
    (42, "tredecillion"),
    (39, "duodecillion"),
    (36, "undecillion"),
    (33, "decillion"),
    (30, "nonillion"),
    (27, "octillion"),
    (24, "septillion"),
    (21, "sextillion"),
    (18, "quintillion"),
    (15, "quadrillion"),
    (12, "trillion"),
    (9, "billion"),
    (6, "million"),
    (3, "thousand"),
];

const MID: [(u128, &str); 12] = [
    (100, "hundred"),
    (90, "ninety"),
    (80, "eighty"),
    (70, "seventy"),
    (60, "sixty"),
    (50, "fifty"),
    (40, "forty"),
    (30, "thirty"),
    (20, "twenty"),
    (19, "nineteen"),
    (18, "eighteen"),
    (17, "seventeen"),
];

const LOW: [&str; 17] = [
    "sixteen", "fifteen", "fourteen", "thirteen", "twelve", "eleven", "ten", "nine", "eight",
    "seven", "six", "five", "four", "three", "two", "one", "zero",
];

/// Every card, largest first (the order `splitnum` walks them in).
fn cards() -> Vec<(u128, String)> {
    let mut v: Vec<(u128, String)> = Vec::new();
    for (exp, name) in HIGH {
        if let Some(pow) = 10u128.checked_pow(exp) {
            v.push((pow, name.to_string()));
        }
    }
    for (n, w) in MID {
        v.push((n, w.to_string()));
    }
    for (i, w) in LOW.iter().enumerate() {
        v.push((16 - i as u128, w.to_string()));
    }
    v
}

fn merge(l: (String, u128), r: (String, u128)) -> (String, u128) {
    let (lt, ln) = l;
    let (rt, rn) = r;
    if ln == 1 && rn < 100 {
        (rt, rn)
    } else if 100 > ln && ln > rn {
        (format!("{lt}-{rt}"), ln + rn)
    } else if ln >= 100 && 100 > rn {
        (format!("{lt} and {rt}"), ln + rn)
    } else if rn > ln {
        (format!("{lt} {rt}"), ln * rn)
    } else {
        (format!("{lt}, {rt}"), ln + rn)
    }
}

fn splitnum(value: u128, cards: &[(u128, String)]) -> Vec<Node> {
    for (elem, word) in cards {
        if *elem > value {
            continue;
        }
        let mut out = Vec::new();
        let (div, modv) = if value == 0 {
            (1, 0)
        } else {
            (value / elem, value % elem)
        };
        if div == 1 {
            out.push(Node::Pair("one".into(), 1));
        } else {
            out.push(Node::List(splitnum(div, cards)));
        }
        out.push(Node::Pair(word.clone(), *elem));
        if modv > 0 {
            out.push(Node::List(splitnum(modv, cards)));
        }
        return out;
    }
    Vec::new()
}

fn clean(mut val: Vec<Node>) -> Node {
    loop {
        if val.len() == 1 {
            return val.remove(0);
        }
        let mut out: Vec<Node> = Vec::new();
        if let (Node::Pair(..), Node::Pair(..)) = (&val[0], &val[1]) {
            let rest: Vec<Node> = val.split_off(2);
            let right = val.pop().unwrap();
            let left = val.pop().unwrap();
            if let (Node::Pair(lt, ln), Node::Pair(rt, rn)) = (left, right) {
                let (t, n) = merge((lt, ln), (rt, rn));
                out.push(Node::Pair(t, n));
            }
            if !rest.is_empty() {
                out.push(Node::List(rest));
            }
        } else {
            for elem in val {
                match elem {
                    Node::List(mut l) => {
                        if l.len() == 1 {
                            out.push(l.remove(0));
                        } else {
                            out.push(clean(l));
                        }
                    }
                    p => out.push(p),
                }
            }
        }
        val = out;
    }
}

/// "one hundred and one", "twelve thousand, three hundred and forty-five".
pub fn cardinal(n: u128) -> String {
    let c = cards();
    match clean(splitnum(n, &c)) {
        Node::Pair(t, _) => t,
        Node::List(_) => String::new(),
    }
}

fn ordinal_word(word: &str) -> String {
    let w = word.to_lowercase();
    let fixed = match w.as_str() {
        "one" => Some("first"),
        "two" => Some("second"),
        "three" => Some("third"),
        "four" => Some("fourth"),
        "five" => Some("fifth"),
        "six" => Some("sixth"),
        "seven" => Some("seventh"),
        "eight" => Some("eighth"),
        "nine" => Some("ninth"),
        "ten" => Some("tenth"),
        "eleven" => Some("eleventh"),
        "twelve" => Some("twelfth"),
        _ => None,
    };
    if let Some(f) = fixed {
        return f.to_string();
    }
    let mut w = w;
    if w.ends_with('y') {
        w.pop();
        w.push_str("ie");
    }
    w.push_str("th");
    w
}

/// "first", "twenty-first", "one hundredth".
pub fn ordinal(n: u128) -> String {
    let card = cardinal(n);
    let mut words: Vec<&str> = card.split(' ').collect();
    let last = words.pop().unwrap_or("");
    let mut dashed: Vec<String> = last.split('-').map(str::to_string).collect();
    let tail = dashed.pop().unwrap_or_default();
    dashed.push(ordinal_word(&tail));
    let joined = dashed.join("-");
    words.push(&joined);
    words.join(" ")
}

/// Arbitrary-length cardinal number as lowercase words (up to vigintillion `10^63`,
/// falling back to digit-by-digit capped at 24 digits above `10^66 - 1`).
pub fn cardinal_str(digits: &str) -> Vec<String> {
    let clean: String = digits.chars().filter(|c| c.is_ascii_digit()).collect();
    let trimmed = clean.trim_start_matches('0');
    if trimmed.is_empty() {
        return vec!["zero".to_string()];
    }
    let bytes = trimmed.as_bytes();
    let num_groups = bytes.len().div_ceil(3);
    if num_groups > HIGH.len() + 1 {
        return trimmed
            .bytes()
            .take(24)
            .map(|b| LOW[16 - (b - b'0') as usize].to_string())
            .collect();
    }
    let mut out: Vec<String> = Vec::new();
    let mut pos = 0usize;
    for group_i in 0..num_groups {
        let end = if group_i == 0 && bytes.len() % 3 != 0 {
            bytes.len() % 3
        } else {
            pos + 3
        };
        let chunk_str = std::str::from_utf8(&bytes[pos..end]).unwrap();
        pos = end;
        let val: u128 = chunk_str.parse().unwrap();
        if val == 0 {
            continue;
        }
        let scale_idx = num_groups - 1 - group_i;
        if scale_idx == 0 && !out.is_empty() && val < 100 {
            out.push("and".to_string());
        }
        let chunk_words = cardinal(val);
        for w in chunk_words.split(|c: char| c.is_whitespace() || c == '-') {
            if !w.is_empty() {
                out.push(w.to_string());
            }
        }
        if scale_idx > 0 {
            out.push(HIGH[HIGH.len() - scale_idx].1.to_string());
        }
    }
    if out.is_empty() {
        out.push("zero".to_string());
    }
    out
}

/// Arbitrary-length ordinal number as lowercase words.
pub fn ordinal_str(digits: &str) -> Vec<String> {
    let mut words = cardinal_str(digits);
    if let Some(last) = words.last_mut() {
        *last = ordinal_word(last);
    }
    words
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_python_num2words() {
        let raw = include_str!("../tests/data/num2words.json");
        let rows: Vec<(u64, String, String)> = serde_json::from_str(raw).unwrap();
        assert!(rows.len() > 1000);
        for (n, card, ord) in rows {
            let n = n as u128;
            assert_eq!(cardinal(n), card, "cardinal {n}");
            assert_eq!(ordinal(n), ord, "ordinal {n}");
        }
    }

    #[test]
    fn big_cardinals_and_ordinals() {
        assert_eq!(cardinal_str("0"), vec!["zero"]);
        assert_eq!(cardinal_str("000"), vec!["zero"]);
        assert_eq!(ordinal_str("0"), vec!["zeroth"]);
        assert_eq!(cardinal_str("1000000000000000"), vec!["one", "quadrillion"]);
        assert_eq!(
            ordinal_str("1000000000000000"),
            vec!["one", "quadrillionth"]
        );
        assert_eq!(
            cardinal_str("1000000000000007"),
            vec!["one", "quadrillion", "and", "seven"]
        );
        assert_eq!(
            ordinal_str("1000000000000007"),
            vec!["one", "quadrillion", "and", "seventh"]
        );
        assert_eq!(
            cardinal_str("1000000000000000000000000000000000"),
            vec!["one", "decillion"]
        );
        let vig = format!("1{}", "0".repeat(63));
        assert_eq!(cardinal_str(&vig), vec!["one", "vigintillion"]);
        assert_eq!(ordinal_str(&vig), vec!["one", "vigintillionth"]);

        let huge = format!("1{}", "0".repeat(66));
        let huge_words = cardinal_str(&huge);
        assert_eq!(huge_words.len(), 24);
        assert_eq!(huge_words[0], "one");
        assert!(huge_words[1..].iter().all(|w| w == "zero"));
        let huge_ord = ordinal_str(&huge);
        assert_eq!(huge_ord.len(), 24);
        assert_eq!(huge_ord.last().map(String::as_str), Some("zeroth"));

        assert!(cardinal(u128::MAX).contains("undecillion"));
    }
}
