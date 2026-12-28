// splash.rs — หน้าโหลดตอนเปิดเครื่อง: เป็ด ชื่อ แถบความคืบหน้า และข้อความว่ากำลังทำอะไร
//
// ใช้ร่วมกันสองที่ (จึงไม่พึ่งอะไรเลยนอกจากหน่วยความจำจอ: ไม่มี heap ไม่มีกุญแจ):
// - ตัวบูต UEFI (uefi/src/main.rs) วาดเป็นคนแรก  - เคอร์เนล (bootlog.rs) ขยับแถบต่อจนถึง desktop
// คนดูเห็นหน้าเดียวตลอด ไม่รู้ว่าเปลี่ยนมือกัน

static PICTURE: &[u8] = include_bytes!("art/splash.bin"); // ขนาด, สี, แล้ว (ยาวกี่จุด, สีที่เท่าไร) ไปเรื่อย ๆ
const BACK: [u8; 3] = [255, 240, 214]; // สีเดียวกับพื้นของรูป (splash.html)
const TRACK: [u8; 3] = [246, 218, 174];
const FILL: [u8; 3] = [240, 112, 10];
const INK: [u8; 3] = [96, 70, 46];
const FAINT: [u8; 3] = [178, 146, 108];
const BAR: (usize, usize) = (300, 8);

#[derive(Clone, Copy)]
pub struct Splash {
    pub base: usize, // หน่วยความจำจอ จุดละ 32 บิต
    pub stride: usize, // จุดต่อแถว
    pub width: usize,
    pub height: usize,
    pub shift: (u8, u8, u8), // แดง เขียว น้ำเงิน อยู่บิตไหน
}

fn half(at: usize) -> usize {
    PICTURE[at] as usize | (PICTURE[at + 1] as usize) << 8
}

impl Splash {
    // SAFETY ของทั้งไฟล์: คนสร้าง Splash รับรองว่า base ถึง base + stride * height * 4 เป็นหน่วยความจำจอที่เขียนได้
    fn row(&self, x: usize, y: usize, w: usize, rgb: [u8; 3]) {
        if y >= self.height || x >= self.width {
            return;
        }
        let color = (rgb[0] as u32) << self.shift.0 | (rgb[1] as u32) << self.shift.1 | (rgb[2] as u32) << self.shift.2;
        let start = (self.base + (y * self.stride + x) * 4) as *mut u32;
        for i in 0..w.min(self.width - x) {
            unsafe { start.add(i).write_volatile(color) };
        }
    }

    fn fill(&self, x: usize, y: usize, w: usize, h: usize, rgb: [u8; 3]) {
        (y..y + h).for_each(|y| self.row(x, y, w, rgb));
    }

    // มุมซ้ายบนของรูป: กลางจอ ค่อนขึ้นบนนิดหน่อย
    fn corner(&self) -> (usize, usize) {
        (self.width.saturating_sub(half(0)) / 2, self.height.saturating_sub(half(2) + 110) / 2)
    }

    fn bar_at(&self) -> (usize, usize) {
        (self.width.saturating_sub(BAR.0) / 2, self.corner().1 + half(2) + 26)
    }

    // ทั้งหน้า โดยแถบอยู่ที่ part จาก 1000
    pub fn paint(&self, part: usize) {
        self.fill(0, 0, self.width, self.height, BACK);
        let (w, colors) = (half(0), half(4));
        let (left, top) = self.corner();
        let mut at = 0;
        for run in PICTURE[6 + colors * 3..].chunks_exact(2) {
            let (n, color) = (run[0] as usize, 6 + run[1] as usize * 3);
            let rgb = [PICTURE[color], PICTURE[color + 1], PICTURE[color + 2]];
            let mut done = 0;
            while done < n {
                // หนึ่งช่วงอาจยาวข้ามแถว
                let (x, y) = ((at + done) % w, (at + done) / w);
                let part = (n - done).min(w - x);
                if rgb != BACK {
                    self.row(left + x, top + y, part, rgb);
                }
                done += part;
            }
            at += n;
        }
        self.progress(part);
    }

    // แถบถึงกี่ส่วนจาก 1000
    pub fn progress(&self, part: usize) {
        let (x, y) = self.bar_at();
        let done = BAR.0 * part.min(1000) / 1000;
        for row in 0..BAR.1 {
            let cut = [3, 1, 1, 0, 0, 1, 1, 3][row]; // ปลายมน
            self.row(x + cut, y + row, BAR.0 - 2 * cut, TRACK);
            if done > 2 * cut {
                self.row(x + cut, y + row, done - 2 * cut, FILL);
            }
        }
    }

    // ข้อความกลางจอใต้แถบ (แทนของเดิม)
    pub fn say(&self, font: &[u8], text: &str) {
        let y = self.bar_at().1 + 28;
        self.fill(0, y, self.width, 16, BACK);
        self.text(font, self.width.saturating_sub(text.len() * 8) / 2, y, text.bytes(), INK);
    }

    // บรรทัดเล็ก ๆ ชิดล่าง นับจากล่างขึ้นบน: ไว้ดูว่าหยุดตรงไหนเมื่อเครื่องมีปัญหา
    pub fn note(&self, font: &[u8], line: usize, text: impl Iterator<Item = u8>) {
        let y = self.height.saturating_sub(30 + line * 18);
        self.fill(0, y, self.width, 16, BACK);
        self.text(font, 24, y, text, FAINT);
    }

    // หน้าจอแบบตัวหนังสือล้วน (พื้นดำ ตัวขาว) เมื่อมีเรื่องร้ายแรง
    #[allow(dead_code)]
    pub fn clear(&self) {
        self.fill(0, 0, self.width, self.height, [0; 3]);
    }

    #[allow(dead_code)]
    pub fn letter(&self, font: &[u8], x: usize, y: usize, letter: u8) {
        self.text(font, x, y, core::iter::once(letter), [255; 3]);
    }

    fn text(&self, font: &[u8], x: usize, y: usize, text: impl Iterator<Item = u8>, rgb: [u8; 3]) {
        for (i, c) in text.enumerate() {
            for row in 0..16 {
                let bits = font[c as usize * 16 + row];
                for column in 0..8 {
                    if bits & (0x80 >> column) != 0 {
                        self.row(x + i * 8 + column, y + row, 1, rgb);
                    }
                }
            }
        }
    }
}
