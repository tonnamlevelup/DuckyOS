// intel_commands.rs — ภาษาของการ์ดจอ Intel รุ่นที่ 9 (Core รุ่นที่ 6-7): เลขรีจิสเตอร์ คำสั่ง และ "ภาพของงาน" (context)
//
// ไม่พึ่งเคอร์เนลและไม่แตะเครื่อง: ประกอบตัวเลขอย่างเดียว ทดสอบบน Windows ได้ (tools/gputest)
// แนวคิด:
// - การ์ดมีหลายเครื่องยนต์ (engine) ทำงานคนละอย่าง: BLT = ก๊อป/ระบายสี่เหลี่ยม, RENDER = 3D
// - งานหนึ่งงาน = context: ก้อนหน่วยความจำที่เก็บรีจิสเตอร์ของเครื่องยนต์ไว้ เหมือน context ของ CPU ตอนสลับงาน
//   เราเตรียมภาพนั้นไว้ (คำสั่งอยู่ที่ไหน ตารางหน้าอันไหน) แล้วบอกการ์ดว่า "ทำงานนี้" (execlist) การ์ดโหลดเอง ทำเอง จบแล้วเก็บเอง
// - คำสั่งวางเรียงใน ring: วงแหวนหน่วยความจำ การ์ดอ่านจาก head ไปถึง tail
//
// เลขรีจิสเตอร์ ค่าแก้บั๊ก สถานะเริ่มต้น และผังของ context มาจากไดรเวอร์ i915 ของ Linux 5.10 (Copyright Intel Corporation, ใบอนุญาต MIT:
// ข้อความเต็มใน third_party/i915/LICENSE) และเอกสาร Intel Graphics PRM ของ Kaby Lake

use alloc::vec::Vec;

pub const PAGE: usize = 4096;
pub const RENDER: u32 = 0x2000;

// รีจิสเตอร์ของเครื่องยนต์: บวกกับ RENDER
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
    pub power: u32,  // ขอหน่วยคำนวณกี่หน่วย (all_units)
    pub at_switch: Option<(u32, u32)>, // คำสั่งที่ต้องทำทุกครั้งที่สลับมางานนี้: (ที่อยู่ในตารางรวม, กี่ไบต์)
}

// ช่องในหน้ารีจิสเตอร์ของ context ที่เราเขียนใหม่ก่อนส่งงานแต่ละครั้ง (ลำดับของคำ 32 บิต)
pub const STATE_CONTROL: usize = 0x03;
pub const STATE_HEAD: usize = 0x05;
pub const STATE_TAIL: usize = 0x07;
pub const STATE_RING: usize = 0x09;
pub const STATE_TABLES: (usize, usize) = (0x33, 0x31); // ครึ่งล่าง, ครึ่งบน
pub const KEEP_STATE: u32 = on(1 << 3) | off(1 | 1 << 1 | 1 << 2); // เคยทำงานแล้ว: โหลดสถานะเดิมกลับมา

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
        (0x110, 0), (0x11C, 0), (0x114, 0), (0x118, 0), (0x1C0, 0),
        (0x1C4, job.at_switch.map_or(0, |(at, size)| at | size / 64)), (0x1C8, if job.at_switch.is_some() { 0x26 << 6 } else { 0 }),
    ]);
    skip(&mut out, 3);
    load(&mut out, true, &[
        (0x3A8, 0), (0x28C, 0), (0x288, 0), (0x284, 0), (0x280, 0), (0x27C, 0), (0x278, 0), (0x274, (job.tables >> 32) as u32), (0x270, job.tables as u32),
    ]);
    skip(&mut out, 13);
    if e == RENDER { load(&mut out, false, &[(0xC8, job.power)]) } else { load(&mut out, true, &[(0x200, 0)]) }
    skip(&mut out, 13);
    let mut rest: Vec<(u32, u32)> = [0x28, 0x9C, 0xC0, 0x178, 0x17C, 0x358, 0x170, 0x150, 0x154, 0x158, 0x41C].into_iter().chain((0x600..=0x67C).step_by(4)).chain([0x68]).map(|r| (r, 0)).collect();
    rest[1].1 = off(STOP_RING);
    load(&mut out, true, &rest);
    out.resize(out.len().max(176), NOOP);
    out.push(BATCH_END);
    out.resize(PAGE / 4, NOOP);
    out
}

// ขอให้เปิดหน่วยคำนวณครบทุกตัวของทุกส่วนย่อย (ไม่ขอ = การ์ดอาจเปิดไว้แค่บางส่วน)
pub fn all_units(per_part: u32) -> u32 {
    1 << 31 | per_part.min(15) << 4 | per_part.min(15)
}

// คำบอกการ์ดว่าให้ทำงานไหน: ที่อยู่ของ context + ใช้ได้ + ตารางหน้าสี่ชั้น + สิทธิ์เต็ม, 32 บิตบน = หมายเลขงาน
pub fn descriptor(context: u32, id: u32) -> u64 {
    (id as u64) << 32 | (context | 1 << 8 | 3 << 3 | 1) as u64
}

// ---------- คำสั่ง ----------

// PIPE_CONTROL: จุดนัดพบของท่อ 3D (รอ/ล้าง cache แล้วเขียนค่าได้หนึ่งค่า)
const FLUSH_DEPTH: u32 = 1;
const FORGET_STATE: u32 = 1 << 2;
const FORGET_CONSTANTS: u32 = 1 << 3;
const FORGET_VERTICES: u32 = 1 << 4;
const FLUSH_DATA: u32 = 1 << 5;
const FLUSH_ALL: u32 = 1 << 7;
const FORGET_TEXTURES: u32 = 1 << 10;
const FORGET_PROGRAMS: u32 = 1 << 11;
const FLUSH_COLOR: u32 = 1 << 12;
pub const WRITE_VALUE: u32 = 1 << 14;
const FORGET_ADDRESSES: u32 = 1 << 18;
const STALL: u32 = 1 << 20;
pub const IN_REPORT: u32 = 1 << 21; // ที่อยู่ = ระยะในหน้าแรกของ context
pub const IN_GLOBAL: u32 = 1 << 24;
const FLUSH_L3: u32 = 1 << 27;
const SPARE: u32 = 0x34 * 4; // ช่องในหน้าแรกของ context ที่ไม่มีใครอ่าน

const FORGET: u32 = STALL | FORGET_ADDRESSES | FORGET_PROGRAMS | FORGET_TEXTURES | FORGET_VERTICES | FORGET_CONSTANTS | FORGET_STATE | WRITE_VALUE | IN_REPORT;
const FLUSH: u32 = FLUSH_COLOR | FLUSH_DEPTH | FLUSH_DATA | FLUSH_ALL;

fn pipe(flags: u32, at: u32, value: u32) -> [u32; 6] {
    [3 << 29 | 3 << 27 | 2 << 24 | 4, flags, at, 0, value, 0]
}

const SWITCHING_OFF: u32 = 0x08 << 23; // MI_ARB_ON_OFF: ห้าม/ให้การ์ดสลับงานตรงนี้
const SWITCHING_ON: u32 = SWITCHING_OFF | 1;
const MAY_SWITCH: u32 = 0x05 << 23;

fn load(out: &mut Vec<u32>, pairs: &[(u32, u32)]) {
    out.push(0x22 << 23 | (pairs.len() as u32 * 2 - 1));
    pairs.iter().for_each(|&(register, value)| out.extend([register, value]));
    out.push(NOOP);
}

// ไปทำรายการคำสั่งที่อื่นแล้วกลับมา own = ที่อยู่ในตารางหน้าของงาน (สิทธิ์ต่ำ: แตะรีจิสเตอร์ได้เฉพาะที่อนุญาต)
fn call(out: &mut Vec<u32>, at: u64, own: bool) {
    out.extend([SWITCHING_ON, 0x31 << 23 | (own as u32) << 8 | 1, at as u32, (at >> 32) as u32, SWITCHING_OFF, NOOP]);
}

// งานหนึ่งงานใน ring: ลืม cache เก่า → ทำรายการคำสั่งของโปรแกรม → ล้าง cache ลง RAM → เขียน ticket
pub fn job(out: &mut Vec<u32>, batch: u64, report: u32, ticket: u32) {
    out.extend(pipe(0, 0, 0)); // รุ่นที่ 9: ต้องมีอันเปล่าก่อนสั่งลืมจุดยอด
    out.extend(pipe(FORGET, SPARE, 0));
    call(out, batch, true);
    out.extend(pipe(FLUSH_COLOR | FLUSH_DEPTH | FLUSH_DATA, 0, 0));
    out.extend(pipe(FLUSH_ALL | STALL | WRITE_VALUE | IN_GLOBAL, report, ticket));
    out.extend([SWITCHING_ON, MAY_SWITCH]);
    if out.len() % 2 == 1 {
        out.push(NOOP);
    }
}

// ก่อนงานแรกของ context: ค่าแก้บั๊กของฮาร์ดแวร์ แล้วสถานะ 3D เริ่มต้น (blank = ที่อยู่ของ blank_state ในตารางรวม)
pub fn first_job(out: &mut Vec<u32>, fixes: &[(u32, u32)], blank: u32) {
    let settle = |out: &mut Vec<u32>| {
        out.extend(pipe(0, 0, 0));
        out.extend(pipe(FORGET | FLUSH, SPARE, 0));
    };
    settle(out);
    load(out, fixes);
    settle(out);
    call(out, blank as u64, false);
}

// คำสั่งที่การ์ดทำทุกครั้งที่สลับมา context นี้ (indirect context): spare = ที่จดชั่วคราว 4 ไบต์ในตารางรวม
pub fn at_switch(spare: u32) -> Vec<u32> {
    const L3: u32 = 0xB118;
    let mut out = alloc::vec![SWITCHING_OFF, 0x24 << 23 | 1 << 22 | 2, L3, spare, 0, 0x22 << 23 | 1, L3, 0x4040_0000 | 1 << 21];
    out.extend(pipe(STALL | FLUSH_DATA, 0, 0));
    out.extend([0x29 << 23 | 1 << 22 | 2, L3, spare, 0]);
    out.extend(pipe(FLUSH_L3 | IN_REPORT | STALL | WRITE_VALUE, SPARE, 0));
    load(&mut out, &[(0x7014, off(1 << 12)), (0x2088, on(1 << 1)), (0x2090, on(1 << 12))]);
    out.push(SWITCHING_ON);
    out.resize(out.len().next_multiple_of(16), NOOP);
    out
}

// ---------- ค่าแก้บั๊กของฮาร์ดแวร์ (workaround) ----------

// ของแต่ละ context newer = Core รุ่นที่ 7, small_part = ส่วนย่อยที่มีหน่วยคำนวณ 7 หน่วยแทน 8 (ถ้ามีอันเดียว)
pub fn context_fixes(newer: bool, small_part: Option<u32>) -> Vec<(u32, u32)> {
    let mut out = alloc::vec![
        (0x7014, on(1 << 13 | if newer { 1 << 8 } else { 0 })), (0xE194, on(1 << 8 | 1 << 4 | 1 << 2)), (0xE4F0, on(1 << 15 | 1 << 8)),
        (0x7004, on(1 << 6 | 1 << 1)), (0xE188, off(1 << 3)), (0x7300, on(1 << 5 | 1 << 15 | 1 << 4)), (0xE184, on(1 << 1)), (0xE180, on(1 << 13)),
        (0x2580, off(0b111) | 1 << 2),
    ];
    if newer {
        out.push((0xE100, on(1 << 4)));
    } else if let Some(part) = small_part {
        out.push((0x7008, off(0b11_1111) | 3 - part.min(3)));
    }
    out
}

// ของทั้งการ์ด: (รีจิสเตอร์, บิตที่ต้องเปิดเพิ่ม)
pub const CARD_FIXES: [(u32, u32); 4] = [(0x4090, 1 << 8 | 1 << 25), (0x4DDC, 1 << 31 | 1 << 27), (0x940C, 1 << 14), (0x4AB0, 1 << 18)];
pub const RENDER_FIXES: [(u32, u32); 3] = [(0xB004, 1 << 7), (0xB11C, 1 << 2), (0xB118, 1 << 21)];
pub const RENDER_MASKED: [(u32, u32); 2] = [(0x20E0, on(1 << 14)), (0x20D4, on(1 << 2))];
// รีจิสเตอร์ที่รายการคำสั่งของโปรแกรมตั้งเองได้ (นอกจากนี้การ์ดไม่ทำให้) ช่องที่เหลือชี้ไปที่ที่เขียนแล้วไม่เกิดอะไร
pub const ALLOWED: [u32; 5] = [0x2248, 0x2580, 0x7304, 0x7014, 0xB118];
pub const ALLOW: u32 = 0x4D0;
pub const ALLOW_SLOTS: u32 = 12;
pub const NOTHING: u32 = 0x94;

// ตารางชนิดของ cache ที่ Mesa เลือกด้วยลำดับ (MOCS): 0 = ไม่ใช้, 1 = ตามตารางหน้า, 2 = ใช้เต็มที่
pub const CACHE_KINDS: u32 = 0xC800;
pub const L3_KINDS: u32 = 0xB020;
pub fn cache_kind(index: u32) -> u32 {
    match index { 0 => 0x09, 2 => 0x3B, 63 => 0x37, _ => 0x38 }
}
pub fn l3_kinds(pair: u32) -> u32 {
    let one = |i: u32| if matches!(i, 0 | 63) { 0x10 } else { 0x30 };
    one(pair * 2) | one(pair * 2 + 1) << 16
}

pub const FORGET_RENDER: u32 = 0x4260; // ลืมที่อยู่ที่จำไว้ (TLB): เขียน 1 แล้วรอจนเป็น 0
pub const POWER_DOWN: u32 = 0xA090; // RC6: การ์ดดับตัวเองเมื่อว่าง
pub const POWER_STATE: u32 = 0xA094;
pub const POWER_PARTS: u32 = 0xA210;
pub const SPEED_ASK: u32 = 0xA008;
pub const SPEED_MODE: u32 = 0xA024;
pub const SPEED_MODE_VALUE: u32 = 1 << 11 | 2 << 9 | 1 << 8 | 1 << 7 | 2 << 3 | 2;
pub const SPEED_LIMIT: u32 = 0xA014;
pub const SPEED_VIDEO: u32 = 0xA00C;
pub const EU_OFF: u32 = 0x9134;
pub const TIMESTAMP: u32 = 0x358;
pub const EMR: u32 = 0xB4;
pub const WENT_IDLE: u32 = 1 << 3; // ในบันทึก CSB

// สถานะ 3D เริ่มต้น (gen9_null_state ของ i915): ทุกคำที่ไม่ใช่ศูนย์ (ลำดับ, ค่า) และช่องที่ต้องบวกที่อยู่ของตัวมันเอง
const BLANK_WORDS: usize = 960;
const BLANK_MOVES: [usize; 4] = [0x1EA, 0x1ED, 0x1EF, 0x1F3];
const BLANK: &[(u16, u32)] = &[
    (0x0, 0x7A00_0004), (0x1, 0x0100_0000), (0x6, 0x6904_0300), (0x7, 0x7814_0000), (0x8, 0x0400_0000), (0x9, 0x7820_000A), (0xC, 0x8000_0000), (0x15, 0x7813_0002),
    (0x18, 0x0200_1808), (0x19, 0x781F_0004), (0x1F, 0x7851_0009), (0x2A, 0x7810_0007), (0x2D, 0x0001_0000), (0x33, 0x781B_0007), (0x3A, 0x0000_0800), (0x3C, 0x7811_0008),
    (0x46, 0x781E_0003), (0x4B, 0x781D_0009), (0x56, 0x7812_0002), (0x5A, 0x7850_0003), (0x5F, 0x781C_0002), (0x63, 0x780C_0000), (0x65, 0x7852_0003), (0x6A, 0x7830_0000),
    (0x6B, 0x0801_0040), (0x6C, 0x7831_0000), (0x6D, 0x1E00_0000), (0x6E, 0x7832_0000), (0x6F, 0x1E00_0000), (0x70, 0x7833_0000), (0x71, 0x1E00_0000), (0x72, 0x7919_0002),
    (0x76, 0x791A_0002), (0x7A, 0x791B_0002), (0x7E, 0x7912_0000), (0x80, 0x7913_0000), (0x82, 0x7914_0000), (0x84, 0x7915_0000), (0x86, 0x7916_0000), (0x88, 0x7815_0009),
    (0x93, 0x7819_0009), (0x9E, 0x781A_0009), (0xA9, 0x7816_0009), (0xB4, 0x7817_0009), (0xBF, 0x7849_0001), (0xC2, 0x784A_0000), (0xC4, 0x784B_0000), (0xC5, 0x0000_0004),
    (0xC6, 0x7917_0101), (0xC8, 0x0000_0080), (0x1C9, 0x7918_0006), (0x1D1, 0x7918_0006), (0x1D2, 0x2000_0000), (0x1D9, 0x7918_0006), (0x1DA, 0x4000_0000), (0x1E1, 0x7918_0006),
    (0x1E2, 0x6000_0000), (0x1E9, 0x6101_0011), (0x1EA, 0x0000_0001), (0x1ED, 0x0000_0001), (0x1EF, 0x0000_0001), (0x1F1, 0x0000_0001), (0x1F3, 0x0000_0001), (0x1F5, 0x0000_1001),
    (0x1F6, 0x0000_1001), (0x1F7, 0x0000_0001), (0x1F8, 0x0000_1001), (0x1FC, 0x6102_0001), (0x1FF, 0x7900_0002), (0x203, 0x7805_0006), (0x20B, 0x7904_0002), (0x20F, 0x7904_0002),
    (0x210, 0x4000_0000), (0x213, 0x7904_0002), (0x214, 0x8000_0000), (0x217, 0x7904_0002), (0x218, 0xC000_0000), (0x21B, 0x7908_0001), (0x21E, 0x790A_0001), (0x221, 0x7806_0003),
    (0x226, 0x7807_0003), (0x22B, 0x7804_0001), (0x22E, 0x7911_0000), (0x230, 0x780D_0000), (0x232, 0x7906_0000), (0x234, 0x7907_001F), (0x255, 0x7902_000F), (0x266, 0x790C_000F),
    (0x277, 0x780A_0003), (0x27C, 0x7808_0083), (0x27D, 0x0000_4000), (0x281, 0x0400_4000), (0x285, 0x0800_4000), (0x289, 0x0C00_4000), (0x28D, 0x1000_4000), (0x291, 0x1400_4000),
    (0x295, 0x1800_4000), (0x299, 0x1C00_4000), (0x29D, 0x2000_4000), (0x2A1, 0x2400_4000), (0x2A5, 0x2800_4000), (0x2A9, 0x2C00_4000), (0x2AD, 0x3000_4000), (0x2B1, 0x3400_4000),
    (0x2B5, 0x3800_4000), (0x2B9, 0x3C00_4000), (0x2BD, 0x4000_4000), (0x2C1, 0x4400_4000), (0x2C5, 0x4800_4000), (0x2C9, 0x4C00_4000), (0x2CD, 0x5000_4000), (0x2D1, 0x5400_4000),
    (0x2D5, 0x5800_4000), (0x2D9, 0x5C00_4000), (0x2DD, 0x6000_4000), (0x2E1, 0x6400_4000), (0x2E5, 0x6800_4000), (0x2E9, 0x6C00_4000), (0x2ED, 0x7000_4000), (0x2F1, 0x7400_4000),
    (0x2F5, 0x7800_4000), (0x2F9, 0x7C00_4000), (0x2FD, 0x8000_4000), (0x301, 0x7809_0043), (0x302, 0x0200_0000), (0x303, 0x2222_0000), (0x346, 0x7855_0003), (0x347, 0x0000_000F),
    (0x34B, 0x680B_0001), (0x34C, 0x780E_0000), (0x34D, 0x0000_0E01), (0x34E, 0x7824_0000), (0x34F, 0x0000_0E41), (0x350, 0x784F_0000), (0x351, 0x8000_0100), (0x352, 0x784D_0000),
    (0x353, 0x4000_0000), (0x354, 0x782B_0000), (0x356, 0x782C_0000), (0x358, 0x782D_0000), (0x35A, 0x782E_0000), (0x35C, 0x782F_0000), (0x35E, 0x780F_0000), (0x360, 0x7823_0000),
    (0x361, 0x0000_0EA0), (0x362, 0x7821_0000), (0x363, 0x0000_0EC0), (0x364, 0x7826_0000), (0x366, 0x7827_0000), (0x368, 0x7828_0000), (0x36A, 0x7829_0000), (0x36C, 0x782A_0000),
    (0x36E, 0x7B00_0005), (0x36F, 0x0000_0004), (0x370, 0x0000_0001), (0x372, 0x0000_0001), (0x375, 0x0500_0000), (0x382, 0x3F80_0000), (0x383, 0x3F80_0000), (0x384, 0x3F80_0000),
    (0x385, 0x3F80_0000),
];

pub fn blank_state(at: u32) -> Vec<u32> {
    let mut out = alloc::vec![NOOP; BLANK_WORDS];
    BLANK.iter().for_each(|&(i, v)| out[i as usize] = v);
    BLANK_MOVES.iter().for_each(|&i| out[i] += at);
    out
}
