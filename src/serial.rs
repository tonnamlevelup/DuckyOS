// serial.rs — ส่งข้อความออกพอร์ตอนุกรม (COM1 ที่พอร์ต 0x3F8)
//
// ใช้ส่งข้อความออกไปให้เครื่องมือทดสอบอ่าน (QEMU -serial stdio) หรือดู log ตอนจอพัง
// ใช้ได้จากทุกที่ด้วย serial_print! / serial_println! แบบเดียวกับ print! / println!
//
// ใครต่อสายเข้าพอร์ตนี้ก็อ่านได้หมด: ห้ามส่งสิ่งที่ผู้ใช้พิมพ์ (อาจเป็นรหัสผ่าน) กุญแจ หรือเนื้อหาไฟล์ออกมา

use crate::port::outb;
use core::fmt;
use core::fmt::Write;

const COM1: u16 = 0x3F8;

macro_rules! serial_print {
    ($($arg:tt)*) => ($crate::serial::_print(format_args!($($arg)*)));
}

macro_rules! serial_println {
    () => (serial_print!("\n"));
    ($($arg:tt)*) => (serial_print!("{}\n", format_args!($($arg)*)));
}

// struct ที่ไม่มีข้อมูลข้างในเลย มีไว้ให้ใช้ระบบจัดรูปแบบข้อความ (fmt::Write) ของ Rust
struct SerialWriter;

// 64 KB ล่าสุดของข้อความพวกนี้ ให้คำสั่ง dmesg แสดง (เครื่องจริงไม่มีสาย serial ให้อ่าน)
const KEEP: usize = 64 << 10;
struct Book {
    text: [u8; KEEP],
    written: usize,
}
static BOOK: crate::spin::SpinLock<Book> = crate::spin::SpinLock::new(Book { text: [0; KEEP], written: 0 });

pub fn book() -> alloc::string::String {
    let mut out = alloc::vec::Vec::with_capacity(KEEP); // จองก่อนถือกุญแจ: heap อาจพิมพ์ข้อความเองตอน RAM น้อย
    {
        let book = BOOK.lock();
        let start = book.written.saturating_sub(KEEP);
        for i in start..book.written {
            out.push(book.text[i % KEEP]);
        }
        if start > 0 {
            let line = out.iter().position(|&b| b == b'\n').map_or(0, |i| i + 1); // บรรทัดแรกถูกทับไปครึ่งหนึ่ง
            out.drain(..line);
        }
    }
    alloc::string::String::from_utf8_lossy(&out).chars().filter(|&c| c == '\n' || !c.is_control()).collect()
}

impl Write for SerialWriter {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for byte in s.bytes() {
            outb(COM1, byte);
        }
        crate::bootlog::write(s);
        if let Some(mut book) = BOOK.try_lock() {
            for byte in s.bytes() {
                let at = book.written % KEEP;
                book.text[at] = byte;
                book.written += 1;
            }
        }
        Ok(())
    }
}

static LOCK: crate::spin::SpinLock<()> = crate::spin::SpinLock::new(());

pub fn _print(args: fmt::Arguments) {
    // หลายคอร์พิมพ์พร้อมกันได้: รอคิวกัน ข้อความจะได้ไม่ปนกัน
    // แต่รอไม่ตลอดไป เพราะ panic อาจเกิดขณะมีคนถือกุญแจนี้อยู่ แล้วเราต้องยังพิมพ์สาเหตุออกไปได้
    let mut guard = None;
    for _ in 0..20_000 {
        guard = LOCK.try_lock();
        if guard.is_some() {
            break;
        }
        crate::tasks::relax();
    }
    let _ = SerialWriter.write_fmt(args);
    drop(guard);
}
