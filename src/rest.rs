// rest.rs — พักเครื่อง: พับจอหรือเลือก Sleep แล้วล็อกหน้าจอ ดับไฟจอ หยุดโปรแกรม ปิดวิทยุ และให้ CPU หลับลึก
//
// แนวคิด OS:
// - พักเครื่องมีสองแบบ: S3 = ตัดไฟเกือบทั้งเครื่องเหลือแต่ RAM กับ "พักขณะยังเปิดอยู่" (suspend-to-idle) = ไม่ตัดไฟ แต่ไม่มีใครทำอะไรเลย
//   เราใช้แบบหลัง: ตื่นจาก S3 แล้วจอจะไม่ติดจนกว่าจะมีไดรเวอร์การ์ดจอของจริงมาตั้งค่าใหม่ (เฟิร์มแวร์ไม่ทำให้) ซึ่งเรายังไม่มี
//   ข้อดี: ตื่นทันที ข้อเสีย: กินแบตมากกว่า S3
// - โปรแกรมผู้ใช้ถูกแช่ไว้ตอนมันอยู่ใน ring 3 เท่านั้น (tasks.rs) กลาง system call อาจถือกุญแจของเคอร์เนลอยู่ ห้ามแช่
// - ระดับการหลับของ CPU (C-state): คำสั่ง hlt = C1 แค่หยุดนาฬิกา, mwait ขอระดับลึกกว่าได้ (C6 = ตัดไฟคอร์)
//   ใช้เฉพาะ CPU ที่บอกว่านาฬิกา APIC กับ TSC เดินต่อขณะหลับลึก ไม่งั้นไม่มีใครปลุก
// - ไฟจอของโน้ตบุ๊ก Intel: บิตเดียวในรีจิสเตอร์คุมไฟแผงจอ (PP_CONTROL) ปิดแค่ไฟส่องหลัง ภาพยังส่งอยู่ เปิดกลับจึงติดทันที

use crate::pci::Device;
use crate::spin::SpinLock;
use core::arch::asm;
use core::arch::x86_64::{__cpuid, __cpuid_count};
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};

static ASLEEP: AtomicBool = AtomicBool::new(false);

#[inline(always)]
pub fn asleep() -> bool {
    ASLEEP.load(Ordering::Relaxed)
}

pub fn begin() {
    serial_println!("rest: going to sleep");
    ASLEEP.store(true, Ordering::SeqCst);
    crate::wifi::rest(true);
}

pub fn end() {
    ASLEEP.store(false, Ordering::SeqCst);
    panel(true);
    crate::wifi::rest(false);
    serial_println!("rest: awake");
}

// ---------- ฝาพับ ----------

const UNKNOWN: u8 = 0;
const OPEN: u8 = 1;
const CLOSED: u8 = 2;
static LID: AtomicU8 = AtomicU8::new(UNKNOWN);
static MOVED: AtomicU8 = AtomicU8::new(UNKNOWN); // เพิ่งเปิด/ปิด desktop ยังไม่ได้ดู
static STAY: AtomicBool = AtomicBool::new(false); // ผู้ใช้เลือกว่าพับจอแล้วไม่ต้องทำอะไร
const FILE: &str = "lid.cfg";

// งาน "battery" บอกทุกครึ่งวินาที
pub fn lid_is(open: bool) {
    let now = if open { OPEN } else { CLOSED };
    let before = LID.swap(now, Ordering::AcqRel);
    if before != now && before != UNKNOWN {
        serial_println!("rest: lid {}", if open { "opened" } else { "closed" });
        MOVED.store(now, Ordering::Release);
    }
}

pub fn lid_closed() -> bool {
    LID.load(Ordering::Acquire) == CLOSED
}

pub fn has_lid() -> bool {
    LID.load(Ordering::Acquire) != UNKNOWN
}

// Some(true) = เพิ่งเปิดฝา, Some(false) = เพิ่งพับ
pub fn lid_moved() -> Option<bool> {
    match MOVED.swap(UNKNOWN, Ordering::AcqRel) {
        OPEN => Some(true),
        CLOSED => Some(false),
        _ => None,
    }
}

pub fn lid_sleeps() -> bool {
    !STAY.load(Ordering::Relaxed)
}

pub fn load() {
    let path = crate::fs::join(&crate::users::home(), FILE);
    let text = crate::fs::FS.lock().read(&path).map(|d| d.to_vec()).unwrap_or_default();
    STAY.store(text.starts_with(b"stay"), Ordering::Relaxed);
}

pub fn set_lid_sleeps(on: bool) {
    STAY.store(!on, Ordering::Relaxed);
    let path = crate::fs::join(&crate::users::home(), FILE);
    let _ = crate::fs::FS.lock().write(&path, if on { b"sleep\n" } else { b"stay\n" }, false);
}

// ---------- ไฟจอ ----------

const PP_STATUS: u64 = 0xC7200;
const PP_CONTROL: u64 = 0xC7204;
const BACKLIGHT: u32 = 1 << 2;

struct Panel {
    base: u64, // 0 = ยังไม่ได้หา, 1 = ไม่มี
    before: Option<u32>,
}

static PANEL: SpinLock<Panel> = SpinLock::new(Panel { base: 0, before: None });

// การ์ดจอในตัวของ Core รุ่นที่ 6-9 (Skylake ถึง Coffee Lake: รีจิสเตอร์ชุดนี้อยู่ที่เดียวกัน)
fn find_panel() -> u64 {
    let d = Device { bus: 0, slot: 2, function: 0 };
    let id = d.read32(0);
    let known = matches!(id >> 24, 0x19 | 0x59 | 0x3E) || id >> 16 == 0x87C0;
    if id & 0xFFFF != 0x8086 || !known || d.read32(8) >> 24 != 3 {
        return 1;
    }
    let Some(base) = d.mmio_base(0) else { return 1 };
    // SAFETY: mmio_base map 1 MiB แรกไว้แล้ว รีจิสเตอร์สองตัวนี้อยู่ในนั้น
    let (status, control) = unsafe { (((base + PP_STATUS) as *const u32).read_volatile(), ((base + PP_CONTROL) as *const u32).read_volatile()) };
    serial_println!("rest: panel power {:#x} {:#x}", status, control);
    // ต้องเห็นว่าแผงจอเปิดอยู่จริง (สถานะบิต 31, คำสั่งบิต 0) และไฟส่องหลังเปิดอยู่ ไม่งั้นเราไม่รู้ว่ากำลังแก้อะไร
    let sane = status != u32::MAX && status >> 31 == 1 && control != u32::MAX && control & (1 | BACKLIGHT) == 1 | BACKLIGHT;
    if sane { base } else { 1 }
}

// ที่อยู่รีจิสเตอร์ของการ์ดจอ (light.rs ใช้ด้วย) None = ไม่รู้จัก
pub fn panel_base() -> Option<u64> {
    let mut p = PANEL.lock();
    if p.base == 0 {
        p.base = find_panel();
    }
    (p.base > 1).then_some(p.base)
}

// ชิปเซ็ตของรุ่นที่ 6-7 (รุ่น 8-9 บางเครื่องวางรีจิสเตอร์ของไฟหลังจอไว้คนละแบบ)
pub fn panel_is_sunrise_point() -> bool {
    matches!(Device { bus: 0, slot: 2, function: 0 }.read32(0) >> 24, 0x19 | 0x59)
}

// เครื่องที่ไม่รู้จัก = จอเป็นสีดำเฉย ๆ ไฟส่องหลังยังติด
pub fn panel(on: bool) {
    let mut p = PANEL.lock();
    if p.base == 0 {
        if on {
            return;
        }
        p.base = find_panel();
    }
    if p.base == 1 {
        return;
    }
    let at = (p.base + PP_CONTROL) as *mut u32;
    // SAFETY: เหมือน find_panel
    unsafe {
        if !on && p.before.is_none() {
            let now = at.read_volatile();
            p.before = Some(now);
            at.write_volatile(now & !BACKLIGHT);
        } else if let Some(before) = p.before.take_if(|_| on) {
            at.write_volatile(before);
        }
    }
}

// ---------- CPU หลับ ----------

const PLAIN: u32 = u32::MAX; // ใช้ hlt
// ระดับที่ใช้ปกติ: hlt ไปก่อน (หลับลึกตอนใช้งานจะประหยัดแบตขึ้นอีก แต่รอผลของตอนพักบนเครื่องจริงก่อน)
static LIGHT: AtomicU32 = AtomicU32::new(PLAIN);
static DEEP: AtomicU32 = AtomicU32::new(PLAIN); // ระดับที่ใช้ตอนพักเครื่อง

#[repr(align(64))]
struct Line(AtomicU64);
static LINES: [Line; 32] = [const { Line(AtomicU64::new(0)) }; 32];

// ดูว่า CPU หลับลึกได้แค่ไหน (เรียกครั้งเดียวตอนบูต)
pub fn init() {
    let top = __cpuid(0);
    let intel = top.ebx == 0x756E_6547;
    let can = |leaf: u32| top.eax >= leaf;
    let wait = __cpuid(1).ecx >> 3 & 1 != 0;
    if option_env!("MYOS_MWAIT").is_some() && wait {
        LIGHT.store(0, Ordering::Relaxed); // build ทดสอบใน QEMU: ใช้คำสั่ง mwait แต่ไม่หลับลึก
        DEEP.store(0, Ordering::Relaxed);
        serial_println!("rest: mwait test");
        return;
    }
    if !intel || !wait || !can(6) {
        return;
    }
    let (five, six) = (__cpuid_count(5, 0), __cpuid(6));
    let clock_goes_on = __cpuid(0x8000_0000).eax >= 0x8000_0007 && __cpuid(0x8000_0007).edx >> 8 & 1 != 0 && six.eax >> 2 & 1 != 0;
    if five.ecx & 3 != 3 || !clock_goes_on {
        return;
    }
    // edx: ช่องละสี่บิต = ระดับนั้นมีกี่แบบย่อย | เลขที่ใช้กับ mwait: 0x20 = C6, 0x33 = C7s, 0x40 = C8
    let kinds = |level: u32| five.edx >> (level * 4) & 15;
    if kinds(3) > 0 {
        DEEP.store(if kinds(5) > 0 { 0x40 } else if kinds(4) >= 4 { 0x33 } else { 0x20 }, Ordering::Relaxed);
    }
    serial_println!("rest: cpu can sleep with {:#x} (has {:#x})", DEEP.load(Ordering::Relaxed), five.edx);
}

// คอร์นี้ไม่มีอะไรทำ: หลับจนกว่าจะมี interrupt
pub fn idle(cpu: usize) {
    let level = if asleep() { &DEEP } else { &LIGHT }.load(Ordering::Relaxed);
    if level == PLAIN {
        // SAFETY: sti มีผลหลังคำสั่งถัดไป interrupt จึงแทรกระหว่างสองคำสั่งนี้ไม่ได้
        unsafe { asm!("sti", "hlt", options(nomem, nostack)) };
        return;
    }
    // ปิด interrupt ก่อน แต่สั่ง mwait ให้ตื่นเมื่อมี interrupt รออยู่ (ecx บิต 0): ไม่มีช่องให้หลับเลยสัญญาณไป
    // SAFETY: monitor แค่เฝ้าที่อยู่ของตัวเราเอง
    unsafe {
        asm!("cli", options(nomem, nostack));
        asm!("monitor", in("rax") LINES[cpu % 32].0.as_ptr(), in("ecx") 0, in("edx") 0, options(nostack));
        asm!("mwait", in("eax") level, in("ecx") if level == 0 { 0 } else { 1 }, options(nostack));
        asm!("sti", "nop", options(nomem, nostack));
    }
}
