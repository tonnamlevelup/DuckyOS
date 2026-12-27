// aml.rs — ตัวแปลภาษา AML ของ ACPI
//
// แนวคิด OS:
// - โน้ตบุ๊กแต่ละรุ่นวัดแบตเตอรี่คนละวิธี ผู้ผลิตจึงแถม "โปรแกรมเล็ก ๆ" มากับ firmware ในตาราง DSDT/SSDT
//   เขียนด้วยภาษา AML (ไบต์โค้ดที่ OS ทุกตัวแปลเหมือนกัน) OS แค่เรียกชื่อมาตรฐาน เช่น _BST = "แบตเหลือเท่าไร"
// - ทุกอย่างอยู่ในต้นไม้ชื่อ (namespace): \_SB.BAT0._BST = เมธอด _BST ของอุปกรณ์ BAT0 ใต้ \_SB
// - เมธอดแตะฮาร์ดแวร์ผ่าน "region" (ช่วงพอร์ต, หน่วยความจำ, PCI, EC) ซึ่งซอยเป็น field ระดับบิต
//   การแตะจริงอยู่ฝั่ง Host (battery.rs) ไฟล์นี้ไม่พึ่งเคอร์เนล ทดสอบบน Windows ได้: cd tools/amltest; cargo run --release
//
// ไวยากรณ์ Rust: Rc<RefCell<T>> = ของชิ้นเดียวที่หลายที่ถือร่วมกันและแก้ได้ (AML อ้างช่องในตารางเดียวกันจากหลายตัวแปร)
// Rc ใช้ข้ามงานไม่ได้ Machine จึงอยู่ในงาน "battery" งานเดียวตลอดชีวิต
//
// เขียนจากสเปก ACPI 6.5 บทที่ 19-20 เอง

use alloc::collections::BTreeMap;
use alloc::rc::Rc;
use alloc::string::String;
use alloc::vec::Vec;
use core::cell::RefCell;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Error(pub &'static str);
type R<T> = Result<T, Error>;

fn fail<T>(why: &'static str) -> R<T> {
    Err(Error(why))
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Space {
    Memory,
    Port,
    Pci { bus: u8, slot: u8, function: u8 },
    Embedded, // ชิปคุมแบต/แป้น/พัดลมของโน้ตบุ๊ก (EC)
    Cmos,
}

// ฝั่งที่แตะเครื่องจริง None = ไม่ได้ (ไม่มี หรือไม่อนุญาต)
pub trait Host {
    fn read(&mut self, space: Space, address: u64, bytes: usize) -> Option<u64>;
    fn write(&mut self, space: Space, address: u64, bytes: usize, value: u64) -> Option<()>;
    fn time(&mut self) -> u64; // หน่วย 100 นาโนวินาที
    fn wait(&mut self, microseconds: u64);
    fn embedded(&mut self, _controller: crate::acpi_battery::Controller) {} // EC อยู่ที่พอร์ตไหน
}

type Seg = [u8; 4];
type Bytes = Rc<RefCell<Vec<u8>>>;
type Items = Rc<RefCell<Vec<Value>>>;
type Slot = Rc<RefCell<Value>>;

#[derive(Clone, Debug)]
pub struct Path {
    root: bool,
    up: usize, // จำนวน ^
    parts: Vec<Seg>,
}

#[derive(Clone, Debug)]
pub enum Value {
    Nothing,
    Int(u64),
    Text(Bytes),
    Buffer(Bytes),
    Package(Items),
    // การอ้างถึงของที่อื่น
    Node(usize),
    Slot(Slot),
    ByteOf(Bytes, usize),
    ItemOf(Items, usize),
    Path(usize, Path), // ชื่อในตารางที่ยังหาไม่เจอตอนสร้าง
}

#[derive(Clone)]
enum Target {
    Nowhere,
    Local(Slot),
    Arg(Slot),
    Ref(Value),
}

#[derive(Clone)]
enum Place {
    Region(usize),
    Bank { region: usize, bank: usize, value: u64 },
    Index { index: usize, data: usize },
}

struct Field {
    place: Place,
    bit: u64,
    width: u64,
    access: u8, // 0 อะไรก็ได้, 1-4 = ทีละ 1 2 4 8 ไบต์
    update: u8, // บิตข้าง ๆ ตอนเขียน: 0 คงไว้, 1 เป็นหนึ่ง, 2 เป็นศูนย์
}

#[derive(Clone)]
enum Kind {
    Scope,
    Device,
    Other, // Processor, PowerResource, ThermalZone
    Data(Value),
    Method { code: Rc<[u8]>, from: usize, to: usize, args: usize },
    Osi,
    Region { space: u8, base: u64, length: u64 },
    Field(Rc<Field>),
    Bits { bytes: Bytes, bit: usize, width: usize },
    Mutex,
    Event,
    Gone,
}

struct Node {
    name: Seg,
    parent: usize,
    children: BTreeMap<Seg, usize>,
    kind: Kind,
}

enum Flow {
    Next,
    Break,
    Continue,
    Return(Value),
}

struct Frame {
    code: Rc<[u8]>,
    at: usize,
    end: usize,
    scope: usize,
    locals: [Slot; 8],
    args: [Slot; 7],
    loading: bool,    // กำลังอ่านตารางตอนเริ่ม: ชิ้นไหนพังข้ามแค่ชิ้นนั้น
    made: Vec<usize>, // ชื่อที่เมธอดนี้สร้าง หายไปเมื่อจบ
}

pub struct Machine<H: Host> {
    pub host: H,
    nodes: Vec<Node>,
    free: Vec<usize>,
    wide: bool, // ตารางรุ่น 2 ขึ้นไป: ตัวเลข 64 บิต
    steps: u64,
    depth: u32,
    pub skipped: usize, // ตอนโหลด: กี่ชิ้นที่ข้าม
    pub trouble: String, // ที่ที่พังครั้งล่าสุด
}

const ROOT: usize = 0;
const MOST_STEPS: u64 = 3_000_000;
const MOST_DEPTH: u32 = 160;
const MOST_BYTES: usize = 1 << 20;

fn slot() -> Slot {
    Rc::new(RefCell::new(Value::Nothing))
}

fn bytes(v: Vec<u8>) -> Bytes {
    Rc::new(RefCell::new(v))
}

pub fn text(s: &str) -> Value {
    Value::Text(bytes(s.as_bytes().to_vec()))
}

fn is_name_start(b: u8) -> bool {
    matches!(b, b'A'..=b'Z' | b'_' | b'\\' | b'^' | 0x2E | 0x2F)
}

impl Frame {
    fn new(code: Rc<[u8]>, at: usize, end: usize, scope: usize) -> Frame {
        Frame { code, at, end, scope, locals: core::array::from_fn(|_| slot()), args: core::array::from_fn(|_| slot()), loading: false, made: Vec::new() }
    }

    fn peek(&self) -> R<u8> {
        if self.at < self.end { Ok(self.code[self.at]) } else { fail("code ends too early") }
    }

    fn byte(&mut self) -> R<u8> {
        let b = self.peek()?;
        self.at += 1;
        Ok(b)
    }

    fn number(&mut self, count: usize) -> R<u64> {
        (0..count).try_fold(0u64, |n, i| Ok(n | (self.byte()? as u64) << (8 * i)))
    }

    // ตัวเลขแบบสั้นยาว: สองบิตบนของไบต์แรก = มีอีกกี่ไบต์
    fn length(&mut self) -> R<usize> {
        let first = self.byte()? as usize;
        let more = first >> 6;
        if more == 0 {
            return Ok(first & 0x3F);
        }
        Ok((0..more).try_fold(first & 0xF, |n, i| Ok(n | (self.byte()? as usize) << (4 + 8 * i)))?)
    }

    // ความยาวของชิ้น (นับรวมตัวมันเอง) → จบที่ตำแหน่งไหน
    fn package(&mut self) -> R<usize> {
        let start = self.at;
        let end = start + self.length()?;
        if end < self.at || end > self.end { fail("a piece is longer than its table") } else { Ok(end) }
    }

    fn seg(&mut self) -> R<Seg> {
        let s = [self.byte()?, self.byte()?, self.byte()?, self.byte()?];
        let good = matches!(s[0], b'A'..=b'Z' | b'_') && s[1..].iter().all(|b| matches!(b, b'A'..=b'Z' | b'_' | b'0'..=b'9'));
        if good { Ok(s) } else { fail("bad name") }
    }

    fn path(&mut self) -> R<Path> {
        let mut path = Path { root: false, up: 0, parts: Vec::new() };
        if self.peek()? == b'\\' {
            self.at += 1;
            path.root = true;
        }
        while self.peek()? == b'^' {
            self.at += 1;
            path.up += 1;
        }
        let count = match self.peek()? {
            0 => {
                self.at += 1;
                0
            }
            0x2E => {
                self.at += 1;
                2
            }
            0x2F => {
                self.at += 1;
                self.byte()? as usize
            }
            _ => 1,
        };
        for _ in 0..count {
            path.parts.push(self.seg()?);
        }
        Ok(path)
    }
}

impl<H: Host> Machine<H> {
    pub fn new(host: H) -> Machine<H> {
        let mut m = Machine { host, nodes: Vec::new(), free: Vec::new(), wide: true, steps: 0, depth: 0, skipped: 0, trouble: String::new() };
        m.nodes.push(Node { name: *b"\\___", parent: ROOT, children: BTreeMap::new(), kind: Kind::Scope });
        for name in [b"_GPE", b"_PR_", b"_SB_", b"_SI_", b"_TZ_"] {
            m.add(ROOT, *name, Kind::Scope);
        }
        m.add(ROOT, *b"_GL_", Kind::Mutex);
        m.add(ROOT, *b"_REV", Kind::Data(Value::Int(2)));
        m.add(ROOT, *b"_OS_", Kind::Data(text("Microsoft Windows NT")));
        m.add(ROOT, *b"_OSI", Kind::Osi);
        m
    }

    // ---------- ต้นไม้ชื่อ ----------

    fn add(&mut self, parent: usize, name: Seg, kind: Kind) -> usize {
        let node = Node { name, parent, children: BTreeMap::new(), kind };
        let index = match self.free.pop() {
            Some(i) => {
                self.nodes[i] = node;
                i
            }
            None => {
                self.nodes.push(node);
                self.nodes.len() - 1
            }
        };
        self.nodes[parent].children.insert(name, index);
        index
    }

    fn walk(&self, scope: usize, path: &Path, count: usize) -> Option<usize> {
        let mut at = if path.root { ROOT } else { scope };
        for _ in 0..path.up {
            at = self.nodes[at].parent;
        }
        path.parts[..count].iter().try_fold(at, |at, name| self.nodes[at].children.get(name).copied())
    }

    fn lookup(&self, scope: usize, path: &Path) -> Option<usize> {
        if path.root || path.up > 0 || path.parts.len() != 1 {
            return self.walk(scope, path, path.parts.len());
        }
        // ชื่อเดี่ยว: หาที่นี่ก่อน แล้วไล่ขึ้นไปหาแม่
        let mut at = scope;
        loop {
            if let Some(&found) = self.nodes[at].children.get(&path.parts[0]) {
                return Some(found);
            }
            if at == ROOT {
                return None;
            }
            at = self.nodes[at].parent;
        }
    }

    // ตั้งชื่อใหม่ มีอยู่แล้ว: ตารางที่มาทีหลังใช้ของเดิม, ในเมธอดแทนที่
    fn create(&mut self, f: &mut Frame, path: &Path, kind: Kind) -> R<usize> {
        let Some((&name, _)) = path.parts.split_last() else { return fail("nothing to name") };
        let Some(parent) = self.walk(f.scope, path, path.parts.len() - 1) else { return fail("no such parent") };
        if let Some(&old) = self.nodes[parent].children.get(&name) {
            if !f.loading {
                self.nodes[old].kind = kind;
            } else if matches!(self.nodes[old].kind, Kind::Scope) {
                self.nodes[old].kind = kind; // External/Scope มาก่อนตัวจริง
            }
            return Ok(old);
        }
        if self.nodes.len() - self.free.len() > 60_000 {
            return fail("too many names");
        }
        let node = self.add(parent, name, kind);
        if !f.loading {
            f.made.push(node);
        }
        Ok(node)
    }

    fn remove(&mut self, node: usize) {
        let (parent, name) = (self.nodes[node].parent, self.nodes[node].name);
        if self.nodes[parent].children.get(&name) == Some(&node) {
            self.nodes[parent].children.remove(&name);
        }
        for child in core::mem::take(&mut self.nodes[node].children).into_values() {
            self.remove(child);
        }
        self.nodes[node].kind = Kind::Gone;
        self.free.push(node);
    }

    pub fn path_of(&self, mut node: usize) -> String {
        let mut names = Vec::new();
        while node != ROOT {
            names.push(self.nodes[node].name);
            node = self.nodes[node].parent;
        }
        let mut out = String::from("\\");
        for (i, name) in names.iter().rev().enumerate() {
            if i > 0 {
                out.push('.');
            }
            out.extend(name.iter().map(|&b| b as char));
        }
        out
    }

    // ---------- สำหรับผู้เรียกจากข้างนอก ----------

    // อ่านตารางหนึ่งใบ (มีหัว 36 ไบต์)
    pub fn load(&mut self, table: &[u8]) -> R<()> {
        if table.len() < 36 {
            return fail("no table");
        }
        if &table[..4] == b"DSDT" {
            self.wide = table[8] >= 2;
        }
        let mut f = Frame::new(Rc::from(table), 36, table.len(), ROOT);
        f.loading = true;
        self.start();
        self.body(&mut f, table.len(), ROOT).map(|_| ())
    }

    fn start(&mut self) {
        self.steps = MOST_STEPS;
        self.depth = 0;
    }

    pub fn child(&self, node: usize, name: &[u8; 4]) -> Option<usize> {
        self.nodes[node].children.get(name).copied()
    }

    pub fn parent(&self, node: usize) -> Option<usize> {
        (node != ROOT).then(|| self.nodes[node].parent)
    }

    #[allow(dead_code)] // amltest ใช้
    pub fn find(&self, name: &str) -> Option<usize> {
        name.trim_start_matches('\\').split('.').filter(|s| !s.is_empty()).try_fold(ROOT, |at, part| {
            let mut seg = *b"____";
            seg.iter_mut().zip(part.bytes()).for_each(|(s, b)| *s = b);
            self.nodes[at].children.get(&seg).copied()
        })
    }

    pub fn all(&self) -> Vec<usize> {
        let mut out = Vec::new();
        let mut todo = alloc::vec![ROOT];
        while let Some(node) = todo.pop() {
            out.push(node);
            todo.extend(self.nodes[node].children.values().rev());
        }
        out
    }

    #[allow(dead_code)] // amltest ใช้
    pub fn arg_count(&self, node: usize) -> usize {
        if let Kind::Method { args, .. } = self.nodes[node].kind { args } else { 0 }
    }

    // เรียกเมธอดหรืออ่านค่าของชื่อนี้
    pub fn eval(&mut self, node: usize, args: Vec<Value>) -> R<Value> {
        self.start();
        let result = self.value_of(node, args);
        if let Err(e) = result {
            if self.trouble.is_empty() {
                self.trouble = alloc::format!("{}: {}", self.path_of(node), e.0);
            }
        }
        result
    }

    pub fn number(&mut self, node: usize, name: &[u8; 4]) -> Option<u64> {
        let child = self.child(node, name)?;
        let v = self.eval(child, Vec::new()).ok()?;
        self.int(&v).ok()
    }

    // อุปกรณ์ทุกตัวที่ประกาศตัวว่าเป็นชนิดนี้ (เช่น "PNP0C0A" = แบตเตอรี่)
    pub fn devices(&mut self, id: &str) -> Vec<usize> {
        self.all().into_iter().filter(|&n| matches!(self.nodes[n].kind, Kind::Device) && self.has_id(n, id)).collect()
    }

    pub fn has_id(&mut self, node: usize, id: &str) -> bool {
        [b"_HID", b"_CID"].into_iter().any(|name| {
            let Some(child) = self.child(node, name) else { return false };
            let Ok(v) = self.eval(child, Vec::new()) else { return false };
            match &v {
                Value::Package(items) => {
                    let items = items.borrow().clone();
                    items.iter().any(|v| same_id(v, id))
                }
                v => same_id(v, id),
            }
        })
    }

    pub fn items(&mut self, v: &Value) -> Option<Vec<Value>> {
        match self.deref(v).ok()? {
            Value::Package(items) => Some(items.borrow().clone()),
            _ => None,
        }
    }

    pub fn string(&mut self, v: &Value) -> Option<String> {
        match self.deref(v).ok()? {
            Value::Text(b) | Value::Buffer(b) => Some(b.borrow().iter().take_while(|&&b| b != 0).filter(|b| (0x20..0x7F).contains(*b)).map(|&b| b as char).collect()),
            _ => None,
        }
    }

    pub fn raw(&mut self, v: &Value) -> Option<Vec<u8>> {
        match self.deref(v).ok()? {
            Value::Buffer(b) => Some(b.borrow().clone()),
            _ => None,
        }
    }

    // ---------- ค่า ----------

    fn mask(&self) -> u64 {
        if self.wide { u64::MAX } else { u32::MAX as u64 }
    }

    // ตามการอ้างถึงจนได้ค่าจริง
    fn deref(&mut self, v: &Value) -> R<Value> {
        let mut v = v.clone();
        for _ in 0..16 {
            v = match v {
                Value::Node(n) if matches!(self.nodes[n].kind, Kind::Data(_) | Kind::Field(_) | Kind::Bits { .. }) => self.value_of(n, Vec::new())?,
                Value::Slot(s) => s.borrow().clone(),
                Value::ByteOf(b, i) => return b.borrow().get(i).map(|&b| Value::Int(b as u64)).ok_or(Error("index out of range")),
                Value::ItemOf(p, i) => p.borrow().get(i).cloned().ok_or(Error("index out of range"))?,
                Value::Path(scope, path) => Value::Node(self.lookup(scope, &path).ok_or(Error("unknown name"))?),
                v => return Ok(v),
            };
        }
        fail("references go round in circles")
    }

    pub fn int(&mut self, v: &Value) -> R<u64> {
        let n = match self.deref(v)? {
            Value::Int(n) => n,
            Value::Text(b) => {
                // ข้อความ = เลขฐานสิบหก อ่านจนเจอตัวที่ไม่ใช่
                let b = b.borrow();
                let digits = b.strip_prefix(b"0x").unwrap_or(&b);
                digits.iter().map_while(|&c| (c as char).to_digit(16)).take(16).fold(0, |n, d| n << 4 | d as u64)
            }
            Value::Buffer(b) => b.borrow().iter().take(if self.wide { 8 } else { 4 }).enumerate().fold(0, |n, (i, &b)| n | (b as u64) << (8 * i)),
            _ => return fail("not a number"),
        };
        Ok(n & self.mask())
    }

    fn as_bytes(&mut self, v: &Value) -> R<Vec<u8>> {
        Ok(match self.deref(v)? {
            Value::Int(n) => n.to_le_bytes()[..if self.wide { 8 } else { 4 }].to_vec(),
            Value::Buffer(b) => b.borrow().clone(),
            Value::Text(b) => {
                let mut b = b.borrow().clone();
                b.push(0);
                b
            }
            _ => return fail("not bytes"),
        })
    }

    fn as_text(&mut self, v: &Value) -> R<Vec<u8>> {
        Ok(match self.deref(v)? {
            Value::Int(n) => (if self.wide { alloc::format!("{:016X}", n) } else { alloc::format!("{:08X}", n) }).into_bytes(),
            Value::Text(b) => b.borrow().clone(),
            Value::Buffer(b) => {
                let words: Vec<String> = b.borrow().iter().map(|b| alloc::format!("{:02X}", b)).collect();
                words.join(" ").into_bytes()
            }
            _ => return fail("not text"),
        })
    }

    // Store เก็บสำเนา ไม่ใช่ของชิ้นเดียวกัน
    fn copy(&self, v: &Value, deep: u32) -> R<Value> {
        if deep > 12 {
            return fail("packages inside packages are too deep");
        }
        Ok(match v {
            Value::Text(b) => Value::Text(bytes(b.borrow().clone())),
            Value::Buffer(b) => Value::Buffer(bytes(b.borrow().clone())),
            Value::Package(p) => Value::Package(Rc::new(RefCell::new(p.borrow().iter().map(|v| self.copy(v, deep + 1)).collect::<R<Vec<_>>>()?))),
            v => v.clone(),
        })
    }

    fn store(&mut self, target: &Target, v: &Value) -> R<()> {
        let v = self.copy(v, 0)?;
        match target {
            Target::Nowhere => Ok(()),
            Target::Local(s) => {
                *s.borrow_mut() = v;
                Ok(())
            }
            Target::Arg(s) => {
                // ผู้เรียกส่งการอ้างถึงมา: เขียนถึงตัวจริงของเขา
                let now = s.borrow().clone();
                match now {
                    Value::Node(_) | Value::Slot(_) | Value::ByteOf(..) | Value::ItemOf(..) => self.store_ref(&now, v),
                    _ => {
                        *s.borrow_mut() = v;
                        Ok(())
                    }
                }
            }
            Target::Ref(r) => self.store_ref(r, v),
        }
    }

    fn store_ref(&mut self, target: &Value, v: Value) -> R<()> {
        match target {
            Value::Node(n) => self.store_node(*n, v),
            Value::Slot(s) => {
                *s.borrow_mut() = v;
                Ok(())
            }
            Value::ByteOf(b, i) => {
                let n = self.int(&v)? as u8;
                *b.borrow_mut().get_mut(*i).ok_or(Error("index out of range"))? = n;
                Ok(())
            }
            Value::ItemOf(p, i) => {
                *p.borrow_mut().get_mut(*i).ok_or(Error("index out of range"))? = v;
                Ok(())
            }
            _ => fail("can't store there"),
        }
    }

    // เก็บลงชื่อ: แปลงให้เป็นชนิดเดิมของมัน
    fn store_node(&mut self, n: usize, v: Value) -> R<()> {
        match self.nodes[n].kind.clone() {
            Kind::Data(Value::Int(_)) => self.nodes[n].kind = Kind::Data(Value::Int(self.int(&v)?)),
            Kind::Data(Value::Text(old)) => {
                let new = self.as_text(&v)?;
                *old.borrow_mut() = new;
            }
            Kind::Data(Value::Buffer(old)) => {
                let new = self.as_bytes(&v)?;
                let mut old = old.borrow_mut();
                if old.is_empty() {
                    *old = new;
                } else {
                    let length = old.len();
                    old.fill(0);
                    let count = length.min(new.len());
                    old[..count].copy_from_slice(&new[..count]);
                }
            }
            Kind::Data(_) => self.nodes[n].kind = Kind::Data(v),
            Kind::Field(field) => {
                let new = self.as_bytes(&v)?;
                self.write_field(&field, &new)?;
            }
            Kind::Bits { bytes, bit, width } => {
                let new = self.as_bytes(&v)?;
                let mut b = bytes.borrow_mut();
                for i in 0..width {
                    let on = new.get(i / 8).is_some_and(|x| x >> (i % 8) & 1 != 0);
                    let at = bit + i;
                    let Some(byte) = b.get_mut(at / 8) else { return fail("field outside its buffer") };
                    *byte = *byte & !(1 << (at % 8)) | (on as u8) << (at % 8);
                }
            }
            _ => return fail("can't store there"),
        }
        Ok(())
    }

    fn value_of(&mut self, n: usize, args: Vec<Value>) -> R<Value> {
        match self.nodes[n].kind.clone() {
            Kind::Data(v) => Ok(v),
            Kind::Method { code, from, to, args: count } => {
                if args.len() != count {
                    return fail("wrong number of arguments");
                }
                let mut f = Frame::new(code, from, to, n);
                for (slot, v) in f.args.iter().zip(args) {
                    *slot.borrow_mut() = v;
                }
                let result = self.run(&mut f, to);
                for node in core::mem::take(&mut f.made).into_iter().rev() {
                    self.remove(node);
                }
                match result {
                    Ok(Flow::Return(v)) => Ok(v),
                    Ok(_) => Ok(Value::Nothing),
                    Err(e) => {
                        if self.trouble.is_empty() {
                            self.trouble = alloc::format!("{} at {:#x}: {}", self.path_of(n), f.at, e.0);
                        }
                        Err(e)
                    }
                }
            }
            Kind::Osi => {
                // "OS นี้ทำแบบ ... ได้ไหม": ตอบแบบ Windows เหมือนที่ Linux ทำ เพราะผู้ผลิตทดสอบทางนั้นทางเดียว
                let asked = match args.first() {
                    Some(v) => self.as_text(v)?,
                    None => return fail("wrong number of arguments"),
                };
                let known: [&[u8]; 14] = [
                    b"Windows 2000", b"Windows 2001", b"Windows 2001 SP1", b"Windows 2001 SP2", b"Windows 2001.1", b"Windows 2006", b"Windows 2006 SP1", b"Windows 2006 SP2",
                    b"Windows 2009", b"Windows 2012", b"Windows 2013", b"Windows 2015", b"Windows 2016", b"Windows 2017",
                ];
                Ok(Value::Int(if known.contains(&&asked[..]) { self.mask() } else { 0 }))
            }
            Kind::Field(field) => self.read_field(&field),
            Kind::Bits { bytes, bit, width } => {
                let b = bytes.borrow();
                let mut out = alloc::vec![0u8; width.div_ceil(8)];
                for i in 0..width {
                    let at = bit + i;
                    let Some(byte) = b.get(at / 8) else { return fail("field outside its buffer") };
                    out[i / 8] |= (byte >> (at % 8) & 1) << (i % 8);
                }
                Ok(self.from_bits(out, width as u64))
            }
            Kind::Gone => fail("that name is gone"),
            _ => Ok(Value::Node(n)),
        }
    }

    fn from_bits(&self, out: Vec<u8>, width: u64) -> Value {
        if width <= if self.wide { 64 } else { 32 } {
            Value::Int(out.iter().enumerate().fold(0, |n, (i, &b)| n | (b as u64) << (8 * i)))
        } else {
            Value::Buffer(bytes(out))
        }
    }

    // ---------- ช่องของฮาร์ดแวร์ ----------

    // แตะครั้งละกี่ไบต์
    fn unit(&self, field: &Field) -> R<u64> {
        let space_and_length = match field.place {
            Place::Region(r) | Place::Bank { region: r, .. } => match self.nodes[r].kind {
                Kind::Region { space, length, .. } => Some((space, length)),
                _ => return fail("the region is gone"),
            },
            Place::Index { .. } => None,
        };
        let unit = match field.access {
            0 => {
                // เล็กสุดที่ครอบทั้งช่องได้ในครั้งเดียว
                let fits = [1u64, 2, 4, 8].into_iter().find(|u| field.bit / (8 * u) == (field.bit + field.width - 1) / (8 * u));
                match (space_and_length, fits) {
                    (Some((0..=2, _)), Some(u)) => u.min(4),
                    (Some((0 | 2, _)), None) => 4,
                    _ => 1,
                }
            }
            n @ 1..=4 => 1 << (n - 1),
            _ => return fail("this kind of access is not supported"),
        };
        // หน่วยสุดท้ายเลยขอบ region: ใช้ทีละไบต์
        match space_and_length {
            Some((_, length)) if (field.bit + field.width).div_ceil(8 * unit) * unit > length => Ok(1),
            _ => Ok(unit),
        }
    }

    fn touch(&mut self, field: &Field, offset: u64, size: u64, write: Option<u64>) -> R<u64> {
        self.step()?;
        let region = match field.place {
            Place::Region(r) => r,
            Place::Bank { region, bank, value } => {
                self.store_node(bank, Value::Int(value))?;
                region
            }
            Place::Index { index, data } => {
                self.store_node(index, Value::Int(offset))?;
                return match write {
                    Some(v) => self.store_node(data, Value::Int(v)).map(|_| 0),
                    None => {
                        let v = self.value_of(data, Vec::new())?;
                        self.int(&v)
                    }
                };
            }
        };
        let Kind::Region { space, base, length } = self.nodes[region].kind else { return fail("the region is gone") };
        if offset + size > length {
            return fail("outside its region");
        }
        let space = match space {
            0 => Space::Memory,
            1 => Space::Port,
            2 => self.pci_place(region)?,
            3 => Space::Embedded,
            5 => Space::Cmos,
            _ => return fail("this kind of region is not supported"),
        };
        let address = base.wrapping_add(offset);
        match write {
            Some(v) => self.host.write(space, address, size as usize, v).map(|_| 0),
            None => self.host.read(space, address, size as usize),
        }
        .ok_or(Error("the hardware can't be reached"))
    }

    fn read_field(&mut self, field: &Field) -> R<Value> {
        if field.width == 0 {
            return Ok(Value::Int(0));
        }
        let unit = self.unit(field)?;
        let bits = unit * 8;
        let mut out = alloc::vec![0u8; field.width.div_ceil(8) as usize];
        for u in field.bit / bits..=(field.bit + field.width - 1) / bits {
            let value = self.touch(field, u * unit, unit, None)?;
            for i in 0..bits {
                let at = u * bits + i;
                if at >= field.bit && at < field.bit + field.width {
                    let to = (at - field.bit) as usize;
                    out[to / 8] |= ((value >> i & 1) as u8) << (to % 8);
                }
            }
        }
        Ok(self.from_bits(out, field.width))
    }

    fn write_field(&mut self, field: &Field, new: &[u8]) -> R<()> {
        if field.width == 0 {
            return Ok(());
        }
        let unit = self.unit(field)?;
        let bits = unit * 8;
        for u in field.bit / bits..=(field.bit + field.width - 1) / bits {
            let (mut value, mut ours) = (0u64, 0u64);
            for i in 0..bits {
                let at = u * bits + i;
                if at >= field.bit && at < field.bit + field.width {
                    let from = (at - field.bit) as usize;
                    ours |= 1 << i;
                    value |= ((new.get(from / 8).copied().unwrap_or(0) >> (from % 8) & 1) as u64) << i;
                }
            }
            let whole = if bits == 64 { u64::MAX } else { (1 << bits) - 1 };
            if ours != whole {
                value |= !ours & whole & match field.update {
                    0 => self.touch(field, u * unit, unit, None)?,
                    1 => u64::MAX,
                    _ => 0,
                };
            }
            self.touch(field, u * unit, unit, Some(value))?;
        }
        Ok(())
    }

    // region แบบ PCI เป็นของอุปกรณ์ PCI ตัวไหน: _ADR ของแม่ที่ใกล้ที่สุด, bus ไล่จากสะพานตัวบนสุดลงมา
    fn pci_place(&mut self, region: usize) -> R<Space> {
        let mut chain = Vec::new();
        let mut bus = 0;
        let mut at = self.nodes[region].parent;
        while at != ROOT {
            if matches!(self.nodes[at].kind, Kind::Device) {
                if let Some(bbn) = self.nodes[at].children.get(b"_BBN").copied() {
                    let v = self.value_of(bbn, Vec::new())?;
                    bus = self.int(&v)? as u8;
                    if chain.is_empty() {
                        chain.push(0);
                    }
                    break;
                }
                if self.nodes[at].children.contains_key(b"_HID") && !chain.is_empty() {
                    break; // host bridge ที่ไม่มี _BBN = bus 0
                }
                if let Some(adr) = self.nodes[at].children.get(b"_ADR").copied() {
                    let v = self.value_of(adr, Vec::new())?;
                    chain.push(self.int(&v)?);
                }
            }
            at = self.nodes[at].parent;
        }
        if chain.is_empty() {
            return fail("a PCI region without a device");
        }
        for (i, adr) in chain.iter().rev().enumerate() {
            let place = Space::Pci { bus, slot: (adr >> 16) as u8 & 31, function: *adr as u8 & 7 };
            if i + 1 == chain.len() {
                return Ok(place);
            }
            bus = self.host.read(place, 0x19, 1).ok_or(Error("the hardware can't be reached"))? as u8;
        }
        fail("a PCI region without a device")
    }

    // ---------- รันโค้ด ----------

    fn step(&mut self) -> R<()> {
        if self.steps == 0 {
            return fail("it runs too long");
        }
        self.steps -= 1;
        Ok(())
    }

    // เนื้อของ Scope/Device ฯลฯ
    fn body(&mut self, f: &mut Frame, end: usize, scope: usize) -> R<Flow> {
        let before = core::mem::replace(&mut f.scope, scope);
        let result = self.run(f, end);
        f.scope = before;
        f.at = end;
        self.forgive(f, result)
    }

    fn forgive(&mut self, f: &Frame, result: R<Flow>) -> R<Flow> {
        match result {
            Err(e) if f.loading => {
                self.skipped += 1;
                if self.trouble.is_empty() {
                    self.trouble = alloc::format!("loading {}: {}", self.path_of(f.scope), e.0);
                }
                Ok(Flow::Next)
            }
            r => r,
        }
    }

    fn run(&mut self, f: &mut Frame, end: usize) -> R<Flow> {
        self.depth += 1;
        let before = core::mem::replace(&mut f.end, end);
        let result = if self.depth > MOST_DEPTH { fail("calls inside calls are too deep") } else { self.statements(f) };
        f.end = before;
        self.depth -= 1;
        result
    }

    fn statements(&mut self, f: &mut Frame) -> R<Flow> {
        while f.at < f.end {
            self.step()?;
            let start = f.at;
            let op = f.byte()?;
            match op {
                0xA0 => {
                    // If ... Else ...
                    let end = f.package()?;
                    let yes = self.term_int(f)? != 0;
                    let mut flow = Flow::Next;
                    if yes {
                        let r = self.run(f, end);
                        flow = self.forgive(f, r)?;
                    }
                    f.at = end;
                    if f.at < f.end && f.code[f.at] == 0xA1 {
                        f.at += 1;
                        let end = f.package()?;
                        if !yes {
                            let r = self.run(f, end);
                            flow = self.forgive(f, r)?;
                        }
                        f.at = end;
                    }
                    if !matches!(flow, Flow::Next) {
                        return Ok(flow);
                    }
                }
                0xA1 => f.at = f.package()?,
                0xA2 => {
                    let end = f.package()?;
                    let start = f.at;
                    loop {
                        f.at = start;
                        self.step()?;
                        if self.term_int(f)? == 0 {
                            break;
                        }
                        match self.run(f, end)? {
                            Flow::Break => break,
                            Flow::Return(v) => return Ok(Flow::Return(v)),
                            _ => {}
                        }
                    }
                    f.at = end;
                }
                0xA3 | 0xCC => {}
                0xA4 => return Ok(Flow::Return(self.term(f)?)),
                0xA5 => return Ok(Flow::Break),
                0x9F => return Ok(Flow::Continue),
                0x06 => {
                    let from = f.path()?;
                    let to = f.path()?;
                    let Some(node) = self.lookup(f.scope, &from) else { return fail("unknown name") };
                    let Some((&name, _)) = to.parts.split_last() else { return fail("nothing to name") };
                    let Some(parent) = self.walk(f.scope, &to, to.parts.len() - 1) else { return fail("no such parent") };
                    self.nodes[parent].children.entry(name).or_insert(node);
                }
                0x08 => {
                    let path = f.path()?;
                    let v = self.term(f)?;
                    let v = self.copy(&v, 0)?;
                    self.create(f, &path, Kind::Data(v))?;
                }
                0x10 => {
                    let end = f.package()?;
                    let path = f.path()?;
                    match self.lookup(f.scope, &path) {
                        Some(scope) => {
                            let flow = self.body(f, end, scope)?;
                            if !matches!(flow, Flow::Next) {
                                return Ok(flow);
                            }
                        }
                        None => {
                            self.skipped += 1;
                            f.at = end;
                        }
                    }
                }
                0x14 => {
                    let end = f.package()?;
                    let path = f.path()?;
                    let flags = f.byte()?;
                    let kind = Kind::Method { code: f.code.clone(), from: f.at, to: end, args: (flags & 7) as usize };
                    self.create(f, &path, kind)?;
                    f.at = end;
                }
                0x15 => {
                    f.path()?;
                    f.number(2)?;
                }
                0x8A..=0x8D | 0x8F => {
                    let source = self.term(f)?;
                    let at = self.term_int(f)? as usize;
                    let path = f.path()?;
                    let width = match op {
                        0x8A => 32,
                        0x8B => 16,
                        0x8C => 8,
                        0x8D => 1,
                        _ => 64,
                    };
                    let bit = if width == 1 { at } else { at.checked_mul(8).ok_or(Error("field outside its buffer"))? };
                    self.create_bits(f, &path, &source, bit, width)?;
                }
                0x5B => {
                    let op = f.byte()?;
                    match op {
                        0x01 => {
                            let path = f.path()?;
                            f.byte()?;
                            self.create(f, &path, Kind::Mutex)?;
                        }
                        0x02 => {
                            let path = f.path()?;
                            self.create(f, &path, Kind::Event)?;
                        }
                        0x13 => {
                            let source = self.term(f)?;
                            let bit = self.term_int(f)? as usize;
                            let width = self.term_int(f)? as usize;
                            let path = f.path()?;
                            self.create_bits(f, &path, &source, bit, width)?;
                        }
                        0x80 => {
                            let path = f.path()?;
                            let space = f.byte()?;
                            let base = self.term_int(f)?;
                            let length = self.term_int(f)?;
                            self.create(f, &path, Kind::Region { space, base, length: length.min(1 << 32) })?;
                        }
                        0x88 => {
                            let path = f.path()?;
                            for _ in 0..3 {
                                self.term(f)?;
                            }
                            self.create(f, &path, Kind::Region { space: 0xFF, base: 0, length: 0 })?;
                        }
                        0x81 | 0x86 | 0x87 => {
                            let end = f.package()?;
                            let first = f.path()?;
                            let first = self.lookup(f.scope, &first).ok_or(Error("unknown region"))?;
                            let place = if op == 0x81 {
                                Place::Region(first)
                            } else {
                                let second = f.path()?;
                                let second = self.lookup(f.scope, &second).ok_or(Error("unknown field"))?;
                                if op == 0x86 { Place::Index { index: first, data: second } } else { Place::Bank { region: first, bank: second, value: self.term_int(f)? } }
                            };
                            self.fields(f, end, place)?;
                            f.at = end;
                        }
                        0x82..=0x85 => {
                            let end = f.package()?;
                            let path = f.path()?;
                            f.number(match op {
                                0x83 => 6,
                                0x84 => 3,
                                _ => 0,
                            })?;
                            let node = self.create(f, &path, if op == 0x82 { Kind::Device } else { Kind::Other })?;
                            let flow = self.body(f, end, node)?;
                            if !matches!(flow, Flow::Next) {
                                return Ok(flow);
                            }
                        }
                        _ => {
                            f.at = start;
                            self.term(f)?;
                        }
                    }
                }
                _ => {
                    f.at = start;
                    self.term(f)?;
                }
            }
        }
        Ok(Flow::Next)
    }

    fn create_bits(&mut self, f: &mut Frame, path: &Path, source: &Value, bit: usize, width: usize) -> R<()> {
        let Value::Buffer(bytes) = self.deref(source)? else { return fail("not a buffer") };
        let inside = bit.checked_add(width).is_some_and(|end| end <= bytes.borrow().len() * 8);
        if width == 0 || !inside {
            return fail("field outside its buffer");
        }
        self.create(f, path, Kind::Bits { bytes, bit, width }).map(|_| ())
    }

    fn fields(&mut self, f: &mut Frame, end: usize, place: Place) -> R<()> {
        let flags = f.byte()?;
        let (mut access, update) = (flags & 0xF, flags >> 5 & 3);
        let mut bit = 0u64;
        while f.at < end {
            match f.peek()? {
                0 => {
                    f.at += 1;
                    bit += f.length()? as u64;
                }
                1 => {
                    f.at += 1;
                    access = f.byte()? & 0xF;
                    f.byte()?;
                }
                2 => {
                    f.at += 1;
                    if f.peek()? == 0x11 {
                        self.term(f)?;
                    } else {
                        f.path()?;
                    }
                }
                3 => {
                    f.at += 1;
                    access = f.byte()? & 0xF;
                    f.number(2)?;
                }
                _ => {
                    let name = f.seg()?;
                    let width = f.length()? as u64;
                    if width > MOST_BYTES as u64 * 8 {
                        return fail("a field is too big");
                    }
                    let path = Path { root: false, up: 0, parts: alloc::vec![name] };
                    self.create(f, &path, Kind::Field(Rc::new(Field { place: place.clone(), bit, width, access, update })))?;
                    bit += width;
                }
            }
        }
        Ok(())
    }

    fn term_int(&mut self, f: &mut Frame) -> R<u64> {
        let v = self.term(f)?;
        self.int(&v)
    }

    // ที่เก็บผล / ของที่ถูกอ้างถึง
    fn target(&mut self, f: &mut Frame) -> R<Target> {
        Ok(match f.peek()? {
            0 => {
                f.at += 1;
                Target::Nowhere
            }
            op @ 0x60..=0x67 => {
                f.at += 1;
                Target::Local(f.locals[(op - 0x60) as usize].clone())
            }
            op @ 0x68..=0x6E => {
                f.at += 1;
                Target::Arg(f.args[(op - 0x68) as usize].clone())
            }
            0x5B if f.code.get(f.at + 1) == Some(&0x31) => {
                f.at += 2;
                Target::Nowhere // Debug
            }
            b if is_name_start(b) => {
                let start = f.at;
                let path = f.path()?;
                let node = self.lookup(f.scope, &path).ok_or(Error("unknown name"))?;
                if matches!(self.nodes[node].kind, Kind::Method { .. }) {
                    f.at = start;
                    Target::Ref(self.term(f)?) // เมธอดที่คืนการอ้างถึง
                } else {
                    Target::Ref(Value::Node(node))
                }
            }
            _ => Target::Ref(self.term(f)?),
        })
    }

    fn reference(&mut self, f: &mut Frame) -> R<Value> {
        Ok(match self.target(f)? {
            Target::Nowhere => Value::Nothing,
            Target::Local(s) | Target::Arg(s) => Value::Slot(s),
            Target::Ref(v) => v,
        })
    }

    fn put(&mut self, f: &mut Frame, v: Value) -> R<Value> {
        let target = self.target(f)?;
        self.store(&target, &v)?;
        Ok(v)
    }

    fn put_int(&mut self, f: &mut Frame, n: u64) -> R<Value> {
        let n = n & self.mask();
        self.put(f, Value::Int(n))
    }

    fn truth(&self, yes: bool) -> Value {
        Value::Int(if yes { self.mask() } else { 0 })
    }

    fn term(&mut self, f: &mut Frame) -> R<Value> {
        self.step()?;
        self.depth += 1;
        let result = if self.depth > MOST_DEPTH { fail("calls inside calls are too deep") } else { self.expression(f) };
        self.depth -= 1;
        result
    }

    fn expression(&mut self, f: &mut Frame) -> R<Value> {
        let op = f.byte()?;
        Ok(match op {
            0x00 => Value::Int(0),
            0x01 => Value::Int(1),
            0xFF => Value::Int(self.mask()),
            0x0A => Value::Int(f.number(1)?),
            0x0B => Value::Int(f.number(2)?),
            0x0C => Value::Int(f.number(4)?),
            0x0E => Value::Int(f.number(8)?),
            0x0D => {
                let mut s = Vec::new();
                loop {
                    match f.byte()? {
                        0 => break,
                        b => s.push(b),
                    }
                }
                Value::Text(bytes(s))
            }
            0x11 => {
                let end = f.package()?;
                let size = self.term_int(f)? as usize;
                if f.at > end || size > MOST_BYTES {
                    return fail("bad buffer");
                }
                let mut b = f.code[f.at..end].to_vec();
                b.resize(size.max(b.len()), 0);
                f.at = end;
                Value::Buffer(bytes(b))
            }
            0x12 | 0x13 => {
                let end = f.package()?;
                let count = if op == 0x12 { f.byte()? as usize } else { self.term_int(f)? as usize };
                if count > 65536 {
                    return fail("a package is too big");
                }
                let mut items = Vec::new();
                while f.at < end && items.len() < count {
                    items.push(if is_name_start(f.peek()?) {
                        let path = f.path()?;
                        match self.lookup(f.scope, &path) {
                            Some(n) => match &self.nodes[n].kind {
                                Kind::Data(v) => v.clone(),
                                _ => Value::Node(n),
                            },
                            None => Value::Path(f.scope, path),
                        }
                    } else {
                        self.term(f)?
                    });
                }
                items.resize_with(count, || Value::Nothing);
                f.at = end;
                Value::Package(Rc::new(RefCell::new(items)))
            }
            0x60..=0x67 => f.locals[(op - 0x60) as usize].borrow().clone(),
            0x68..=0x6E => f.args[(op - 0x68) as usize].borrow().clone(),
            b if is_name_start(b) => {
                f.at -= 1;
                let path = f.path()?;
                let node = self.lookup(f.scope, &path).ok_or(Error("unknown name"))?;
                let count = match self.nodes[node].kind {
                    Kind::Method { args, .. } => args,
                    Kind::Osi => 1,
                    _ => 0,
                };
                let mut args = Vec::with_capacity(count);
                for _ in 0..count {
                    args.push(self.term(f)?);
                }
                self.value_of(node, args)?
            }
            0x70 => {
                let v = self.term(f)?;
                self.put(f, v)?
            }
            0x9D => {
                // CopyObject: เปลี่ยนชนิดของปลายทางได้
                let v = self.term(f)?;
                let target = self.target(f)?;
                if let Target::Ref(Value::Node(n)) = target {
                    if matches!(self.nodes[n].kind, Kind::Data(_)) {
                        self.nodes[n].kind = Kind::Data(self.copy(&v, 0)?);
                        return Ok(v);
                    }
                }
                self.store(&target, &v)?;
                v
            }
            0x71 => self.reference(f)?,
            0x72 | 0x74 | 0x77 | 0x79..=0x7F | 0x85 => {
                let a = self.term_int(f)?;
                let b = self.term_int(f)?;
                let n = match op {
                    0x72 => a.wrapping_add(b),
                    0x74 => a.wrapping_sub(b),
                    0x77 => a.wrapping_mul(b),
                    0x79 => a.checked_shl(b.min(64) as u32).unwrap_or(0),
                    0x7A => a.checked_shr(b.min(64) as u32).unwrap_or(0),
                    0x7B => a & b,
                    0x7C => !(a & b),
                    0x7D => a | b,
                    0x7E => !(a | b),
                    0x7F => a ^ b,
                    _ => a.checked_rem(b).ok_or(Error("divided by zero"))?,
                };
                self.put_int(f, n)?
            }
            0x78 => {
                let a = self.term_int(f)?;
                let b = self.term_int(f)?;
                if b == 0 {
                    return fail("divided by zero");
                }
                self.put_int(f, a % b)?;
                self.put_int(f, a / b)?
            }
            0x75 | 0x76 => {
                let what = self.reference(f)?;
                let n = self.int(&what)?;
                let n = (if op == 0x75 { n.wrapping_add(1) } else { n.wrapping_sub(1) }) & self.mask();
                self.store_ref(&what, Value::Int(n))?;
                Value::Int(n)
            }
            0x80 => {
                let n = self.term_int(f)?;
                self.put_int(f, !n)?
            }
            0x81 => {
                let n = self.term_int(f)?;
                self.put_int(f, 64 - n.leading_zeros() as u64)?
            }
            0x82 => {
                let n = self.term_int(f)?;
                self.put_int(f, if n == 0 { 0 } else { n.trailing_zeros() as u64 + 1 })?
            }
            0x73 => {
                let a = self.term(f)?;
                let b = self.term(f)?;
                let joined = match self.deref(&a)? {
                    Value::Text(_) => {
                        let mut s = self.as_text(&a)?;
                        s.extend(self.as_text(&b)?);
                        Value::Text(bytes(s))
                    }
                    Value::Int(_) => {
                        let n = self.int(&b)?;
                        let mut s = self.as_bytes(&a)?;
                        s.extend(self.as_bytes(&Value::Int(n))?);
                        Value::Buffer(bytes(s))
                    }
                    _ => {
                        let mut s = self.as_bytes(&a)?;
                        s.extend(self.as_bytes(&b)?);
                        Value::Buffer(bytes(s))
                    }
                };
                if let Value::Text(b) | Value::Buffer(b) = &joined {
                    if b.borrow().len() > MOST_BYTES {
                        return fail("bad buffer");
                    }
                }
                self.put(f, joined)?
            }
            0x84 => {
                // ต่อสองรายการทรัพยากร: ตัดป้ายท้าย (2 ไบต์) ของอันแรก
                let a = self.term(f)?;
                let b = self.term(f)?;
                let mut a = self.as_bytes(&a)?;
                let b = self.as_bytes(&b)?;
                a.truncate(a.len().saturating_sub(2));
                a.extend(b);
                self.put(f, Value::Buffer(bytes(a)))?
            }
            0x83 => {
                let v = self.term(f)?;
                match self.deref_once(&v, f.scope)? {
                    Value::Path(scope, path) => {
                        let n = self.lookup(scope, &path).ok_or(Error("unknown name"))?;
                        self.value_of(n, Vec::new())?
                    }
                    v => v,
                }
            }
            0x86 => {
                self.reference(f)?;
                self.term(f)?;
                Value::Nothing // Notify: ไม่มีใครรอฟัง (งาน battery ถามเองเป็นระยะ)
            }
            0x87 => {
                let v = self.reference(f)?;
                let n = match self.deref(&v)? {
                    Value::Text(b) | Value::Buffer(b) => b.borrow().len(),
                    Value::Package(p) => p.borrow().len(),
                    _ => return fail("it has no size"),
                };
                Value::Int(n as u64)
            }
            0x88 => {
                let v = self.term(f)?;
                let i = self.term_int(f)? as usize;
                let v = match self.deref(&v)? {
                    Value::Text(b) | Value::Buffer(b) if i < b.borrow().len() => Value::ByteOf(b, i),
                    Value::Package(p) if i < p.borrow().len() => Value::ItemOf(p, i),
                    Value::Text(_) | Value::Buffer(_) | Value::Package(_) => return fail("index out of range"),
                    _ => return fail("it can't be indexed"),
                };
                self.put(f, v)?
            }
            0x89 => {
                // Match: ช่องแรกที่เข้าทั้งสองเงื่อนไข
                let p = self.term(f)?;
                let op1 = f.byte()?;
                let v1 = self.term_int(f)?;
                let op2 = f.byte()?;
                let v2 = self.term_int(f)?;
                let start = self.term_int(f)? as usize;
                let items = self.items(&p).ok_or(Error("not a package"))?;
                let fits = |op: u8, x: u64, v: u64| match op {
                    0 => true,
                    1 => x == v,
                    2 => x <= v,
                    3 => x < v,
                    4 => x >= v,
                    _ => x > v,
                };
                let mut found = self.mask();
                for (i, item) in items.iter().enumerate().skip(start) {
                    if let Ok(x) = self.int(item) {
                        if fits(op1, x, v1) && fits(op2, x, v2) {
                            found = i as u64;
                            break;
                        }
                    }
                }
                Value::Int(found)
            }
            0x8E => {
                let v = self.reference(f)?;
                let v = match v {
                    Value::Node(n) => match &self.nodes[n].kind {
                        Kind::Data(v) => v.clone(),
                        kind => {
                            return Ok(Value::Int(match kind {
                                Kind::Field(_) => 5,
                                Kind::Device => 6,
                                Kind::Event => 7,
                                Kind::Method { .. } | Kind::Osi => 8,
                                Kind::Mutex => 9,
                                Kind::Region { .. } => 10,
                                Kind::Bits { .. } => 14,
                                _ => 0,
                            }));
                        }
                    },
                    v => self.deref(&v)?,
                };
                Value::Int(match v {
                    Value::Int(_) => 1,
                    Value::Text(_) => 2,
                    Value::Buffer(_) => 3,
                    Value::Package(_) => 4,
                    Value::Node(_) => 6,
                    _ => 0,
                })
            }
            0x90 | 0x91 => {
                let a = self.term_int(f)? != 0;
                let b = self.term_int(f)? != 0;
                self.truth(if op == 0x90 { a && b } else { a || b })
            }
            0x92 => {
                let a = self.term_int(f)?;
                self.truth(a == 0)
            }
            0x93..=0x95 => {
                let a = self.term(f)?;
                let b = self.term(f)?;
                let order = match self.deref(&a)? {
                    Value::Text(_) => {
                        let (a, b) = (self.as_text(&a)?, self.as_text(&b)?);
                        a.cmp(&b)
                    }
                    Value::Buffer(_) => {
                        let (a, b) = (self.as_bytes(&a)?, self.as_bytes(&b)?);
                        a.cmp(&b)
                    }
                    _ => {
                        let (a, b) = (self.int(&a)?, self.int(&b)?);
                        a.cmp(&b)
                    }
                };
                self.truth(match op {
                    0x93 => order.is_eq(),
                    0x94 => order.is_gt(),
                    _ => order.is_lt(),
                })
            }
            0x96 => {
                let v = self.term(f)?;
                let b = self.as_bytes(&v)?;
                self.put(f, Value::Buffer(bytes(b)))?
            }
            0x97 | 0x98 => {
                let v = self.term(f)?;
                let show = |n: u64| if op == 0x97 { alloc::format!("{}", n) } else { alloc::format!("0x{:X}", n) };
                let s = match self.deref(&v)? {
                    Value::Text(b) => b.borrow().clone(),
                    Value::Buffer(b) => b.borrow().iter().map(|&b| show(b as u64)).collect::<Vec<_>>().join(",").into_bytes(),
                    v => show(self.int(&v)?).into_bytes(),
                };
                self.put(f, Value::Text(bytes(s)))?
            }
            0x99 => {
                let v = self.term(f)?;
                let n = match self.deref(&v)? {
                    // ToInteger อ่านข้อความเป็นฐานสิบ เว้นแต่ขึ้นต้นด้วย 0x
                    Value::Text(b) if !b.borrow().starts_with(b"0x") => b.borrow().iter().map_while(|&c| (c as char).to_digit(10)).fold(0u64, |n, d| n.wrapping_mul(10).wrapping_add(d as u64)),
                    v => self.int(&v)?,
                };
                self.put_int(f, n)?
            }
            0x9C => {
                let v = self.term(f)?;
                let most = self.term_int(f)? as usize;
                let b = self.as_bytes(&v)?;
                let s: Vec<u8> = b.into_iter().take(most).take_while(|&b| b != 0).collect();
                self.put(f, Value::Text(bytes(s)))?
            }
            0x9E => {
                let v = self.term(f)?;
                let from = self.term_int(f)? as usize;
                let count = self.term_int(f)? as usize;
                let v = self.deref(&v)?;
                let is_text = matches!(v, Value::Text(_));
                let b = if is_text { self.as_text(&v)? } else { self.as_bytes(&v)? };
                let part: Vec<u8> = b.into_iter().skip(from).take(count).collect();
                self.put(f, if is_text { Value::Text(bytes(part)) } else { Value::Buffer(bytes(part)) })?
            }
            0x5B => self.extended(f)?,
            _ => return fail("unknown instruction"),
        })
    }

    // DerefOf: ถอดการอ้างถึงชั้นเดียว (ข้อความ = ชื่อของสิ่งที่อ้างถึง)
    fn deref_once(&mut self, v: &Value, scope: usize) -> R<Value> {
        Ok(match v {
            Value::Node(n) => self.value_of(*n, Vec::new())?,
            Value::Slot(s) => {
                let inner = s.borrow().clone();
                match inner {
                    Value::Node(_) | Value::ItemOf(..) | Value::ByteOf(..) => return self.deref(&inner),
                    v => v,
                }
            }
            Value::ItemOf(p, i) => p.borrow().get(*i).cloned().ok_or(Error("index out of range"))?,
            Value::Text(b) => {
                let mut path = Path { root: false, up: 0, parts: Vec::new() };
                let b = b.borrow();
                let mut rest = &b[..];
                while let Some((&c, after)) = rest.split_first() {
                    match c {
                        b'\\' => path.root = true,
                        b'^' => path.up += 1,
                        _ => break,
                    }
                    rest = after;
                }
                for part in rest.split(|&c| c == b'.').filter(|p| !p.is_empty()) {
                    let mut seg = *b"____";
                    seg.iter_mut().zip(part).for_each(|(s, &b)| *s = b);
                    path.parts.push(seg);
                }
                Value::Path(scope, path)
            }
            v => self.deref(v)?,
        })
    }

    fn extended(&mut self, f: &mut Frame) -> R<Value> {
        Ok(match f.byte()? {
            0x12 => {
                // CondRefOf: มีชื่อนี้ไหม
                let found = if is_name_start(f.peek()?) {
                    let path = f.path()?;
                    self.lookup(f.scope, &path).map(Value::Node)
                } else {
                    Some(self.reference(f)?)
                };
                let target = self.target(f)?;
                if let Some(v) = &found {
                    self.store(&target, v)?;
                }
                self.truth(found.is_some())
            }
            0x21 => {
                let us = self.term_int(f)?;
                self.host.wait(us.min(1000));
                Value::Nothing
            }
            0x22 => {
                let ms = self.term_int(f)?;
                self.host.wait(ms.min(2000) * 1000);
                Value::Nothing
            }
            0x23 => {
                // มีงานเดียวที่รัน AML: กุญแจว่างเสมอ
                self.reference(f)?;
                f.number(2)?;
                Value::Int(0)
            }
            0x24 | 0x26 | 0x27 => {
                self.reference(f)?;
                Value::Nothing
            }
            0x25 => {
                self.reference(f)?;
                self.term(f)?;
                Value::Int(0)
            }
            0x28 => {
                let n = self.term_int(f)?;
                let v = (0..16).rev().fold(0u64, |v, i| v.wrapping_mul(10).wrapping_add(n >> (4 * i) & 0xF));
                self.put_int(f, v)?
            }
            0x29 => {
                let mut n = self.term_int(f)?;
                let mut v = 0;
                for i in 0..16 {
                    v |= n % 10 << (4 * i);
                    n /= 10;
                }
                self.put_int(f, v)?
            }
            0x30 => Value::Int(2),
            0x31 => Value::Nothing,
            0x32 => {
                f.number(5)?;
                self.term(f)?;
                return fail("the firmware reports a fatal error");
            }
            0x33 => Value::Int(self.host.time()),
            _ => return fail("this instruction is not supported"),
        })
    }
}

// _HID เป็นข้อความ หรือเลข 32 บิตที่อัดตัวอักษร 3 ตัว (ตัวละ 5 บิต) กับเลขฐานสิบหก 4 ตัว
fn same_id(v: &Value, id: &str) -> bool {
    match v {
        Value::Text(b) => b.borrow().eq_ignore_ascii_case(id.as_bytes()),
        Value::Int(n) => {
            let n = (*n as u32).swap_bytes();
            let letter = |at: u32| (0x40 + (n >> at & 0x1F)) as u8 as char;
            id.len() == 7 && alloc::format!("{}{}{}{:04X}", letter(26), letter(21), letter(16), n & 0xFFFF).eq_ignore_ascii_case(id)
        }
        _ => false,
    }
}
