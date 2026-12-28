// machine.rs — ชื่อรุ่นของเครื่องนี้ (หน้า About)
//
// บูตแบบ UEFI: ตัวบูตถาม firmware ให้แล้วส่งมาในแท็กชื่อตัวบูต ("model:...")  บูตแบบ BIOS: หาป้าย _SM_ ใน RAM เอง

use crate::spin::SpinLock;
use alloc::string::String;

static MODEL: SpinLock<String> = SpinLock::new(String::new());

pub fn init(boot_info: usize) {
    let name = crate::multiboot::loader_name(boot_info);
    let model = name.strip_prefix("model:").map(String::from).or_else(from_bios).unwrap_or_default();
    serial_println!("machine: {}", model);
    *MODEL.lock() = model;
}

pub fn model() -> String {
    let model = MODEL.lock().clone();
    if model.is_empty() { String::from("unknown") } else { model }
}

fn from_bios() -> Option<String> {
    // SAFETY: เมกะไบต์แรก map ไว้แล้ว ช่วงนี้เป็น ROM ของ BIOS อ่านอย่างเดียว
    let rom = unsafe { core::slice::from_raw_parts(0xF0000 as *const u8, 0x10000) };
    let number = |at: usize, size: usize| rom[at..at + size].iter().rev().fold(0usize, |v, &b| v << 8 | b as usize);
    let (address, length) = (0..0xFFE0).step_by(16).find_map(|at| match &rom[at..at + 5] {
        b"_SM3_" => Some((number(at + 16, 8), number(at + 12, 4))),
        [b'_', b'S', b'M', b'_', _] => Some((number(at + 24, 4), number(at + 22, 2))),
        _ => None,
    })?;
    if address == 0 || address >= 1 << 32 {
        return None;
    }
    // SAFETY: BIOS บอกที่อยู่นี้เอง และอยู่ใน 4 GiB แรกที่ map ไว้
    let table = unsafe { core::slice::from_raw_parts(address as *const u8, length.min(1 << 16)) };
    crate::smbios::product(table).map(|t| String::from_utf8_lossy(t).into_owned())
}

// ชื่อ CPU แบบสั้น: "Intel(R) Core(TM) i5-7300U CPU @ 2.60GHz" → "Intel Core i5-7300U"
pub fn processor() -> String {
    let full = crate::avx::brand().replace("(R)", "").replace("(TM)", "").replace("(tm)", "");
    let words = full.split('@').next().unwrap_or("").split_whitespace().filter(|w| *w != "CPU");
    let mut out = String::new();
    for word in words {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    if out.is_empty() { String::from("x86-64") } else { out }
}
