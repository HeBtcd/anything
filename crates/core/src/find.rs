use anything_ntfs_parse::unix_nanos_to_ntfs_time;

const DAY_TICKS: i64 = 24 * 60 * 60 * 10_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NumCmp {
    Lt,
    Eq,
    Gt,
}

impl NumCmp {
    fn matches<T: Ord>(self, value: T, n: T) -> bool {
        match self {
            Self::Lt => value < n,
            Self::Eq => value == n,
            Self::Gt => value > n,
        }
    }
}

fn parse_prefixed_number(text: &str) -> Result<(NumCmp, &str), String> {
    let (cmp, digits) = match text.as_bytes().first() {
        Some(b'+') => (NumCmp::Gt, &text[1..]),
        Some(b'-') => (NumCmp::Lt, &text[1..]),
        _ => (NumCmp::Eq, text),
    };
    if digits.is_empty() || !digits.as_bytes()[0].is_ascii_digit() {
        return Err(format!("invalid numeric predicate {text:?}"));
    }
    Ok((cmp, digits))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SizeSpec {
    cmp: NumCmp,
    n: u64,
    unit: u64,
}

impl SizeSpec {
    pub fn matches(&self, size: u64) -> bool {
        let units = size / self.unit + u64::from(size % self.unit != 0);
        self.cmp.matches(units, self.n)
    }
}

pub fn parse_size_spec(text: &str) -> Result<SizeSpec, String> {
    let (cmp, rest) = parse_prefixed_number(text)?;
    let digit_len = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
    let (digits, suffix) = rest.split_at(digit_len);
    if digits.len() != rest.len() && suffix.len() != 1 {
        return Err(format!("invalid -size predicate {text:?}"));
    }
    let unit = match suffix {
        "" | "b" => 512,
        "c" => 1,
        "w" => 2,
        "k" => 1024,
        "M" => 1024 * 1024,
        "G" => 1024 * 1024 * 1024,
        _ => return Err(format!("invalid -size unit in {text:?}")),
    };
    let n: u64 = digits
        .parse()
        .map_err(|_| format!("invalid -size number in {text:?}"))?;
    Ok(SizeSpec { cmp, n, unit })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MtimeSpec {
    cmp: NumCmp,
    days: i64,
    reference_ticks: i64,
}

impl MtimeSpec {
    pub fn matches(&self, modified_ticks: i64) -> bool {
        let age_days = (self.reference_ticks - modified_ticks).div_euclid(DAY_TICKS);
        self.cmp.matches(age_days, self.days)
    }
}

fn now_ntfs_ticks() -> i64 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as i64)
        .unwrap_or(0);
    unix_nanos_to_ntfs_time(nanos).unwrap_or(i64::MAX)
}

fn parse_mtime_spec_at(text: &str, reference_ticks: i64) -> Result<MtimeSpec, String> {
    let (cmp, digits) = parse_prefixed_number(text)?;
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("invalid -mtime predicate {text:?}"));
    }
    let days: i64 = digits
        .parse()
        .map_err(|_| format!("invalid -mtime number in {text:?}"))?;
    Ok(MtimeSpec {
        cmp,
        days,
        reference_ticks,
    })
}

pub fn parse_mtime_spec(text: &str) -> Result<MtimeSpec, String> {
    parse_mtime_spec_at(text, now_ntfs_ticks())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FindType {
    File,
    Directory,
}

pub fn parse_find_type(text: &str) -> Result<FindType, String> {
    match text {
        "f" => Ok(FindType::File),
        "d" => Ok(FindType::Directory),
        _ => Err(format!(
            "unsupported -type {text:?}; anything supports 'f' and 'd'"
        )),
    }
}

#[derive(Clone, Debug)]
enum ClassItem {
    Char(char),
    Range(char, char),
    Posix(PosixClass),
}

#[derive(Clone, Copy, Debug)]
enum PosixClass {
    Alnum,
    Alpha,
    Blank,
    Cntrl,
    Digit,
    Graph,
    Lower,
    Print,
    Punct,
    Space,
    Upper,
    Xdigit,
}

impl PosixClass {
    fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "alnum" => Self::Alnum,
            "alpha" => Self::Alpha,
            "blank" => Self::Blank,
            "cntrl" => Self::Cntrl,
            "digit" => Self::Digit,
            "graph" => Self::Graph,
            "lower" => Self::Lower,
            "print" => Self::Print,
            "punct" => Self::Punct,
            "space" => Self::Space,
            "upper" => Self::Upper,
            "xdigit" => Self::Xdigit,
            _ => return None,
        })
    }

    fn matches(self, c: char, insensitive: bool) -> bool {
        match self {
            Self::Alnum => c.is_alphabetic() || c.is_ascii_digit(),
            Self::Alpha => c.is_alphabetic(),
            Self::Blank => c == ' ' || c == '\t',
            Self::Cntrl => c.is_control(),
            Self::Digit => c.is_ascii_digit(),
            Self::Graph => !c.is_control() && !c.is_whitespace(),
            Self::Lower => c.is_lowercase() || (insensitive && c.is_uppercase()),
            Self::Print => !c.is_control(),
            Self::Punct => c.is_ascii_punctuation(),
            Self::Space => c.is_whitespace(),
            Self::Upper => c.is_uppercase() || (insensitive && c.is_lowercase()),
            Self::Xdigit => c.is_ascii_hexdigit(),
        }
    }
}

#[derive(Clone, Debug)]
enum Token {
    AnySeq,
    AnyChar,
    Lit(char),
    Class {
        negated: bool,
        items: Vec<ClassItem>,
    },
}

fn fold_char(c: char) -> char {
    c.to_lowercase().next().unwrap_or(c)
}

fn char_eq(a: char, b: char, insensitive: bool) -> bool {
    a == b || (insensitive && fold_char(a) == fold_char(b))
}

impl Token {
    fn matches(&self, c: char, insensitive: bool) -> bool {
        match self {
            Self::AnySeq => false,
            Self::AnyChar => true,
            Self::Lit(lit) => char_eq(*lit, c, insensitive),
            Self::Class { negated, items } => {
                let yes = items.iter().any(|item| match item {
                    ClassItem::Char(x) => char_eq(*x, c, insensitive),
                    ClassItem::Range(lo, hi) => {
                        if insensitive {
                            let c = fold_char(c);
                            fold_char(*lo) <= c && c <= fold_char(*hi)
                        } else {
                            *lo <= c && c <= *hi
                        }
                    }
                    ClassItem::Posix(class) => class.matches(c, insensitive),
                });
                yes != *negated
            }
        }
    }
}

fn parse_posix_class(chars: &[char], start: usize) -> Option<(PosixClass, usize)> {
    if chars.get(start) != Some(&'[') || chars.get(start + 1) != Some(&':') {
        return None;
    }
    let mut end = start + 2;
    while end + 1 < chars.len() {
        if chars[end] == ':' && chars[end + 1] == ']' {
            let name: String = chars[start + 2..end].iter().collect();
            return PosixClass::parse(&name).map(|class| (class, end + 2));
        }
        end += 1;
    }
    None
}

fn parse_bracketed_char(chars: &[char], start: usize, delimiter: char) -> Option<(char, usize)> {
    if chars.get(start) != Some(&'[') || chars.get(start + 1) != Some(&delimiter) {
        return None;
    }
    let mut end = start + 2;
    while end + 1 < chars.len() {
        if chars[end] == delimiter && chars[end + 1] == ']' {
            let inner = &chars[start + 2..end];
            if inner.len() == 1 {
                return Some((inner[0], end + 2));
            }
            return None;
        }
        end += 1;
    }
    None
}

fn class_char(chars: &[char], i: usize) -> Option<(char, usize)> {
    let c = *chars.get(i)?;
    if c == '\\' {
        chars.get(i + 1).map(|escaped| (*escaped, i + 2))
    } else {
        Some((c, i + 1))
    }
}

fn parse_class(chars: &[char], start: usize) -> Option<(Token, usize)> {
    let mut i = start + 1;
    let mut negated = false;
    if matches!(chars.get(i), Some('!') | Some('^')) {
        negated = true;
        i += 1;
    }
    let mut items = Vec::new();
    if chars.get(i) == Some(&']') {
        items.push(ClassItem::Char(']'));
        i += 1;
    }
    while i < chars.len() {
        if chars[i] == ']' {
            if items.is_empty() {
                return None;
            }
            return Some((Token::Class { negated, items }, i + 1));
        }
        if let Some((class, next)) = parse_posix_class(chars, i) {
            items.push(ClassItem::Posix(class));
            i = next;
            continue;
        }
        if let Some((c, next)) =
            parse_bracketed_char(chars, i, '=').or_else(|| parse_bracketed_char(chars, i, '.'))
        {
            items.push(ClassItem::Char(c));
            i = next;
            continue;
        }
        let (lo, next) = class_char(chars, i)?;
        i = next;
        if chars.get(i) == Some(&'-')
            && chars.get(i + 1).is_some()
            && chars.get(i + 1) != Some(&']')
        {
            let (hi, next) = class_char(chars, i + 1)?;
            items.push(ClassItem::Range(lo, hi));
            i = next;
        } else {
            items.push(ClassItem::Char(lo));
        }
    }
    None
}

#[derive(Clone, Debug)]
pub struct Fnmatch {
    tokens: Vec<Token>,
    insensitive: bool,
}

impl Fnmatch {
    pub fn ascii_extension_suffix(&self) -> Option<String> {
        let mut lit = Vec::new();
        for token in self.tokens.iter().rev() {
            match token {
                Token::Lit(c) if c.is_ascii() => lit.push(*c),
                Token::Lit(_) => break,
                _ => break,
            }
        }
        lit.reverse();
        if lit.len() < 2 || lit[0] != '.' {
            return None;
        }
        let ext: String = lit[1..].iter().collect();
        if ext.is_empty() {
            None
        } else {
            Some(ext)
        }
    }

    pub fn longest_ascii_literal(&self) -> Option<String> {
        let mut best = String::new();
        let mut run = String::new();
        for token in &self.tokens {
            match token {
                Token::Lit(c) if c.is_ascii() => run.push(*c),
                _ => {
                    if run.len() > best.len() {
                        std::mem::swap(&mut run, &mut best);
                    }
                    run.clear();
                }
            }
        }
        if run.len() > best.len() {
            best = run;
        }
        if best.is_empty() {
            None
        } else {
            Some(best)
        }
    }

    pub fn new(pattern: &str, insensitive: bool) -> Self {
        let chars: Vec<char> = pattern.chars().collect();
        let mut tokens = Vec::new();
        let mut i = 0;
        while i < chars.len() {
            match chars[i] {
                '*' => {
                    tokens.push(Token::AnySeq);
                    i += 1;
                }
                '?' => {
                    tokens.push(Token::AnyChar);
                    i += 1;
                }
                '\\' if i + 1 < chars.len() => {
                    tokens.push(Token::Lit(chars[i + 1]));
                    i += 2;
                }
                '[' => {
                    if let Some((token, next)) = parse_class(&chars, i) {
                        tokens.push(token);
                        i = next;
                    } else {
                        tokens.push(Token::Lit('['));
                        i += 1;
                    }
                }
                c => {
                    tokens.push(Token::Lit(c));
                    i += 1;
                }
            }
        }
        Self {
            tokens,
            insensitive,
        }
    }

    pub fn matches(&self, text: &str) -> bool {
        let text: Vec<char> = text.chars().collect();
        let mut pi = 0usize;
        let mut ti = 0usize;
        let mut star = None;
        let mut star_text = 0usize;
        while ti < text.len() {
            if pi < self.tokens.len() && matches!(self.tokens[pi], Token::AnySeq) {
                star = Some(pi);
                star_text = ti;
                pi += 1;
            } else if pi < self.tokens.len() && self.tokens[pi].matches(text[ti], self.insensitive)
            {
                pi += 1;
                ti += 1;
            } else if let Some(star_pi) = star {
                if star_text == text.len() {
                    break;
                }
                star_text += 1;
                ti = star_text;
                pi = star_pi + 1;
            } else {
                return false;
            }
        }
        while pi < self.tokens.len() && matches!(self.tokens[pi], Token::AnySeq) {
            pi += 1;
        }
        pi == self.tokens.len()
    }
}

#[derive(Clone, Debug, Default)]
pub struct FindPredicates {
    pub names: Vec<Fnmatch>,
    pub paths: Vec<Fnmatch>,
    pub file_type: Option<FindType>,
    pub size: Option<SizeSpec>,
    pub mtime: Option<MtimeSpec>,
    pub maxdepth: Option<usize>,
}

impl FindPredicates {
    pub fn is_empty(&self) -> bool {
        !self.needs_path_filter()
            && self.file_type.is_none()
            && self.size.is_none()
            && self.mtime.is_none()
    }

    pub fn needs_path_filter(&self) -> bool {
        !self.names.is_empty() || !self.paths.is_empty() || self.maxdepth.is_some()
    }

    pub fn matches_presented(&self, path: &str, depth: usize) -> bool {
        if let Some(maxdepth) = self.maxdepth {
            if depth > maxdepth {
                return false;
            }
        }
        if self.paths.iter().any(|pattern| !pattern.matches(path)) {
            return false;
        }
        let basename = path.rsplit('/').next().unwrap_or(path);
        self.names.iter().all(|pattern| pattern.matches(basename))
    }

    pub fn matches_path(&self, path: &str) -> bool {
        let depth = if path.is_empty() || path == "." {
            0
        } else {
            path.split('/').filter(|part| !part.is_empty()).count()
        };
        self.matches_presented(path, depth)
    }
}

pub fn fnmatch_path(path: &str) -> String {
    path.trim_start_matches(|c| c == '\\' || c == '/')
        .replace('\\', "/")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn yes(pattern: &str, text: &str) {
        assert!(
            Fnmatch::new(pattern, false).matches(text),
            "{pattern:?} !~ {text:?}"
        );
    }

    fn no(pattern: &str, text: &str) {
        assert!(
            !Fnmatch::new(pattern, false).matches(text),
            "{pattern:?} =~ {text:?}"
        );
    }

    #[test]
    fn fnmatch_star_question_and_dot_semantics() {
        yes("*", ".hidden");
        yes("*", "sub/x");
        yes("*hidden", ".hidden");
        yes("a?", "ab");
        no("a?", "a/bb");
        yes("*sub?x", "aa/sub/x");
        yes("*sub*x", "aa/sub/deep/x");
        yes("*sub**x", "aa/sub/deep/x");
        yes("sub/x", "sub/x");
        no("sub/x", "aa/sub/x");
    }

    #[test]
    fn fnmatch_braces_are_literal_and_double_star_is_not_special() {
        yes("a{b,c}", "a{b,c}");
        no("a{b,c}", "ab");
        yes("a{b,c", "a{b,c");
        yes("*sub/**/y", "sub/deep/y");
    }

    #[test]
    fn fnmatch_classes_ranges_and_escapes() {
        yes("[ab]b", "ab");
        yes("[!a]b", "cb");
        yes("[^a]b", "cb");
        no("[!a]b", "ab");
        yes("[[:digit:]]", "5");
        yes("[a-c]c", "ac");
        yes("*slashclass[/]x", "aa/slashclass/x");
        yes("bracket[", "bracket[");
        yes(r"bracket\[", "bracket[");
        yes("[]a]", "]");
        yes("[]a]", "a");
        yes("[!]a]", "5");
        no("[!]a]", "a");
        yes("[[]", "[");
    }

    #[test]
    fn fnmatch_case_insensitive_mode() {
        assert!(Fnmatch::new("ab", true).matches("AB"));
        assert!(Fnmatch::new("[a]b", true).matches("AB"));
        assert!(Fnmatch::new("[[:lower:]]", true).matches("A"));
        assert!(!Fnmatch::new("ab", false).matches("AB"));
    }

    #[test]
    fn size_uses_ceiling_units_and_comparisons() {
        let one_block = parse_size_spec("1").unwrap();
        assert!(one_block.matches(1));
        assert!(one_block.matches(512));
        assert!(!one_block.matches(0));
        assert!(!one_block.matches(513));

        let two_blocks = parse_size_spec("2").unwrap();
        assert!(two_blocks.matches(513));
        assert!(two_blocks.matches(1024));
        assert!(!two_blocks.matches(512));
        assert!(!two_blocks.matches(1025));

        assert!(parse_size_spec("-1").unwrap().matches(0));
        assert!(!parse_size_spec("-1").unwrap().matches(1));
        assert!(parse_size_spec("+1").unwrap().matches(513));
        assert!(!parse_size_spec("+1").unwrap().matches(512));
        assert!(parse_size_spec("0c").unwrap().matches(0));
        assert!(!parse_size_spec("0c").unwrap().matches(1));
        assert!(parse_size_spec("1M").unwrap().matches(1));
        assert!(parse_size_spec("1M").unwrap().matches(1024 * 1024));
        assert!(!parse_size_spec("1M").unwrap().matches(1024 * 1024 + 1));
        assert!(parse_size_spec("18446744073709551615").is_ok());
    }

    #[test]
    fn mtime_uses_truncated_24_hour_age() {
        let reference = unix_nanos_to_ntfs_time(1_800_000_000_000_000_000).unwrap();
        let at_age = |days: i64, ticks_in_day: i64| reference - (days * DAY_TICKS + ticks_in_day);
        let zero = parse_mtime_spec_at("0", reference).unwrap();
        assert!(zero.matches(at_age(0, 0)));
        assert!(zero.matches(at_age(0, DAY_TICKS - 1)));
        assert!(!zero.matches(at_age(1, 0)));

        let one = parse_mtime_spec_at("1", reference).unwrap();
        assert!(one.matches(at_age(1, 0)));
        assert!(one.matches(at_age(1, DAY_TICKS - 1)));
        assert!(!one.matches(at_age(0, DAY_TICKS - 1)));
        assert!(!one.matches(at_age(2, 0)));

        assert!(parse_mtime_spec_at("+1", reference)
            .unwrap()
            .matches(at_age(2, 0)));
        assert!(!parse_mtime_spec_at("+1", reference)
            .unwrap()
            .matches(at_age(1, 0)));
        assert!(parse_mtime_spec_at("-1", reference)
            .unwrap()
            .matches(at_age(0, 12 * 60 * 60 * 10_000_000)));
        assert!(!parse_mtime_spec_at("-1", reference)
            .unwrap()
            .matches(at_age(1, 1)));

        let future = reference + DAY_TICKS / 2;
        assert!(!parse_mtime_spec_at("0", reference).unwrap().matches(future));
        assert!(parse_mtime_spec_at("-0", reference)
            .unwrap()
            .matches(future));
    }
}
