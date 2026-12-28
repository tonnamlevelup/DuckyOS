// notify.rs — แจ้งเตือนจากโปรแกรม (Discord, Brave, notify-send): กล่องกลางระหว่างคนส่ง (linux_dbus.rs) กับ desktop
//
// - คนส่งวาง `Note` ไว้ที่นี่ desktop หยิบไปแสดงเป็นการ์ดมุมขวาบน ครั้งละไม่เกิน 3 ใบ ที่เหลือรอคิว
// - ผู้ใช้กดหรือปิด = `answer` ส่งกลับไปบอกโปรแกรม
// - ล็อกหน้าจออยู่: ไม่แสดง (คนเดินผ่านต้องไม่เห็นข้อความ) ปลดล็อกแล้วค่อยขึ้น
// - Settings > Personalization > Notifications = Quiet: ไม่ขึ้นเลย แต่ยังลงประวัติ
// - ประวัติ (กระดิ่งบนแถบบน): อยู่ใน RAM เท่านั้น ออกจากระบบ = หาย ไม่เคยเขียนลงดิสก์ (ข้อความส่วนตัวของผู้ใช้)

use crate::gfx::Rgb;
use crate::spin::SpinLock;
use crate::tasks;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

pub const PICTURE: usize = 48; // ภาพในการ์ด (จุดต่อด้าน)
const MOST: usize = 30; // ค้างได้กี่ใบ โปรแกรมเกเรส่งรัว = ใบเก่าสุดหาย
const FILE: &str = "notify.cfg";

pub struct Note {
    pub id: u32,
    pub from: u32, // สายไหนใน linux_dbus.rs
    pub uid: u32,
    pub pid: u32,
    pub app: String,
    pub title: String,
    pub body: String,
    pub program: Option<u16>, // ลำดับใน art::program
    pub picture: Option<Vec<u8>>, // PICTURE x PICTURE แบบที่ draw_rgba ต้องการ
    pub actions: Vec<(String, String)>, // (ชื่อที่ส่งกลับ, ป้าย) "default" = คลิกที่การ์ด
    pub stay: u64, // แสดงกี่ tick (0 = จนกว่าจะปิดเอง)
}

impl Note {
    pub fn icon(&self) -> (Rgb, char) {
        self.program.map_or(crate::art::Icon::Program.look(), crate::art::program_look)
    }
}

pub const REMEMBER: usize = 50;

// ใบเก่าในประวัติ
pub struct Old {
    pub note: Arc<Note>,
    pub time: String, // "14:05"
}

static HISTORY: SpinLock<Vec<Arc<Old>>> = SpinLock::new(Vec::new()); // ใหม่สุดอยู่หน้า
static UNSEEN: AtomicU32 = AtomicU32::new(0);

pub fn history() -> Vec<Arc<Old>> {
    HISTORY.lock().clone()
}

pub fn unseen() -> u32 {
    UNSEEN.load(Ordering::Relaxed)
}

pub fn mark_seen() {
    UNSEEN.store(0, Ordering::Relaxed);
}

// เอาออกจากประวัติ (None = ทั้งหมด)
pub fn erase(which: Option<&Arc<Old>>) {
    HISTORY.lock().retain(|o| which.is_some_and(|w| !Arc::ptr_eq(o, w)));
    VERSION.fetch_add(1, Ordering::AcqRel);
}

// ลงประวัติ: โปรแกรมแก้ใบเดิม (เลขเดิม จากสายเดิม) = แทนที่ ไม่ใช่เพิ่ม
pub fn record(note: Arc<Note>) {
    let t = crate::rtc::now();
    let old = Arc::new(Old { note, time: alloc::format!("{:02}:{:02}", t.hour, t.minute) });
    let mut h = HISTORY.lock();
    let same = h.iter().position(|o| o.note.id == old.note.id && o.note.from == old.note.from);
    if let Some(i) = same {
        h.remove(i);
    }
    h.insert(0, old);
    h.truncate(REMEMBER);
    drop(h);
    if same.is_none() {
        UNSEEN.fetch_add(1, Ordering::Relaxed);
    }
    VERSION.fetch_add(1, Ordering::AcqRel);
}

pub enum Outcome {
    Action(String),
    Closed(u32), // 1 = หมดเวลา, 2 = ผู้ใช้ปิด, 3 = โปรแกรมสั่งปิด
}

static NOTES: SpinLock<Vec<Arc<Note>>> = SpinLock::new(Vec::new());
static ANSWERS: SpinLock<Vec<(u32, u32, Outcome)>> = SpinLock::new(Vec::new()); // (สาย, เลขการ์ด, เกิดอะไร)
static VERSION: AtomicU32 = AtomicU32::new(0);
static QUIET: AtomicBool = AtomicBool::new(false);

pub fn quiet() -> bool {
    QUIET.load(Ordering::Relaxed)
}

pub fn load() {
    let path = crate::fs::join(&crate::users::home(), FILE);
    let text = crate::fs::FS.lock().read(&path).map(|d| d.to_vec()).unwrap_or_default();
    QUIET.store(text.starts_with(b"quiet"), Ordering::Relaxed);
}

pub fn set_quiet(on: bool) {
    QUIET.store(on, Ordering::Relaxed);
    let path = crate::fs::join(&crate::users::home(), FILE);
    let _ = crate::fs::FS.lock().write(&path, if on { b"quiet\n" } else { b"show\n" }, false);
    if on {
        for n in list() {
            answer(&n, Outcome::Closed(2));
        }
    }
}

pub fn version() -> u32 {
    VERSION.load(Ordering::Acquire)
}

pub fn list() -> Vec<Arc<Note>> {
    NOTES.lock().clone()
}

pub fn bell() -> tasks::Bells {
    tasks::bell(&ANSWERS, 0)
}

pub fn post(note: Note) {
    let note = Arc::new(note);
    record(note.clone());
    let mut lost = None;
    {
        let mut notes = NOTES.lock();
        match notes.iter_mut().find(|n| n.id == note.id) {
            Some(old) => *old = note, // แทนที่ใบเดิม
            None => {
                if notes.len() >= MOST {
                    lost = Some(notes.remove(0));
                }
                notes.push(note);
            }
        }
    }
    VERSION.fetch_add(1, Ordering::AcqRel);
    if let Some(n) = lost {
        ANSWERS.lock().push((n.from, n.id, Outcome::Closed(1)));
        tasks::ring(bell());
    }
}

// โปรแกรมสั่งปิดใบของตัวเอง
pub fn withdraw(from: u32, id: u32) -> bool {
    let mut notes = NOTES.lock();
    let before = notes.len();
    notes.retain(|n| n.id != id || n.from != from);
    let gone = notes.len() != before;
    drop(notes);
    if gone {
        VERSION.fetch_add(1, Ordering::AcqRel);
    }
    gone
}

// การ์ดใบนี้จบแล้ว
pub fn answer(note: &Note, outcome: Outcome) {
    NOTES.lock().retain(|n| n.id != note.id);
    VERSION.fetch_add(1, Ordering::AcqRel);
    ANSWERS.lock().push((note.from, note.id, outcome));
    tasks::ring(bell());
}

pub fn answers() -> Vec<(u32, u32, Outcome)> {
    core::mem::take(&mut *ANSWERS.lock())
}

// ออกจากระบบ: ข้อความของคนก่อนต้องไม่เหลือ
pub fn forget() {
    NOTES.lock().clear();
    HISTORY.lock().clear();
    mark_seen();
    VERSION.fetch_add(1, Ordering::AcqRel);
}
