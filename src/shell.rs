// shell.rs — แยกบรรทัดคำสั่งแบบ shell ของ Linux (ไม่พึ่งเคอร์เนล ทดสอบด้วย cd tools/shelltest; cargo run)
//
// แนวคิด:
// - บรรทัดเดียวมีได้หลายคำสั่ง:  a ; b = ทำ b ต่อเสมอ   a && b = ทำ b ถ้า a สำเร็จ   a || b = ทำ b ถ้า a ล้มเหลว
// - ในคำสั่งหนึ่ง คำคั่นด้วยช่องว่าง ครอบด้วย "..." หรือ '...' = คำเดียวที่มีช่องว่างได้
// - * ? [abc] ในคำที่ไม่ได้ครอบ = ชื่อไฟล์ทุกตัวที่ตรงแบบ (shell เป็นคนแปลง คำสั่งอย่าง rm เห็นแค่รายชื่อไฟล์)
// Terminal (terminal.rs) เป็นคนทำตาม ไฟล์นี้แค่บอกว่าบรรทัดนั้นแปลว่าอะไร

use alloc::string::String;
use alloc::vec::Vec;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Link {
    Then, // ;  (และคำสั่งแรกของบรรทัด)
    And,  // &&
    Or,   // ||
}

impl Link {
    pub fn text(self) -> &'static str {
        match self {
            Link::Then => ";",
            Link::And => "&&",
            Link::Or => "||",
        }
    }
}

#[derive(Clone, PartialEq, Debug)]
pub struct Piece {
    pub link: Link, // ต่อจากคำสั่งก่อนหน้ายังไง
    pub text: String,
}

// ไล่ดูทีละตัวว่าอยู่ในเครื่องหมายคำพูดหรือวงเล็บไหม: คืน (ตำแหน่งไบต์, ตัวอักษร, อยู่ข้างนอกจริงไหม)
struct Scan<'a> {
    chars: core::iter::Peekable<core::str::CharIndices<'a>>,
    quote: Option<char>,
    depth: usize,
}

impl<'a> Scan<'a> {
    fn new(line: &'a str) -> Scan<'a> {
        Scan { chars: line.char_indices().peekable(), quote: None, depth: 0 }
    }

    fn next(&mut self) -> Option<(usize, char, bool)> {
        let (at, c) = self.chars.next()?;
        if c == '\\' && self.quote != Some('\'') {
            self.chars.next(); // \ = ตัวถัดไปไม่มีความหมายพิเศษ
            return Some((at, c, false));
        }
        match self.quote {
            Some(q) => {
                if c == q {
                    self.quote = None;
                }
                Some((at, c, false))
            }
            None => {
                match c {
                    '"' | '\'' | '`' => self.quote = Some(c),
                    '(' => self.depth += 1,
                    ')' => self.depth = self.depth.saturating_sub(1),
                    _ => return Some((at, c, self.depth == 0)),
                }
                Some((at, c, false))
            }
        }
    }
}

// แบ่งบรรทัดเป็นคำสั่ง ๆ Err = เขียนไม่ครบ (บอกผู้ใช้)
pub fn split(line: &str) -> Result<Vec<Piece>, &'static str> {
    let mut out: Vec<Piece> = Vec::new();
    let (mut start, mut link) = (0, Link::Then);
    let mut scan = Scan::new(line);
    while let Some((at, c, plain)) = scan.next() {
        let next = scan.chars.peek().map(|p| p.1);
        let (found, long) = match (plain, c, next) {
            (true, ';', _) => (Link::Then, 1),
            (true, '&', Some('&')) => (Link::And, 2),
            (true, '|', Some('|')) => (Link::Or, 2),
            _ => continue,
        };
        if long == 2 {
            scan.chars.next();
        }
        let text = line[start..at].trim();
        if text.is_empty() {
            return Err("a command is missing before ; && or ||");
        }
        out.push(Piece { link, text: String::from(text) });
        (start, link) = (at + long, found);
    }
    if scan.quote.is_some() {
        return Err("a quote is not closed");
    }
    let text = line[start..].trim();
    if !text.is_empty() {
        out.push(Piece { link, text: String::from(text) });
    } else if link != Link::Then {
        return Err("a command is missing after && or ||");
    }
    Ok(out)
}

// ต่อกลับเป็นบรรทัดเดียว (ส่งให้ shell จริงทำทั้งก้อน)
pub fn join(pieces: &[Piece]) -> String {
    let mut out = String::new();
    for (i, p) in pieces.iter().enumerate() {
        if i > 0 {
            out.push(' ');
            out.push_str(p.link.text());
            out.push(' ');
        }
        out.push_str(&p.text);
    }
    out
}

// บรรทัดนี้เป็นภาษาของ shell เต็มตัว (ลูป เงื่อนไข ตัวแปร) แบ่งเป็นคำสั่ง ๆ ไม่ได้: ต้องให้ shell จริงทำทั้งบรรทัด
pub fn is_script(line: &str) -> bool {
    let first = line.split(|c: char| c.is_whitespace() || c == ';').next().unwrap_or("");
    let name = first.split('=').next().unwrap_or("");
    let assignment = first.contains('=') && !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') && !name.starts_with(|c: char| c.is_ascii_digit());
    assignment || first.starts_with('(') || matches!(first, "for" | "while" | "until" | "if" | "case" | "function" | "{" | "!" | "[" | "[[" | "export" | "set" | "unset" | "alias" | "source" | ".")
}

// คำหนึ่งคำ: ตัวอักษรพร้อมบอกว่าตัวไหนเป็นเครื่องหมายของแบบ (* ? [ ที่ไม่ได้ครอบ)
#[derive(Clone, Default)]
pub struct Word(Vec<(char, bool)>);

impl Word {
    pub fn text(&self) -> String {
        self.0.iter().map(|c| c.0).collect()
    }

    pub fn is_pattern(&self) -> bool {
        self.0.iter().any(|c| c.1)
    }
}

// variable(ชื่อ) = ค่าของ $ชื่อ (ใน '...' ไม่แปลง แบบ Linux) ค่าที่ได้ไม่ถูกแบ่งคำและไม่ใช่แบบ
pub fn words(args: &str, variable: impl Fn(&str) -> String) -> Vec<Word> {
    let (mut out, mut word, mut quote, mut any) = (Vec::new(), Word::default(), None, false);
    let mut chars = args.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '$' && quote != Some('\'') && chars.peek().is_some_and(|c| c.is_ascii_alphabetic() || matches!(c, '_' | '{')) {
            let braces = chars.next_if_eq(&'{').is_some();
            let mut name = String::new();
            while let Some(c) = chars.next_if(|c| c.is_ascii_alphanumeric() || *c == '_') {
                name.push(c);
            }
            if braces {
                chars.next_if_eq(&'}');
            }
            word.0.extend(variable(&name).chars().map(|c| (c, false)));
            continue;
        }
        match quote {
            None if c == '\\' => {
                word.0.extend(chars.next().map(|c| (c, false)));
                any = true;
            }
            Some('"') if c == '\\' => match chars.next() {
                Some(next @ ('"' | '\\')) => word.0.push((next, false)),
                next => {
                    word.0.push((c, false));
                    word.0.extend(next.map(|c| (c, false)));
                }
            },
            Some(q) if c == q => quote = None,
            Some(_) => word.0.push((c, false)),
            None if c == '"' || c == '\'' => (quote, any) = (Some(c), true),
            None if c.is_whitespace() => {
                if any || !word.0.is_empty() {
                    out.push(core::mem::take(&mut word));
                }
                any = false;
            }
            None => word.0.push((c, matches!(c, '*' | '?' | '['))),
        }
    }
    if any || !word.0.is_empty() {
        out.push(word);
    }
    out
}

// "ls > รายชื่อ.txt": (ส่วนของคำสั่ง, Some((ต่อท้ายไหม, ชื่อไฟล์)))
pub fn redirect(line: &str) -> (&str, Option<(bool, &str)>) {
    let mut scan = Scan::new(line);
    while let Some((at, c, plain)) = scan.next() {
        if plain && c == '>' {
            let rest = &line[at + 1..];
            return match rest.strip_prefix('>') {
                Some(name) => (line[..at].trim(), Some((true, name.trim()))),
                None => (line[..at].trim(), Some((false, rest.trim()))),
            };
        }
    }
    (line.trim(), None)
}

// ชื่อนี้ตรงแบบไหม (ชื่อที่ขึ้นต้นด้วยจุดตรงเฉพาะแบบที่ขึ้นต้นด้วยจุดเหมือนกัน แบบ Linux: rm * ไม่แตะไฟล์ซ่อน)
fn matches(pattern: &[(char, bool)], name: &str) -> bool {
    if name.starts_with('.') && pattern.first() != Some(&('.', false)) {
        return false;
    }
    let name: Vec<char> = name.chars().collect();
    // * จำที่ล่าสุดไว้ตัวเดียวพอ: ไม่ตรงก็ถอยกลับไปให้ * กินเพิ่มอีกตัว (ไม่ลองทุกทาง จึงไม่ช้าแม้มี * หลายตัว)
    let (mut p, mut n, mut star) = (0, 0, None);
    while n < name.len() {
        let step = match pattern.get(p) {
            Some(('*', true)) => {
                star = Some((p + 1, n));
                p += 1;
                continue;
            }
            Some(('?', true)) => Some(1),
            Some(('[', true)) => one_of(&pattern[p..], name[n]),
            Some((c, _)) if *c == name[n] => Some(1),
            _ => None,
        };
        match (step, star) {
            (Some(long), _) => (p, n) = (p + long, n + 1),
            (None, Some((after, from))) => {
                star = Some((after, from + 1));
                (p, n) = (after, from + 1);
            }
            (None, None) => return false,
        }
    }
    pattern[p..].iter().all(|c| *c == ('*', true))
}

// [abc] [a-z] [!abc]: ตรง = คืนความยาวของกลุ่มนี้ในแบบ ([ ที่ไม่มี ] ปิด = ตัว [ ธรรมดา)
fn one_of(pattern: &[(char, bool)], c: char) -> Option<usize> {
    let not = matches!(pattern.get(1), Some(('!' | '^', _)));
    let first = 1 + not as usize;
    let Some(end) = (first + 1..pattern.len()).find(|&i| pattern[i].0 == ']') else {
        return (c == '[').then_some(1);
    };
    let (set, mut i, mut found) = (&pattern[first..end], 0, false);
    while i < set.len() {
        if i + 2 < set.len() && set[i + 1].0 == '-' {
            found |= (set[i].0..=set[i + 2].0).contains(&c);
            i += 3;
        } else {
            found |= set[i].0 == c;
            i += 1;
        }
    }
    (found != not).then_some(end + 1)
}

// แปลงคำที่เป็นแบบให้เป็นรายชื่อไฟล์จริง เรียงตามตัวอักษร ไม่ตรงกับอะไรเลย = คงคำเดิมไว้ (คำสั่งจะบอกเองว่าไม่พบ)
// list(โฟลเดอร์ตามที่พิมพ์ ไม่มี / ท้าย หรือว่าง) = ชื่อข้างใน + เป็นโฟลเดอร์ไหม
pub fn expand(words: &[Word], list: impl Fn(&str) -> Vec<(String, bool)>) -> Vec<String> {
    let mut out = Vec::new();
    for word in words {
        if !word.is_pattern() {
            out.push(word.text());
            continue;
        }
        // ทีละชั้นของ path: ชั้นที่ไม่มีแบบต่อท้ายไปเฉย ๆ
        let parts: Vec<&[(char, bool)]> = word.0.split(|c| c.0 == '/').collect();
        let mut found: Vec<String> = Vec::from([String::new()]);
        for (i, part) in parts.iter().enumerate() {
            let last = i + 1 == parts.len();
            let mut next = Vec::new();
            for base in &found {
                if !part.iter().any(|c| c.1) {
                    let mut path = base.clone();
                    path.extend(part.iter().map(|c| c.0));
                    if !last {
                        path.push('/');
                    }
                    next.push(path);
                    continue;
                }
                let folder = if base.len() > 1 { base.trim_end_matches('/') } else { base.as_str() };
                for (name, is_dir) in list(folder) {
                    if (last || is_dir) && matches(part, &name) {
                        next.push(alloc::format!("{}{}{}", base, name, if last { "" } else { "/" }));
                    }
                }
            }
            found = next;
        }
        found.sort();
        if found.is_empty() {
            out.push(word.text());
        }
        out.append(&mut found);
    }
    out
}
