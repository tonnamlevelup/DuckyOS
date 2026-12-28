// intel_fake.rs — การ์ดจอ Intel ปลอมสำหรับทดสอบใน QEMU (build ด้วย env MYOS_FAKE_INTEL=1 เท่านั้น)
//
// เดินตามรายการคำสั่งแบบที่การ์ดจริงทำ: ตารางรวม → context → ring → รายการของโปรแกรมผ่านตารางหน้าของโปรแกรมนั้น
// วาดภาพไม่เป็น แต่เขียนเลข "ทำถึงตรงนี้แล้ว" ให้ครบ Mesa จึงทำงานต่อได้ และบ่นเมื่อเจอของที่การ์ดจริงจะค้าง:
// คำสั่งที่ไม่มีจริง, ที่อยู่ที่ไม่มีหน้า RAM, รีจิสเตอร์ที่ห้ามแตะ

use crate::intel_commands::*;
use crate::intel_gpu::Card;
use core::sync::atomic::{AtomicU32, Ordering};

static TOLD: AtomicU32 = AtomicU32::new(0);
pub static BATCHES: AtomicU32 = AtomicU32::new(0);
pub static WORDS: AtomicU32 = AtomicU32::new(0);
pub static TROUBLES: AtomicU32 = AtomicU32::new(0);
pub static HANG: AtomicU32 = AtomicU32::new(u32::MAX); // `gpu intel hang N`: แกล้งค้างในการส่งครั้งที่เท่านี้

struct Walk<'a> {
    card: &'a Card,
    context: u32,
    top: u64, // ตารางหน้าชั้นบนสุดของโปรแกรม
}

fn complain(what: core::fmt::Arguments) {
    TROUBLES.fetch_add(1, Ordering::Relaxed);
    if TOLD.fetch_add(1, Ordering::Relaxed) < 40 {
        serial_println!("fake intel: {}", what);
    }
}

impl Walk<'_> {
    // ที่อยู่ของการ์ด → ที่อยู่จริง
    fn place(&self, at: u64, own: bool) -> Option<u64> {
        if !own {
            let e = self.card.entry(at >> 12);
            return (e & 1 != 0).then_some((e & 0x7F_FFFF_F000) + (at & 0xFFF));
        }
        let mut table = self.top;
        for shift in [39, 30, 21, 12] {
            // SAFETY: ตารางที่ intel_render.rs สร้าง ทุกช่องชี้ไปที่หน้าของมันเอง
            let e = unsafe { ((table + (at >> shift & 511) * 8) as *const u64).read_volatile() };
            if e & 3 != 3 {
                return None;
            }
            table = e & 0x7F_FFFF_F000;
        }
        Some(table + (at & 0xFFF))
    }

    fn read(&self, at: u64, own: bool) -> u32 {
        match self.place(at, own) {
            Some(p) => unsafe { (p as *const u32).read_volatile() },
            None => {
                complain(format_args!("nothing at {:#x} (own {})", at, own));
                BATCH_END
            }
        }
    }

    fn write(&self, at: u64, own: bool, value: u32) {
        match self.place(at & 0xFFFF_FFFF_FFFC, own) {
            Some(p) => unsafe { (p as *mut u32).write_volatile(value) },
            None => complain(format_args!("write to nothing at {:#x} (own {})", at, own)),
        }
    }

    // ทำจนเจอคำสั่งจบ (end = ring: จบเมื่อถึงที่อยู่นี้)
    fn run(&self, mut at: u64, own: bool, end: Option<u64>, depth: u32) {
        for _ in 0..400_000 {
            if end == Some(at) {
                return;
            }
            let c = self.read(at, own);
            WORDS.fetch_add(1, Ordering::Relaxed);
            let word = |i: u64| self.read(at + i * 4, own);
            let far = |i: u64| word(i) as u64 | (word(i + 1) as u64 & 0xFFFF) << 32;
            let code = c >> 23 & 0x3F;
            let length = match c >> 29 {
                0 if code == 0x0A => return,
                0 if code < 0x10 => 1,
                0 => (c & 0xFF) as u64 + 2,
                3 if c >> 27 & 3 == 1 => 1,
                3 if c >> 27 & 3 == 2 && c >> 16 & 0xFF < 5 => (c & 0xFFFF) as u64 + 2,
                3 => (c & 0xFF) as u64 + 2,
                _ => return complain(format_args!("{:#x} at {:#x} is no command (own {})", c, at, own)),
            };
            match (c >> 29, code) {
                (0, 0x31) => {
                    let (to, inside) = (far(1), c >> 8 & 1 != 0);
                    if own && !inside {
                        return complain(format_args!("a program list jumps to the global table"));
                    }
                    if end.is_some() || c >> 22 & 1 != 0 {
                        if depth > 2 {
                            return complain(format_args!("too many lists inside each other"));
                        }
                        self.run(to, inside, None, depth + 1);
                    } else {
                        at = to;
                        continue;
                    }
                }
                (0, 0x22) => for i in (1..length).step_by(2).filter(|_| own) {
                    let register = word(i) & 0x7F_FFFF;
                    // ของ context เอง (3D ทั้งหมด) การ์ดยอมให้โปรแกรมตั้ง นอกนั้นต้องอยู่ในรายชื่อ
                    if !(0x2000..0x2800).contains(&register) && !(0x5000..0x5400).contains(&register) && !(0x7000..0x7400).contains(&register) && !(0xB000..0xB200).contains(&register) && !(0xE000..0xE600).contains(&register) {
                        complain(format_args!("a program sets register {:#x}", register));
                    }
                },
                // STORE_DATA_IMM, STORE_REGISTER_MEM, COPY_MEM_MEM
                (0, 0x20) => {
                    let inside = own && c >> 22 & 1 == 0;
                    self.write(far(1), inside, word(3));
                    if c >> 21 & 1 != 0 {
                        self.write(far(1) + 4, inside, word(4));
                    }
                }
                (0, 0x24) => self.write(far(2), own && c >> 22 & 1 == 0, self.card.time() as u32),
                (0, 0x2E) => { let v = self.read(far(3), own); self.write(far(1), own, v) }
                (3, _) if c >> 16 == 0x7A00 => {
                    let (flags, value) = (word(1), if length > 4 { word(4) } else { 0 });
                    let kind = flags >> 14 & 3;
                    if kind != 0 {
                        let (to, inside) = if flags & IN_REPORT != 0 { (self.context as u64 + (word(2) & 0xFFF) as u64, false) } else { (far(2), own || flags & IN_GLOBAL == 0) };
                        let value = if kind == 1 { value } else { self.card.time() as u32 };
                        self.write(to, inside, value);
                        if kind != 1 {
                            self.write(to + 4, inside, 0);
                        }
                    }
                }
                _ => {}
            }
            at += length * 4;
        }
        complain(format_args!("a list that never ends"));
    }
}

const BATCH_END: u32 = 0x0A << 23;

// การ์ดได้ context นี้มา: ทำทุกอย่างใน ring ตั้งแต่ head ถึง tail แล้วบันทึกว่าว่าง
pub fn run(card: &Card, context: u32) {
    if BATCHES.fetch_add(1, Ordering::Relaxed) == HANG.load(Ordering::Relaxed) {
        return;
    }
    let mut walk = Walk { card, context, top: 0 };
    let state = |w: &Walk, i: usize| w.read(context as u64 + (PAGE + i * 4) as u64, false);
    walk.top = state(&walk, STATE_TABLES.0) as u64 | (state(&walk, STATE_TABLES.1) as u64) << 32;
    let (ring, head, tail) = (state(&walk, STATE_RING) as u64, state(&walk, STATE_HEAD) as u64, state(&walk, STATE_TAIL) as u64);
    let size = (state(&walk, 0x0B) as u64 & !0xFFF) + PAGE as u64;
    let switch = state(&walk, 0x1B) as u64;
    if switch != 0 {
        let from = switch & !63;
        walk.run(from, false, Some(from + (switch & 63) * 64), 0);
    }
    if tail < head {
        walk.run(ring + head, false, Some(ring + size), 0);
        walk.run(ring, false, Some(ring + tail), 0);
    } else {
        walk.run(ring + head, false, Some(ring + tail), 0);
    }
    walk.write(context as u64 + (PAGE + STATE_HEAD * 4) as u64, false, tail as u32);
    let next = ((card.read(RENDER + CSB_PTR) & 7) + 1) % 6;
    card.write(RENDER + CSB + next * 8, WENT_IDLE | 1 << 4);
    card.write(RENDER + CSB_PTR, next);
}
