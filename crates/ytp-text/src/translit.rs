//! Zero-dependency multilingual transliterator converting non-ASCII scripts and
//! accented Latin text into English-pronounceable ASCII words for YTP speech
//! stitching.

use std::sync::OnceLock;

/// Returns `true` if `s` contains any non-ASCII character.
#[inline]
pub fn has_non_ascii(s: &str) -> bool {
    !s.is_ascii()
}

/// Converts non-ASCII scripts and accented words into space-separated,
/// English-pronounceable ASCII words while preserving ASCII words, numbers, and
/// basic punctuation (`.`, `!`, `?`, `,`, `'`).
///
/// Fast-paths pure ASCII strings by returning `s.to_string()` unchanged.
pub fn transliterate_text(s: &str) -> String {
    if s.is_ascii() {
        return s.to_string();
    }

    let chars: Vec<char> = s.chars().collect();
    let has_kana = chars.iter().copied().any(is_kana);
    let mut out = OutputBuf::with_capacity(s.len() * 2);
    let mut i = 0;

    while i < chars.len() {
        let c = chars[i];

        if c.is_whitespace() || c == '・' || c == '\u{3000}' {
            out.mark_space();
            i += 1;
            continue;
        }

        match c {
            '.' | '。' | '．' => {
                out.push_punct('.');
                i += 1;
                continue;
            }
            '!' | '！' => {
                out.push_punct('!');
                i += 1;
                continue;
            }
            '?' | '？' => {
                out.push_punct('?');
                i += 1;
                continue;
            }
            ',' | '、' | '，' => {
                out.push_punct(',');
                i += 1;
                continue;
            }
            '\'' | '’' | '‘' | '＇' => {
                if i + 1 < chars.len()
                    && (chars[i + 1].is_alphanumeric() || is_latin_letter(chars[i + 1]))
                {
                    out.push_word("'");
                    out.need_space = false;
                } else {
                    out.push_punct('\'');
                }
                i += 1;
                continue;
            }
            '-' | '‐' | '–' | '—' | '−' => {
                out.mark_space();
                i += 1;
                continue;
            }
            _ => {}
        }

        if c.is_ascii_digit() {
            let start = i;
            while i < chars.len() && chars[i].is_ascii_digit() {
                i += 1;
            }
            let num: String = chars[start..i].iter().collect();
            out.push_word(&num);
            continue;
        }

        if is_latin_letter(c) {
            let start = i;
            while i < chars.len()
                && (is_latin_letter(chars[i])
                    || is_combining_latin(chars[i])
                    || ((chars[i] == '\'' || chars[i] == '’')
                        && i + 1 < chars.len()
                        && is_latin_letter(chars[i + 1])))
            {
                i += 1;
            }
            let raw: String = chars[start..i].iter().collect();
            let word = transliterate_latin_word(&raw);
            out.push_word(&word);
            continue;
        }

        if let Some((len, romaji)) = match_japanese_word(&chars[i..], has_kana) {
            out.push_word(romaji);
            i += len;
            continue;
        }

        if is_kana(c) {
            let start = i;
            while i < chars.len() && (is_kana(chars[i]) || chars[i] == 'ー') {
                i += 1;
            }
            let romaji = transliterate_kana(&chars[start..i]);
            out.push_word(&romaji);
            continue;
        }

        if is_cjk_ideograph(c) {
            if let Some(syl) = lookup_hanzi(c) {
                out.push_word(syl);
            }
            i += 1;
            continue;
        }

        if is_hangul_syllable(c) {
            let syl = transliterate_hangul_syllable(c);
            out.push_word(&syl);
            i += 1;
            continue;
        }

        if is_hebrew(c) {
            let start = i;
            while i < chars.len() && is_hebrew(chars[i]) {
                i += 1;
            }
            let word = transliterate_hebrew_word(&chars[start..i]);
            out.push_word(&word);
            continue;
        }

        if is_arabic(c) {
            let start = i;
            while i < chars.len() && is_arabic(chars[i]) {
                i += 1;
            }
            let word = transliterate_arabic_word(&chars[start..i]);
            out.push_word(&word);
            continue;
        }

        if is_cyrillic(c) {
            let start = i;
            while i < chars.len() && is_cyrillic(chars[i]) {
                i += 1;
            }
            let word = transliterate_cyrillic_word(&chars[start..i]);
            out.push_word(&word);
            continue;
        }

        if is_greek(c) {
            let start = i;
            while i < chars.len() && is_greek(chars[i]) {
                i += 1;
            }
            let word = transliterate_greek_word(&chars[start..i]);
            out.push_word(&word);
            continue;
        }

        // Other unknown non-ASCII symbols act as word boundaries.
        out.mark_space();
        i += 1;
    }

    out.buf
}

struct OutputBuf {
    buf: String,
    need_space: bool,
}

impl OutputBuf {
    fn with_capacity(cap: usize) -> Self {
        Self {
            buf: String::with_capacity(cap),
            need_space: false,
        }
    }

    fn push_word(&mut self, word: &str) {
        if word.is_empty() {
            return;
        }
        if !self.buf.is_empty() && self.need_space {
            self.buf.push(' ');
        }
        self.buf.push_str(word);
        self.need_space = true;
    }

    fn push_punct(&mut self, p: char) {
        if p == '\'' && self.buf.is_empty() {
            self.buf.push('\'');
            self.need_space = false;
            return;
        }
        self.buf.push(p);
        self.need_space = p != '\'';
    }

    fn mark_space(&mut self) {
        if !self.buf.is_empty() {
            self.need_space = true;
        }
    }
}

#[inline]
fn is_hiragana(c: char) -> bool {
    ('\u{3040}'..='\u{309F}').contains(&c)
}

#[inline]
fn is_katakana(c: char) -> bool {
    ('\u{30A0}'..='\u{30FF}').contains(&c)
}

#[inline]
fn is_kana(c: char) -> bool {
    is_hiragana(c) || is_katakana(c)
}

#[inline]
fn is_cjk_ideograph(c: char) -> bool {
    ('\u{4E00}'..='\u{9FFF}').contains(&c) || ('\u{3400}'..='\u{4DBF}').contains(&c)
}

#[inline]
fn is_hangul_syllable(c: char) -> bool {
    ('\u{AC00}'..='\u{D7A3}').contains(&c)
}

#[inline]
fn is_hebrew(c: char) -> bool {
    ('\u{0590}'..='\u{05FF}').contains(&c)
}

#[inline]
fn is_arabic(c: char) -> bool {
    ('\u{0600}'..='\u{06FF}').contains(&c)
}

#[inline]
fn is_cyrillic(c: char) -> bool {
    ('\u{0400}'..='\u{04FF}').contains(&c)
}

#[inline]
fn is_greek(c: char) -> bool {
    ('\u{0370}'..='\u{03FF}').contains(&c) || ('\u{1F00}'..='\u{1FFF}').contains(&c)
}

#[inline]
fn is_combining_latin(c: char) -> bool {
    ('\u{0300}'..='\u{036F}').contains(&c)
}

#[inline]
fn is_latin_letter(c: char) -> bool {
    c.is_alphabetic()
        && (c.is_ascii_alphabetic()
            || ('\u{00C0}'..='\u{024F}').contains(&c)
            || ('\u{1E00}'..='\u{1EFF}').contains(&c))
}

// ============================================================================
// Japanese (Kanji compounds + Hepburn Hiragana/Katakana)
// ============================================================================

struct JpEntry {
    word: &'static str,
    romaji: &'static str,
    unmistakable: bool,
}

const fn jp(word: &'static str, romaji: &'static str, unmistakable: bool) -> JpEntry {
    JpEntry {
        word,
        romaji,
        unmistakable,
    }
}

/// Common Japanese Kanji words/compounds and irregular Kana greetings.
/// Matched longest-first when Kana is present or for unmistakably Japanese entries.
static JP_COMPOUNDS: &[JpEntry] = &[
    // Irregular / particle-bearing Kana greetings
    jp("ありがとうございます", "arigatou gozaimasu", true),
    jp("ごちそうさまでした", "gochisousama deshita", true),
    jp("おねがいします", "onegaishimasu", true),
    jp("お願いします", "onegaishimasu", true),
    jp("いただきます", "itadakimasu", true),
    jp("ごちそうさま", "gochisousama", true),
    jp("すみません", "sumimasen", true),
    jp("さようなら", "sayounara", true),
    jp("こんにちは", "konnichiwa", true),
    jp("こんばんは", "konbanwa", true),
    jp("おはよう", "ohayou", true),
    jp("おやすみ", "oyasumi", true),
    jp("ありがとう", "arigatou", true),
    // Multi-char Kanji compounds & okurigana words
    jp("日本語", "nihongo", true),
    jp("大丈夫", "daijoubu", true),
    jp("可愛い", "kawaii", true),
    jp("美味しい", "oishii", true),
    jp("新しい", "atarashii", true),
    jp("大きい", "ookii", true),
    jp("小さい", "chiisai", true),
    jp("楽しい", "tanoshii", true),
    jp("嬉しい", "ureshii", true),
    jp("悲しい", "kanashii", true),
    jp("面白い", "omoshiroi", true),
    jp("食べる", "taberu", true),
    jp("飲む", "nomu", true),
    jp("見る", "miru", true),
    jp("聞く", "kiku", true),
    jp("話す", "hanasu", true),
    jp("読む", "yomu", true),
    jp("書く", "kaku", true),
    jp("行く", "iku", true),
    jp("来る", "kuru", true),
    jp("帰る", "kaeru", true),
    jp("好き", "suki", true),
    jp("嫌い", "kirai", true),
    jp("古い", "furui", true),
    jp("良い", "yoi", true),
    jp("悪い", "warui", true),
    jp("綺麗", "kirei", true),
    jp("凄い", "sugoi", true),
    jp("新幹線", "shinkansen", true),
    jp("秋葉原", "akihabara", true),
    jp("北海道", "hokkaido", true),
    jp("富士山", "fujisan", true),
    jp("日本", "nihon", true),
    jp("東京", "tokyo", true),
    jp("大阪", "osaka", true),
    jp("京都", "kyoto", true),
    jp("沖縄", "okinawa", true),
    jp("新宿", "shinjuku", true),
    jp("渋谷", "shibuya", true),
    jp("先生", "sensei", true),
    jp("彼女", "kanojo", true),
    jp("友達", "tomodachi", true),
    jp("仕事", "shigoto", true),
    jp("子供", "kodomo", true),
    jp("馬鹿", "baka", true),
    jp("阿呆", "aho", true),
    jp("最悪", "saiaku", true),
    jp("音楽", "ongaku", true),
    jp("映画", "eiga", true),
    jp("漫画", "manga", true),
    jp("昨日", "kinou", true),
    jp("神社", "jinja", true),
    jp("着物", "kimono", true),
    jp("忍者", "ninja", true),
    jp("寿司", "sushi", true),
    jp("刺身", "sashimi", true),
    jp("侍", "samurai", true),
    jp("桜", "sakura", true),
    // Shared Sino-Japanese compounds & single-Kanji words (matched when Kana is present)
    jp("世界", "sekai", false),
    jp("人間", "ningen", false),
    jp("時間", "jikan", false),
    jp("今日", "kyou", false),
    jp("明日", "ashita", false),
    jp("家族", "kazoku", false),
    jp("学校", "gakkou", false),
    jp("大人", "otona", false),
    jp("本当", "hontou", false),
    jp("最高", "saikou", false),
    jp("今", "ima", false),
    jp("私", "watashi", false),
    jp("僕", "boku", false),
    jp("俺", "ore", false),
    jp("彼", "kare", false),
    jp("神", "kami", false),
    jp("愛", "ai", false),
    jp("心", "kokoro", false),
    jp("夢", "yume", false),
    jp("空", "sora", false),
    jp("海", "umi", false),
    jp("山", "yama", false),
    jp("川", "kawa", false),
    jp("花", "hana", false),
    jp("猫", "neko", false),
    jp("犬", "inu", false),
    jp("水", "mizu", false),
    jp("火", "hi", false),
    jp("風", "kaze", false),
    jp("雨", "ame", false),
    jp("雪", "yuki", false),
    jp("光", "hikari", false),
    jp("闇", "yami", false),
    jp("死", "shi", false),
    jp("生", "sei", false),
    jp("男", "otoko", false),
    jp("女", "onna", false),
];

fn match_japanese_word(slice: &[char], has_kana: bool) -> Option<(usize, &'static str)> {
    let first = *slice.first()?;
    let mut best: Option<(usize, &'static str)> = None;

    for entry in JP_COMPOUNDS {
        if !entry.unmistakable && !has_kana {
            continue;
        }
        let mut ech = entry.word.chars();
        if ech.next() != Some(first) {
            continue;
        }
        let mut idx = 1;
        let mut matched = true;
        for ec in ech {
            if idx >= slice.len() || slice[idx] != ec {
                matched = false;
                break;
            }
            idx += 1;
        }
        if matched && best.map_or(true, |(blen, _)| idx > blen) {
            best = Some((idx, entry.romaji));
        }
    }

    best
}

fn transliterate_kana(chars: &[char]) -> String {
    let norm: Vec<char> = chars
        .iter()
        .map(|&c| {
            if ('\u{30A1}'..='\u{30F6}').contains(&c) {
                char::from_u32(c as u32 - 0x60).unwrap_or(c)
            } else {
                c
            }
        })
        .collect();

    let mut out = String::with_capacity(norm.len() * 2);
    let mut i = 0;

    while i < norm.len() {
        let c = norm[i];
        if c == 'っ' {
            if let Some((_, next)) = match_kana_unit(&norm[i + 1..]) {
                if next.starts_with("ch") {
                    out.push('t');
                } else if let Some(b) = next.bytes().next() {
                    if b.is_ascii_alphabetic() && !matches!(b, b'a' | b'e' | b'i' | b'o' | b'u') {
                        out.push(b as char);
                    }
                }
            }
            i += 1;
        } else if c == 'ー' {
            if let Some(last) = out.bytes().last() {
                if matches!(last, b'a' | b'e' | b'i' | b'o' | b'u') {
                    out.push(last as char);
                }
            }
            i += 1;
        } else if let Some((len, romaji)) = match_kana_unit(&norm[i..]) {
            out.push_str(romaji);
            i += len;
        } else {
            i += 1;
        }
    }

    out
}

fn match_kana_unit(norm: &[char]) -> Option<(usize, &'static str)> {
    if norm.len() >= 2 {
        let pair = match (norm[0], norm[1]) {
            // Standard yoon digraphs
            ('き', 'ゃ') => Some("kya"),
            ('き', 'ゅ') => Some("kyu"),
            ('き', 'ょ') => Some("kyo"),
            ('し', 'ゃ') => Some("sha"),
            ('し', 'ゅ') => Some("shu"),
            ('し', 'ょ') => Some("sho"),
            ('ち', 'ゃ') => Some("cha"),
            ('ち', 'ゅ') => Some("chu"),
            ('ち', 'ょ') => Some("cho"),
            ('に', 'ゃ') => Some("nya"),
            ('に', 'ゅ') => Some("nyu"),
            ('に', 'ょ') => Some("nyo"),
            ('ひ', 'ゃ') => Some("hya"),
            ('ひ', 'ゅ') => Some("hyu"),
            ('ひ', 'ょ') => Some("hyo"),
            ('み', 'ゃ') => Some("mya"),
            ('み', 'ゅ') => Some("myu"),
            ('み', 'ょ') => Some("myo"),
            ('り', 'ゃ') => Some("rya"),
            ('り', 'ゅ') => Some("ryu"),
            ('り', 'ょ') => Some("ryo"),
            ('ぎ', 'ゃ') => Some("gya"),
            ('ぎ', 'ゅ') => Some("gyu"),
            ('ぎ', 'ょ') => Some("gyo"),
            ('じ', 'ゃ') => Some("ja"),
            ('じ', 'ゅ') => Some("ju"),
            ('じ', 'ょ') => Some("jo"),
            ('ぢ', 'ゃ') => Some("ja"),
            ('ぢ', 'ゅ') => Some("ju"),
            ('ぢ', 'ょ') => Some("jo"),
            ('び', 'ゃ') => Some("bya"),
            ('び', 'ゅ') => Some("byu"),
            ('び', 'ょ') => Some("byo"),
            ('ぴ', 'ゃ') => Some("pya"),
            ('ぴ', 'ゅ') => Some("pyu"),
            ('ぴ', 'ょ') => Some("pyo"),
            // Katakana loanword combinations
            ('て', 'ぃ') => Some("ti"),
            ('で', 'ぃ') => Some("di"),
            ('と', 'ぅ') => Some("tu"),
            ('ど', 'ぅ') => Some("du"),
            ('て', 'ゅ') => Some("tyu"),
            ('で', 'ゅ') => Some("dyu"),
            ('ふ', 'ぁ') => Some("fa"),
            ('ふ', 'ぃ') => Some("fi"),
            ('ふ', 'ぇ') => Some("fe"),
            ('ふ', 'ぉ') => Some("fo"),
            ('ふ', 'ゅ') => Some("fyu"),
            ('う', 'ぃ') => Some("wi"),
            ('う', 'ぇ') => Some("we"),
            ('う', 'ぉ') => Some("wo"),
            ('ゔ', 'ぁ') => Some("va"),
            ('ゔ', 'ぃ') => Some("vi"),
            ('ゔ', 'ぇ') => Some("ve"),
            ('ゔ', 'ぉ') => Some("vo"),
            ('ゔ', 'ゅ') => Some("vyu"),
            ('つ', 'ぁ') => Some("tsa"),
            ('つ', 'ぃ') => Some("tsi"),
            ('つ', 'ぇ') => Some("tse"),
            ('つ', 'ぉ') => Some("tso"),
            ('ち', 'ぇ') => Some("che"),
            ('し', 'ぇ') => Some("she"),
            ('じ', 'ぇ') => Some("je"),
            ('い', 'ぇ') => Some("ye"),
            ('く', 'ぁ') => Some("kwa"),
            ('く', 'ぃ') => Some("kwi"),
            ('く', 'ぇ') => Some("kwe"),
            ('く', 'ぉ') => Some("kwo"),
            ('ぐ', 'ぁ') => Some("gwa"),
            _ => None,
        };
        if let Some(r) = pair {
            return Some((2, r));
        }
    }

    let c = *norm.first()?;
    let single = match c {
        'あ' | 'ぁ' => "a",
        'い' | 'ぃ' => "i",
        'う' | 'ぅ' => "u",
        'え' | 'ぇ' => "e",
        'お' | 'ぉ' => "o",
        'か' | 'ゕ' => "ka",
        'き' => "ki",
        'く' => "ku",
        'け' | 'ゖ' => "ke",
        'こ' => "ko",
        'さ' => "sa",
        'し' => "shi",
        'す' => "su",
        'せ' => "se",
        'そ' => "so",
        'た' => "ta",
        'ち' => "chi",
        'つ' => "tsu",
        'て' => "te",
        'と' => "to",
        'な' => "na",
        'に' => "ni",
        'ぬ' => "nu",
        'ね' => "ne",
        'の' => "no",
        'は' => "ha",
        'ひ' => "hi",
        'ふ' => "fu",
        'へ' => "he",
        'ほ' => "ho",
        'ま' => "ma",
        'み' => "mi",
        'む' => "mu",
        'め' => "me",
        'も' => "mo",
        'や' | 'ゃ' => "ya",
        'ゆ' | 'ゅ' => "yu",
        'よ' | 'ょ' => "yo",
        'ら' => "ra",
        'り' => "ri",
        'る' => "ru",
        'れ' => "re",
        'ろ' => "ro",
        'わ' | 'ゎ' => "wa",
        'ゐ' => "wi",
        'ゑ' => "we",
        'を' => "wo",
        'ん' => "n",
        'が' => "ga",
        'ぎ' => "gi",
        'ぐ' => "gu",
        'げ' => "ge",
        'ご' => "go",
        'ざ' => "za",
        'じ' => "ji",
        'ず' => "zu",
        'ぜ' => "ze",
        'ぞ' => "zo",
        'だ' => "da",
        'ぢ' => "ji",
        'づ' => "zu",
        'で' => "de",
        'ど' => "do",
        'ば' => "ba",
        'び' => "bi",
        'ぶ' => "bu",
        'べ' => "be",
        'ぼ' => "bo",
        'ぱ' => "pa",
        'ぴ' => "pi",
        'ぷ' => "pu",
        'ぺ' => "pe",
        'ぽ' => "po",
        'ゔ' => "vu",
        _ => return None,
    };
    Some((1, single))
}

// ============================================================================
// Chinese (Hanzi -> English-readable Pinyin syllables)
// ============================================================================

static HANZI_RAW: &[(char, &str)] = &[
    ('你', "nee"),
    ('好', "how"),
    ('我', "woh"),
    ('是', "shih"),
    ('的', "duh"),
    ('不', "boo"),
    ('了', "luh"),
    ('在', "dzai"),
    ('有', "yoh"),
    ('人', "ren"),
    ('这', "juh"),
    ('這', "juh"),
    ('中', "jong"),
    ('国', "gwoh"),
    ('國', "gwoh"),
    ('大', "dah"),
    ('小', "shyow"),
    ('为', "way"),
    ('為', "way"),
    ('上', "shahng"),
    ('下', "shyah"),
    ('个', "guh"),
    ('個', "guh"),
    ('们', "men"),
    ('們', "men"),
    ('来', "lai"),
    ('來', "lai"),
    ('去', "chyoo"),
    ('到', "dow"),
    ('说', "shwoh"),
    ('說', "shwoh"),
    ('要', "yow"),
    ('就', "jyoh"),
    ('出', "choo"),
    ('也', "yeh"),
    ('得', "duh"),
    ('里', "lee"),
    ('裡', "lee"),
    ('后', "hoh"),
    ('後', "hoh"),
    ('自', "dzih"),
    ('以', "ee"),
    ('会', "hway"),
    ('會', "hway"),
    ('家', "jyah"),
    ('可', "kuh"),
    ('而', "er"),
    ('过', "gwoh"),
    ('過', "gwoh"),
    ('天', "tyen"),
    ('能', "nung"),
    ('对', "dway"),
    ('對', "dway"),
    ('多', "dwoh"),
    ('少', "show"),
    ('然', "rahn"),
    ('于', "yoo"),
    ('於', "yoo"),
    ('心', "shin"),
    ('学', "shweh"),
    ('學', "shweh"),
    ('之', "jih"),
    ('都', "doh"),
    ('看', "kahn"),
    ('起', "chee"),
    ('发', "fah"),
    ('發', "fah"),
    ('当', "dahng"),
    ('當', "dahng"),
    ('没', "may"),
    ('沒', "may"),
    ('成', "chung"),
    ('只', "jih"),
    ('如', "roo"),
    ('事', "shih"),
    ('把', "bah"),
    ('还', "hai"),
    ('還', "hai"),
    ('用', "yong"),
    ('第', "dee"),
    ('样', "yahng"),
    ('樣', "yahng"),
    ('道', "dow"),
    ('想', "shyahng"),
    ('作', "dzwoh"),
    ('种', "jong"),
    ('種', "jong"),
    ('开', "kai"),
    ('開', "kai"),
    ('美', "may"),
    ('总', "dzong"),
    ('總', "dzong"),
    ('从', "tsong"),
    ('從', "tsong"),
    ('无', "woo"),
    ('無', "woo"),
    ('情', "ching"),
    ('己', "jee"),
    ('面', "myen"),
    ('最', "dzway"),
    ('女', "nyoo"),
    ('男', "nahn"),
    ('但', "dahn"),
    ('现', "shyen"),
    ('現', "shyen"),
    ('前', "chyen"),
    ('些', "shyeh"),
    ('所', "swoh"),
    ('同', "tong"),
    ('日', "rih"),
    ('手', "shoh"),
    ('又', "yoh"),
    ('行', "shing"),
    ('意', "ee"),
    ('动', "dong"),
    ('動', "dong"),
    ('方', "fahng"),
    ('期', "chee"),
    ('它', "tah"),
    ('他', "tah"),
    ('她', "tah"),
    ('头', "toh"),
    ('頭', "toh"),
    ('经', "jing"),
    ('經', "jing"),
    ('长', "chahng"),
    ('長', "chahng"),
    ('儿', "er"),
    ('兒', "er"),
    ('回', "hway"),
    ('位', "way"),
    ('分', "fen"),
    ('爱', "ai"),
    ('愛', "ai"),
    ('老', "low"),
    ('因', "yin"),
    ('很', "hen"),
    ('给', "gay"),
    ('給', "gay"),
    ('名', "ming"),
    ('法', "fah"),
    ('间', "jyen"),
    ('間', "jyen"),
    ('斯', "sih"),
    ('知', "jih"),
    ('世', "shih"),
    ('界', "jyeh"),
    ('什', "shen"),
    ('么', "muh"),
    ('麼', "muh"),
    ('两', "lyahng"),
    ('兩', "lyahng"),
    ('次', "tsih"),
    ('使', "shih"),
    ('身', "shen"),
    ('者', "juh"),
    ('被', "bay"),
    ('高', "gow"),
    ('已', "ee"),
    ('亲', "chin"),
    ('親', "chin"),
    ('其', "chee"),
    ('进', "jin"),
    ('進', "jin"),
    ('此', "tsih"),
    ('话', "hwah"),
    ('話', "hwah"),
    ('常', "chahng"),
    ('与', "yoo"),
    ('與', "yoo"),
    ('活', "hwoh"),
    ('正', "jung"),
    ('感', "gahn"),
    ('见', "jyen"),
    ('見', "jyen"),
    ('明', "ming"),
    ('问', "wen"),
    ('問', "wen"),
    ('力', "lee"),
    ('理', "lee"),
    ('尔', "er"),
    ('爾', "er"),
    ('点', "dyen"),
    ('點', "dyen"),
    ('文', "wen"),
    ('几', "jee"),
    ('幾', "jee"),
    ('定', "ding"),
    ('本', "ben"),
    ('公', "gong"),
    ('特', "tuh"),
    ('做', "dzwoh"),
    ('外', "wai"),
    ('孩', "hai"),
    ('相', "shyahng"),
    ('西', "shee"),
    ('东', "dong"),
    ('東', "dong"),
    ('南', "nahn"),
    ('北', "bay"),
    ('果', "gwoh"),
    ('走', "dzoh"),
    ('将', "jyahng"),
    ('將', "jyahng"),
    ('月', "yweh"),
    ('年', "nyen"),
    ('十', "shih"),
    ('一', "ee"),
    ('二', "er"),
    ('三', "sahn"),
    ('四', "sih"),
    ('五', "woo"),
    ('六', "lyoh"),
    ('七', "chee"),
    ('八', "bah"),
    ('九', "jyoh"),
    ('零', "ling"),
    ('百', "bai"),
    ('千', "chyen"),
    ('万', "wahn"),
    ('萬', "wahn"),
    ('谢', "shyeh"),
    ('謝', "shyeh"),
    ('再', "dzai"),
    ('吃', "chih"),
    ('喝', "huh"),
    ('水', "shway"),
    ('火', "hwoh"),
    ('风', "fung"),
    ('風', "fung"),
    ('山', "shahn"),
    ('海', "hai"),
    ('花', "hwah"),
    ('猫', "mow"),
    ('貓', "mow"),
    ('狗', "goh"),
    ('鸡', "jee"),
    ('雞', "jee"),
    ('龙', "long"),
    ('龍', "long"),
    ('王', "wahng"),
    ('神', "shen"),
    ('鬼', "gway"),
    ('死', "sih"),
    ('生', "shung"),
    ('新', "shin"),
    ('快', "kwai"),
    ('慢', "mahn"),
    ('红', "hong"),
    ('紅', "hong"),
    ('黑', "hay"),
    ('白', "bai"),
    ('蓝', "lahn"),
    ('藍', "lahn"),
    ('绿', "lyoo"),
    ('綠', "lyoo"),
    ('黄', "hwahng"),
    ('黃', "hwahng"),
    ('金', "jin"),
    ('钱', "chyen"),
    ('錢', "chyen"),
    ('朋', "pung"),
    ('友', "yoh"),
    ('欢', "hwahn"),
    ('歡', "hwahn"),
    ('迎', "ying"),
    ('早', "dzow"),
    ('晚', "wahn"),
    ('安', "ahn"),
    ('请', "ching"),
    ('請', "ching"),
    ('帮', "bahng"),
    ('幫', "bahng"),
    ('忙', "mahng"),
    ('真', "jen"),
    ('假', "jyah"),
    ('太', "tai"),
    ('棒', "bahng"),
    ('牛', "nyoh"),
    ('逼', "bee"),
    ('草', "tsow"),
    ('哈', "hah"),
    ('呵', "huh"),
    ('啊', "ah"),
    ('呀', "yah"),
    ('吧', "bah"),
    ('吗', "mah"),
    ('嗎', "mah"),
    ('呢', "nuh"),
    ('哦', "oh"),
    ('嗯', "en"),
    // Additional high-frequency Hanzi
    ('谁', "shway"),
    ('哪', "nah"),
    ('怎', "dzen"),
    ('叫', "jyow"),
    ('字', "dzih"),
    ('书', "shoo"),
    ('听', "ting"),
    ('写', "shyeh"),
    ('读', "doo"),
    ('买', "mai"),
    ('卖', "mai"),
    ('跑', "pow"),
    ('飞', "fay"),
    ('坐', "dzwoh"),
    ('站', "jahn"),
    ('住', "joo"),
    ('睡', "shway"),
    ('觉', "jyow"),
    ('笑', "shyow"),
    ('哭', "koo"),
    ('打', "dah"),
    ('杀', "shah"),
    ('救', "jyoh"),
    ('找', "jow"),
    ('玩', "wahn"),
    ('教', "jyow"),
    ('工', "gong"),
    ('车', "chuh"),
    ('船', "chwahn"),
    ('机', "jee"),
    ('电', "dyen"),
    ('脑', "now"),
    ('网', "wahng"),
    ('音', "yin"),
    ('乐', "luh"),
    ('影', "ying"),
    ('片', "pyen"),
    ('歌', "guh"),
    ('舞', "woo"),
    ('画', "hwah"),
    ('色', "suh"),
    ('光', "gwahng"),
    ('声', "shung"),
    ('响', "shyahng"),
    ('气', "chee"),
    ('味', "way"),
    ('冷', "lung"),
    ('热', "ruh"),
    ('暖', "nwahn"),
    ('干', "gahn"),
    ('湿', "shih"),
    ('旧', "jyoh"),
    ('古', "goo"),
    ('坏', "hwai"),
    ('恶', "uh"),
    ('错', "tswoh"),
    ('苦', "koo"),
    ('甜', "tyen"),
    ('酸', "swahn"),
    ('辣', "lah"),
    ('香', "shyahng"),
    ('臭', "choh"),
    ('饿', "uh"),
    ('渴', "kuh"),
    ('累', "lay"),
    ('病', "bing"),
    ('痛', "tong"),
    ('医', "ee"),
    ('药', "yow"),
    ('城', "chung"),
    ('市', "shih"),
    ('路', "loo"),
    ('门', "men"),
    ('衣', "ee"),
    ('服', "foo"),
    ('饭', "fahn"),
    ('菜', "tsai"),
    ('肉', "roh"),
    ('鱼', "yoo"),
    ('蛋', "dahn"),
    ('茶', "chah"),
    ('酒', "jyoh"),
    ('糖', "tahng"),
    ('米', "mee"),
    ('树', "shoo"),
    ('木', "moo"),
    ('石', "shih"),
    ('土', "too"),
    ('河', "huh"),
    ('江', "jyahng"),
    ('雨', "yoo"),
    ('雪', "shweh"),
    ('云', "yoon"),
    ('星', "shing"),
    ('春', "chwen"),
    ('夏', "shyah"),
    ('秋', "chyoh"),
    ('冬', "dong"),
    ('今', "jin"),
    ('昨', "dzwoh"),
    ('夜', "yeh"),
    ('时', "shih"),
    ('號', "how"),
    ('号', "how"),
    ('子', "dzih"),
    ('父', "foo"),
    ('母', "moo"),
    ('爸', "bah"),
    ('妈', "mah"),
    ('哥', "guh"),
    ('姐', "jyeh"),
    ('弟', "dee"),
    ('妹', "may"),
    ('师', "shih"),
    ('民', "min"),
    ('官', "gwahn"),
    ('军', "jyoon"),
    ('战', "jahn"),
    ('和', "huh"),
    ('平', "ping"),
    ('福', "foo"),
    ('喜', "shee"),
    ('怕', "pah"),
    ('恨', "hen"),
    ('思', "sih"),
    ('忘', "wahng"),
    ('记', "jee"),
    ('懂', "dong"),
    ('信', "shin"),
    ('望', "wahng"),
    ('全', "chwen"),
    ('半', "bahn"),
    ('空', "kong"),
    ('满', "mahn"),
    ('够', "goh"),
    ('别', "byeh"),
    ('您', "nin"),
    ('京', "jing"),
    ('校', "shyow"),
    ('族', "dzoo"),
    ('川', "chwahn"),
    ('马', "mah"),
    ('呆', "dai"),
    ('哇', "wah"),
    ('嘿', "hay"),
    ('喂', "way"),
    ('圆', "ywen"),
    ('园', "ywen"),
    ('元', "ywen"),
];

fn hanzi_table() -> &'static [(char, &'static str)] {
    static TABLE: OnceLock<Vec<(char, &'static str)>> = OnceLock::new();
    TABLE.get_or_init(|| {
        let mut v = HANZI_RAW.to_vec();
        v.sort_by_key(|&(c, _)| c);
        v.dedup_by_key(|&mut (c, _)| c);
        v
    })
}

fn lookup_hanzi(c: char) -> Option<&'static str> {
    let table = hanzi_table();
    table
        .binary_search_by_key(&c, |&(ch, _)| ch)
        .ok()
        .map(|idx| table[idx].1)
}

// ============================================================================
// Hebrew
// ============================================================================

static HEBREW_DICT: &[(&str, &str)] = &[
    ("שלום", "shalom"),
    ("תודה", "toda"),
    ("רבה", "raba"),
    ("בבקשה", "bevakasha"),
    ("סליחה", "slicha"),
    ("בוקר", "boker"),
    ("טוב", "tov"),
    ("ערב", "erev"),
    ("לילה", "layla"),
    ("ישראל", "yisrael"),
    ("ירושלים", "yerushalayim"),
    ("אהבה", "ahava"),
    ("חיים", "chaim"),
    ("מזל", "mazal"),
    ("סבבה", "sababa"),
    ("יאללה", "yalla"),
    ("בסדר", "beseder"),
    ("מה", "ma"),
    ("כן", "ken"),
    ("לא", "lo"),
    ("אני", "ani"),
    ("אתה", "ata"),
    ("את", "at"),
    ("הוא", "hu"),
    ("היא", "hi"),
    ("אנחנו", "anachnu"),
    ("אלוהים", "elohim"),
    ("שבת", "shabbat"),
    ("כשר", "kosher"),
    ("חבר", "chaver"),
    ("מים", "mayim"),
    ("לחם", "lechem"),
    ("משפחה", "mishpacha"),
    ("אמא", "ima"),
    ("אבא", "aba"),
    ("כלב", "kelev"),
    ("חתול", "chatul"),
    ("יהודי", "yehudi"),
    ("עברית", "ivrit"),
    ("הכל", "hakol"),
    ("שלומך", "shlomcha"),
    ("נשמה", "neshama"),
    ("חוצפה", "chutzpah"),
    ("מלך", "melech"),
    ("עולם", "olam"),
    ("אחד", "echad"),
    ("שתיים", "shtayim"),
    ("שלוש", "shalosh"),
    ("בית", "bayit"),
    ("ספר", "sefer"),
];

#[inline]
fn is_hebrew_letter(c: char) -> bool {
    ('\u{05D0}'..='\u{05EA}').contains(&c)
}

#[inline]
fn hebrew_niqqud_vowel(c: char) -> Option<&'static str> {
    match c {
        '\u{05B0}' | '\u{05B1}' | '\u{05B5}' | '\u{05B6}' => Some("e"),
        '\u{05B2}' | '\u{05B7}' | '\u{05B8}' => Some("a"),
        '\u{05B3}' | '\u{05B9}' | '\u{05BA}' | '\u{05C7}' => Some("o"),
        '\u{05B4}' => Some("i"),
        '\u{05BB}' => Some("u"),
        _ => None,
    }
}

fn transliterate_hebrew_word(chars: &[char]) -> String {
    let stripped: String = chars.iter().copied().filter(|&c| is_hebrew_letter(c)).collect();
    if stripped.is_empty() {
        return String::new();
    }
    for &(word, romaji) in HEBREW_DICT {
        if word == stripped {
            return romaji.to_string();
        }
    }

    let has_vowels = chars.iter().any(|&c| hebrew_niqqud_vowel(c).is_some());

    struct HebUnit {
        letter: char,
        dagesh: bool,
        sin_dot: bool,
        vowel: Option<&'static str>,
    }

    let mut units: Vec<HebUnit> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if is_hebrew_letter(c) {
            let mut dagesh = false;
            let mut sin_dot = false;
            let mut vowel = None;
            i += 1;
            while i < chars.len() && !is_hebrew_letter(chars[i]) {
                let m = chars[i];
                if m == '\u{05BC}' {
                    dagesh = true;
                } else if m == '\u{05C2}' {
                    sin_dot = true;
                } else if let Some(v) = hebrew_niqqud_vowel(m) {
                    vowel = Some(v);
                }
                i += 1;
            }
            units.push(HebUnit {
                letter: c,
                dagesh,
                sin_dot,
                vowel,
            });
        } else {
            i += 1;
        }
    }

    let mut out = String::with_capacity(units.len() * 2);
    let mut bare_consonant = false;
    let total = units.len();

    for (idx, u) in units.iter().enumerate() {
        let at_start = idx == 0;
        let at_end = idx + 1 == total;

        // Vav with dagesh (shuruq) is vowel "u"
        if u.letter == 'ו' && u.dagesh && u.vowel.is_none() {
            out.push('u');
            bare_consonant = false;
            continue;
        }

        // Unpointed mater lectionis ו/י/ה
        if !has_vowels {
            if u.letter == 'ו' && !at_start && units.get(idx + 1).map_or(true, |n| n.letter != 'ו')
            {
                out.push('o');
                bare_consonant = false;
                continue;
            }
            if u.letter == 'י' && !at_start && !at_end {
                out.push('i');
                bare_consonant = false;
                continue;
            }
            if u.letter == 'י' && at_end {
                out.push('i');
                bare_consonant = false;
                continue;
            }
            if u.letter == 'ה' && at_end {
                if bare_consonant {
                    out.push('a');
                }
                bare_consonant = false;
                continue;
            }
        }

        let (cons, is_vowel_like): (&str, bool) = match u.letter {
            'א' => ("", false),
            'ב' => (if at_start || u.dagesh { "b" } else { "v" }, false),
            'ג' => ("g", false),
            'ד' => ("d", false),
            'ה' => (if at_end && u.vowel.is_none() && !u.dagesh { "" } else { "h" }, false),
            'ו' => ("v", false),
            'ז' => ("z", false),
            'ח' => ("ch", false),
            'ט' => ("t", false),
            'י' => ("y", false),
            'כ' | 'ך' => (if at_start || u.dagesh { "k" } else { "ch" }, false),
            'ל' => ("l", false),
            'מ' | 'ם' => ("m", false),
            'נ' | 'ן' => ("n", false),
            'ס' => ("s", false),
            'ע' => ("a", true),
            'פ' | 'ף' => (if at_start || u.dagesh { "p" } else { "f" }, false),
            'צ' | 'ץ' => ("ts", false),
            'ק' => ("k", false),
            'ר' => ("r", false),
            'ש' => (if u.sin_dot { "s" } else { "sh" }, false),
            'ת' => ("t", false),
            _ => ("", false),
        };

        if !cons.is_empty() {
            if !has_vowels && !is_vowel_like && bare_consonant {
                let filler = if at_end { 'e' } else { 'a' };
                out.push(filler);
            }
            out.push_str(cons);
            bare_consonant = !is_vowel_like;
        }

        if let Some(v) = u.vowel {
            out.push_str(v);
            bare_consonant = false;
        }
    }

    out
}

// ============================================================================
// Korean Hangul
// ============================================================================

const HANGUL_INITIALS: [&str; 19] = [
    "g", "kk", "n", "d", "tt", "r", "m", "b", "pp", "s", "ss", "", "j", "jj", "ch", "k", "t",
    "p", "h",
];

const HANGUL_MEDIALS: [&str; 21] = [
    "a", "ae", "ya", "yae", "eo", "e", "yeo", "ye", "o", "wa", "wae", "oe", "yo", "u", "wo", "we",
    "wi", "yu", "eu", "ui", "i",
];

const HANGUL_FINALS: [&str; 28] = [
    "", "k", "k", "k", "n", "n", "n", "t", "l", "k", "m", "p", "l", "l", "p", "l", "m", "p", "p",
    "t", "t", "ng", "t", "t", "k", "t", "p", "t",
];

fn transliterate_hangul_syllable(c: char) -> String {
    let s = c as u32 - 0xAC00;
    let l = (s / 588) as usize;
    let v = ((s % 588) / 28) as usize;
    let t = (s % 28) as usize;

    let mut out = String::with_capacity(6);
    out.push_str(HANGUL_INITIALS[l]);
    out.push_str(HANGUL_MEDIALS[v]);
    out.push_str(HANGUL_FINALS[t]);
    out
}

// ============================================================================
// Cyrillic
// ============================================================================

fn transliterate_cyrillic_word(chars: &[char]) -> String {
    let mut out = String::with_capacity(chars.len() * 2);
    for &raw in chars {
        for c in raw.to_lowercase() {
            let s = match c {
                'а' => "a",
                'б' => "b",
                'в' => "v",
                'г' | 'ґ' => "g",
                'д' => "d",
                'е' => "e",
                'ё' => "yo",
                'ж' => "zh",
                'з' => "z",
                'и' | 'і' => "i",
                'й' | 'ј' => "y",
                'к' => "k",
                'л' => "l",
                'м' => "m",
                'н' => "n",
                'о' => "o",
                'п' => "p",
                'р' => "r",
                'с' => "s",
                'т' => "t",
                'у' => "u",
                'ф' | 'ѳ' => "f",
                'х' => "kh",
                'ц' => "ts",
                'ч' | 'ћ' => "ch",
                'ш' => "sh",
                'щ' => "shch",
                'ъ' | 'ь' => "",
                'ы' => "ih",
                'э' => "eh",
                'ю' => "yu",
                'я' => "ya",
                'є' | 'ѣ' => "ye",
                'ї' => "yi",
                'ђ' => "dj",
                'љ' => "ly",
                'њ' => "ny",
                'џ' => "j",
                'ў' => "w",
                _ => "",
            };
            out.push_str(s);
        }
    }
    out
}

// ============================================================================
// Greek
// ============================================================================

fn normalize_greek_char(c: char) -> Option<char> {
    let lc = c.to_lowercase().next()?;
    let base = match lc {
        'ά' | 'ἀ' | 'ἁ' | 'ἂ' | 'ἃ' | 'ἄ' | 'ἅ' | 'ἆ' | 'ἇ' | 'ὰ' | 'ᾀ' | 'ᾁ' | 'ᾴ'
        | 'ᾶ' | 'ᾷ' | 'ᾰ' | 'ᾱ' => 'α',
        'έ' | 'ἐ' | 'ἑ' | 'ἒ' | 'ἓ' | 'ἔ' | 'ἕ' | 'ὲ' => 'ε',
        'ή' | 'ἠ' | 'ἡ' | 'ἢ' | 'ἣ' | 'ἤ' | 'ἥ' | 'ἦ' | 'ἧ' | 'ὴ' | 'ᾐ' | 'ᾑ' | 'ῄ' | 'ῆ'
        | 'ῇ' => 'η',
        'ί' | 'ϊ' | 'ΐ' | 'ἰ' | 'ἱ' | 'ἲ' | 'ἳ' | 'ἴ' | 'ἵ' | 'ἶ' | 'ἷ' | 'ὶ' | 'ῐ' | 'ῑ'
        | 'ῒ' | 'ῖ' | 'ῗ' => 'ι',
        'ό' | 'ὀ' | 'ὁ' | 'ὂ' | 'ὃ' | 'ὄ' | 'ὅ' | 'ὸ' => 'ο',
        'ύ' | 'ϋ' | 'ΰ' | 'ὐ' | 'ὑ' | 'ὒ' | 'ὓ' | 'ὔ' | 'ὕ' | 'ὖ' | 'ὗ' | 'ὺ' | 'ῠ' | 'ῡ'
        | 'ῢ' | 'ῦ' | 'ῧ' => 'υ',
        'ώ' | 'ὠ' | 'ὡ' | 'ὢ' | 'ὣ' | 'ὤ' | 'ὥ' | 'ὦ' | 'ὧ' | 'ὼ' | 'ᾠ' | 'ᾡ' | 'ῴ' | 'ῶ'
        | 'ῷ' => 'ω',
        'ς' => 'σ',
        other => other,
    };
    Some(base)
}

fn transliterate_greek_word(chars: &[char]) -> String {
    let norm: Vec<char> = chars.iter().filter_map(|&c| normalize_greek_char(c)).collect();
    let mut out = String::with_capacity(norm.len() * 2);
    let mut i = 0;

    while i < norm.len() {
        if i + 1 < norm.len() {
            let dig = match (norm[i], norm[i + 1]) {
                ('α', 'ι') => Some("e"),
                ('ε', 'ι') => Some("ee"),
                ('ο', 'ι') => Some("ee"),
                ('ο', 'υ') => Some("oo"),
                ('α', 'υ') => Some("av"),
                ('ε', 'υ') => Some("ev"),
                ('η', 'υ') => Some("eev"),
                ('μ', 'π') => Some("b"),
                ('ν', 'τ') => Some("d"),
                ('γ', 'κ') => Some("g"),
                ('γ', 'γ') => Some("ng"),
                ('τ', 'σ') => Some("ts"),
                ('τ', 'ζ') => Some("dz"),
                _ => None,
            };
            if let Some(s) = dig {
                out.push_str(s);
                i += 2;
                continue;
            }
        }

        let single = match norm[i] {
            'α' => "a",
            'β' => "v",
            'γ' => "g",
            'δ' => "d",
            'ε' => "e",
            'ζ' => "z",
            'η' => "ee",
            'θ' => "th",
            'ι' => "i",
            'κ' => "k",
            'λ' => "l",
            'μ' => "m",
            'ν' => "n",
            'ξ' => "ks",
            'ο' => "o",
            'π' => "p",
            'ρ' => "r",
            'σ' => "s",
            'τ' => "t",
            'υ' => "i",
            'φ' => "f",
            'χ' => "ch",
            'ψ' => "ps",
            'ω' => "o",
            _ => "",
        };
        out.push_str(single);
        i += 1;
    }

    out
}

// ============================================================================
// Arabic
// ============================================================================

static ARABIC_DICT: &[(&str, &str)] = &[
    ("مرحبا", "marhaba"),
    ("شكرا", "shukran"),
    ("سلام", "salam"),
    ("السلام", "assalam"),
    ("عليكم", "alaykum"),
    ("اهلا", "ahlan"),
    ("وسهلا", "wasahlan"),
    ("حبيبي", "habibi"),
    ("حبيبتي", "habibti"),
    ("الله", "allah"),
    ("والله", "wallah"),
    ("انشاء", "insha"),
    ("الحمد", "alhamdu"),
    ("لله", "lillah"),
    ("يلا", "yalla"),
    ("نعم", "naam"),
    ("لا", "la"),
    ("كيف", "kayf"),
    ("حالك", "halak"),
    ("بخير", "bikhayr"),
    ("صباح", "sabah"),
    ("مساء", "masa"),
    ("الخير", "alkhayr"),
    ("النور", "annoor"),
    ("مع", "maa"),
    ("من", "min"),
    ("في", "fi"),
    ("على", "ala"),
    ("انا", "ana"),
    ("انت", "anta"),
    ("هو", "huwa"),
    ("هي", "hiya"),
    ("نحن", "nahnu"),
    ("جميل", "jamil"),
    ("كثير", "kathir"),
    ("جدا", "jiddan"),
    ("ممتاز", "mumtaz"),
    ("تمام", "tamam"),
    ("خلاص", "khalas"),
    ("بسم", "bism"),
];

#[inline]
fn is_arabic_diacritic(c: char) -> bool {
    ('\u{064B}'..='\u{065F}').contains(&c) || c == '\u{0670}' || c == '\u{0640}'
}

#[inline]
fn arabic_short_vowel(c: char) -> Option<&'static str> {
    match c {
        '\u{064E}' => Some("a"),
        '\u{064F}' => Some("u"),
        '\u{0650}' => Some("i"),
        '\u{064B}' => Some("an"),
        '\u{064C}' => Some("un"),
        '\u{064D}' => Some("in"),
        _ => None,
    }
}

fn normalize_arabic_for_dict(c: char) -> char {
    match c {
        'أ' | 'إ' | 'آ' | 'ٱ' => 'ا',
        _ => c,
    }
}

fn transliterate_arabic_word(chars: &[char]) -> String {
    let stripped: String = chars
        .iter()
        .copied()
        .filter(|&c| !is_arabic_diacritic(c))
        .map(normalize_arabic_for_dict)
        .collect();

    if stripped.is_empty() {
        return String::new();
    }
    for &(word, romaji) in ARABIC_DICT {
        if word == stripped {
            return romaji.to_string();
        }
    }

    let has_vowels = chars.iter().any(|&c| arabic_short_vowel(c).is_some());

    struct ArUnit {
        letter: char,
        shadda: bool,
        vowel: Option<&'static str>,
    }

    let mut units: Vec<ArUnit> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if is_arabic_diacritic(c) {
            i += 1;
            continue;
        }
        let mut shadda = false;
        let mut vowel = None;
        i += 1;
        while i < chars.len() && is_arabic_diacritic(chars[i]) {
            let d = chars[i];
            if d == '\u{0651}' {
                shadda = true;
            } else if let Some(v) = arabic_short_vowel(d) {
                vowel = Some(v);
            }
            i += 1;
        }
        units.push(ArUnit {
            letter: c,
            shadda,
            vowel,
        });
    }

    let mut out = String::with_capacity(units.len() * 2);
    let mut bare_consonant = false;
    for (idx, u) in units.iter().enumerate() {
        let at_start = idx == 0;

        let (sym, is_vowel): (&str, bool) = match u.letter {
            'ا' | 'أ' | 'إ' | 'آ' | 'ٱ' | 'ع' | 'ء' | 'ئ' | 'ؤ' => ("a", true),
            'ة' | 'ى' => ("a", true),
            'و' => {
                if at_start || u.vowel.is_some() {
                    ("w", false)
                } else {
                    ("oo", true)
                }
            }
            'ي' => {
                if at_start || u.vowel.is_some() {
                    ("y", false)
                } else {
                    ("ee", true)
                }
            }
            'ب' => ("b", false),
            'ت' => ("t", false),
            'ث' => ("th", false),
            'ج' => ("j", false),
            'ح' | 'ه' => ("h", false),
            'خ' => ("kh", false),
            'د' => ("d", false),
            'ذ' => ("dh", false),
            'ر' => ("r", false),
            'ز' => ("z", false),
            'س' | 'ص' => ("s", false),
            'ش' => ("sh", false),
            'ض' => ("d", false),
            'ط' => ("t", false),
            'ظ' => ("z", false),
            'غ' => ("gh", false),
            'ف' => ("f", false),
            'ق' => ("q", false),
            'ك' => ("k", false),
            'ل' => ("l", false),
            'م' => ("m", false),
            'ن' => ("n", false),
            'پ' => ("p", false),
            'چ' => ("ch", false),
            'ژ' => ("zh", false),
            'گ' => ("g", false),
            'ڤ' => ("v", false),
            _ => ("", false),
        };

        if !sym.is_empty() {
            if !has_vowels && !is_vowel && bare_consonant {
                out.push('a');
            }
            out.push_str(sym);
            if u.shadda && !is_vowel {
                out.push_str(sym);
            }
            bare_consonant = !is_vowel;
        }

        if let Some(v) = u.vowel {
            out.push_str(v);
            bare_consonant = false;
        }
    }

    out
}

// ============================================================================
// Latin (Turkish, German, and European diacritics)
// ============================================================================

fn transliterate_latin_word(raw: &str) -> String {
    let normalized_apos: String = raw
        .chars()
        .map(|c| match c {
            '’' => '\'',
            'İ' => 'i',
            _ => c,
        })
        .collect();

    if normalized_apos.is_ascii() {
        return normalized_apos;
    }

    let has_turkish_markers = raw
        .chars()
        .any(|c| matches!(c, 'ğ' | 'Ğ' | 'ı' | 'İ' | 'ş' | 'Ş'));
    let has_turkish_any = has_turkish_markers
        || raw
            .chars()
            .any(|c| matches!(c, 'ç' | 'Ç' | 'ö' | 'Ö' | 'ü' | 'Ü'));

    let lower: Vec<char> = normalized_apos
        .chars()
        .flat_map(|c| c.to_lowercase())
        .filter(|&c| !is_combining_latin(c))
        .collect();
    let lower_str: String = lower.iter().collect();

    let has_german_markers = !has_turkish_markers
        && !raw.chars().any(|c| matches!(c, 'ç' | 'Ç'))
        && (raw
            .chars()
            .any(|c| matches!(c, 'ß' | 'ä' | 'Ä' | 'ö' | 'Ö' | 'ü' | 'Ü'))
            || (!has_turkish_any
                && (lower_str.contains("sch") || lower_str.contains("tsch"))));

    let mut out = String::with_capacity(lower.len() * 2);
    let mut i = 0;

    while i < lower.len() {
        if has_german_markers {
            if i + 2 < lower.len() && lower[i] == 's' && lower[i + 1] == 'c' && lower[i + 2] == 'h'
            {
                out.push_str("sh");
                i += 3;
                continue;
            }
            if i + 1 < lower.len() {
                let dig = match (lower[i], lower[i + 1]) {
                    ('ä', 'u') | ('e', 'u') => Some("oy"),
                    ('e', 'i') => Some("eye"),
                    ('i', 'e') => Some("ee"),
                    _ => None,
                };
                if let Some(s) = dig {
                    out.push_str(s);
                    i += 2;
                    continue;
                }
            }
            match lower[i] {
                'z' => {
                    out.push_str("ts");
                    i += 1;
                    continue;
                }
                'w' => {
                    out.push('v');
                    i += 1;
                    continue;
                }
                'j' => {
                    out.push('y');
                    i += 1;
                    continue;
                }
                _ => {}
            }
        }

        if has_turkish_markers && lower[i] == 'c' {
            out.push('j');
            i += 1;
            continue;
        }

        let mapped = match lower[i] {
            'ß' => "ss",
            'ä' => "eh",
            'ö' | 'ø' | 'œ' => "er",
            'ü' => "oo",
            'ç' | 'č' | 'ć' => "ch",
            'ş' | 'š' | 'ś' | 'ș' => "sh",
            'ğ' => "",
            'ı' => "uh",
            'ñ' | 'ń' | 'ņ' => "ny",
            'ł' => "w",
            'æ' => "ae",
            'ð' | 'þ' => "th",
            'ž' | 'ź' | 'ż' => "zh",
            'ř' => "rzh",
            'á' | 'à' | 'â' | 'ã' | 'å' | 'ā' | 'ă' | 'ą' => "a",
            'é' | 'è' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => "e",
            'í' | 'ì' | 'î' | 'ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' => "i",
            'ó' | 'ò' | 'ô' | 'õ' | 'ō' | 'ŏ' | 'ő' => "o",
            'ú' | 'ù' | 'û' | 'ů' | 'ũ' | 'ū' | 'ŭ' | 'ű' | 'ų' => "u",
            'ý' | 'ÿ' | 'ŷ' => "y",
            'ď' => "d",
            'ť' | 'ţ' | 'ț' => "t",
            'ĺ' | 'ľ' => "l",
            'ŕ' => "r",
            ch if ch.is_ascii() => {
                out.push(ch);
                i += 1;
                continue;
            }
            _ => "",
        };
        out.push_str(mapped);
        i += 1;
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_passthrough() {
        assert!(!has_non_ascii("Hello, world! 123"));
        assert_eq!(
            transliterate_text("Hello, world! Don't stop 123."),
            "Hello, world! Don't stop 123."
        );
    }

    #[test]
    fn japanese_kana_and_kanji() {
        assert!(has_non_ascii("こんにちは"));
        assert_eq!(transliterate_text("こんにちは"), "konnichiwa");
        assert_eq!(transliterate_text("カタカナ"), "katakana");
        assert_eq!(transliterate_text("日本語"), "nihongo");
        assert_eq!(transliterate_text("ありがとう"), "arigatou");
        assert_eq!(transliterate_text("きって"), "kitte");
        assert_eq!(transliterate_text("カップ"), "kappu");
        assert_eq!(transliterate_text("ラーメン"), "raamen");
        assert_eq!(transliterate_text("パーティー"), "paatii");
        assert_eq!(transliterate_text("私の猫は可愛い！"), "watashi no neko ha kawaii!");
    }

    #[test]
    fn chinese_hanzi() {
        assert_eq!(transliterate_text("你好"), "nee how");
        assert_eq!(transliterate_text("谢谢"), "shyeh shyeh");
        assert_eq!(transliterate_text("你好，世界！"), "nee how, shih jyeh!");
    }

    #[test]
    fn hebrew_words_and_fallback() {
        assert_eq!(transliterate_text("שלום"), "shalom");
        assert_eq!(transliterate_text("תודה"), "toda");
        let unknown = transliterate_text("שמר");
        assert!(unknown.is_ascii() && !unknown.is_empty());
    }

    #[test]
    fn korean_hangul() {
        assert_eq!(transliterate_text("안녕하세요"), "an nyeong ha se yo");
    }

    #[test]
    fn turkish_words() {
        assert_eq!(transliterate_text("teşekkürler"), "teshekkoorler");
        assert_eq!(transliterate_text("çocuk"), "chocuk");
        assert_eq!(transliterate_text("ağaç"), "aach");
        assert_eq!(transliterate_text("sıcak"), "suhjak");
    }

    #[test]
    fn german_words() {
        assert_eq!(transliterate_text("schön"), "shern");
        assert_eq!(transliterate_text("straße"), "strasse");
        assert_eq!(transliterate_text("tschüss"), "tshooss");
        assert_eq!(transliterate_text("weiß"), "veyess");
        assert_eq!(transliterate_text("häuser"), "hoyser");
    }

    #[test]
    fn russian_greek_arabic_spanish() {
        assert_eq!(transliterate_text("привет"), "privet");
        assert_eq!(transliterate_text("γεια"), "geea");
        assert_eq!(transliterate_text("مرحبا"), "marhaba");
        assert_eq!(transliterate_text("niño"), "ninyo");
    }

    #[test]
    fn cjk_punctuation_and_mixed() {
        assert_eq!(
            transliterate_text("Hello、東京！How are you？"),
            "Hello, tokyo! How are you?"
        );
        assert_eq!(transliterate_text("2026年12月。"), "2026 nyen 12 yweh.");
    }
}
