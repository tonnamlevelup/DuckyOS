// wifi.rs — Wi-Fi ส่วนที่ไม่ขึ้นกับการ์ด: รายชื่อเครือข่ายที่ได้ยิน และคำสั่ง wifi
//
// แนวคิด:
// - เราเตอร์ทุกตัวประกาศตัวเอง (beacon) ราว 10 ครั้งต่อวินาทีในช่องของมัน: ชื่อ ช่อง ความเร็ว วิธีเข้ารหัส
//   "ค้นหา Wi-Fi" คือไล่ฟังทีละช่องแล้วจดสิ่งที่ได้ยิน ไม่ต้องส่งอะไรออกไปเลย
// - ใครก็ประกาศอะไรก็ได้: ทุกค่าที่อ่านจากอากาศต้องตรวจความยาวก่อนใช้ และชื่อต้องตัดตัวควบคุมทิ้งก่อนแสดง

use crate::iwl::{Card, Firmware};
use crate::spin::SpinLock;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt::Write;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Security {
    Open,
    Old, // WEP หรือ WPA รุ่นแรก: ไม่ปลอดภัยแล้ว
    Wpa2,
    Wpa3,
}

#[derive(Clone, Debug)]
pub struct Network {
    pub name: String, // ว่าง = ซ่อนชื่อ
    pub bssid: [u8; 6],
    pub channel: u8,
    pub dbm: i32,
    pub security: Security,
}

impl Network {
    // เฟรม beacon หรือคำตอบของการถาม: หัว 24 ไบต์ + เวลา 8 + ช่วงห่าง 2 + ความสามารถ 2 + รายการ (ชนิด, ยาว, เนื้อ)
    pub fn from_beacon(frame: &[u8], channel: u8, dbm: i32) -> Option<Network> {
        if !matches!(frame.first()?, 0x80 | 0x50) || frame.len() < 36 {
            return None;
        }
        let private = frame[34] & 0x10 != 0;
        let mut n = Network { name: String::new(), bssid: frame[16..22].try_into().ok()?, channel, dbm, security: if private { Security::Old } else { Security::Open } };
        let mut rest = &frame[36..];
        while let [kind, length, tail @ ..] = rest {
            let Some(body) = tail.get(..*length as usize) else { break };
            rest = &tail[*length as usize..];
            match kind {
                0 => n.name = String::from_utf8_lossy(&body[..body.len().min(32)]).chars().filter(|c| !c.is_control()).collect(),
                3 if body.len() == 1 => n.channel = body[0],
                61 if !body.is_empty() => n.channel = body[0],
                48 => n.security = rsn(body).unwrap_or(n.security),
                _ => {}
            }
        }
        Some(n)
    }
}

// วิธีพิสูจน์ตัวใน RSN: รุ่น 2 + รหัสกลุ่ม 4 + จำนวน + รหัสคู่ 4 x n + จำนวน + วิธี 4 x n
fn rsn(b: &[u8]) -> Option<Security> {
    let count = |at: usize| Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?) as usize);
    let at = 8 + 4 * count(6)?;
    let mut found = None;
    for i in 0..count(at)?.min(16) {
        let kind = b.get(at + 2 + i * 4..at + 6 + i * 4)?;
        match kind {
            [0x00, 0x0F, 0xAC, 2 | 6] => return Some(Security::Wpa2), // รหัสผ่านแบบบ้าน (WPA2 หรือ WPA2/WPA3 ปนกัน)
            [0x00, 0x0F, 0xAC, 8] => found = Some(Security::Wpa3),
            _ => {}
        }
    }
    found
}

// เครื่องเดิมได้ยินซ้ำ: เก็บค่าที่ชัดกว่า
pub fn remember(list: &mut Vec<Network>, n: Network) {
    if let Some(old) = list.iter_mut().find(|o| o.bssid == n.bssid) {
        old.dbm = old.dbm.max(n.dbm);
        if old.name.is_empty() {
            old.name = n.name;
        }
    } else if list.len() < 256 {
        list.push(n);
    }
}

pub fn address(mac: &[u8; 6]) -> String {
    mac.map(|b| format!("{:02x}", b)).join(":")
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

fn firmware() -> Result<Firmware, String> {
    let mut data = *FIRMWARE.lock();
    if data.is_none() {
        let _root = crate::tasks::AsUser::root();
        if let Ok(file) = crate::fs::read_any("lib/firmware/iwlwifi-8265-36.ucode") {
            data = Some(Vec::leak(file.to_vec()));
            *FIRMWARE.lock() = data;
        }
    }
    let data = data.ok_or("the firmware file iwlwifi-8265-36.ucode is not on the boot disk (EFI/DuckyOS) or in /lib/firmware")?;
    let f = Firmware::parse(data).ok_or("the firmware file is damaged")?;
    log(f.about());
    Ok(f)
}

// ---------- คำสั่ง ----------

static CARD: SpinLock<Option<Card>> = SpinLock::new(None);
static BUSY: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

// ค้นหาแล้วคืนตาราง (เรียกจากงานเบื้องหลัง: ครั้งแรกใช้เวลาหลายวินาที)
pub fn scan() -> String {
    use core::sync::atomic::Ordering;
    if BUSY.swap(true, Ordering::AcqRel) {
        return String::from("the card is busy, try again soon");
    }
    let mut card = CARD.lock().take();
    let result = search(&mut card);
    if let (Err(why), Some(c)) = (&result, &mut card) {
        log(format!("FAILED: {}", why));
        c.stop();
        card = None; // ครั้งหน้าเริ่มใหม่ทั้งหมด
    }
    *CARD.lock() = card;
    BUSY.store(false, Ordering::Release);
    match result {
        Ok(list) => table(&list),
        Err(why) => format!("{}\n(more: wifi log)", why),
    }
}

fn search(card: &mut Option<Card>) -> Result<Vec<Network>, String> {
    if card.is_none() {
        *card = Some(Card::find(firmware()?)?);
    }
    let c = card.as_mut().unwrap();
    if !c.ready {
        c.open()?;
    }
    c.scan()?;
    let mut list = c.heard.clone();
    list.sort_by_key(|n| -n.dbm);
    log(format!("{} networks heard", list.len()));
    Ok(list)
}

fn table(list: &[Network]) -> String {
    if list.is_empty() {
        return String::from("no Wi-Fi network heard");
    }
    let mut out = String::from("signal   channel  security  name");
    for n in list {
        let security = match n.security {
            Security::Open => "open",
            Security::Old => "old",
            Security::Wpa2 => "WPA2",
            Security::Wpa3 => "WPA3",
        };
        let name = if n.name.is_empty() { "(hidden)" } else { &n.name };
        let _ = write!(out, "\n{:4} dBm {:7}  {:8}  {}", n.dbm, n.channel, security, name);
    }
    out
}
