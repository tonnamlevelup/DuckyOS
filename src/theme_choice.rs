// theme_choice.rs — ผู้ใช้แต่ละคนเลือกหน้าตา (Ducky หรือแบบเดิม) และธีมมืดหรือสว่าง
// แยกจาก theme.rs เพราะไฟล์นั้นแอปใน user/ ใช้ด้วย: แอปถามธีมจากเคอร์เนลด้วย system call 50
//
// สองหน้าตาจำธีมของตัวเองแยกกัน สลับไปแล้วสลับกลับจึงได้ของเดิมทุกอย่าง:
//   style.cfg = "ducky light" (หน้าตาที่ใช้, ธีมของ Ducky)   theme.cfg = "dark" (ธีมของแบบเดิม)

use crate::theme;
use core::sync::atomic::{AtomicBool, Ordering};

const THEME_FILE: &str = "theme.cfg";
const STYLE_FILE: &str = "style.cfg";
static DUCK_LIGHT: AtomicBool = AtomicBool::new(true);

fn read(name: &str) -> alloc::vec::Vec<u8> {
    let path = crate::fs::join(&crate::users::home(), name);
    crate::fs::FS.lock().read(&path).map(|d| d.to_vec()).unwrap_or_default()
}

fn write(name: &str, text: &str) {
    let path = crate::fs::join(&crate::users::home(), name);
    let _ = crate::fs::FS.lock().write(&path, text.as_bytes(), false);
}

fn apply(duck: bool) {
    theme::set_duck(duck);
    theme::set(if duck { DUCK_LIGHT.load(Ordering::Relaxed) } else { read(THEME_FILE).starts_with(b"light") });
    crate::gfx::set_round(if duck { 20 } else { 10 });
}

fn save_style() {
    let words = [if theme::duck() { "ducky" } else { "classic" }, if DUCK_LIGHT.load(Ordering::Relaxed) { "light" } else { "dark" }];
    write(STYLE_FILE, &alloc::format!("{} {}\n", words[0], words[1]));
}

// ก่อนมีใครล็อกอิน
pub fn start() {
    theme::set_duck(true);
    theme::set(true);
    crate::gfx::set_round(20);
}

pub fn load() {
    let text = read(STYLE_FILE);
    let mut words = core::str::from_utf8(&text).unwrap_or("").split_whitespace();
    let duck = words.next() != Some("classic");
    DUCK_LIGHT.store(words.next() != Some("dark"), Ordering::Relaxed);
    apply(duck);
}

pub fn choose(light: bool) {
    theme::set(light);
    if theme::duck() {
        DUCK_LIGHT.store(light, Ordering::Relaxed);
        save_style();
    } else {
        write(THEME_FILE, if light { "light\n" } else { "dark\n" });
    }
}

pub fn choose_style(duck: bool) {
    apply(duck);
    save_style();
}
