// dbus_wire.rs — ภาษา D-Bus: แปลงไบต์เป็นข้อความและกลับ (ไม่พึ่งเคอร์เนล ทดสอบด้วย tools/dbustest)
//
// แนวคิด:
// - โปรแกรมบน Linux คุยกันเองผ่าน "รถเมล์" กลาง (bus) ข้อความหนึ่งอัน = หัว + เนื้อ
//   หัวบอกว่าเป็นอะไร (เรียก / ตอบ / ตอบว่าผิด / ข่าว) ส่งถึงใคร เรื่องอะไร และเนื้อมีชนิดอะไรเรียงกัน (signature)
// - ค่าทุกตัวเริ่มที่ตำแหน่งหาร 1/2/4/8 ลงตัวตามชนิด (นับจากต้นข้อความ) จึงต้องข้ามช่องว่างก่อนอ่าน
// - ทุกอย่างมาจากโปรแกรม เชื่อไม่ได้: อ่านเกิน = Err ชนิดซ้อนกันลึกเกิน = Err ห้าม panic

use alloc::string::String;
use alloc::vec::Vec;

pub const MOST: usize = 2 << 20; // ข้อความหนึ่งอัน (ของจริงในมาตรฐาน 128 MB)
const MOST_HEAD: usize = 64 << 10;
const DEEPEST: u32 = 16;

pub type Res<T> = Result<T, &'static str>;
const SHORT: &str = "message too short";

pub const CALL: u8 = 1;
pub const REPLY: u8 = 2;
pub const ERROR: u8 = 3;
pub const SIGNAL: u8 = 4;
pub const NO_REPLY: u8 = 1; // ธง: ไม่ต้องตอบ

#[derive(Default, Clone, Copy, Debug, PartialEq)]
pub struct Message<'a> {
    pub kind: u8,
    pub flags: u8,
    pub serial: u32,
    pub path: &'a str,
    pub interface: &'a str,
    pub member: &'a str,
    pub error: &'a str,
    pub reply_to: u32,
    pub to: &'a str,
    pub from: &'a str,
    pub signature: &'a str,
    pub fds: u32,
    pub body: &'a [u8],
}

// ข้อความที่ขึ้นต้นตรงนี้ยาวเท่าไร (None = มายังไม่พอจะรู้)
pub fn length(b: &[u8]) -> Res<Option<usize>> {
    if b.first().is_some_and(|&e| e != b'l') {
        return Err("only little endian is spoken here");
    }
    let Some(b) = b.get(..16) else { return Ok(None) };
    let word = |at: usize| u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]) as usize;
    let (body, head) = (word(4), word(12));
    if b[3] != 1 || head > MOST_HEAD || body > MOST {
        return Err("bad header");
    }
    Ok(Some((16 + head).next_multiple_of(8) + body))
}

impl<'a> Message<'a> {
    pub fn parse(b: &'a [u8]) -> Res<Message<'a>> {
        let whole = length(b)?.filter(|&n| n == b.len()).ok_or(SHORT)?;
        let mut m = Message { kind: b[1], flags: b[2], ..Message::default() };
        let mut r = Reader { b, at: 4 };
        let body = r.u32()? as usize;
        m.serial = r.u32()?;
        let end = r.u32()? as usize + r.at;
        while r.at < end {
            r.align(8)?;
            let code = r.byte()?;
            let sig = r.signature()?;
            match (code, sig) {
                (1, "o") => m.path = r.text()?,
                (2, "s") => m.interface = r.text()?,
                (3, "s") => m.member = r.text()?,
                (4, "s") => m.error = r.text()?,
                (5, "u") => m.reply_to = r.u32()?,
                (6, "s") => m.to = r.text()?,
                (7, "s") => m.from = r.text()?,
                (8, "g") => m.signature = r.signature()?,
                (9, "u") => m.fds = r.u32()?,
                (0..=9, _) => return Err("header field of the wrong type"),
                _ => r.skip_one(sig.as_bytes(), 0).map(|_| ())?,
            }
        }
        if r.at != end || m.serial == 0 {
            return Err("bad header");
        }
        m.body = &b[whole - body..];
        let complete = match m.kind {
            CALL => !m.path.is_empty() && !m.member.is_empty(),
            REPLY => m.reply_to != 0,
            ERROR => m.reply_to != 0 && !m.error.is_empty(),
            SIGNAL => !m.path.is_empty() && !m.member.is_empty() && !m.interface.is_empty(),
            _ => false,
        };
        if complete { Ok(m) } else { Err("header is missing something") }
    }

    pub fn build(&self) -> Vec<u8> {
        let mut w = Writer::new();
        w.b.extend_from_slice(&[b'l', self.kind, self.flags, 1]);
        w.u32(self.body.len() as u32);
        w.u32(self.serial);
        w.u32(0); // ความยาวหัว เติมทีหลัง
        for (code, sig, text) in [(1u8, "o", self.path), (2, "s", self.interface), (3, "s", self.member), (4, "s", self.error), (6, "s", self.to), (7, "s", self.from), (8, "g", self.signature)] {
            if !text.is_empty() {
                w.align(8);
                w.b.push(code);
                w.signature(sig);
                if sig == "g" { w.signature(text) } else { w.text(text) }
            }
        }
        if self.reply_to != 0 {
            w.align(8);
            w.b.push(5);
            w.signature("u");
            w.u32(self.reply_to);
        }
        let head = (w.b.len() - 16) as u32;
        w.b[12..16].copy_from_slice(&head.to_le_bytes());
        w.align(8);
        w.b.extend_from_slice(self.body);
        w.b
    }

    pub fn reader(&self) -> Reader<'a> {
        Reader { b: self.body, at: 0 }
    }

    // ค่าที่ n ของเนื้อ ถ้าทุกตัวจนถึงตัวนั้นเป็นข้อความ (ใช้กับกฎ arg0='...')
    pub fn arg(&self, n: usize) -> Option<&'a str> {
        let mut r = self.reader();
        let mut found = None;
        for (i, kind) in self.signature.bytes().take(n + 1).enumerate() {
            if !matches!(kind, b's' | b'o') {
                return None;
            }
            let text = r.text().ok()?;
            if i == n {
                found = Some(text);
            }
        }
        found
    }
}

#[derive(Clone)]
pub struct Reader<'a> {
    pub b: &'a [u8],
    pub at: usize,
}

impl<'a> Reader<'a> {
    fn align(&mut self, n: usize) -> Res<()> {
        self.at = self.at.next_multiple_of(n);
        if self.at > self.b.len() { Err(SHORT) } else { Ok(()) }
    }
    pub fn take(&mut self, n: usize) -> Res<&'a [u8]> {
        let end = self.at.checked_add(n).ok_or(SHORT)?;
        let part = self.b.get(self.at..end).ok_or(SHORT)?;
        self.at = end;
        Ok(part)
    }
    pub fn byte(&mut self) -> Res<u8> {
        Ok(self.take(1)?[0])
    }
    pub fn u32(&mut self) -> Res<u32> {
        self.align(4)?;
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    pub fn text(&mut self) -> Res<&'a str> {
        let n = self.u32()? as usize;
        self.ended(n)
    }
    pub fn signature(&mut self) -> Res<&'a str> {
        let n = self.byte()? as usize;
        self.ended(n)
    }
    fn ended(&mut self, n: usize) -> Res<&'a str> {
        let b = self.take(n)?;
        if self.byte()? != 0 || b.contains(&0) {
            return Err("text without an end");
        }
        core::str::from_utf8(b).map_err(|_| "text is not UTF-8")
    }
    // เริ่มอ่านรายการ (element = ชนิดของสมาชิก): คืนตำแหน่งที่จบ
    pub fn list(&mut self, element: u8) -> Res<usize> {
        let n = self.u32()? as usize;
        self.align(align_of(element))?;
        let end = self.at.checked_add(n).filter(|&e| e <= self.b.len()).ok_or(SHORT)?;
        Ok(end)
    }
    pub fn pair(&mut self) -> Res<()> {
        self.align(8)
    }

    // ข้ามค่าหนึ่งตัวตามชนิดตัวแรกใน sig คืนชนิดที่เหลือ
    pub fn skip_one<'s>(&mut self, sig: &'s [u8], deep: u32) -> Res<&'s [u8]> {
        if deep > DEEPEST {
            return Err("types nested too deep");
        }
        let (&kind, rest) = sig.split_first().ok_or("missing type")?;
        match kind {
            b'y' => drop(self.byte()?),
            b'n' | b'q' => {
                self.align(2)?;
                self.take(2)?;
            }
            b'b' | b'i' | b'u' | b'h' => drop(self.u32()?),
            b'x' | b't' | b'd' => {
                self.align(8)?;
                self.take(8)?;
            }
            b's' | b'o' => drop(self.text()?),
            b'g' => drop(self.signature()?),
            b'v' => {
                let inner = self.signature()?;
                if !self.skip_one(inner.as_bytes(), deep + 1)?.is_empty() {
                    return Err("a variant holds one value");
                }
            }
            b'a' => {
                let after = type_end(rest, deep)?;
                self.at = self.list(rest[0])?; // ความยาวรวมบอกไว้แล้ว ไม่ต้องไล่ทีละตัว
                return Ok(&rest[after..]);
            }
            b'(' | b'{' => {
                self.align(8)?;
                let close = if kind == b'(' { b')' } else { b'}' };
                let mut left = rest;
                while *left.first().ok_or("unfinished type")? != close {
                    left = self.skip_one(left, deep + 1)?;
                }
                return Ok(&left[1..]);
            }
            _ => return Err("unknown type"),
        }
        Ok(rest)
    }
}

// ชนิดตัวแรกใน sig กินกี่ตัวอักษร
fn type_end(sig: &[u8], deep: u32) -> Res<usize> {
    if deep > DEEPEST {
        return Err("types nested too deep");
    }
    match sig.first() {
        Some(b'a') => Ok(1 + type_end(&sig[1..], deep + 1)?),
        Some(&open @ (b'(' | b'{')) => {
            let close = if open == b'(' { b')' } else { b'}' };
            let mut at = 1;
            while *sig.get(at).ok_or("unfinished type")? != close {
                at += type_end(&sig[at..], deep + 1)?;
            }
            Ok(at + 1)
        }
        Some(_) => Ok(1),
        None => Err("missing type"),
    }
}

fn align_of(kind: u8) -> usize {
    match kind {
        b'n' | b'q' => 2,
        b'b' | b'i' | b'u' | b'h' | b's' | b'o' | b'a' => 4,
        b'x' | b't' | b'd' | b'(' | b'{' => 8,
        _ => 1,
    }
}

pub struct Writer {
    pub b: Vec<u8>,
}

impl Writer {
    pub fn new() -> Writer {
        Writer { b: Vec::new() }
    }
    pub fn align(&mut self, n: usize) {
        self.b.resize(self.b.len().next_multiple_of(n), 0);
    }
    pub fn u32(&mut self, v: u32) {
        self.align(4);
        self.b.extend_from_slice(&v.to_le_bytes());
    }
    pub fn text(&mut self, t: &str) {
        self.u32(t.len() as u32);
        self.b.extend_from_slice(t.as_bytes());
        self.b.push(0);
    }
    pub fn signature(&mut self, t: &str) {
        self.b.push(t.len().min(255) as u8);
        self.b.extend_from_slice(&t.as_bytes()[..t.len().min(255)]);
        self.b.push(0);
    }
    pub fn texts<'s>(&mut self, list: impl Iterator<Item = &'s str>) {
        self.list(4, |w| list.for_each(|t| w.text(t)));
    }
    // รายการ: ความยาวนับจากสมาชิกตัวแรก (หลังช่องว่างที่เติมให้หารลงตัว)
    pub fn list(&mut self, align: usize, fill: impl FnOnce(&mut Writer)) {
        self.u32(0);
        let at = self.b.len() - 4;
        self.align(align);
        let start = self.b.len();
        fill(self);
        let n = (self.b.len() - start) as u32;
        self.b[at..at + 4].copy_from_slice(&n.to_le_bytes());
    }
}

// ---------- กฎ "ฉันอยากฟังข่าวแบบนี้" (AddMatch) ----------

#[derive(Default, Debug)]
pub struct Rule {
    kind: Option<u8>,
    pub from: Option<String>,
    interface: Option<String>,
    member: Option<String>,
    path: Option<String>,
    under: Option<String>, // path_namespace
    args: Vec<(usize, bool, String)>, // (ตัวที่เท่าไร, เทียบแบบ path, ค่า)
    space: Option<String>, // arg0namespace
}

impl Rule {
    pub fn parse(text: &str) -> Res<Rule> {
        let mut rule = Rule::default();
        let mut rest = text.trim();
        while !rest.is_empty() {
            let (key, after) = rest.split_once('=').ok_or("bad match rule")?;
            // ค่า: ส่วนใน '...' ตรงตามตัว, นอกนั้น \' = ' และ , = จบ
            let (mut value, mut quoted, mut end) = (String::new(), false, after.len());
            let mut letters = after.char_indices().peekable();
            while let Some((i, c)) = letters.next() {
                match c {
                    '\'' => quoted = !quoted,
                    '\\' if !quoted && letters.peek().is_some_and(|n| n.1 == '\'') => {
                        letters.next();
                        value.push('\'');
                    }
                    ',' if !quoted => {
                        end = i;
                        break;
                    }
                    c => value.push(c),
                }
            }
            if quoted {
                return Err("bad match rule");
            }
            rest = after.get(end + 1..).unwrap_or("").trim_start();
            match key.trim() {
                "type" => rule.kind = Some(match value.as_str() {
                    "method_call" => CALL,
                    "method_return" => REPLY,
                    "error" => ERROR,
                    "signal" => SIGNAL,
                    _ => return Err("bad match rule"),
                }),
                "sender" => rule.from = Some(value),
                "interface" => rule.interface = Some(value),
                "member" => rule.member = Some(value),
                "path" => rule.path = Some(value),
                "path_namespace" => rule.under = Some(value),
                "arg0namespace" => rule.space = Some(value),
                "destination" | "eavesdrop" => {}
                key => {
                    let arg = key.strip_prefix("arg").ok_or("bad match rule")?;
                    let (number, path) = arg.strip_suffix("path").map_or((arg, false), |n| (n, true));
                    let n = number.parse::<usize>().ok().filter(|n| *n < 64).ok_or("bad match rule")?;
                    rule.args.push((n, path, value));
                }
            }
        }
        Ok(rule)
    }

    // ทุกอย่างยกเว้นผู้ส่ง (ผู้ส่งมีหลายชื่อ คนที่รู้ว่าใครชื่ออะไรต้องดูเอง)
    pub fn fits(&self, m: &Message) -> bool {
        let same = |want: &Option<String>, is: &str| want.as_deref().is_none_or(|w| w == is);
        let below = |of: &str, is: &str, mark: char| is.strip_prefix(of).is_some_and(|r| r.is_empty() || r.starts_with(mark) || of.ends_with(mark));
        self.kind.is_none_or(|k| k == m.kind)
            && same(&self.interface, m.interface)
            && same(&self.member, m.member)
            && same(&self.path, m.path)
            && self.under.as_deref().is_none_or(|u| below(u, m.path, '/'))
            && self.space.as_deref().is_none_or(|s| m.arg(0).is_some_and(|a| below(s, a, '.')))
            && self.args.iter().all(|(n, path, want)| {
                m.arg(*n).is_some_and(|a| a == want || *path && (want.ends_with('/') && a.starts_with(want.as_str()) || a.ends_with('/') && want.starts_with(a)))
            })
    }
}
