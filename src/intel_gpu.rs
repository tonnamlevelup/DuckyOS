// intel_gpu.rs — ไดรเวอร์การ์ดจอ Intel รุ่นที่ 9 (Core รุ่นที่ 6-7: HD 520/530/620/630) ขั้นที่ 1: ให้การ์ดรับคำสั่ง
//
// แนวคิด OS:
// - การ์ดจอในตัว CPU ใช้ RAM ก้อนเดียวกับเรา แต่เห็นผ่าน "ตารางหน้า" ของมันเอง เหมือนโปรแกรมแต่ละตัวมีที่อยู่ของตัวเอง
//     ตารางรวม (GGTT): ช่องอยู่ในการ์ด (BAR0 + 8 MB) จอภาพก็ใช้ตารางนี้ เราจึงใช้เฉพาะช่องกลางตาราง และคืนของเดิมเมื่อเสร็จ
//     ตารางของแต่ละงาน (PPGTT): อยู่ใน RAM สี่ชั้นแบบเดียวกับของ CPU งานหนึ่งแตะ RAM ของงานอื่นไม่ได้
// - การ์ดหลับเองเมื่อว่าง ต้อง "ปลุก" (forcewake) ก่อนแตะรีจิสเตอร์ส่วนที่หลับ
// - ส่งงาน = เขียนที่อยู่ของ context ลงช่อง ELSP แล้วการ์ดไปทำเอง เสร็จแล้วเขียนเลขที่เราขอไว้ลง RAM
//
// ความปลอดภัย: ทำงานเมื่อผู้ดูแลสั่ง `sudo gpu intel` เท่านั้น ตอนเปิดเครื่องไม่แตะอะไรเลย | จดทุกขั้นลงไฟล์ก่อนทำ (เครื่องค้าง
// ก็รู้ว่าค้างตรงไหน) | งานที่ไม่เสร็จ = ไม่คืน RAM ที่การ์ดยังรู้ที่อยู่
//
// ไม่มีการ์ดนี้ใน QEMU: ลองได้บนเครื่องจริงเท่านั้น ส่วนที่ทดสอบก่อนได้อยู่ใน intel_commands.rs

use crate::intel_commands::*;
use crate::pci::Device;
use crate::tasks;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{fence, AtomicBool, Ordering};

const PLACE: Device = Device { bus: 0, slot: 2, function: 0 };
const REGISTERS: u64 = 8 << 20; // ครึ่งแรกของ BAR0 = รีจิสเตอร์ ครึ่งหลัง = ตารางรวม
const PICTURE: u64 = 0x40_0000; // ที่อยู่ของภาพทดสอบในตารางหน้าของงาน
const SIDE: u32 = 256;
const COLOR: u32 = 0xFFF2_7210; // สีส้มของ DuckyOS

static BUSY: AtomicBool = AtomicBool::new(false);

struct Card {
    base: u64,
    entries: u64, // ช่องในตารางรวม
}

// RAM ที่การ์ดกับเราใช้ร่วมกัน: ติดกัน เริ่มที่ขอบหน้า ใต้ 4 GiB
struct Shared {
    data: Vec<u8>,
}

impl Shared {
    fn new(pages: usize) -> Result<Shared, String> {
        crate::heap::low_block(pages * PAGE).map(|data| Shared { data }).ok_or_else(|| String::from("not enough memory"))
    }

    fn at(&self) -> u64 {
        self.data.as_ptr() as u64
    }

    fn put(&mut self, at: usize, words: &[u32]) {
        for (i, w) in words.iter().enumerate() {
            self.data[at + i * 4..at + i * 4 + 4].copy_from_slice(&w.to_le_bytes());
        }
    }

    fn put64(&mut self, index: usize, value: u64) {
        self.data[index * 8..index * 8 + 8].copy_from_slice(&value.to_le_bytes());
    }

    // การ์ดเขียนอยู่: ต้องอ่านจาก RAM จริงทุกครั้ง
    fn word(&self, at: usize) -> u32 {
        assert!(at + 4 <= self.data.len());
        unsafe { (self.data.as_ptr().add(at) as *const u32).read_volatile() }
    }

    // ให้สิ่งที่ CPU เขียนลง RAM จริง และครั้งหน้าที่อ่านไปเอาจาก RAM
    fn flush(&self) {
        fence(Ordering::SeqCst);
        for at in (0..self.data.len()).step_by(64) {
            unsafe { core::arch::x86_64::_mm_clflush(self.data.as_ptr().add(at)) };
        }
        fence(Ordering::SeqCst);
    }
}

// ช่องของตารางรวมที่ยืมมา: คืนค่าเดิมเองเมื่อเลิกใช้
struct Window<'a> {
    card: &'a Card,
    first: u64,
    old: Vec<u64>,
}

impl Window<'_> {
    fn map(&mut self, shared: &Shared) -> u32 {
        let at = self.first + self.old.len() as u64;
        for i in 0..(shared.data.len() / PAGE) as u64 {
            self.old.push(self.card.entry(at + i));
            self.card.set_entry(at + i, (shared.at() + i * PAGE as u64) | GLOBAL_PTE);
        }
        self.card.forget_entries();
        (at * PAGE as u64) as u32
    }
}

impl Drop for Window<'_> {
    fn drop(&mut self) {
        for (i, &old) in self.old.iter().enumerate() {
            self.card.set_entry(self.first + i as u64, old);
        }
        self.card.forget_entries();
    }
}

impl Card {
    fn open() -> Result<Card, String> {
        let id = PLACE.read32(0);
        if id as u16 != 0x8086 || !matches!(id >> 24, 0x19 | 0x59) {
            return Err(String::from("no Intel graphics of the 6th or 7th Core generation in this computer"));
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
        Ok(Card { base, entries: (1u64 << size) << 20 >> 3 })
    }

    fn read(&self, register: u32) -> u32 {
        assert!((register as u64) < REGISTERS);
        // SAFETY: อยู่ในครึ่งแรกของ BAR0 ซึ่ง map ไว้ใน open
        unsafe { ((self.base + register as u64) as *const u32).read_volatile() }
    }

    fn write(&self, register: u32, value: u32) {
        assert!((register as u64) < REGISTERS);
        unsafe { ((self.base + register as u64) as *mut u32).write_volatile(value) }
    }

    fn entry(&self, index: u64) -> u64 {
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
        while self.read(register) & mask != value {
            if crate::pic::nanoseconds() > end {
                return false;
            }
            crate::usb::delay_us(10);
        }
        true
    }

    fn wake(&self, awake: bool) -> Result<(), String> {
        for (ask, answer, name) in FORCEWAKE {
            if awake {
                self.write(ask, off(0xFFFF)); // ล้างคำขอเก่าของเฟิร์มแวร์
                self.wait(answer, 1, 0, 50);
                self.write(ask, on(1));
                if !self.wait(answer, 1, 1, 50) {
                    return Err(format!("the {} part does not wake up ({:#x})", name, self.read(answer)));
                }
            } else {
                self.write(ask, off(1));
            }
        }
        Ok(())
    }

    // เริ่มเครื่องยนต์ใหม่จากศูนย์ (จอภาพไม่เกี่ยว: เป็นคนละส่วน)
    fn reset(&self, engine: u32) -> Result<(), String> {
        self.write(engine + RESET_CTL, on(1));
        let ready = self.wait(engine + RESET_CTL, 2, 2, 10);
        let part = if engine == RENDER { RESET_RENDER } else { RESET_BLT };
        self.write(GDRST, part);
        let done = self.wait(GDRST, part, 0, 10);
        self.write(engine + RESET_CTL, off(1));
        if ready && done { Ok(()) } else { Err(format!("reset did not finish (ready {}, done {})", ready, done)) }
    }

    // ความเร็วเป็น MHz: (ตอนนี้, ต่ำสุด, สูงสุด)
    fn speed(&self) -> (u32, u32, u32) {
        let mhz = |v: u32| v * 50 / 3;
        let can = self.read(SPEEDS);
        (mhz(self.read(SPEED_NOW) >> 23), mhz(can >> 16 & 0xFF), mhz(can & 0xFF))
    }

    // สภาพของเครื่องยนต์ (ไว้หาสาเหตุเมื่องานไม่เสร็จ)
    fn condition(&self, engine: u32) -> String {
        let r = |x: u32| self.read(engine + x);
        format!(
            "head {:#x} tail {:#x} at {:#x} command {:#x} done {:#x} errors {:#x} mode {:#x}/{:#x} status {:#x}/{:#x} reset {:#x} report {:#x}\nevents {:#x}: {}\nmemory fault {:#x} at {:#x} {:#x}",
            r(HEAD), r(TAIL), r(ACTHD), r(IPEHR), r(INSTDONE), r(EIR), r(MODE), r(MI_MODE), r(STATUS), r(STATUS + 4), r(RESET_CTL), r(HWS_PGA), r(CSB_PTR),
            (0..6).map(|i| format!("{:#x}/{:#x}", r(CSB + i * 8), r(CSB + i * 8 + 4))).collect::<Vec<_>>().join(" "),
            self.read(FAULT), self.read(FAULT_AT), self.read(FAULT_AT + 4)
        )
    }

    // ให้เครื่องยนต์ทำงานหนึ่งงาน: คำสั่งใน ring จบด้วยการเขียนเลข ticket ลงหน้ารายงาน
    fn run(&self, engine: u32, note: &mut dyn FnMut(String)) -> Result<(), String> {
        const TICKET: u32 = 0x0D0C_0001;
        let name = if engine == RENDER { "render" } else { "blitter" };
        // หน้ารายงาน 1, ring 1, context: หน้าแรก + รีจิสเตอร์ + ที่เก็บสถานะ (3D ใช้ 22 หน้า) , ตารางหน้า 4 ชั้น, ภาพ
        let (mut report, mut ring, mut context) = (Shared::new(1)?, Shared::new(1)?, Shared::new(if engine == RENDER { 24 } else { 4 })?);
        let (mut tables, mut picture) = (Shared::new(4)?, Shared::new((SIDE * SIDE * 4) as usize / PAGE)?);
        picture.data.fill(0x11);
        let page = |t: &Shared, n: usize| t.at() + (n * PAGE) as u64;
        // ชั้น 4 → 3 → 2 → 1 → หน้าของภาพ
        let (l3, l2, l1) = (page(&tables, 1) | OWN_PTE, page(&tables, 2) | OWN_PTE, page(&tables, 3) | OWN_PTE);
        tables.put64(0, l3);
        tables.put64(512, l2);
        tables.put64(1024 + (PICTURE >> 21) as usize, l1);
        for i in 0..picture.data.len() / PAGE {
            let at = page(&picture, i) | OWN_PTE;
            tables.put64(1536 + i, at);
        }

        note(format!("{}: resetting", name));
        self.reset(engine)?;

        // ช่องกลางตารางรวม (จอภาพอยู่ต้นตาราง)
        let mut window = Window { card: self, first: self.entries / 2, old: Vec::new() };
        let result = (|| {
            let (report_at, ring_at, context_at) = (window.map(&report), window.map(&ring), window.map(&context));
            let mut commands: Vec<u32> = Vec::new();
            if engine == BLT {
                commands.extend(fill(PICTURE, SIDE * 4, SIDE, SIDE, COLOR));
                commands.extend(done_blt(report_at + 0x100, TICKET));
            } else {
                commands.extend(done_render(report_at + 0x100, TICKET));
            }
            commands.resize((commands.len() + 2).next_multiple_of(2), 0); // จบที่ขอบ 8 ไบต์
            ring.put(0, &commands);
            let job = Job { engine, ring: ring_at, ring_size: PAGE as u32, tail: commands.len() as u32 * 4, tables: tables.at() };
            context.put(PAGE, &state(&job));
            report.data.fill(0);
            for s in [&report, &ring, &context, &tables, &picture] {
                s.flush();
            }

            note(format!("{}: starting it", name));
            self.write(engine + IMR, u32::MAX); // ไม่ใช้ interrupt: ถามเอง
            self.write(engine + HWSTAM, u32::MAX);
            self.write(engine + MODE, on(RUN_LIST));
            self.write(engine + MI_MODE, off(STOP_RING));
            self.write(engine + HWS_PGA, report_at);
            self.read(engine + HWS_PGA);
            self.write(engine + CSB_PTR, 0xFFFF << 16 | 5 << 8 | 5);

            note(format!("{}: handing over the job", name));
            let job = descriptor(context_at, 1);
            let start = crate::pic::nanoseconds();
            // สองช่อง ช่องที่สองว่าง เขียนสี่ครั้งตามลำดับนี้ การ์ดเริ่มเมื่อได้ครั้งสุดท้าย
            for part in [0, 0, (job >> 32) as u32, job as u32] {
                self.write(engine + ELSP, part);
            }
            let finished = loop {
                if report.word(0x100) == TICKET {
                    break true;
                }
                if crate::pic::nanoseconds() - start > 300_000_000 {
                    break false;
                }
                crate::usb::delay_us(5);
            };
            let took = (crate::pic::nanoseconds() - start) / 1000;
            tasks::sleep(3); // ให้การ์ดเก็บ context เสร็จก่อนเราเอาหน้าคืน
            if !finished {
                return Err(format!("the job did not finish\n{}", self.condition(engine)));
            }
            note(format!("{}: finished after {} us", name, took));
            if engine == BLT {
                picture.flush();
                let right = (0..(SIDE * SIDE) as usize).filter(|&i| picture.word(i * 4) == COLOR).count();
                note(format!("{}: {} of {} points have the right colour", name, right, SIDE * SIDE));
                if right != (SIDE * SIDE) as usize {
                    return Err(format!("the picture is wrong, first point {:#x}\n{}", picture.word(0), self.condition(engine)));
                }
            }
            Ok(())
        })();
        // หยุดเครื่องยนต์ให้แน่ใจก่อนคืนหน้า ถ้าหยุดไม่ได้ RAM ก้อนนี้ห้ามให้ใครใช้อีก
        let quiet = self.reset(engine).is_ok();
        drop(window);
        if !quiet || result.is_err() {
            for s in [report, ring, context, tables, picture] {
                core::mem::forget(s);
            }
        }
        result
    }
}

// ชื่อกับความเร็ว สำหรับคำสั่ง gpu (อ่านอย่างเดียว)
pub fn is_here() -> bool {
    let id = PLACE.read32(0);
    id as u16 == 0x8086 && matches!(id >> 24, 0x19 | 0x59)
}

// `sudo gpu intel`: ลองให้การ์ดทำงานจริงหนึ่งงานต่อเครื่องยนต์ path = ไฟล์ที่จดทุกขั้น
pub fn test(path: &str) -> String {
    if BUSY.swap(true, Ordering::SeqCst) {
        return String::from("the test is already running");
    }
    let mut lines: Vec<String> = Vec::new();
    // จดลงดิสก์ให้ถึงจริงก่อนทำขั้นถัดไป
    let mut note = |line: String| {
        serial_println!("intel: {}", line);
        lines.push(line);
        let _ = crate::fs::write_any(path, (lines.join("\n") + "\n").as_bytes());
        crate::fs::save_now();
    };
    let result = Card::open().and_then(|card| {
        let id = PLACE.read32(0);
        note(format!("Intel graphics {:04x}, revision {:02x}, DuckyOS {}", id >> 16, PLACE.read32(8) as u8, crate::update::VERSION));
        note(format!("registers at {:#x}, {} entries in the address table", card.base, card.entries));
        let middle = card.entries / 2;
        note(format!("entries now: {:#x} {:#x} ... {:#x} {:#x}", card.entry(0), card.entry(1), card.entry(middle), card.entry(middle + 1)));
        note(String::from("waking it up"));
        let awake = card.wake(true);
        let result = awake.and_then(|_| {
            let (now, low, high) = card.speed();
            note(format!("awake: {} MHz now, {} to {} MHz possible, units {:#x}", now, low, high, card.read(FUSE2)));
            note(format!("cache table {:#x} {:#x}, fault {:#x}", card.read(PAT), card.read(PAT + 4), card.read(FAULT)));
            card.write(PAT, PAT_VALUE as u32);
            card.write(PAT + 4, (PAT_VALUE >> 32) as u32);
            card.write(FAULT, 0);
            // ทั้งสองอย่างลองเสมอ: รู้ว่าอันไหนใช้ได้มีประโยชน์กว่าหยุดที่อันแรก
            let (first, second) = (card.run(BLT, &mut note), card.run(RENDER, &mut note));
            match (first, second) {
                (Ok(()), Ok(())) => Ok(()),
                (a, b) => Err([a, b].into_iter().filter_map(|r| r.err()).collect::<Vec<_>>().join("\n")),
            }
        });
        let _ = card.wake(false);
        result
    });
    note(match &result {
        Ok(()) => String::from("GOOD: the graphics card does what DuckyOS says"),
        Err(why) => format!("NOT YET: {}", why),
    });
    BUSY.store(false, Ordering::SeqCst);
    lines.join("\n")
}
