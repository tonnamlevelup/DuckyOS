// wifi_speed.rs — ความเร็วของ Wi-Fi ในภาษาของการ์ด Intel: ตาราง 802.11a/g/n/ac และลำดับการส่งซ้ำ
//
// ไม่พึ่งเคอร์เนล: ตรวจกับตัวเลขในมาตรฐานตอนทดสอบบน Windows (tools/wifitest) ห้ามตรวจตอนเปิดการ์ด
// (เคยตรวจตอนเปิดแล้วเลขที่คาดไว้ปัดเศษผิดไป 1: Wi-Fi บน Dell ใช้ไม่ได้ตั้งแต่ test 12 ถึง 15 และ QEMU มองไม่เห็น)
use crate::wlan::Fast;
use alloc::vec::Vec;

// ความเร็ว 6 9 12 18 24 36 48 54 Mbps (บิต 14 = เสา A)
pub const SPEEDS: [u32; 8] = [13, 15, 5, 7, 9, 11, 1, 3];
pub const ANTENNA: u32 = 1 << 14;

pub fn wide_code(width: u8) -> u32 {
    match width {
        80 => 2,
        40 => 1,
        _ => 0,
    }
}

// ความเร็วของ 802.11n/ac หน่วย 0.1 Mbps
pub fn speed_of(width: u8, streams: u8, mcs: u8, short: bool) -> u32 {
    const ONE: [u32; 10] = [585, 1170, 1755, 2340, 3510, 4680, 5265, 5850, 7020, 7800]; // 20 MHz สายเดียว คูณ 9 ไว้ (MCS 9 = 86.67 ไม่ลงตัว)
    // จำนวนคลื่นย่อยที่ขนข้อมูล: 52, 108, 234
    let wide = ONE[mcs.min(9) as usize] * streams as u32 * [52, 108, 234][wide_code(width) as usize];
    if short { wide * 10 / (52 * 81) } else { wide / (52 * 9) }
}

// ทุกแบบที่เราเตอร์รับได้ เรียงจากช้าไปเร็ว ตัวที่ใช้สองสายแต่ไม่เร็วกว่าสายเดียวตัดทิ้ง (สายเดียวทนกว่า)
pub fn ladder(f: &Fast) -> Vec<(u8, u8)> {
    let mut all: Vec<(u32, u8, u8)> = Vec::new();
    for (i, best) in f.best.iter().enumerate() {
        let streams = i as u8 + 1;
        for mcs in 0..=best.unwrap_or(0) {
            if best.is_some() && !(mcs == 9 && f.width == 20) {
                all.push((speed_of(f.width, streams, mcs, false), streams, mcs));
            }
        }
    }
    all.sort();
    let mut out: Vec<(u32, u8, u8)> = Vec::new();
    for a in all {
        if out.last().is_none_or(|l| a.0 > l.0) {
            out.push(a);
        }
    }
    out.into_iter().map(|(_, s, m)| (s, m)).collect()
}

// ลำดับที่การ์ดใช้ส่งซ้ำ 16 ครั้ง: เต็มความกว้างก่อน แล้วแคบลง แล้วช้าลง ท้ายสุดคือแบบเก่าที่ช้าสุด
// คืนตำแหน่งที่เลิกใช้สองสายด้วย
pub fn rate_list(f: &Fast, (streams, mcs): (u8, u8), slowest: u32) -> ([u32; 16], u8) {
    let mut out = [slowest | ANTENNA; 16];
    let mut mcs = mcs as i32;
    let mut end = 16;
    for (i, o) in out.iter_mut().enumerate() {
        if mcs < 0 {
            end = i;
            break;
        }
        let width = match (f.width, i) {
            (80, 0..=1) => 80,
            (80, 2..=3) | (40, 0..=1) => 40,
            _ => 20,
        };
        let m = if width == 20 { mcs.min(8) } else { mcs } as u32;
        let shape = if f.ac { 1 << 26 | (streams as u32 - 1) << 4 | m } else { 1 << 8 | (streams as u32 - 1) << 3 | m };
        let both = if streams > 1 { 3 << 14 } else { ANTENNA };
        let ask = if width > 20 { 1 << 30 } else { 0 }; // ช่องกว้าง: ขอจองก่อน (RTS) เพื่อนบ้านในช่องข้าง ๆ จะได้หลบ
        *o = shape | both | ask | wide_code(width) << 11 | if f.short && width == f.width { 1 << 13 } else { 0 };
        if width == 20 {
            mcs -= 1;
        }
    }
    (out, if streams > 1 { end as u8 } else { 0 })
}
