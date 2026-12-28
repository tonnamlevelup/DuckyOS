// bootlog.rs — หน้าโหลดตอนเปิดเครื่องฝั่งเคอร์เนล จนกว่า desktop จะมาแทน
//
// คนใช้เห็นเป็ดกับแถบความคืบหน้า (splash.rs) ส่วนข้อความ serial สี่บรรทัดล่าสุดอยู่ตัวเล็ก ๆ ด้านล่าง:
// เครื่องจริงไม่มีสาย serial ถ้าเคอร์เนลหยุดก่อน desktop ขึ้น รูปถ่ายหน้าจอต้องบอกได้ว่าหยุดตรงไหน
// panic = ลบหน้าโหลด แล้วพิมพ์ข้อความทั้งหมดเต็มจอแทน
// ใช้แค่หน่วยความจำจอที่ตัวบูตบอกมา: ไม่ใช้ heap ไม่ใช้กุญแจ เรียกได้ตั้งแต่บรรทัดแรกของเคอร์เนล

use crate::font::FONT;
use crate::multiboot;
use crate::splash::Splash;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

const LOADED: usize = 120; // ตัวบูต UEFI พาแถบมาถึงตรงนี้
const LINES: usize = 4;
const WIDE: usize = 120;

struct State {
    screen: Option<Splash>,
    notes: bool, // แสดงบรรทัดเล็ก ๆ ด้านล่าง (ตัวบูต UEFI = เครื่องจริง)
    lines: [([u8; WIDE], usize); LINES], // (ข้อความ, ยาว) บรรทัดที่กำลังเขียนคืออันแรก
}

struct Shared(UnsafeCell<State>);
// SAFETY: ตอนที่ ON เป็นจริงมีแค่คอร์แรกที่ทำงาน และ interrupt ยังปิดอยู่ (stop ถูกเรียกก่อนเริ่มอย่างอื่น)
unsafe impl Sync for Shared {}

static STATE: Shared = Shared(UnsafeCell::new(State { screen: None, notes: false, lines: [([0; WIDE], 0); LINES] }));
static ON: AtomicBool = AtomicBool::new(false);
static ALARM: AtomicBool = AtomicBool::new(false);
static DONE: AtomicUsize = AtomicUsize::new(0); // แถบถึงไหนแล้ว จาก 1000
static GOAL: AtomicUsize = AtomicUsize::new(LOADED); // ขั้นนี้จบที่ไหน
static PLACE: AtomicUsize = AtomicUsize::new(0); // ตอน panic: ตัวอักษรที่เท่าไรของจอ

pub fn start(info: usize) {
    let Some(fb) = multiboot::find_framebuffer(info).filter(|f| f.kind == 1 && f.bpp == 32 && f.addr + f.pitch as u64 * f.height as u64 <= 1 << 32) else { return };
    let screen = Splash {
        base: fb.addr as usize,
        stride: fb.pitch as usize / 4,
        width: fb.width as usize,
        height: fb.height as usize,
        shift: (fb.red_shift, fb.green_shift, fb.blue_shift),
    };
    screen.paint(LOADED);
    // SAFETY: ดูที่ Shared
    let state = unsafe { &mut *STATE.0.get() };
    (state.screen, state.notes) = (Some(screen), multiboot::has_option(info, "log"));
    ON.store(true, Relaxed);
}

// desktop กำลังจะวาดเอง
pub fn stop() {
    ON.store(false, Relaxed);
}

// เริ่มขั้นใหม่: ขั้นก่อนหน้าจบแล้ว ขั้นนี้จะพาแถบไปถึง goal (จาก 1000)
pub fn step(goal: usize, text: &str) {
    if !ON.load(Relaxed) {
        return;
    }
    // SAFETY: ดูที่ Shared
    let Some(screen) = (unsafe { (*STATE.0.get()).screen }) else { return };
    let before = GOAL.swap(goal, Relaxed);
    DONE.store(before, Relaxed);
    screen.progress(before);
    screen.say(&FONT, text);
}

// panic ก่อน desktop ขึ้น: จากนี้ข้อความมาก่อนความสวย
pub fn alarm() {
    if ON.load(Relaxed) && !ALARM.swap(true, Relaxed) {
        // SAFETY: ดูที่ Shared
        if let Some(screen) = unsafe { (*STATE.0.get()).screen } {
            screen.clear();
        }
    }
}

pub fn write(text: &str) {
    if !ON.load(Relaxed) {
        return;
    }
    // SAFETY: ดูที่ Shared
    let state = unsafe { &mut *STATE.0.get() };
    let Some(screen) = state.screen else { return };
    for b in text.bytes() {
        if ALARM.load(Relaxed) {
            let across = screen.width / 8;
            let at = PLACE.load(Relaxed);
            if b != b'\n' {
                screen.letter(&FONT, at % across * 8, at / across * 18, b);
            }
            PLACE.store(if b == b'\n' { (at / across + 1) * across } else { at + 1 }, Relaxed);
            continue;
        }
        if b != b'\n' {
            let (line, used) = &mut state.lines[0];
            if *used < WIDE {
                line[*used] = b;
                *used += 1;
            }
            continue;
        }
        // จบบรรทัด: เลื่อนขึ้นหนึ่งแถว และขยับแถบเข้าใกล้ปลายของขั้นนี้ (ไม่มีวันถึงเอง)
        if state.notes {
            for (i, (line, used)) in state.lines.iter().enumerate() {
                screen.note(&FONT, i, line[..*used].iter().copied());
            }
        }
        state.lines.rotate_right(1);
        state.lines[0].1 = 0;
        let (done, goal) = (DONE.load(Relaxed), GOAL.load(Relaxed));
        let next = done + goal.saturating_sub(done) / 6;
        if next != done {
            DONE.store(next, Relaxed);
            screen.progress(next);
        }
    }
}
