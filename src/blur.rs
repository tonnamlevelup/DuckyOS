// blur.rs — พื้นหลังแบบเบลอของหน้าใส่รหัส (ผู้ใช้ส่งภาพตัวอย่างมา 2026-12-28)
//
// แนวคิด:
// - เบลอทั้งจอตรง ๆ ช้า: ย่อเหลือ 1/8 ก่อน (แต่ละจุด = เฉลี่ย 64 จุด) เบลอภาพเล็ก แล้วขยายกลับแบบไล่สี ตาแยกไม่ออก
// - ทำครั้งเดียวในงานเบื้องหลัง "blur" ตอนหน้าจอเพิ่งล็อก กว่าผู้ใช้จะปัดขึ้นก็เสร็จแล้ว ปลดล็อก = คืนแรม
// - หรี่ให้ตัวหนังสือสีขาวอ่านออกบนทุกภาพ: ภาพยิ่งสว่างยิ่งหรี่มาก
// - พื้นหลังเปลี่ยน (คนล็อกอินเปลี่ยน) = ทิ้งภาพเก่าทันที รูปของคนหนึ่งห้ามโผล่ให้อีกคน

use crate::gfx::{Canvas, PixelFormat, Rect, Rgb};
use crate::spin::SpinLock;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

const SMALL: usize = 8; // ย่อกี่เท่า
const REACH: usize = 4; // เบลอไกลกี่จุดของภาพเล็ก (ทำสามรอบ = นุ่มแบบระฆังคว่ำ)
const BRIGHT: u32 = 134; // ความสว่างเฉลี่ยไม่เกินนี้ (0-255)

// พื้นหลังไหน, ขนาดจอ, ภาพรุ่นที่เท่าไร
type Key = (usize, (usize, usize), u32);

struct State {
    key: Option<Key>,
    picture: Option<Arc<Vec<u32>>>,
}

static STATE: SpinLock<State> = SpinLock::new(State { key: None, picture: None });

pub fn picture() -> Option<Arc<Vec<u32>>> {
    STATE.lock().picture.clone()
}

pub fn forget() {
    let mut s = STATE.lock();
    s.key = None;
    let old = s.picture.take();
    drop(s);
    drop(old); // คืนแรมหลังปล่อยกุญแจ
}

// เรียกเป็นระยะขณะอยู่หน้าล็อก
pub fn want(key: Key, format: PixelFormat) {
    let mut s = STATE.lock();
    if s.key == Some(key) {
        return;
    }
    s.key = Some(key);
    let old = s.picture.take();
    drop(s);
    drop(old);
    let (w, h) = key.1;
    if crate::heap::free_bytes() < w * h * 8 + (48 << 20) || w < 64 || h < 64 {
        return; // แรมน้อย: หน้าใส่รหัสใช้พื้นหลังเดิมแบบหรี่แทน
    }
    let made = crate::tasks::spawn("blur", false, move || {
        let picture = make(key.0, w, h, format);
        let mut s = STATE.lock();
        if s.key == Some(key) {
            s.picture = Some(Arc::new(picture));
            drop(s);
            READY.store(true, core::sync::atomic::Ordering::Release);
        }
        String::new()
    });
    if let Some(task) = made {
        crate::tasks::release(task);
    }
}

static READY: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

// เพิ่งทำเสร็จ: ต้องวาดใหม่
pub fn news() -> bool {
    READY.swap(false, core::sync::atomic::Ordering::AcqRel)
}

fn make(index: usize, w: usize, h: usize, format: PixelFormat) -> Vec<u32> {
    let plain = PixelFormat { red_shift: 16, green_shift: 8, blue_shift: 0 };
    let mut full = alloc::vec![0u32; w * h];
    crate::wallpaper::draw(&mut Canvas::new(&mut full, w, h, w, plain), index, Rect::new(0, 0, w as i32, h as i32));

    // ย่อ: ช่องละ 8 x 8 จุด ค่าเก็บละเอียดกว่า 8 บิต (x 64) ภาพไล่สีจะได้ไม่เป็นริ้ว
    let (sw, sh) = (w.div_ceil(SMALL), h.div_ceil(SMALL));
    let mut small = alloc::vec![[0u32; 3]; sw * sh];
    for (i, out) in small.iter_mut().enumerate() {
        let (x, y) = (i % sw * SMALL, i / sw * SMALL);
        let (x1, y1) = ((x + SMALL).min(w), (y + SMALL).min(h));
        for row in y..y1 {
            for p in &full[row * w + x..row * w + x1] {
                for (k, o) in out.iter_mut().enumerate() {
                    *o += p >> (16 - 8 * k) & 255;
                }
            }
        }
        let n = ((x1 - x) * (y1 - y)) as u32;
        *out = out.map(|v| v * 64 / n);
    }
    for _ in 0..3 {
        smear(&mut small, sw, sh, 1, sw);
        smear(&mut small, sh, sw, sw, 1);
    }

    // ภาพสว่าง: คูณสีด้วยตัวมันเองก่อน (แบบแว่นกันแดดสีเดียวกับภาพ) ครีมกลายเป็นส้ม ไม่ใช่น้ำตาลหม่น แล้วค่อยหรี่เท่าที่ยังขาด
    let light = |c: &[u32; 3]| (c[0] * 77 + c[1] * 151 + c[2] * 28) / 256;
    let average = |all: &[[u32; 3]]| (all.iter().map(|c| light(c) as u64).sum::<u64>() / all.len() as u64 / 64) as u32;
    if average(&small) > BRIGHT {
        const TOP: u32 = 255 * 64;
        for c in &mut small {
            *c = c.map(|v| (v * v / TOP * 2 + v) / 3);
        }
    }
    let keep = (BRIGHT * 256 / average(&small).max(1)).min(218); // จาก 256: มืดอยู่แล้วก็ยังหรี่ลงนิดหนึ่ง
    for c in &mut small {
        *c = c.map(|v| v * keep / 256);
    }

    // ขยายกลับ: เฉลี่ยสี่จุดรอบ ๆ ตามระยะ
    let place = |v: usize, most: usize| {
        let at = (v * 2 + 1).saturating_sub(SMALL); // ครึ่งจุดของภาพใหญ่ นับจากกลางช่องแรก
        let (cell, rest) = (at / (2 * SMALL), at % (2 * SMALL));
        (cell.min(most - 1), (cell + 1).min(most - 1), rest as u32 * 128 / SMALL as u32)
    };
    let across: Vec<_> = (0..w).map(|x| place(x, sw)).collect();
    let mut line = alloc::vec![[0u32; 3]; sw];
    for (y, row) in full.chunks_exact_mut(w).enumerate() {
        let (a, b, t) = place(y, sh);
        for (x, l) in line.iter_mut().enumerate() {
            let (up, down) = (small[a * sw + x], small[b * sw + x]);
            *l = core::array::from_fn(|k| (up[k] * (256 - t) + down[k] * t) / 256);
        }
        for (x, (p, &(a, b, t))) in row.iter_mut().zip(&across).enumerate() {
            // เศษที่เหลือจาก 1/64 กระจายเป็นลายละเอียด (dither) แทนการปัดทิ้ง: ไม่เห็นเป็นชั้นสี
            let grain = ((x * 5 + y * 3) % 8 * 8 + 4) as u32;
            let c: [u8; 3] = core::array::from_fn(|k| (((line[a][k] * (256 - t) + line[b][k] * t) / 256 + grain) / 64).min(255) as u8);
            *p = format.encode(Rgb(c[0], c[1], c[2]));
        }
    }
    full
}

// เฉลี่ยกับเพื่อนบ้านตามแนวเดียว: lines แถว แถวละ count จุด ห่างกัน step (ผลรวมเลื่อน: เร็วเท่าเดิมไม่ว่าเบลอไกลแค่ไหน)
fn smear(cells: &mut [[u32; 3]], count: usize, lines: usize, step: usize, next: usize) {
    let mut old = alloc::vec![[0u32; 3]; count];
    for l in 0..lines {
        for (i, o) in old.iter_mut().enumerate() {
            *o = cells[l * next + i * step];
        }
        let at = |i: isize| old[i.clamp(0, count as isize - 1) as usize];
        let mut sum = [0u32; 3];
        for i in -(REACH as isize)..=REACH as isize {
            for (s, v) in sum.iter_mut().zip(at(i)) {
                *s += v;
            }
        }
        for i in 0..count as isize {
            cells[l * next + i as usize * step] = sum.map(|v| v / (2 * REACH as u32 + 1));
            let (gone, new) = (at(i - REACH as isize), at(i + REACH as isize + 1));
            for k in 0..3 {
                sum[k] = sum[k] + new[k] - gone[k];
            }
        }
    }
}
