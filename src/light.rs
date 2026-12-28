// light.rs — ความสว่างของจอโน้ตบุ๊ก
//
// แนวคิด OS:
// - ไฟหลังจอหรี่ด้วยการกะพริบเร็วมาก (PWM): เปิดนานแค่ไหนในแต่ละรอบ = สว่างแค่ไหน การ์ดจอเป็นคนกะพริบ
//   เราเขียนแค่ "รอบหนึ่งยาวเท่าไร" (firmware ตั้งไว้แล้ว ไม่แตะ) กับ "เปิดกี่ส่วน"
// - รู้จักเฉพาะชิปเซ็ตของ Core รุ่นที่ 6-7 (Sunrise Point: Dell Latitude 7480) เครื่องอื่น = ไม่มีแถบให้ปรับ
// - ต่ำสุด 5%: จอดำสนิทแล้วผู้ใช้หาทางเปิดกลับไม่เจอ

use core::sync::atomic::{AtomicU8, AtomicU64, Ordering};

const PWM_CONTROL: u64 = 0xC8250; // บิต 31 = กำลังทำงาน
const PWM: u64 = 0xC8254; // 16 บิตบน = รอบหนึ่งยาวเท่าไร, ล่าง = เปิดเท่าไร
const LEAST: u8 = 5;
const FILE: &str = "light.cfg";
const FAKE: bool = option_env!("MYOS_FAKE_LIGHT").is_some(); // ลองหน้าจอใน QEMU
static PRETEND: AtomicU8 = AtomicU8::new(80);
static BASE: AtomicU64 = AtomicU64::new(0); // 0 = ยังไม่ได้หา, 1 = ไม่มี

fn base() -> Option<u64> {
    let known = match BASE.load(Ordering::Acquire) {
        0 => {
            let found = find().unwrap_or(1);
            BASE.store(found, Ordering::Release);
            found
        }
        b => b,
    };
    (known > 1).then_some(known)
}

fn find() -> Option<u64> {
    let base = crate::rest::panel_base().filter(|_| crate::rest::panel_is_sunrise_point())?;
    // SAFETY: panel_base = BAR ของการ์ดจอที่ map ไว้แล้ว 1 MiB รีจิสเตอร์สองตัวนี้อยู่ในนั้น
    let (control, pwm) = unsafe { (((base + PWM_CONTROL) as *const u32).read_volatile(), ((base + PWM) as *const u32).read_volatile()) };
    serial_println!("light: backlight {:#x} {:#x}", control, pwm);
    let (most, now) = (pwm >> 16, pwm & 0xFFFF);
    (control != u32::MAX && control >> 31 == 1 && most >= 100 && now > 0 && now <= most).then_some(base)
}

pub fn percent() -> Option<u8> {
    if FAKE {
        return Some(PRETEND.load(Ordering::Relaxed));
    }
    // SAFETY: base ผ่านการตรวจใน find แล้ว
    let pwm = unsafe { ((base()? + PWM) as *const u32).read_volatile() };
    Some(((pwm & 0xFFFF) * 100 / (pwm >> 16).max(1)).min(100) as u8)
}

pub fn set(percent: u8) {
    let percent = percent.clamp(LEAST, 100);
    if FAKE {
        PRETEND.store(percent, Ordering::Relaxed);
        return;
    }
    let Some(base) = base() else { return };
    let at = (base + PWM) as *mut u32;
    // SAFETY: เหมือน percent; เขียนเฉพาะครึ่งล่าง ความยาวรอบคงเดิม
    unsafe {
        let most = at.read_volatile() >> 16;
        at.write_volatile(most << 16 | (most * percent as u32).div_ceil(100).min(most));
    }
}

// จำของแต่ละคน
pub fn save() {
    if let Some(p) = percent() {
        let path = crate::fs::join(&crate::users::home(), FILE);
        let _ = crate::fs::FS.lock().write(&path, alloc::format!("{}\n", p).as_bytes(), false);
    }
}

pub fn load() {
    if percent().is_none() {
        return;
    }
    let path = crate::fs::join(&crate::users::home(), FILE);
    let text = crate::fs::FS.lock().read(&path).map(|d| d.to_vec()).unwrap_or_default();
    if let Some(p) = core::str::from_utf8(&text).ok().and_then(|t| t.trim().parse().ok()) {
        set(p);
    }
}
