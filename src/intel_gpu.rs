// intel_gpu.rs — ไดรเวอร์การ์ดจอ Intel รุ่นที่ 9 (Core รุ่นที่ 6-7: HD 520/530/620/630): ส่วนที่แตะการ์ด
//
// แนวคิด OS:
// - การ์ดจอในตัว CPU ใช้ RAM ก้อนเดียวกับเรา แต่เห็นผ่าน "ตารางหน้า" ของมันเอง เหมือนโปรแกรมแต่ละตัวมีที่อยู่ของตัวเอง
//     ตารางรวม (GGTT): ช่องอยู่ในการ์ด (BAR0 + 8 MB) จอภาพก็ใช้ตารางนี้ เราจึงใช้เฉพาะช่องตั้งแต่กลางตาราง และคืนของเดิมเมื่อเสร็จ
//     ตารางของแต่ละโปรแกรม (PPGTT): อยู่ใน RAM สี่ชั้นแบบเดียวกับของ CPU (intel_render.rs) แตะ RAM ของคนอื่นไม่ได้
// - การ์ดหลับเองเมื่อว่าง ต้อง "ปลุก" (forcewake) ก่อนแตะรีจิสเตอร์ส่วนที่หลับ
// - ส่งงาน = เขียนที่อยู่ของ context ลงช่อง ELSP แล้วการ์ดไปทำเอง เสร็จแล้วเขียนเลขที่เราขอไว้ลง RAM
//
// ความปลอดภัย: ไม่แตะการ์ดจนกว่าผู้ดูแลสั่ง `sudo gpu intel` (ยืนยันบน Dell Latitude 7480 แล้ว 2026-12-28: รับงาน BLT กับ RENDER ได้)
//
// ทดสอบใน QEMU: build ด้วย env MYOS_FAKE_INTEL=1 = "รีจิสเตอร์" เป็น RAM ธรรมดา และ intel_fake.rs ทำตามคำสั่งแทนการ์ด

use crate::intel_commands::*;
use crate::pci::Device;
use crate::spin::SpinLock;
use crate::vm::SharedMemory;
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{fence, AtomicU32, Ordering};

const PLACE: Device = Device { bus: 0, slot: 2, function: 0 };
const REGISTERS: u64 = 8 << 20; // ครึ่งแรกของ BAR0 = รีจิสเตอร์ ครึ่งหลัง = ตารางรวม

pub fn faking() -> bool {
    option_env!("MYOS_FAKE_INTEL").is_some()
}

// ชนิดการ์ด: (เลขรุ่น, revision) None = เครื่องนี้ไม่มีการ์ดที่เรารู้จัก
pub fn model() -> Option<(u32, u32)> {
    if faking() {
        return Some((0x1916, 7));
    }
    let id = PLACE.read32(0);
    (id as u16 == 0x8086 && matches!(id >> 24, 0x19 | 0x59)).then(|| (id >> 16, PLACE.read32(8) & 0xFF))
}

// หน้า RAM ที่การ์ดกับเราใช้ร่วมกัน (ไม่ต้องติดกัน: การ์ดเห็นผ่านตารางหน้า)
pub struct Pages {
    _memory: Arc<SharedMemory>,
    frames: Vec<u64>,
}

impl Pages {
    pub fn new(count: usize) -> Option<Pages> {
        let memory = SharedMemory::fixed(count)?;
        Some(Pages { frames: memory.frames(), _memory: memory })
    }

    fn place(&self, word: usize) -> *mut u32 {
        // SAFETY (ของคนเรียก): หน้าเป็นของ _memory ที่ถืออยู่ เลขหน้านอกช่วง = panic ที่นี่
        (self.frames[word / 1024] + (word % 1024 * 4) as u64) as *mut u32
    }

    // การ์ดเขียนอยู่: อ่านจาก RAM จริงทุกครั้ง
    pub fn read(&self, word: usize) -> u32 {
        unsafe { self.place(word).read_volatile() }
    }

    pub fn write(&self, word: usize, value: u32) {
        unsafe { self.place(word).write_volatile(value) }
    }

    pub fn put(&self, word: usize, values: &[u32]) {
        values.iter().enumerate().for_each(|(i, &v)| self.write(word + i, v));
        flush_words(values.len(), |i| self.place(word + i) as u64);
    }
}

// ให้สิ่งที่ CPU เขียนลงไปถึง RAM (ตารางหน้าและ context การ์ดอาจไม่ได้มองผ่าน cache ของ CPU)
fn flush_words(count: usize, at: impl Fn(usize) -> u64) {
    fence(Ordering::SeqCst);
    let mut last = 0;
    for line in (0..count).map(|i| at(i) & !63) {
        if line != last {
            unsafe { core::arch::x86_64::_mm_clflush(line as *const u8) };
            last = line;
        }
    }
    fence(Ordering::SeqCst);
}

pub fn flush_page(frame: u64) {
    flush_words(PAGE / 64, |i| frame + i as u64 * 64);
}

pub fn flush_entry(at: u64) {
    flush_words(1, |_| at);
}

// ช่วงของตารางรวมที่ยืมมา: คืนค่าเดิมเองเมื่อเลิกใช้
pub struct Window {
    card: Arc<Card>,
    first: u64,
    old: Vec<u64>,
}

impl Window {
    // first = เริ่มที่หน้าไหน นับจากกลางตาราง
    pub fn new(card: &Arc<Card>, first: u64, pages: &[&Pages]) -> Option<Window> {
        let first = card.entries / 2 + first;
        let frames: Vec<u64> = pages.iter().flat_map(|p| p.frames.iter().copied()).collect();
        if first + frames.len() as u64 > card.entries {
            return None;
        }
        let old = frames.iter().enumerate().map(|(i, &frame)| {
            let at = first + i as u64;
            let old = card.entry(at);
            card.set_entry(at, frame | GLOBAL_PTE);
            old
        }).collect();
        card.forget_entries();
        Some(Window { card: card.clone(), first, old })
    }

    pub fn at(&self, page: usize) -> u32 {
        ((self.first + page as u64) * PAGE as u64) as u32
    }
}

impl Window {
    pub fn clear(&mut self) {
        if self.old.is_empty() {
            return;
        }
        for (i, old) in core::mem::take(&mut self.old).into_iter().enumerate() {
            self.card.set_entry(self.first + i as u64, old);
        }
        self.card.forget_entries();
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        self.clear();
    }
}

pub struct Card {
    base: u64,
    entries: u64, // ช่องในตารางรวม
    awake: SpinLock<u32>, // กี่คนที่ขอให้ตื่นอยู่
    seen: AtomicU32, // อ่านบันทึกของการ์ด (CSB) ถึงช่องไหนแล้ว
    pub id: u32,
    pub revision: u32,
}

impl Card {
    pub fn open() -> Result<Arc<Card>, String> {
        let (id, revision) = model().ok_or("no Intel graphics of the 6th or 7th Core generation in this computer")?;
        let new = |base, entries| Arc::new(Card { base, entries, awake: SpinLock::new(0), seen: AtomicU32::new(5), id, revision });
        if faking() {
            let block = crate::heap::low_block(2 * REGISTERS as usize).ok_or("not enough memory")?;
            let card = new(block.leak().as_ptr() as u64, REGISTERS / 8);
            card.write(FUSE2, 0x2288_1140); // ของ Dell: สามส่วนย่อย
            card.write(SPEEDS, 0x06_06_14);
            return Ok(card);
        }
        PLACE.wake();
        let command = PLACE.read32(0x04) & 0xFFFF;
        PLACE.write32(0x04, command | 0b110); // ตอบรีจิสเตอร์ และอ่าน/เขียน RAM ได้
        let base = PLACE.mmio_base(0).ok_or("the graphics card has no registers")?;
        crate::paging::map_device(base, 2 * REGISTERS);
        // ขนาดตารางรวม: ช่องตั้งค่า 0x50 บิต 6-7 = 1 << n MB
        let size = PLACE.read32(0x50) >> 6 & 3;
        if size == 0 {
            return Err(String::from("the graphics card has no address table"));
        }
        Ok(new(base, (1u64 << size) << 20 >> 3))
    }

    pub fn read(&self, register: u32) -> u32 {
        assert!((register as u64) < REGISTERS);
        // SAFETY: อยู่ในครึ่งแรกของ BAR0 ซึ่ง map ไว้ใน open
        unsafe { ((self.base + register as u64) as *const u32).read_volatile() }
    }

    pub fn write(&self, register: u32, value: u32) {
        assert!((register as u64) < REGISTERS);
        unsafe { ((self.base + register as u64) as *mut u32).write_volatile(value) }
    }

    fn add(&self, register: u32, bits: u32) {
        self.write(register, self.read(register) | bits);
    }

    pub fn entry(&self, index: u64) -> u64 {
        assert!(index < self.entries);
        unsafe { ((self.base + REGISTERS + index * 8) as *const u64).read_volatile() }
    }

    fn set_entry(&self, index: u64, value: u64) {
        assert!(index < self.entries);
        unsafe { ((self.base + REGISTERS + index * 8) as *mut u64).write_volatile(value) }
    }

    // การ์ดจำช่องเก่าไว้: บอกให้ไปอ่านตารางใหม่
    fn forget_entries(&self) {
        fence(Ordering::SeqCst);
        self.write(FLUSH_GTT, 1);
        self.read(FLUSH_GTT);
    }

    fn wait(&self, register: u32, mask: u32, value: u32, ms: u64) -> bool {
        let end = crate::pic::nanoseconds() + ms * 1_000_000;
        while self.read(register) & mask != value && !faking() {
            if crate::pic::nanoseconds() > end {
                return false;
            }
            crate::usb::delay_us(2);
        }
        true
    }

    // ---------- ปลุก ----------

    pub fn hold(&self) -> Result<(), String> {
        let mut awake = self.awake.lock();
        if *awake == 0 {
            for (ask, answer, name) in FORCEWAKE {
                self.write(ask, off(0xFFFF)); // ล้างคำขอเก่าของเฟิร์มแวร์
                self.wait(answer, 1, 0, 50);
                self.write(ask, on(1));
                if !self.wait(answer, 1, 1, 50) {
                    return Err(format!("the {} part does not wake up ({:#x})", name, self.read(answer)));
                }
            }
        }
        *awake += 1;
        Ok(())
    }

    pub fn release(&self) {
        let mut awake = self.awake.lock();
        *awake = awake.saturating_sub(1);
        if *awake == 0 {
            FORCEWAKE.iter().for_each(|f| self.write(f.0, off(1)));
        }
    }

    // ลืมทุกที่อยู่ที่จำไว้ (TLB): ต้องทำก่อนคืน RAM ที่โปรแกรมเคยให้การ์ดเห็น ไม่งั้นรายการคำสั่งที่ยังวิ่งอยู่อาจแตะ RAM ของคนใหม่
    pub fn forget_places(&self) -> bool {
        if self.hold().is_err() {
            return false;
        }
        self.write(FORGET_RENDER, 1);
        let done = self.wait(FORGET_RENDER, 1, 0, 10);
        self.release();
        done
    }

    // ---------- เครื่องยนต์ 3D ----------

    // เริ่มจากศูนย์ (จอภาพไม่เกี่ยว: เป็นคนละส่วน) แล้วตั้งค่าทั้งหมดใหม่ report = หน้ารายงานในตารางรวม
    pub fn start(&self, report: u32) -> Result<(), String> {
        const E: u32 = RENDER;
        self.stop()?;
        self.write(POWER_DOWN, 0);
        self.write(POWER_STATE, 0);
        self.write(POWER_PARTS, 0);
        CARD_FIXES.iter().chain(&RENDER_FIXES).for_each(|&(register, bits)| self.add(register, bits));
        RENDER_MASKED.iter().for_each(|&(register, value)| self.write(register, value));
        for i in 0..ALLOW_SLOTS {
            self.write(E + ALLOW + i * 4, ALLOWED.get(i as usize).copied().unwrap_or(E + NOTHING));
        }
        self.write(PAT, PAT_VALUE as u32);
        self.write(PAT + 4, (PAT_VALUE >> 32) as u32);
        (0..64).for_each(|i| self.write(CACHE_KINDS + i * 4, cache_kind(i)));
        (0..32).for_each(|i| self.write(L3_KINDS + i * 4, l3_kinds(i)));
        self.write(FAULT, 0);
        self.write(E + IMR, u32::MAX); // ไม่ใช้ interrupt: ถามเอง
        self.write(E + HWSTAM, u32::MAX);
        self.write(E + MODE, on(RUN_LIST));
        self.write(E + MI_MODE, off(STOP_RING));
        self.write(E + HWS_PGA, report);
        self.read(E + HWS_PGA);
        self.write(E + EMR, u32::MAX);
        self.write(E + EIR, u32::MAX);
        self.write(E + EMR, !1);
        self.write(E + CSB_PTR, 0xFFFF << 16 | 5 << 8 | 5);
        self.read(E + CSB_PTR);
        self.seen.store(5, Ordering::Relaxed);
        Ok(())
    }

    // หยุดและล้างเครื่องยนต์ 3D: หลังจากนี้มันไม่แตะ RAM อีก
    pub fn stop(&self) -> Result<(), String> {
        const E: u32 = RENDER;
        self.write(E + MI_MODE, on(STOP_RING));
        self.wait(E + MI_MODE, 1 << 9, 1 << 9, 2); // บิต 9 = นิ่งแล้ว (ค้างอยู่ก็ไม่ขึ้น รีเซ็ตต่อได้)
        self.write(E + RESET_CTL, on(1));
        let ready = self.wait(E + RESET_CTL, 2, 2, 10);
        self.write(GDRST, RESET_RENDER);
        let done = self.wait(GDRST, RESET_RENDER, 0, 10);
        self.write(E + RESET_CTL, off(1));
        if done { Ok(()) } else { Err(format!("reset did not finish (ready {})", ready)) }
    }

    // ส่ง context นี้ให้การ์ดทำ (สองช่อง ช่องที่สองว่าง: เขียนสี่ครั้งตามลำดับนี้ การ์ดเริ่มเมื่อได้ครั้งสุดท้าย)
    pub fn submit(&self, context: u32, id: u32) {
        let job = descriptor(context, id);
        for part in [0, 0, (job >> 32) as u32, job as u32] {
            self.write(RENDER + ELSP, part);
        }
        if faking() {
            crate::intel_fake::run(self, context);
        }
    }

    // การ์ดบันทึกว่าทำทุกอย่างที่ส่งไปเสร็จและเก็บ context แล้วหรือยัง (อ่านรายการใหม่ทั้งหมด)
    pub fn went_idle(&self) -> bool {
        let last = self.read(RENDER + CSB_PTR) & 7;
        let mut seen = self.seen.load(Ordering::Relaxed);
        let mut idle = false;
        while seen != last && last < 6 {
            seen = (seen + 1) % 6;
            idle = self.read(RENDER + CSB + seen * 8) & WENT_IDLE != 0;
        }
        if seen != self.seen.swap(seen, Ordering::Relaxed) && !faking() {
            self.write(RENDER + CSB_PTR, 7 << 24 | seen << 8);
        }
        idle
    }

    // ---------- ความเร็ว ----------

    // MHz: (ตอนนี้, ต่ำสุด, สูงสุด)
    pub fn speed(&self) -> (u32, u32, u32) {
        let can = self.read(SPEEDS);
        ((self.read(SPEED_NOW) >> 23) * 50 / 3, (can >> 16 & 0xFF) * 50, (can & 0xFF) * 50)
    }

    // มีงาน = เร็วสุด ว่าง = ช้าสุด (เครื่องร้อนหรือไฟไม่พอ ฮาร์ดแวร์ลดให้เอง)
    pub fn set_speed(&self, fast: bool) {
        let can = self.read(SPEEDS);
        let (low, high) = ((can >> 16 & 0xFF) * 3, (can & 0xFF) * 3); // 50 MHz → หน่วยละ 16.67
        if high == 0 || low > high || high > 511 {
            return;
        }
        self.write(SPEED_VIDEO, (can >> 8 & 0xFF) * 3 << 23);
        self.write(SPEED_LIMIT, high << 23 | if fast { 0 } else { low << 14 });
        self.write(SPEED_MODE, SPEED_MODE_VALUE);
        self.write(SPEED_ASK, if fast { high } else { low } << 23);
    }

    // ---------- ส่วนประกอบ ----------

    // (แผ่นที่มี, ส่วนย่อยที่มี, หน่วยคำนวณทั้งหมด, ส่วนย่อยที่มี 7 หน่วยถ้ามีอันเดียว)
    pub fn units(&self) -> (u32, u32, u32, Option<u32>) {
        let fuse = self.read(FUSE2);
        let (slices, parts) = (fuse >> 25 & 7, !(fuse >> 20) & 0xF);
        let per_part = |s: u32, p: u32| 8 - (self.read(EU_OFF + s * 4) >> (p * 8) & 0xFF).count_ones();
        let all: Vec<(u32, u32)> = (0..3).filter(|s| slices >> s & 1 != 0).flat_map(|s| (0..4).filter(|p| parts >> p & 1 != 0).map(move |p| (s, p))).collect();
        let small: Vec<u32> = all.iter().filter(|&&(s, p)| s == 0 && per_part(s, p) == 7).map(|a| a.1).collect();
        (slices, parts, all.iter().map(|&(s, p)| per_part(s, p)).sum(), if small.len() == 1 { Some(small[0]) } else { None })
    }

    pub fn newer(&self) -> bool {
        self.id >> 8 == 0x59
    }

    // นาฬิกาของการ์ด (12 MHz)
    pub fn time(&self) -> u64 {
        if faking() {
            return crate::pic::nanoseconds() * 12 / 1000;
        }
        if self.hold().is_err() {
            return 0;
        }
        let at = RENDER + TIMESTAMP;
        let time = loop {
            let (high, low, again) = (self.read(at + 4), self.read(at), self.read(at + 4));
            if high == again {
                break (high as u64) << 32 | low as u64;
            }
        };
        self.release();
        time
    }

    // สภาพของเครื่องยนต์ (ไว้หาสาเหตุเมื่องานไม่เสร็จ)
    pub fn condition(&self) -> String {
        let r = |x: u32| self.read(RENDER + x);
        format!(
            "head {:#x} tail {:#x} at {:#x} command {:#x} done {:#x} errors {:#x} mode {:#x}/{:#x} status {:#x}/{:#x} reset {:#x} report {:#x}\nevents {:#x}: {}\nmemory fault {:#x} at {:#x} {:#x}",
            r(HEAD), r(TAIL), r(ACTHD), r(IPEHR), r(INSTDONE), r(EIR), r(MODE), r(MI_MODE), r(STATUS), r(STATUS + 4), r(RESET_CTL), r(HWS_PGA), r(CSB_PTR),
            (0..6).map(|i| format!("{:#x}/{:#x}", r(CSB + i * 8), r(CSB + i * 8 + 4))).collect::<Vec<_>>().join(" "),
            self.read(FAULT), self.read(FAULT_AT), self.read(FAULT_AT + 4)
        )
    }
}
