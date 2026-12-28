// mic.rs — ไมโครโฟน: งาน "mic" ดึงเสียงจากการ์ด (hda::Input) แจกให้ทุกโปรแกรมที่ขอฟัง
//
// แนวคิด OS:
// - ไมค์มีตัวเดียว หลายโปรแกรมฟังพร้อมกันได้: แต่ละคนมีคิวของตัวเอง ("ผู้ฟัง") งานนี้ก๊อปเฟรมเดียวกันใส่ทุกคิว
// - ไม่มีใครฟัง = หยุด DMA ทั้งสาย ไม่มีเสียงของผู้ใช้อยู่ใน RAM เลย
//
// ความเป็นส่วนตัว ห้ามผ่อน:
// - มีคนฟังอยู่ = ไอคอนไมค์สีส้มบนแถบบนเสมอ (desktop.rs) กดดูได้ว่าใคร และปิดไมค์ได้ในคลิกเดียว
// - ปิดไมค์ = DMA หยุดจริง โปรแกรมได้แต่ความเงียบ (ไม่ใช่ error: โปรแกรมคุยเสียงจะได้ไม่หลุดจากห้อง)
// - ฟังได้เฉพาะโปรแกรมของคนที่ล็อกอินอยู่ โปรแกรมที่คนอื่นเปิดค้างไว้ได้ความเงียบ

use crate::hda::{InKind, Input};
use crate::spin::SpinLock;
use crate::tasks;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU8, Ordering};

pub const RATE: usize = crate::audio::RATE as usize;
const KEEP: usize = RATE; // ผู้ฟังที่อ่านไม่ทัน: เก็บให้หนึ่งวินาที เกินนั้นทิ้งของเก่า
const NOBODY: u32 = u32::MAX;

struct Listener {
    id: u32,
    pid: u32, // 0 = เคอร์เนล (Settings, Sound Recorder)
    uid: u32,
    name: String,
    data: Vec<[i16; 2]>,
    start: usize,
}

struct State {
    listeners: Vec<Listener>,
    sources: Vec<(InKind, Option<bool>)>,
    using: usize,
    level: u8,
}

static STATE: SpinLock<State> = SpinLock::new(State { listeners: Vec::new(), sources: Vec::new(), using: 0, level: 0 });
static NEXT: AtomicU32 = AtomicU32::new(1);
static READY: AtomicBool = AtomicBool::new(false);
static ON: AtomicBool = AtomicBool::new(true);
static VOLUME: AtomicU8 = AtomicU8::new(60);
static CHOICE: AtomicU8 = AtomicU8::new(0); // 0 = เลือกเอง, n = ช่องที่ n-1
static OWNER: AtomicU32 = AtomicU32::new(NOBODY); // ใครนั่งอยู่หน้าเครื่อง

pub fn ready() -> bool {
    READY.load(Ordering::Relaxed)
}

pub fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

pub fn volume() -> u8 {
    VOLUME.load(Ordering::Relaxed)
}

// ---------- ฝั่งคนฟัง ----------

pub fn open(name: &str, pid: u32) -> Option<u32> {
    let uid = tasks::cred().uid;
    let mut s = STATE.lock();
    if !ready() || s.listeners.len() >= 16 || pid != 0 && s.listeners.iter().filter(|l| l.pid == pid).count() >= 4 {
        return None;
    }
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    s.listeners.push(Listener { id, pid, uid, name: String::from(name), data: Vec::new(), start: 0 });
    Some(id)
}

pub fn read(id: u32, out: &mut [[i16; 2]]) -> Option<usize> {
    let mut s = STATE.lock();
    let l = s.listeners.iter_mut().find(|l| l.id == id)?;
    let n = out.len().min(l.data.len() - l.start);
    out[..n].copy_from_slice(&l.data[l.start..l.start + n]);
    l.start += n;
    if l.start == l.data.len() {
        l.data.clear();
        l.start = 0;
    }
    Some(n)
}

// ทิ้งที่ค้างไว้ (เริ่มฟังใหม่ตั้งแต่ตอนนี้)
pub fn flush(id: u32) {
    if let Some(l) = STATE.lock().listeners.iter_mut().find(|l| l.id == id) {
        l.data.clear();
        l.start = 0;
    }
}

pub fn close(id: u32) {
    STATE.lock().listeners.retain(|l| l.id != id);
}

pub fn forget(pid: u32) {
    STATE.lock().listeners.retain(|l| l.pid != pid);
}

// ---------- ตั้งค่า (ของแต่ละคน) และข้อมูลสำหรับหน้าจอ ----------

const FILE: &str = "mic.cfg";

pub fn load_settings() {
    let path = crate::fs::join(&crate::users::home(), FILE);
    let text = crate::fs::FS.lock().read(&path).map(|d| String::from_utf8_lossy(&d).into_owned()).unwrap_or_default();
    let value = |name: &str| text.lines().filter_map(|l| l.split_once('=')).find(|(k, _)| *k == name).and_then(|(_, v)| v.trim().parse::<u8>().ok());
    VOLUME.store(value("volume").unwrap_or(60).min(100), Ordering::Relaxed);
    ON.store(value("on") != Some(0), Ordering::Relaxed);
    CHOICE.store(value("source").unwrap_or(0), Ordering::Relaxed);
    OWNER.store(tasks::cred().uid, Ordering::Relaxed);
}

pub fn nobody_here() {
    OWNER.store(NOBODY, Ordering::Relaxed);
}

fn save() {
    let text = alloc::format!("volume={}\non={}\nsource={}\n", volume(), on() as u8, CHOICE.load(Ordering::Relaxed));
    let path = crate::fs::join(&crate::users::home(), FILE);
    let _ = crate::fs::FS.lock().write(&path, text.as_bytes(), false);
}

pub fn set_on(on: bool) {
    ON.store(on, Ordering::Relaxed);
    save();
}

pub fn set_volume(volume: u8) {
    VOLUME.store(volume.min(100), Ordering::Relaxed);
    save();
}

pub fn set_source(choice: u8) {
    CHOICE.store(choice, Ordering::Relaxed);
    save();
}

#[derive(Clone, PartialEq, Default)]
pub struct Info {
    pub ready: bool,
    pub on: bool,
    pub volume: u8,
    pub level: u8, // ความแรงตอนนี้ 0-100
    pub choice: u8,
    pub sources: Vec<(&'static str, Option<bool>, bool)>, // (ชื่อ, เสียบอยู่ไหม, ใช้อยู่ไหม)
    pub programs: Vec<String>, // ใครกำลังฟัง
}

pub fn info() -> Info {
    let s = STATE.lock();
    let mut programs: Vec<String> = Vec::new();
    for l in s.listeners.iter() {
        if !programs.contains(&l.name) {
            programs.push(l.name.clone());
        }
    }
    Info {
        ready: ready(),
        on: on(),
        volume: volume(),
        level: s.level,
        choice: CHOICE.load(Ordering::Relaxed),
        sources: s.sources.iter().enumerate().map(|(i, (k, plugged))| (k.name(), *plugged, i == s.using)).collect(),
        programs,
    }
}

// ---------- งาน "mic" ----------

// ไมค์ที่เสียบอยู่มาก่อน แล้วไมค์ในเครื่อง แล้วรูที่บอกไม่ได้ว่ามีอะไรเสียบไหม
fn choose(sources: &[(InKind, Option<bool>)], choice: u8) -> usize {
    if choice > 0 && (choice as usize) <= sources.len() {
        return choice as usize - 1;
    }
    let find = |want: (InKind, Option<bool>)| sources.iter().position(|s| *s == want);
    find((InKind::Mic, Some(true)))
        .or_else(|| sources.iter().position(|s| s.0 == InKind::Internal))
        .or_else(|| find((InKind::Mic, None)))
        .or_else(|| find((InKind::Line, Some(true))))
        .unwrap_or(0)
}

// แถบ 60 = 2.9 เท่า, 100 = 8 เท่า (เสียงดิบจากไมค์เบากว่าเสียงเพลงมาก)
fn gain() -> f32 {
    let v = volume() as f32 / 100.0;
    v * v * 8.0
}

pub fn run(mut card: Input) -> String {
    tasks::set_realtime(true);
    STATE.lock().sources = card.sources();
    READY.store(true, Ordering::Relaxed);
    let mut raw: Vec<[i16; 2]> = Vec::new();
    let mut steady = [0f32; 2]; // ไฟตรงที่ปนมากับสัญญาณ (ไมค์ราคาถูกมีเสมอ) ลบออก ไม่งั้นแป๊กตอนเริ่ม
    let (mut running, mut checked) = (false, 0);
    let mut silence_from = 0;
    let (mut began, mut heard, mut slowest, mut woke) = (0u64, 0u64, 0u64, 0u64);
    loop {
        let now = crate::pic::ticks();
        if checked == 0 || now - checked >= 50 {
            checked = now.max(1);
            let sources = card.sources();
            let which = choose(&sources, CHOICE.load(Ordering::Relaxed));
            card.select(which);
            let mut s = STATE.lock();
            (s.sources, s.using) = (sources, which);
        }
        let wanted = !STATE.lock().listeners.is_empty();
        let hearing = wanted && on();
        if hearing != running {
            running = hearing;
            if running {
                card.start();
                (began, heard, slowest) = (crate::pic::nanoseconds(), 0, 0);
            } else {
                card.stop();
                // ได้เสียงมาเร็วเท่าเวลาจริงไหม (48,000 ต่อวินาที) และเราตื่นมาช้าสุดแค่ไหน
                serial_println!("mic: {} frames in {} ms, longest pause {} ms", heard, (crate::pic::nanoseconds() - began) / 1_000_000, slowest / 1_000_000);
            }
            silence_from = now;
        }
        if !wanted {
            STATE.lock().level = 0;
            tasks::sleep(3);
            continue;
        }
        if running {
            card.take(&mut raw);
            heard += raw.len() as u64;
            let t = crate::pic::nanoseconds();
            if heard > raw.len() as u64 {
                slowest = slowest.max(t - woke);
            }
            woke = t;
        } else {
            // ปิดไมค์: เวลายังเดิน แต่ได้แต่ความเงียบ
            raw.clear();
            raw.resize((now - silence_from) as usize * RATE / crate::pic::TIMER_HZ as usize, [0, 0]);
            silence_from = now;
        }
        let gain = gain();
        let mut peak = 0f32;
        for f in raw.iter_mut() {
            for (v, still) in f.iter_mut().zip(&mut steady) {
                *still += (*v as f32 - *still) * 0.0013; // ต่ำกว่า 10 Hz
                let x = if running { (*v as f32 - *still) * gain } else { 0.0 };
                peak = peak.max(x).max(-x);
                *v = x as i16; // เกินแล้วหยุดที่ค่าสุด ไม่วนกลับ
            }
        }
        let owner = OWNER.load(Ordering::Relaxed);
        {
            let mut s = STATE.lock();
            s.level = s.level.saturating_sub(4).max((peak * 100.0 / 32768.0).min(100.0) as u8);
            for l in s.listeners.iter_mut() {
                if l.start > 0 {
                    l.data.drain(..l.start);
                    l.start = 0;
                }
                if l.uid == owner {
                    l.data.extend_from_slice(&raw);
                } else {
                    l.data.resize(l.data.len() + raw.len(), [0, 0]);
                }
                if l.data.len() > KEEP {
                    l.start = l.data.len() - KEEP;
                }
            }
        }
        tasks::ring(tasks::SOUND);
        tasks::sleep(1);
    }
}
