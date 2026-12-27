// bootlog.rs — ข้อความตอนบูตขึ้นจอตรง ๆ จนกว่า desktop จะมาแทน
//
// เครื่องจริงไม่มีสาย serial: ถ้าเคอร์เนลหยุดก่อนเริ่มวาดจอ คนดูจะไม่รู้เลยว่าหยุดตรงไหน
// ที่นี่จึงใช้แค่หน่วยความจำจอที่ตัวบูตบอกมากับฟอนต์ 8x16: ไม่ใช้ heap ไม่ใช้กุญแจ เรียกได้ตั้งแต่บรรทัดแรกของเคอร์เนล
// เปิดเมื่อตัวบูตส่งตัวเลือก "log" มา (ตัวบูต UEFI ของเราส่งเสมอ)

use crate::font::FONT;
use crate::multiboot;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

static ON: AtomicBool = AtomicBool::new(false);
static BASE: AtomicUsize = AtomicUsize::new(0);
static STRIDE: AtomicUsize = AtomicUsize::new(0); // พิกเซลต่อแถว
static WIDTH: AtomicUsize = AtomicUsize::new(0);
static HEIGHT: AtomicUsize = AtomicUsize::new(0);
static X: AtomicUsize = AtomicUsize::new(0);
static Y: AtomicUsize = AtomicUsize::new(0);

const TOP: usize = 96; // ใต้ข้อความของตัวบูต
const LINE: usize = 18;

pub fn start(info: usize) {
    if !multiboot::has_option(info, "log") {
        return;
    }
    let Some(fb) = multiboot::find_framebuffer(info).filter(|f| f.kind == 1 && f.bpp == 32 && f.addr + f.pitch as u64 * f.height as u64 <= 1 << 32) else { return };
    BASE.store(fb.addr as usize, Relaxed);
    STRIDE.store(fb.pitch as usize / 4, Relaxed);
    WIDTH.store(fb.width as usize, Relaxed);
    HEIGHT.store(fb.height as usize, Relaxed);
    X.store(0, Relaxed);
    Y.store(TOP, Relaxed);
    ON.store(true, Relaxed);
}

// desktop กำลังจะวาดเอง
pub fn stop() {
    ON.store(false, Relaxed);
}

pub fn write(text: &str) {
    if !ON.load(Relaxed) {
        return;
    }
    for b in text.bytes() {
        if b == b'\n' || X.load(Relaxed) + 8 > WIDTH.load(Relaxed) {
            X.store(0, Relaxed);
            let next = Y.load(Relaxed) + LINE;
            Y.store(if next + LINE > HEIGHT.load(Relaxed) { TOP } else { next }, Relaxed); // เต็มจอ: วนขึ้นบน
            clear_line();
        }
        if b != b'\n' {
            glyph(b);
            X.fetch_add(8, Relaxed);
        }
    }
}

fn put(x: usize, y: usize, color: u32) {
    if x < WIDTH.load(Relaxed) && y < HEIGHT.load(Relaxed) {
        // SAFETY: อยู่ในจอ และทั้งจออยู่ใน 4 GiB แรกที่ map ไว้ตั้งแต่บูต (เช็กใน start)
        unsafe { ((BASE.load(Relaxed) + (y * STRIDE.load(Relaxed) + x) * 4) as *mut u32).write_volatile(color) };
    }
}

fn clear_line() {
    let y = Y.load(Relaxed);
    for row in y..y + LINE {
        for x in 0..WIDTH.load(Relaxed) {
            put(x, row, 0);
        }
    }
}

fn glyph(b: u8) {
    let (x, y) = (X.load(Relaxed), Y.load(Relaxed));
    for row in 0..16 {
        let bits = FONT[b as usize * 16 + row];
        for column in 0..8 {
            put(x + column, y + row, if bits & (0x80 >> column) != 0 { 0x00FF_FFFF } else { 0 });
        }
    }
}
