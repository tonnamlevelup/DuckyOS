// theme.rs — สีชุดเดียวที่ทุกแอปใช้ร่วมกัน (ทั้งในเคอร์เนลและใน user/) อยากเปลี่ยนโทนทั้งระบบแก้ที่นี่ที่เดียว
//
// แนวคิด: สีหนึ่งชื่อมีสองค่า คือธีมมืดกับธีมสว่าง (Tone) ตอนวาดเรียก .now() จะได้ค่าของธีมที่ใช้อยู่
// สลับธีม = เปลี่ยน LIGHT ตัวเดียวแล้ววาดใหม่ทั้งจอ

use crate::gfx::Rgb;
use core::sync::atomic::{AtomicBool, Ordering};

static LIGHT: AtomicBool = AtomicBool::new(false);
static DUCK: AtomicBool = AtomicBool::new(false); // หน้าตาแบบ Ducky (ครีมกับส้ม) แทนแบบเดิม (เทากับน้ำเงิน)

pub fn light() -> bool {
    LIGHT.load(Ordering::Relaxed)
}

pub fn set(light: bool) {
    LIGHT.store(light, Ordering::Relaxed);
}

pub fn duck() -> bool {
    DUCK.load(Ordering::Relaxed)
}

pub fn set_duck(on: bool) {
    DUCK.store(on, Ordering::Relaxed);
}

// (มืด, สว่าง) ของหน้าตาเดิม กับของ Ducky
#[derive(Clone, Copy, PartialEq)]
pub struct Tone {
    plain: (Rgb, Rgb),
    duck: (Rgb, Rgb),
}

// ชื่อเดียวกับ struct โดยตั้งใจ (Rust แยกชื่อชนิดกับชื่อฟังก์ชันออกจากกัน): เขียน Tone(มืด, สว่าง) ได้เหมือนเดิม
// สีที่ไม่ได้บอกค่าของ Ducky ไว้ ใช้ค่าเดียวกันทั้งสองหน้าตา
#[allow(non_snake_case)]
pub const fn Tone(dark: Rgb, light: Rgb) -> Tone {
    Tone { plain: (dark, light), duck: (dark, light) }
}

impl Tone {
    pub const fn duck(self, dark: Rgb, light: Rgb) -> Tone {
        Tone { plain: self.plain, duck: (dark, light) }
    }

    pub fn now(self) -> Rgb {
        let (dark, bright) = if duck() { self.duck } else { self.plain };
        if light() { bright } else { dark }
    }
}

pub const PAGE: Tone = Tone(Rgb(37, 37, 40), Rgb(246, 246, 248)).duck(Rgb(38, 31, 26), Rgb(255, 255, 255)); // พื้นเนื้อหา
pub const SIDE: Tone = Tone(Rgb(31, 31, 34), Rgb(232, 233, 237)).duck(Rgb(28, 23, 19), Rgb(255, 250, 240)); // แถบข้าง
pub const BAR: Tone = Tone(Rgb(45, 45, 49), Rgb(236, 236, 240)).duck(Rgb(46, 38, 32), Rgb(255, 246, 232)); // แถบเครื่องมือ
pub const CARD: Tone = Tone(Rgb(48, 48, 52), Rgb(255, 255, 255)).duck(Rgb(54, 45, 38), Rgb(255, 246, 232)); // การ์ด
pub const CARD_HOVER: Tone = Tone(Rgb(66, 66, 72), Rgb(222, 226, 234)).duck(Rgb(74, 61, 50), Rgb(255, 230, 198));
pub const FIELD: Tone = Tone(Rgb(26, 26, 29), Rgb(255, 255, 255)).duck(Rgb(24, 20, 16), Rgb(255, 252, 246)); // ช่องพิมพ์ กราฟ
pub const BUTTON: Tone = Tone(Rgb(64, 64, 70), Rgb(220, 221, 227)).duck(Rgb(72, 59, 48), Rgb(255, 234, 206));
pub const LINE: Tone = Tone(Rgb(62, 62, 68), Rgb(208, 209, 216)).duck(Rgb(72, 60, 50), Rgb(243, 226, 202));
pub const TEXT: Tone = Tone(Rgb(232, 232, 238), Rgb(28, 28, 32)).duck(Rgb(245, 236, 224), Rgb(60, 42, 26));
pub const DIM: Tone = Tone(Rgb(152, 153, 164), Rgb(100, 102, 112)).duck(Rgb(178, 158, 138), Rgb(140, 110, 80));
pub const FAINT: Tone = Tone(Rgb(98, 99, 108), Rgb(160, 162, 172)).duck(Rgb(112, 98, 84), Rgb(206, 186, 160)); // ปุ่มที่กดไม่ได้ แถบเลื่อน
pub const SELECT: Tone = Tone(Rgb(36, 72, 122), Rgb(184, 214, 255)).duck(Rgb(112, 64, 22), Rgb(255, 220, 174));
pub const HOVER: Tone = Tone(Rgb(255, 255, 255), Rgb(0, 0, 0)).duck(Rgb(255, 236, 214), Rgb(150, 80, 0)); // ทาบาง ๆ ทับตรงที่เมาส์ชี้
pub const GOOD: Tone = Tone(Rgb(92, 208, 128), Rgb(22, 130, 62));
pub const BAD: Tone = Tone(Rgb(255, 116, 104), Rgb(200, 40, 30));
// สองสีนี้เหมือนกันทั้งธีมมืดและสว่าง: ตัวหนังสือขาวบนพื้นนี้อ่านออกเสมอ
pub const ACCENT: Tone = Tone(Rgb(38, 132, 255), Rgb(38, 132, 255)).duck(Rgb(240, 112, 10), Rgb(240, 112, 10));
pub const WHITE: Rgb = Rgb(255, 255, 255);
