// wifi.rs — ผู้จัดการ Wi-Fi: ค้นหา เข้าร่วม จำรหัส ต่อกลับเอง และเป็น "การ์ดแลน" ให้ชั้นเน็ต (nic.rs)
//
// แนวคิด:
// - เราเตอร์ทุกตัวประกาศตัวเอง (beacon) ราว 10 ครั้งต่อวินาทีในช่องของมัน "ค้นหา Wi-Fi" คือไล่ฟังทีละช่อง ไม่ต้องส่งอะไรออกไปเลย
// - งาน "wifi" เป็นคนเดียวที่สั่งการ์ด: desktop และ Terminal แค่ฝากคำขอ (REQUESTS) แล้วอ่านผลจาก INFO จอจึงไม่ต้องรอการ์ด
// - เข้าร่วมแล้ว สายที่ต่ออยู่ (Link) วางไว้ใน LINK ให้งาน "net" หยิบเฟรมเข้า/ส่งเฟรมออกได้เอง
//   ตอนงาน wifi ยืมไปสั่งการ์ด เฟรมขาออกพักใน OUTBOX
// - ที่จำไว้คือกุญแจหลักที่คำนวณแล้ว ไม่ใช่ตัวรหัสผ่าน: /etc/wifi.cfg อ่านได้เฉพาะ root
//
// ห้ามผ่อน: รหัสผ่านและกุญแจห้ามออกทาง log, serial หรือข้อความบนจอ

use crate::iwl::{Card, Firmware};
use crate::spin::SpinLock;
use crate::wifi_fake::Router;
use crate::wlan::{self, Batch, Mac, Network, News, Output, Security, Station};
use crate::{fs, tasks};
use sha2::{Digest, Sha256};
use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

// build ทดสอบ: ไม่มีการ์ดจริง ใช้เราเตอร์จำลองที่ต่อออกเน็ตผ่านการ์ดแลนของ QEMU
pub const FAKE: bool = option_env!("MYOS_FAKE_WIFI").is_some();
const FILE: &str = "etc/wifi.cfg";
const FAR: u32 = 40; // ไม่ได้ยิน beacon ติดกันกี่ครั้งถือว่าหลุด (~4 วินาที)

type Res<T> = Result<T, String>;

pub fn address(mac: &Mac) -> String {
    mac.map(|b| format!("{:02x}", b)).join(":")
}

fn now() -> u64 {
    crate::pic::ticks()
}

// ---------- บันทึกการทำงาน (คำสั่ง wifi log) ----------

static LOG: SpinLock<Vec<String>> = SpinLock::new(Vec::new());

pub fn log(line: String) {
    serial_println!("wifi: {}", line);
    let mut log = LOG.lock();
    if log.len() >= 200 {
        log.remove(0);
    }
    log.push(line);
}

pub fn log_text() -> String {
    let log = LOG.lock();
    if log.is_empty() { String::from("nothing yet, try: wifi scan") } else { log.join("\n") }
}

// ---------- firmware ----------

static FIRMWARE: SpinLock<Option<&'static [u8]>> = SpinLock::new(None);

// ตัวบูต UEFI อ่านไฟล์จากแผ่นบูตมาวางไว้ใน RAM
pub fn init(info: usize) {
    crate::multiboot::modules(info, |start, end| {
        if end > start {
            let data = unsafe { core::slice::from_raw_parts(start as *const u8, end - start) };
            if Firmware::is_one(data) {
                serial_println!("wifi: firmware from the boot disk, {} KB", data.len() >> 10);
                *FIRMWARE.lock() = Some(data);
            }
        }
    });
}

// ตัวบูตไม่ได้ส่งไฟล์ของการ์ดมาให้: เกิดเมื่อรุ่นเก่า (0.2.0) ส่งเครื่องต่อให้รุ่นที่อัปเดต มันส่งมาแค่ชุดโปรแกรม
// ไฟล์ยังอยู่ในพาร์ทิชันบูตของเรา จึงไปหยิบเอง รับเฉพาะไฟล์ที่ตรงกับตัวที่ไดรเวอร์รู้จัก (ใครก็เสียบแฟลชไดรฟ์ที่มีชื่อไฟล์นี้ได้)
const KNOWN: &str = "1336afcd028ed094d1fe33893c84c273bb5711be52970040344a75a12f276d56";

pub fn look_on_disks() {
    if FIRMWARE.lock().is_some() {
        return;
    }
    let _root = tasks::AsUser::root();
    let boot = crate::fat::names().into_iter().map(|n| (format!("mnt/{}/EFI/DuckyOS/WIFI.BIN", n), true));
    for (path, check) in [(String::from("lib/firmware/iwlwifi-8265-36.ucode"), false)].into_iter().chain(boot) {
        let Ok(file) = fs::read_any(&path) else { continue };
        if check && Sha256::digest(&file[..]).iter().map(|b| format!("{:02x}", b)).collect::<String>() != KNOWN {
            log(format!("{} is not the file this driver knows", path));
            continue;
        }
        log(format!("firmware file taken from /{}", path));
        *FIRMWARE.lock() = Some(Vec::leak(file.to_vec()));
        return;
    }
}

fn firmware() -> Res<Firmware> {
    look_on_disks();
    let data = *FIRMWARE.lock();
    let data = data.ok_or("the firmware file iwlwifi-8265-36.ucode is not on the boot disk (EFI/DuckyOS) or in /lib/firmware")?;
    let f = Firmware::parse(data).ok_or("the firmware file is damaged")?;
    log(f.about());
    Ok(f)
}

// เครื่องนี้มีการ์ดที่เรารู้จักไหม
pub fn available() -> bool {
    FAKE || crate::pci::find_any(0x8086, &crate::iwl::DEVICES).is_some()
}

// ---------- ให้คนอื่นดูและสั่ง ----------

#[derive(Clone, PartialEq)]
pub enum State {
    Off,
    Connecting(String),
    On(String),
}

#[derive(Clone, PartialEq)]
pub struct Row {
    pub ssid: Vec<u8>, // ว่าง = ซ่อนชื่อ
    pub name: String,
    pub bssid: Mac,
    pub channel: u8,
    pub dbm: i32,
    pub security: Security,
    pub saved: bool,
    pub here: bool, // ต่ออยู่กับตัวนี้
}

#[derive(Clone, PartialEq)]
pub struct Info {
    pub state: State,
    pub searching: bool,
    pub rows: Vec<Row>,
    pub message: Option<(bool, String)>, // (สำเร็จไหม, ข้อความ)
    pub wrong: Option<Vec<u8>>,          // รหัสของเครือข่ายนี้ผิด: ให้หน้าจอถามใหม่
    pub searches: u32,                   // ค้นหาจบไปกี่ครั้ง / ลองต่อจบไปกี่ครั้ง (คนที่รอผลดูจากเลขที่เปลี่ยน)
    pub tries: u32,
    pub mbps: u32,
}

static INFO: SpinLock<Info> =
    SpinLock::new(Info { state: State::Off, searching: false, rows: Vec::new(), message: None, wrong: None, searches: 0, tries: 0, mbps: 0 });

pub fn info() -> Info {
    INFO.lock().clone()
}

// 802.11n/ac: ปิดได้ด้วย `wifi fast off` (จำใน wifi.cfg)
static FAST: AtomicBool = AtomicBool::new(true);

enum Request {
    Fast(bool),
    Rest(bool),
    Search,
    Connect { ssid: Vec<u8>, bssid: Option<Mac>, password: Option<String> },
    Disconnect,
    Forget(Vec<u8>),
}

static REQUESTS: SpinLock<VecDeque<Request>> = SpinLock::new(VecDeque::new());

fn ask(r: Request) {
    let mut all = REQUESTS.lock();
    if all.len() < 16 {
        all.push_back(r);
    }
}

pub fn search() {
    ask(Request::Search);
}

// password: None = ใช้ที่จำไว้ (หรือเครือข่ายเปิด) | bssid: ตัวที่ซ่อนชื่อ ผู้ใช้พิมพ์ชื่อเอง
pub fn connect(ssid: &[u8], bssid: Option<Mac>, password: Option<String>) {
    ask(Request::Connect { ssid: ssid.to_vec(), bssid, password });
}

pub fn set_fast(on: bool) {
    ask(Request::Fast(on));
}

// พักเครื่อง: ปิดวิทยุ ตื่นแล้วต่อกลับเอง
pub fn rest(on: bool) {
    if available() {
        ask(Request::Rest(on));
    }
}

pub fn disconnect() {
    ask(Request::Disconnect);
}

pub fn forget(ssid: &[u8]) {
    ask(Request::Forget(ssid.to_vec()));
}

// รหัสแบบนี้ใช้ได้ไหม (ตรวจก่อนส่ง จะได้บอกผู้ใช้ทันที)
pub fn check_password(password: &str) -> Result<(), &'static str> {
    let b = password.as_bytes();
    if b.iter().any(|b| !(32..127).contains(b)) {
        Err("A Wi-Fi password has only English letters, digits and signs")
    } else if b.len() < 8 {
        Err("A Wi-Fi password has at least 8 characters")
    } else if b.len() > 64 || b.len() == 64 && !b.iter().all(|b| b.is_ascii_hexdigit()) {
        Err("That password is too long")
    } else {
        Ok(())
    }
}

// ---------- คำสั่งใน Terminal (เรียกจากงานเบื้องหลัง) ----------

fn wait_until(seconds: u64, done: impl Fn(&Info) -> bool) -> bool {
    let end = now() + seconds * 100;
    while !done(&INFO.lock()) {
        if now() > end || tasks::should_stop() {
            return false;
        }
        tasks::sleep(5);
    }
    true
}

pub fn scan() -> String {
    if !available() {
        return String::from("no Wi-Fi card that DuckyOS knows (Intel 8265) in this computer");
    }
    let before = INFO.lock().searches;
    search();
    if !wait_until(60, |i| i.searches != before) {
        return String::from("the search takes too long (more: wifi log)");
    }
    let i = info();
    match i.message {
        Some((false, why)) if i.rows.is_empty() => format!("{}\n(more: wifi log)", why),
        _ => table(&i.rows),
    }
}

pub fn join(name: String, password: Option<String>) -> String {
    let (ssid, before) = {
        let i = INFO.lock();
        (i.rows.iter().find(|r| r.name == name).map_or(name.as_bytes().to_vec(), |r| r.ssid.clone()), i.tries)
    };
    connect(&ssid, None, password);
    if !wait_until(90, |i| i.tries != before) {
        return String::from("no answer from the Wi-Fi card (more: wifi log)");
    }
    match INFO.lock().message.clone() {
        Some((_, text)) => text,
        None => String::from("done"),
    }
}

// ต้องถามรหัสก่อนต่อไหม
pub fn needs_password(name: &str) -> bool {
    !INFO.lock().rows.iter().any(|r| r.name == name && (r.saved || r.security == Security::Open))
}

pub fn security_name(s: Security) -> &'static str {
    match s {
        Security::Open => "open",
        Security::Old => "old",
        Security::Wpa2 => "WPA2",
        Security::Wpa3 => "WPA3",
        Security::Company => "company",
    }
}

fn table(rows: &[Row]) -> String {
    if rows.is_empty() {
        return String::from("no Wi-Fi network heard");
    }
    let mut out = String::from("signal   channel  security  name");
    for r in rows {
        let name = if r.ssid.is_empty() { "(hidden)" } else { &r.name };
        let note = if r.here { "  (connected)" } else if r.saved { "  (saved)" } else { "" };
        let _ = write!(out, "\n{:4} dBm {:7}  {:8}  {}{}", r.dbm, r.channel, security_name(r.security), name, note);
    }
    out
}

// ---------- วิทยุ: การ์ดจริงหรือตัวจำลอง ----------

enum Radio {
    Intel(Box<Card>),
    Pretend(Box<Router>),
}

macro_rules! radio {
    ($self:expr, $r:ident => $do:expr) => {
        match $self {
            Radio::Intel($r) => $do,
            Radio::Pretend($r) => $do,
        }
    };
}

struct Link {
    radio: Radio,
    station: Option<Station>,
    lost: Option<String>,    // หลุดจากเราเตอร์
    trouble: Option<String>, // การ์ดเองมีปัญหา
    batches: Vec<Batch>,     // เราเตอร์ขอส่งเป็นชุด: งาน wifi ต้องไปบอกการ์ด
}

static LINK: SpinLock<Option<Link>> = SpinLock::new(None);
static ONLINE: AtomicBool = AtomicBool::new(false);
static INBOX: SpinLock<VecDeque<Vec<u8>>> = SpinLock::new(VecDeque::new());
static OUTBOX: SpinLock<VecDeque<Vec<u8>>> = SpinLock::new(VecDeque::new());
static MAC: SpinLock<Mac> = SpinLock::new([0; 6]);
static SIGNAL: AtomicU32 = AtomicU32::new(0); // -dBm

impl Link {
    // หยิบทุกอย่างที่มาถึง ตอบที่ต้องตอบ ส่งต่อข้อมูลให้ชั้นเน็ต
    fn turn(&mut self) -> Vec<News> {
        if let Err(why) = radio!(&mut self.radio, r => r.pump()) {
            self.trouble = Some(why);
        }
        let frames = radio!(&mut self.radio, r => core::mem::take(&mut r.frames));
        let Some(station) = &mut self.station else { return Vec::new() };
        let mut out = Output::default();
        station.clock(now(), &mut out);
        frames.iter().for_each(|f| station.input(f, &mut out));
        self.batches.append(&mut out.batches);
        for f in &out.send {
            radio!(&mut self.radio, r => r.transmit(f, true));
        }
        if !out.deliver.is_empty() {
            let mut inbox = INBOX.lock();
            let room = 2048usize.saturating_sub(inbox.len());
            inbox.extend(out.deliver.into_iter().take(room));
        }
        for n in &out.news {
            match n {
                News::Left(why) => self.lost = Some(format!("the router ended the connection ({})", reason(*why))),
                News::Tampered => self.lost = Some(String::from("the network announces other security than it uses: someone may be pretending to be this router")),
                _ => {}
            }
        }
        out.news
    }

    fn send(&mut self, frame: &[u8]) -> bool {
        match self.station.as_mut().and_then(|s| s.wrap(frame)) {
            Some(f) => radio!(&mut self.radio, r => r.transmit(&f, false)),
            None => false,
        }
    }

    // รอข่าวที่ต้องการ (งาน wifi เท่านั้น)
    fn wait(&mut self, ms: u64, mut wanted: impl FnMut(&News) -> bool) -> Option<News> {
        let end = now() + ms.div_ceil(10);
        loop {
            if let Some(n) = self.turn().into_iter().find(|n| wanted(n)) {
                return Some(n);
            }
            if now() > end || self.trouble.is_some() || self.lost.is_some() {
                return None;
            }
            tasks::sleep(1);
        }
    }
}

// ---------- หน้าตาแบบการ์ดแลน (nic.rs) ----------

pub fn online() -> bool {
    ONLINE.load(Ordering::Acquire)
}

pub fn mac() -> Mac {
    *MAC.lock()
}

// แท่งสัญญาณ 1-4 (0 = ไม่ได้ต่อ)
pub fn bars() -> i32 {
    if online() { bars_of(-(SIGNAL.load(Ordering::Relaxed) as i32)) } else { 0 }
}

pub fn bars_of(dbm: i32) -> i32 {
    match dbm {
        -55..=0 => 4,
        -67..=-56 => 3,
        -78..=-68 => 2,
        _ => 1,
    }
}

pub fn receive(out: &mut [u8; 1518]) -> Option<usize> {
    let mut frame = INBOX.lock().pop_front();
    if frame.is_none() && online() {
        if let Some(link) = LINK.lock().as_mut() {
            link.turn();
        }
        frame = INBOX.lock().pop_front();
    }
    let frame = frame?;
    let Some(room) = out.get_mut(..frame.len()) else { return Some(0) };
    room.copy_from_slice(&frame);
    Some(frame.len())
}

pub fn send(frame: &[u8]) -> bool {
    if !online() {
        return false;
    }
    if let Some(link) = LINK.lock().as_mut() {
        return link.send(frame);
    }
    let mut out = OUTBOX.lock(); // งาน wifi ยืมสายไปสั่งการ์ดอยู่
    if out.len() >= 128 {
        return false;
    }
    out.push_back(frame.to_vec());
    true
}

fn put_back(mut link: Link) {
    let mut waiting = core::mem::take(&mut *OUTBOX.lock());
    if online() {
        waiting.drain(..).for_each(|f| {
            link.send(&f);
        });
    }
    *LINK.lock() = Some(link);
}

// ---------- งาน "wifi" ----------

struct Saved {
    ssid: Vec<u8>,
    master: Option<[u8; 32]>, // None = เครือข่ายเปิด
    place: Option<Mac>,       // เครือข่ายที่ซ่อนชื่อ: จำว่าเป็นเราเตอร์ตัวไหน
}

enum Fail {
    Password,
    Other(String),
}

struct Keeper {
    saved: Vec<Saved>,
    loaded: bool,
    list: Vec<Network>,
    listed: u64,
    here: Option<Vec<u8>>, // ชื่อที่ต่ออยู่
    resting: bool,
    slow: Vec<Mac>,        // เราเตอร์ที่คุยแบบ n/ac แล้วมีปัญหา: ใช้แบบเดิม
    since: u64,            // ต่อติดเมื่อไร
    bad: Vec<Vec<u8>>,     // รหัสที่จำไว้ใช้ไม่ได้แล้ว: อย่าลองเองซ้ำ ๆ
    auto: bool,            // ผู้ใช้กด Disconnect = ไม่ต่อเองจนกว่าจะสั่ง
    next_try: u64,
    pause: u64,
    checked: u64,
}

pub fn run() -> String {
    if !wlan::self_test() {
        log(String::from("the encryption does not give the known answers, Wi-Fi stays off"));
        INFO.lock().message = Some((false, String::from("The Wi-Fi encryption failed its self-test")));
        return String::from("self-test failed");
    }
    let mut k = Keeper { saved: Vec::new(), loaded: false, list: Vec::new(), listed: 0, here: None, resting: false, slow: Vec::new(), since: 0, bad: Vec::new(), auto: true, next_try: 0, pause: 500, checked: 0 };
    loop {
        k.load();
        let request = REQUESTS.lock().pop_front();
        if let Some(r) = request {
            k.serve(r);
        }
        k.watch();
        tasks::sleep(5);
    }
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{:02x}", b)).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    let b = s.as_bytes();
    if b.len() % 2 != 0 {
        return None;
    }
    b.chunks(2).map(|p| u8::from_str_radix(core::str::from_utf8(p).ok()?, 16).ok()).collect()
}

impl Keeper {
    // ---------- ที่จำไว้ ----------

    // บรรทัดละเครือข่าย: ชื่อ (ฐานสิบหก) กุญแจ (ฐานสิบหก หรือ open) [เราเตอร์ที่ซ่อนชื่อ]
    fn load(&mut self) {
        if self.loaded || crate::storage::is_locked() {
            return;
        }
        self.loaded = true;
        let _root = tasks::AsUser::root();
        let Ok(data) = fs::read_any(FILE) else { return };
        for line in String::from_utf8_lossy(&data).lines().take(64) {
            if line == "fast off" {
                FAST.store(false, Ordering::Relaxed);
            }
            let mut words = line.split(' ');
            let (Some(name), Some(key)) = (words.next(), words.next()) else { continue };
            let place = words.next().and_then(unhex).and_then(|p| Mac::try_from(p).ok());
            let Some(ssid) = unhex(name).filter(|s| (1..=32).contains(&s.len())) else { continue };
            let master = unhex(key).and_then(|k| <[u8; 32]>::try_from(k).ok());
            if master.is_some() || key == "open" {
                self.saved.push(Saved { ssid, master, place });
            }
        }
    }

    fn save(&self) {
        let _root = tasks::AsUser::root();
        let mut out = String::from(if FAST.load(Ordering::Relaxed) { "" } else { "fast off\n" });
        for s in &self.saved {
            let place = s.place.map_or(String::new(), |p| format!(" {}", hex(&p)));
            let _ = writeln!(out, "{} {}{}", hex(&s.ssid), s.master.map_or(String::from("open"), |m| hex(&m)), place);
        }
        // ปิดสิทธิ์ก่อนใส่กุญแจลงไป
        let ok = fs::write_any(FILE, &[]).and_then(|_| fs::FS.lock().chmod(FILE, 0o600)).and_then(|_| fs::write_any(FILE, out.as_bytes()));
        if let Err(e) = ok {
            log(format!("cannot remember the network: {}", e));
        }
    }

    fn remember(&mut self, ssid: &[u8], master: Option<[u8; 32]>, place: Option<Mac>) {
        self.bad.retain(|b| b != ssid);
        if let Some(i) = self.saved.iter().position(|s| s.ssid == ssid) {
            if self.saved[i].master == master && self.saved[i].place == place {
                return;
            }
            self.saved.remove(i);
        }
        self.saved.insert(0, Saved { ssid: ssid.to_vec(), master, place });
        self.saved.truncate(64);
        self.save();
    }

    // ---------- บอกหน้าจอ ----------

    fn publish(&self) {
        let mut rows: Vec<Row> = Vec::new();
        let mut all: Vec<&Network> = self.list.iter().collect();
        all.sort_by_key(|n| -n.dbm);
        for n in all {
            // ชื่อเดียวกันหลายตัว (หลายย่าน หลายจุด) = แถวเดียว ใช้ตัวที่ชัดสุด
            if !n.ssid.is_empty() && rows.iter().any(|r| r.ssid == n.ssid) {
                continue;
            }
            rows.push(Row {
                name: n.name(),
                bssid: n.bssid,
                channel: n.channel,
                dbm: n.dbm,
                security: n.security,
                saved: self.saved.iter().any(|s| s.ssid == n.ssid),
                here: !n.ssid.is_empty() && self.here.as_ref() == Some(&n.ssid),
                ssid: n.ssid.clone(),
            });
        }
        rows.sort_by_key(|r| (!r.here, r.ssid.is_empty(), -r.dbm));
        rows.truncate(64);
        INFO.lock().rows = rows;
    }

    fn tell(&self, good: bool, text: String) {
        log(text.clone());
        INFO.lock().message = Some((good, text));
    }

    // ---------- คำขอ ----------

    fn serve(&mut self, r: Request) {
        match r {
            Request::Search => {
                if let Err(why) = self.search() {
                    self.tell(false, why);
                }
                INFO.lock().searches += 1;
            }
            Request::Connect { ssid, bssid, password } => {
                self.auto = true;
                INFO.lock().wrong = None;
                self.wanted(&ssid, bssid, password);
                INFO.lock().tries += 1;
                self.pause = 500;
                self.next_try = now() + self.pause;
            }
            Request::Rest(true) => {
                self.resting = true;
                self.part();
                if let Some(link) = LINK.lock().as_mut() {
                    radio!(&mut link.radio, r => if r.ready { r.stop() });
                }
                log(String::from("the radio is off while the computer sleeps"));
            }
            Request::Rest(false) => {
                self.resting = false;
                self.next_try = now();
                self.pause = 500;
            }
            Request::Fast(on) => {
                FAST.store(on, Ordering::Relaxed);
                self.slow.clear();
                self.save();
                // ต่ออยู่: ต่อใหม่ด้วยแบบที่เลือก
                if let Some(ssid) = self.here.clone() {
                    self.wanted(&ssid, None, None);
                }
            }
            Request::Disconnect => {
                self.auto = false;
                self.part();
                self.tell(true, String::from("Disconnected"));
                self.publish();
            }
            Request::Forget(ssid) => {
                self.saved.retain(|s| s.ssid != ssid);
                self.save();
                if self.here.as_ref() == Some(&ssid) {
                    self.part();
                }
                self.tell(true, format!("{} is forgotten", wlan::show(&ssid)));
                self.publish();
            }
        }
    }

    fn wanted(&mut self, ssid: &[u8], bssid: Option<Mac>, password: Option<String>) {
        let name = wlan::show(ssid);
        if ssid.is_empty() || ssid.len() > 32 {
            return self.tell(false, String::from("A network name has 1 to 32 letters"));
        }
        INFO.lock().state = State::Connecting(name.clone());
        if now() - self.listed > 3000 || self.pick(ssid, bssid).is_none() {
            if let Err(why) = self.search() {
                INFO.lock().state = self.state();
                return self.tell(false, why);
            }
        }
        INFO.lock().state = State::Connecting(name.clone());
        let Some(n) = self.pick(ssid, bssid) else {
            INFO.lock().state = self.state();
            return self.tell(false, format!("{} is not heard here", name));
        };
        let master = match (n.security, password) {
            (Security::Open, _) => Ok(None),
            (Security::Wpa2, Some(p)) => wlan::master_key(&p, ssid).map(Some).ok_or("That password cannot be right (8 to 63 English letters, digits or signs)"),
            (Security::Wpa2, None) => self.saved.iter().find(|s| s.ssid == ssid).and_then(|s| s.master).map(Some).ok_or("This network needs a password"),
            (Security::Old, _) => Err("This network uses old encryption that is no longer safe. Set the router to WPA2 (AES)"),
            (Security::Wpa3, _) => Err("This network accepts only WPA3, which DuckyOS does not have yet. Set the router to WPA2/WPA3"),
            (Security::Company, _) => Err("This network needs a user name (802.1X), which DuckyOS does not have yet"),
        };
        match master {
            Ok(master) => {
                self.attempt(n, ssid, master, true);
            }
            Err(why) => self.tell(false, String::from(why)),
        }
        INFO.lock().state = self.state();
        self.publish();
    }

    fn state(&self) -> State {
        match &self.here {
            Some(s) if online() => State::On(wlan::show(s)),
            _ => State::Off,
        }
    }

    // ตัวที่ดีที่สุดของชื่อนี้ (5 GHz ได้เปรียบเล็กน้อยเพราะเร็วกว่า) ไม่มีชื่อนี้ = ลองตัวที่ซ่อนชื่อ
    fn pick(&self, ssid: &[u8], bssid: Option<Mac>) -> Option<Network> {
        let score = |n: &&Network| n.dbm + if n.channel > 14 { 8 } else { 0 };
        if let Some(b) = bssid {
            return self.list.iter().find(|n| n.bssid == b).cloned();
        }
        let named = self.list.iter().filter(|n| n.ssid == ssid).max_by_key(score);
        named.or_else(|| self.list.iter().filter(|n| n.ssid.is_empty() && n.security == Security::Wpa2).max_by_key(score)).cloned()
    }

    // ---------- การ์ด ----------

    // ยืมสายมาใช้คนเดียว (เปิดการ์ดให้ถ้ายังไม่เปิด)
    fn take(&mut self) -> Res<Link> {
        let link = LINK.lock().take();
        let mut link = match link {
            Some(l) => l,
            None => {
                let radio = if FAKE { Radio::Pretend(Box::new(Router::new()?)) } else { Radio::Intel(Box::new(Card::find(firmware()?)?)) };
                Link { radio, station: None, lost: None, trouble: None, batches: Vec::new() }
            }
        };
        if !radio!(&link.radio, r => r.ready) {
            link.station = None;
            link.trouble = None;
            if let Err(why) = radio!(&mut link.radio, r => r.open()) {
                *LINK.lock() = Some(link);
                return Err(why);
            }
            *MAC.lock() = radio!(&link.radio, r => r.mac);
        }
        Ok(link)
    }

    fn stop(&mut self, link: &mut Link, why: &str) {
        log(format!("restarting the card: {}", why));
        radio!(&mut link.radio, r => r.stop());
        link.trouble = None;
    }

    // ค้นหา: เน็ตที่ต่ออยู่ยังใช้ได้ระหว่างนี้
    fn search(&mut self) -> Res<()> {
        INFO.lock().searching = true;
        let result = self.search_steps();
        INFO.lock().searching = false;
        self.publish();
        result
    }

    fn search_steps(&mut self) -> Res<()> {
        let mut link = self.take()?;
        let started = radio!(&mut link.radio, r => r.start_scan());
        if let Err(why) = &started {
            link.trouble = Some(why.clone());
        }
        put_back(link);
        started?;
        let end = now() + 2500;
        loop {
            tasks::sleep(5);
            let mut guard = LINK.lock();
            let Some(link) = guard.as_mut() else { return Err(String::from("the card is gone")) };
            link.turn();
            if let Some(why) = &link.trouble {
                return Err(why.clone()); // watch() เปิดการ์ดใหม่ให้
            }
            let done = radio!(&link.radio, r => r.scan_done);
            if done || now() > end {
                if !done {
                    log(String::from("the search did not say it is done"));
                    radio!(&mut link.radio, r => r.scan_done = true);
                }
                self.list = radio!(&mut link.radio, r => core::mem::take(&mut r.heard));
                break;
            }
        }
        self.name_hidden();
        self.listed = now();
        log(format!("{} networks heard", self.list.len()));
        Ok(())
    }

    // เครือข่ายที่ซ่อนชื่อแต่เราเคยเข้า: ใส่ชื่อให้
    fn name_hidden(&mut self) {
        for n in self.list.iter_mut().filter(|n| n.ssid.is_empty()) {
            if let Some(s) = self.saved.iter().find(|s| s.place == Some(n.bssid)) {
                n.ssid = s.ssid.clone();
            }
        }
    }

    // ---------- เข้าร่วม ----------

    fn attempt(&mut self, n: Network, ssid: &[u8], master: Option<[u8; 32]>, asked: bool) -> bool {
        let name = wlan::show(ssid);
        let known = self.saved.iter().find(|s| s.ssid == ssid).and_then(|s| s.place);
        let place = if n.ssid.is_empty() { Some(n.bssid) } else { known.filter(|p| *p == n.bssid) };
        self.part();
        INFO.lock().state = State::Connecting(name.clone());
        let mut link = match self.take() {
            Ok(l) => l,
            Err(why) => {
                self.tell(false, why);
                return false;
            }
        };
        log(format!("joining {} on channel {} ({}, {} dBm)", name, n.channel, address(&n.bssid), n.dbm));
        let (again, allow) = (n.clone(), FAST.load(Ordering::Relaxed) && !self.slow.contains(&n.bssid));
        let result = introduce(&mut link, n, ssid, master, allow);
        let was_fast = link.station.as_ref().is_some_and(|s| s.network.fast.is_some());
        if let Err(fail) = &result {
            say_goodbye(&mut link);
            if let Some(why) = link.trouble.take() {
                self.stop(&mut link, &why);
            }
            match fail {
                Fail::Password => {
                    self.bad.push(ssid.to_vec());
                    INFO.lock().wrong = Some(ssid.to_vec());
                    self.tell(false, format!("The password for {} is not right", name));
                }
                Fail::Other(why) => self.tell(false, format!("Could not connect to {}: {}", name, why)),
            }
        } else {
            self.here = Some(ssid.to_vec());
            SIGNAL.store(-radio!(&link.radio, r => r.signal) as u32, Ordering::Relaxed);
            INBOX.lock().clear();
            OUTBOX.lock().clear();
            ONLINE.store(true, Ordering::Release);
        }
        put_back(link);
        if matches!(result, Err(Fail::Other(_))) && was_fast {
            log(String::from("trying again without the fast mode"));
            self.slow.push(again.bssid);
            return self.attempt(again, ssid, master, asked);
        }
        if result.is_err() {
            return false;
        }
        self.since = now();
        if asked {
            self.remember(ssid, master, place);
            self.name_hidden();
        }
        self.checked = now();
        self.tell(true, format!("Connected to {}", name));
        INFO.lock().state = self.state();
        self.publish();
        true
    }

    fn part(&mut self) {
        ONLINE.store(false, Ordering::Release);
        self.here = None;
        INBOX.lock().clear();
        OUTBOX.lock().clear();
        let link = LINK.lock().take();
        if let Some(mut link) = link {
            if link.station.is_some() {
                say_goodbye(&mut link);
            }
            if let Some(why) = link.trouble.take() {
                self.stop(&mut link, &why);
            }
            link.lost = None;
            *LINK.lock() = Some(link);
        }
        INFO.lock().state = State::Off;
    }

    // ---------- ดูแลระหว่างต่ออยู่ และต่อกลับเอง ----------

    fn watch(&mut self) {
        if self.resting {
            return;
        }
        let mut gone = None;
        let mut speed = None;
        let mut batches = Vec::new();
        let mut fast_one = None;
        if let Some(link) = LINK.lock().as_mut() {
            link.turn();
            if online() {
                while let Some(f) = OUTBOX.lock().pop_front() {
                    link.send(&f);
                }
                let (missed, signal) = radio!(&link.radio, r => (r.missed, r.signal));
                SIGNAL.store(-signal as u32, Ordering::Relaxed);
                if missed > FAR {
                    link.lost = Some(String::from("the router is out of reach"));
                }
                if now() - self.checked > 100 {
                    self.checked = now();
                    speed = radio!(&link.radio, r => r.better_speed());
                    INFO.lock().mbps = radio!(&link.radio, r => r.mbps());
                }
            }
            batches = core::mem::take(&mut link.batches);
            fast_one = link.station.as_ref().filter(|s| s.network.fast.is_some()).map(|s| s.network.bssid);
            gone = link.trouble.clone().or(link.lost.take());
        }
        // เข้าร่วมได้แต่ขอที่อยู่เน็ตไม่ได้เลย: ข้อมูลอาจไม่ผ่านในโหมดเร็ว ลองแบบเดิมก่อนโทษเราเตอร์
        if let Some(b) = fast_one.filter(|b| gone.is_none() && online() && now() > self.since + 1500 && now() < self.since + 6000 && !self.slow.contains(b)) {
            if crate::net::status() == crate::net::Status::NoAddress {
                log(String::from("no address after 15 s in the fast mode"));
                self.slow.push(b);
                gone = Some(String::from("no data came through, trying the slower mode"));
            }
        }
        if let Some(why) = gone {
            let was = self.here.clone();
            // เพิ่งต่อแบบ n/ac ได้ไม่ถึงนาทีก็หลุด: รอบหน้าใช้แบบเดิมกับเราเตอร์ตัวนี้
            if let Some(b) = fast_one.filter(|b| was.is_some() && now() < self.since + 6000 && !self.slow.contains(b)) {
                log(String::from("lost it soon after joining: next time without the fast mode"));
                self.slow.push(b);
            }
            self.part();
            if let Some(ssid) = was {
                self.tell(false, format!("{} was disconnected: {}", wlan::show(&ssid), why));
                self.next_try = now() + 50;
                self.pause = 500;
            }
            self.publish();
            return;
        }
        if !batches.is_empty() {
            if let Ok(mut link) = self.take() {
                for b in batches {
                    let done = radio!(&mut link.radio, r => r.batch(b));
                    if let Err(why) = &done {
                        log(why.clone());
                    }
                    if let (Batch::Start { tid, window, .. }, Some(s)) = (b, &mut link.station) {
                        let answer = s.answer_batch(b, done.is_ok());
                        radio!(&mut link.radio, r => r.transmit(&answer, true));
                        log(format!("the router sends in batches of up to {} (priority {})", window, tid));
                    }
                }
                put_back(link);
            }
        }
        if let Some(speed) = speed {
            if let Ok(mut link) = self.take() {
                if let Err(why) = radio!(&mut link.radio, r => r.set_speed(speed)) {
                    link.trouble = Some(why);
                }
                put_back(link);
            }
        }
        let known = |k: &Keeper| k.saved.iter().any(|s| !k.bad.contains(&s.ssid));
        if !online() && self.auto && known(self) && now() >= self.next_try && REQUESTS.lock().is_empty() {
            self.come_back();
            self.next_try = now() + self.pause;
            self.pause = (self.pause * 2).min(6000);
        }
    }

    fn come_back(&mut self) {
        if let Err(why) = self.search() {
            return self.tell(false, why);
        }
        let mut found: Vec<Network> = self.list.iter().filter(|n| self.saved.iter().any(|s| s.ssid == n.ssid && s.master.is_some() == (n.security == Security::Wpa2)) && matches!(n.security, Security::Open | Security::Wpa2)).cloned().collect();
        found.retain(|n| !self.bad.contains(&n.ssid));
        found.sort_by_key(|n| -(n.dbm + if n.channel > 14 { 8 } else { 0 }));
        for n in found.into_iter().take(3) {
            if !REQUESTS.lock().is_empty() {
                return; // ผู้ใช้สั่งอย่างอื่นแล้ว
            }
            let ssid = n.ssid.clone();
            let master = self.saved.iter().find(|s| s.ssid == ssid).and_then(|s| s.master);
            if !self.bad.contains(&ssid) && self.attempt(n, &ssid, master, false) {
                return;
            }
        }
        INFO.lock().state = self.state();
        self.publish();
    }
}

fn say_goodbye(link: &mut Link) {
    if let Some(station) = link.station.take() {
        if link.trouble.is_none() {
            let f = station.goodbye();
            radio!(&mut link.radio, r => r.transmit(&f, true));
            tasks::sleep(2);
        }
    }
    link.lost = None;
    if let Err(why) = radio!(&mut link.radio, r => r.leave()) {
        link.trouble = Some(why);
    }
}

// สามขั้นของการเข้าร่วม
fn introduce(link: &mut Link, n: Network, ssid: &[u8], master: Option<[u8; 32]>, fast: bool) -> Result<(), Fail> {
    let tame = |radio: &Radio, n: &mut Network| {
        n.fast = n.fast.filter(|_| fast);
        radio!(radio, r => r.limit(n));
    };
    let mut n = n;
    tame(&link.radio, &mut n);
    let other = |t: &str| Fail::Other(String::from(t));
    link.lost = None;
    let mut nonce = [0u8; 32];
    crate::random::fill(&mut nonce);
    let own = radio!(&link.radio, r => r.mac);
    if let Err(why) = radio!(&mut link.radio, r => r.join(&n)) {
        link.trouble = Some(why.clone());
        return Err(Fail::Other(why));
    }
    link.station = Some(Station::new(own, n, ssid, master, nonce));
    // ให้คำที่ฝากไว้ไม่ค้างเป็นของรอบนี้
    let failed = |link: &Link| link.trouble.clone().or(link.lost.clone()).map(Fail::Other);

    let mut welcome = None;
    for _ in 0..4 {
        let Some(f) = link.station.as_ref().map(|s| s.ask_to_talk()) else { return Err(other("stopped")) };
        radio!(&mut link.radio, r => r.transmit(&f, true));
        welcome = link.wait(300, |n| matches!(n, News::Welcome | News::Refused(_)));
        if welcome.is_some() || link.trouble.is_some() {
            break;
        }
    }
    match welcome {
        Some(News::Refused(why)) => return Err(Fail::Other(format!("the router refused ({})", refusal(why)))),
        Some(_) => log(String::from("the router answers")),
        None => return Err(failed(link).unwrap_or(other("the router does not answer (too far away?)"))),
    }
    // beacon ใหม่ ๆ ของเราเตอร์ตัวนี้: การ์ดตั้งนาฬิกาตามมัน
    let end = now() + 40;
    while radio!(&link.radio, r => r.beacon.is_none()) && now() < end {
        link.wait(10, |_| false);
    }
    if let (Some(mut fresh), Some(s)) = (radio!(&mut link.radio, r => r.beacon.take()), &mut link.station) {
        tame(&link.radio, &mut fresh);
        s.network = fresh;
    } else {
        log(String::from("no fresh beacon, using the one from the search"));
    }

    let mut answer = None;
    for _ in 0..4 {
        let Some(f) = link.station.as_ref().map(|s| s.ask_to_join()) else { return Err(other("stopped")) };
        radio!(&mut link.radio, r => r.transmit(&f, true));
        answer = link.wait(400, |n| matches!(n, News::Joined(_) | News::Refused(_)));
        if answer.is_some() || link.trouble.is_some() || link.lost.is_some() {
            break;
        }
    }
    let id = match answer {
        Some(News::Joined(id)) => id,
        Some(News::Refused(why)) => return Err(Fail::Other(format!("the router refused ({})", refusal(why)))),
        _ => return Err(failed(link).unwrap_or(other("the router stopped answering"))),
    };
    let Some(network) = link.station.as_ref().map(|s| s.network.clone()) else { return Err(other("stopped")) };
    if let Err(why) = radio!(&mut link.radio, r => r.joined(&network, id)) {
        link.trouble = Some(why.clone());
        return Err(Fail::Other(why));
    }
    log(format!("the router let us in (number {})", id));
    if master.is_none() {
        return Ok(());
    }
    // พิสูจน์รหัสผ่าน: เราเตอร์ที่ไม่พอใจคำตอบจะถามซ้ำแล้วตัดสาย
    let end = now() + 800;
    loop {
        link.wait(20, |_| false);
        let Some(s) = &link.station else { return Err(other("stopped")) };
        if s.ready {
            log(String::from("password accepted, keys are set"));
            return Ok(());
        }
        let asked = s.asked;
        if let Some(why) = link.trouble.clone() {
            return Err(Fail::Other(why));
        }
        if asked >= 3 || asked > 0 && (link.lost.is_some() || now() > end) {
            return Err(Fail::Password);
        }
        if link.lost.is_some() || now() > end {
            return Err(failed(link).unwrap_or(other("the router does not begin to check the password")));
        }
    }
}

fn reason(code: u16) -> String {
    String::from(match code {
        2 | 6 | 7 | 9 => "it no longer knows this computer",
        3 | 8 => "it is shutting down or changing its settings",
        4 => "this computer was silent for too long",
        5 => "too many devices",
        14 | 15 | 16 | 23 => "the password check failed",
        _ => return format!("reason {}", code),
    })
}

fn refusal(code: u16) -> String {
    String::from(match code {
        17 => "too many devices",
        18 => "it wants speeds DuckyOS does not have yet",
        30 | 31 => "it wants protected management frames",
        40..=46 => "it wants other encryption",
        _ => return format!("code {}", code),
    })
}
