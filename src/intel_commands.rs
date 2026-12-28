// intel_commands.rs — ภาษาของการ์ดจอ Intel รุ่นที่ 9 (Core รุ่นที่ 6-7): เลขรีจิสเตอร์ คำสั่ง และ "ภาพของงาน" (context)
//
// ไม่พึ่งเคอร์เนลและไม่แตะเครื่อง: ประกอบตัวเลขอย่างเดียว ทดสอบบน Windows ได้ (tools/gputest)
// แนวคิด:
// - การ์ดมีหลายเครื่องยนต์ (engine) ทำงานคนละอย่าง: BLT = ก๊อป/ระบายสี่เหลี่ยม, RENDER = 3D
// - งานหนึ่งงาน = context: ก้อนหน่วยความจำที่เก็บรีจิสเตอร์ของเครื่องยนต์ไว้ เหมือน context ของ CPU ตอนสลับงาน
//   เราเตรียมภาพนั้นไว้ (คำสั่งอยู่ที่ไหน ตารางหน้าอันไหน) แล้วบอกการ์ดว่า "ทำงานนี้" (execlist) การ์ดโหลดเอง ทำเอง จบแล้วเก็บเอง
// - คำสั่งวางเรียงใน ring: วงแหวนหน่วยความจำ การ์ดอ่านจาก head ไปถึง tail
//
// เลขรีจิสเตอร์และผังของ context มาจากไดรเวอร์ i915 ของ Linux 5.10 (Copyright Intel Corporation, ใบอนุญาต MIT:
// ข้อความเต็มใน third_party/i915/LICENSE) และเอกสาร Intel Graphics PRM ของ Kaby Lake

use alloc::vec::Vec;

pub const PAGE: usize = 4096;
pub const RENDER: u32 = 0x2000;
pub const BLT: u32 = 0x2_2000;

// รีจิสเตอร์ของแต่ละเครื่องยนต์: บวกกับ RENDER หรือ BLT
pub const TAIL: u32 = 0x30;
pub const HEAD: u32 = 0x34;
pub const IPEHR: u32 = 0x68; // คำสั่งที่กำลังอ่าน
pub const INSTDONE: u32 = 0x6C;
pub const ACTHD: u32 = 0x74; // ทำถึงที่อยู่ไหน
pub const HWS_PGA: u32 = 0x80; // หน้าที่การ์ดใช้รายงาน
pub const HWSTAM: u32 = 0x98;
pub const MI_MODE: u32 = 0x9C;
pub const IMR: u32 = 0xA8;
pub const EIR: u32 = 0xB0;
pub const RESET_CTL: u32 = 0xD0;
pub const ELSP: u32 = 0x230; // ช่องส่งงาน
pub const STATUS: u32 = 0x234;
pub const MODE: u32 = 0x29C;
pub const CSB: u32 = 0x370; // บันทึกว่างานไหนเริ่ม/จบ
pub const CSB_PTR: u32 = 0x3A0;

pub const STOP_RING: u32 = 1 << 8;
pub const RUN_LIST: u32 = 1 << 15;

// รีจิสเตอร์กลางของการ์ด
pub const FORCEWAKE: [(u32, u32, &str); 3] = [(0xA278, 0x0D84, "render"), (0xA188, 0x13_0044, "blitter"), (0xA270, 0x0D88, "media")]; // (สั่ง, ตอบ)
pub const GDRST: u32 = 0x941C; // รีเซ็ตเครื่องยนต์
pub const RESET_RENDER: u32 = 1 << 1;
pub const RESET_BLT: u32 = 1 << 3;
pub const PAT: u32 = 0x40E0;
pub const FAULT: u32 = 0x4094;
pub const FAULT_AT: u32 = 0x4B10;
pub const FLUSH_GTT: u32 = 0x10_1008;
pub const SPEEDS: u32 = 0x14_5998; // ความเร็วที่ทำได้: ไบต์ 0 = สูงสุด, 1 = คุ้มสุด, 2 = ต่ำสุด หน่วย 16.67 MHz
pub const SPEED_NOW: u32 = 0xA01C;
pub const FUSE2: u32 = 0x9120;

// รีจิสเตอร์แบบ masked: 16 บิตบนบอกว่าจะเปลี่ยนบิตไหน 16 บิตล่างคือค่าใหม่
pub const fn on(bits: u32) -> u32 {
    bits << 16 | bits
}
pub const fn off(bits: u32) -> u32 {
    bits << 16
}

// ชนิดของ cache ที่ตารางหน้าเลือกได้ 8 แบบ (แบบที่ 0 = เขียนกลับทีหลัง ใช้ cache ร่วมกับ CPU)
pub const PAT_VALUE: u64 = {
    const WB: u64 = 3;
    const LLC: u64 = 1 << 2;
    const BOTH: u64 = 2 << 2;
    let table = [WB | LLC, 1 | BOTH, 2 | BOTH, 0, WB | BOTH, WB | BOTH | 1 << 4, WB | BOTH | 2 << 4, WB | BOTH | 3 << 4];
    let (mut out, mut i) = (0, 0);
    while i < 8 {
        out |= table[i] << (i * 8);
        i += 1;
    }
    out
};

// ช่องของตารางหน้า
pub const GLOBAL_PTE: u64 = 1; // ตารางรวมของการ์ด: บิต 0 = มีหน้านี้
pub const OWN_PTE: u64 = 0b11; // ตารางของแต่ละงาน: มี + เขียนได้

// ---------- ภาพของงาน ----------

#[derive(Clone, Copy)]
pub struct Job {
    pub engine: u32,
    pub ring: u32,   // ที่อยู่ในตารางรวม
    pub ring_size: u32,
    pub tail: u32,
    pub tables: u64, // ที่อยู่จริงของตารางหน้าชั้นบนสุด (PML4)
}

const NOOP: u32 = 0;
const BATCH_END: u32 = 0x0A << 23;

// หน้า "รีจิสเตอร์" ของ context (หน้าที่สองของก้อน): เป็นคำสั่งโหลดรีจิสเตอร์เรียงกันตามลำดับที่ฮาร์ดแวร์กำหนด
pub fn state(job: &Job) -> Vec<u32> {
    let e = job.engine;
    let mut out: Vec<u32> = Vec::with_capacity(PAGE / 4);
    let load = |out: &mut Vec<u32>, posted: bool, pairs: &[(u32, u32)]| {
        out.push(0x22 << 23 | (posted as u32) << 12 | (pairs.len() as u32 * 2 - 1));
        for &(register, value) in pairs {
            out.push(e + register);
            out.push(value);
        }
    };
    let skip = |out: &mut Vec<u32>, count: usize| out.extend(core::iter::repeat_n(NOOP, count));

    skip(&mut out, 1);
    // ไม่สลับงานเองกลางทาง (บิต 3) และไม่โหลดสถานะ 3D เก่า (บิต 0) เพราะงานใหม่ยังไม่มีของเก่า
    let control = on(1 << 3) | on(1) | off(1 << 2 | 1 << 1);
    load(&mut out, true, &[
        (0x244, control), (0x34, 0), (0x30, job.tail), (0x38, job.ring), (0x3C, (job.ring_size - PAGE as u32) | 1), (0x168, 0), (0x140, 0),
        (0x110, 0), (0x11C, 0), (0x114, 0), (0x118, 0), (0x1C0, 0), (0x1C4, 0), (0x1C8, 0),
    ]);
    skip(&mut out, 3);
    load(&mut out, true, &[
        (0x3A8, 0), (0x28C, 0), (0x288, 0), (0x284, 0), (0x280, 0), (0x27C, 0), (0x278, 0), (0x274, (job.tables >> 32) as u32), (0x270, job.tables as u32),
    ]);
    skip(&mut out, 13);
    if e == RENDER { load(&mut out, false, &[(0xC8, 0)]) } else { load(&mut out, true, &[(0x200, 0)]) }
    skip(&mut out, 13);
    let mut rest: Vec<(u32, u32)> = [0x28, 0x9C, 0xC0, 0x178, 0x17C, 0x358, 0x170, 0x150, 0x154, 0x158, 0x41C].into_iter().chain((0x600..=0x67C).step_by(4)).chain([0x68]).map(|r| (r, 0)).collect();
    rest[1].1 = off(STOP_RING);
    load(&mut out, true, &rest);
    out.resize(out.len().max(176), NOOP);
    out.push(BATCH_END);
    out.resize(PAGE / 4, NOOP);
    out
}

// คำบอกการ์ดว่าให้ทำงานไหน: ที่อยู่ของ context + ใช้ได้ + ตารางหน้าสี่ชั้น + สิทธิ์เต็ม, 32 บิตบน = หมายเลขงาน
pub fn descriptor(context: u32, id: u32) -> u64 {
    (id as u64) << 32 | (context | 1 << 8 | 3 << 3 | 1) as u64
}

// ---------- คำสั่ง ----------

// ระบายสี่เหลี่ยม: กว้าง/สูงเป็นจุด, pitch เป็นไบต์, at = ที่อยู่ในตารางหน้าของงาน
pub fn fill(at: u64, pitch: u32, width: u32, height: u32, color: u32) -> [u32; 7] {
    [2 << 29 | 0x50 << 22 | 3 << 20 | 5, 3 << 24 | 0xF0 << 16 | pitch, 0, height << 16 | width, at as u32, (at >> 32) as u32, color]
}

// ทำของก่อนหน้าให้เสร็จจริง แล้วเขียน value ลงที่อยู่ในตารางรวม: เราดูเลขนี้เพื่อรู้ว่างานเสร็จ
pub fn done_blt(at: u32, value: u32) -> [u32; 4] {
    [0x26 << 23 | 1 << 14 | 2, at | 1 << 2, 0, value]
}

pub fn done_render(at: u32, value: u32) -> [u32; 6] {
    const FLUSH: u32 = 1 << 12 | 1 << 7 | 1 << 5 | 1; // สี, ทุกชนิด, ข้อมูล, ความลึก
    [3 << 29 | 3 << 27 | 2 << 24 | 4, FLUSH | 1 << 20 | 1 << 14 | 1 << 24, at, 0, value, 0]
}
