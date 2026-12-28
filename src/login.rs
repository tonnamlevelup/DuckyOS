// login.rs — หน้าล็อกอิน และหน้าสร้างบัญชีแรกของเครื่อง
//
// แนวคิด:
// - ก่อนล็อกอิน desktop ทำงานในนามของ NOBODY (users.rs) ซึ่งเปิดไฟล์ของใครไม่ได้เลย
//   ล็อกอินสำเร็จ = desktop เปลี่ยน Cred ของตัวเองเป็นผู้ใช้คนนั้น ทุกแอปที่เปิดต่อจากนี้จึงมีสิทธิ์เท่าคนนั้น
// - ตรวจรหัสผ่านช้าโดยตั้งใจ (~0.1 วินาที หรือหลายวินาทีบน CPU จำลอง) จึงทำในงานเบื้องหลัง "login"
//   แล้ว desktop ถามผลเป็นระยะ (update) หน้าจอไม่ค้างระหว่างรอ
// - ผิดแล้วต้องรอ 1 วินาทีก่อนลองใหม่ กันคนไล่เดารหัส
// - หน้าปก (แบบ Windows, ผู้ใช้ขอ 2026-12-28): เห็นแค่เวลากับวันที่ก่อน ปัดขึ้น คลิก หมุนล้อ หรือกดแป้นไหนก็ได้
//   = ทั้งหน้าเลื่อนขึ้น แล้วแผ่นใส่รหัสตามขึ้นมาจากข้างล่าง (`slide` 0 = หน้าปก, FULL = แผ่นรหัส)
// - แผ่นรหัส (ตามภาพที่ผู้ใช้ส่งมา 2026-12-28): พื้นหลังเบลอ (blur.rs) รูปวงกลม ชื่อ ช่องแบบกระจก กดปุ่มตาค้าง = เห็นรหัส
//   ตัวอักษรที่กดบนหน้าปกลงช่องรหัสเลย คนที่พิมพ์รหัสทันทีจึงไม่เสียตัวแรก | ทิ้งไว้ 30 วินาที = กลับหน้าปกและลบที่พิมพ์ค้าง

use crate::gfx::{text_width, Canvas, Rect, Rgb};
use crate::keyboard::{self, Key};
use crate::rtc::DateTime;
use crate::theme::{duck, Tone};
use crate::spin::SpinLock;
use crate::users::{self, User};
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;

// แบบเดิม: มืดเสมอ (ยังไม่รู้ว่าใครใช้)  Ducky: แผ่นครีมบนพื้นหลังส้ม
const PANEL: Tone = Tone(Rgb(30, 34, 46), Rgb(30, 34, 46)).duck(Rgb(40, 33, 28), Rgb(255, 250, 240));
const EDGE: Tone = Tone(Rgb(86, 92, 108), Rgb(86, 92, 108)).duck(Rgb(112, 98, 84), Rgb(214, 190, 160));
const TEXT: Tone = Tone(Rgb(240, 240, 244), Rgb(240, 240, 244)).duck(Rgb(245, 236, 224), Rgb(60, 42, 26));
const DIM: Tone = Tone(Rgb(160, 162, 170), Rgb(160, 162, 170)).duck(Rgb(178, 158, 138), Rgb(140, 110, 80));
const FIELD: Tone = Tone(Rgb(20, 22, 30), Rgb(20, 22, 30)).duck(Rgb(24, 20, 16), Rgb(255, 236, 210));
const INK: Tone = Tone(Rgb(232, 232, 238), Rgb(232, 232, 238)).duck(Rgb(245, 236, 224), Rgb(60, 42, 26));
const ACCENT: Tone = crate::theme::ACCENT;
const ERROR: Tone = Tone(Rgb(255, 150, 140), Rgb(255, 150, 140)).duck(Rgb(255, 150, 140), Rgb(200, 40, 30));
const WHITE: Rgb = Rgb(255, 255, 255);
const AVATAR_SIZE: i32 = crate::face::BIG as i32;
const SOFT_WHITE: Rgb = Rgb(236, 234, 232);
const RETRY_TICKS: u64 = 100;
const FULL: i32 = 1024; // slide เลื่อนสุดแล้ว
const IDLE_TICKS: u64 = 3000; // ทิ้งแผ่นรหัสไว้นานเท่านี้ = กลับหน้าปก
const TAP: i32 = 6; // เมาส์ขยับไม่เกินนี้ (จุด) = คลิก ไม่ใช่ปัด

type Answer = Arc<SpinLock<Option<Result<User, String>>>>;

pub struct Login {
    locked: bool,         // true = ดิสก์เข้ารหัสไว้ ถามรหัสดิสก์ก่อน (ยังไม่รู้ด้วยซ้ำว่ามีบัญชีใครบ้าง)
    setup: bool,          // true = ยังไม่มีบัญชี ให้สร้าง
    saved: bool,          // มีดิสก์เก็บไฟล์ (ไม่มี = ทุกอย่างหายตอนปิดเครื่อง ต้องบอกก่อนสร้างบัญชี)
    users: Vec<User>,     // บัญชีคนจริงในเครื่อง
    chosen: usize,
    fields: [String; 3],  // ชื่อ, รหัส, รหัสอีกครั้ง (หน้าล็อกอินใช้แค่ช่องรหัส)
    focus: usize,         // กำลังพิมพ์ช่องไหน
    message: String,
    waiting: Option<Answer>,
    retry_at: u64,
    slide: i32,           // หน้าปกเลื่อนขึ้นไปแค่ไหนแล้ว (0 ถึง FULL)
    open: bool,           // กำลังไปทางไหน: true = แผ่นรหัส, false = หน้าปก
    reveal: bool,         // กำลังกดปุ่มตาค้างไว้
    pull: Option<(i32, i32)>, // กำลังปัด: (y ที่เริ่มกด, ขยับไกลสุดกี่จุด)
    used: u64,            // แตะแป้น/เมาส์ครั้งล่าสุด
    faces: u32,           // รุ่นของรูปโปรไฟล์ที่วาดอยู่
    away: bool, // แค่ล็อกหน้าจอ: หน้าต่างของคนนี้ยังเปิดอยู่ข้างหลัง คนอื่นเข้าไม่ได้
}

fn cover_ink(bright: bool) -> Rgb {
    if bright { Rgb(92, 56, 20) } else { WHITE }
}

impl Login {
    pub fn new() -> Login {
        let locked = crate::storage::is_locked();
        let setup = !locked && users::needs_setup();
        let people: Vec<User> = users::all().into_iter().filter(|u| u.uid >= 1000 && u.uid < 60000).collect();
        crate::face::load(&people);
        Login {
            locked,
            setup,
            saved: crate::storage::info().is_some(),
            users: people,
            chosen: 0,
            fields: [const { String::new() }; 3],
            focus: if setup { 0 } else { 1 },
            message: String::new(),
            waiting: None,
            retry_at: 0,
            // หน้าสร้างบัญชีกับหน้ารหัสดิสก์ไม่มีหน้าปก
            slide: if locked || setup { FULL } else { 0 },
            open: locked || setup,
            reveal: false,
            pull: None,
            used: crate::pic::ticks(),
            faces: 0,
            away: false,
        }
    }

    // ล็อกหน้าจอของคนนี้ (ปลดได้ด้วยรหัสของเขาเท่านั้น)
    pub fn lock(name: &str) -> Login {
        let mut login = Login::new();
        login.users.retain(|u| u.name == name);
        login.away = true;
        login
    }

    pub fn is_lock(&self) -> bool {
        self.away
    }

    // เริ่มที่บัญชีนี้ (หลัง log out = คนที่เพิ่งออก)
    pub fn choose(&mut self, name: &str) {
        self.chosen = self.users.iter().position(|u| u.name == name).unwrap_or(0);
    }

    fn has_cover(&self) -> bool {
        !self.setup && !self.locked
    }

    // ---------- หน้าปก ----------

    // กำลังเลื่อนอยู่ไหม
    pub fn moving(&self) -> bool {
        self.pull.is_some() || self.slide != if self.open { FULL } else { 0 }
    }

    // เวลาเดินไป ticks: เลื่อนเข้าหาปลายทาง เร็วตอนต้นแล้วค่อย ๆ ช้าลง คืน true = ภาพเปลี่ยน
    pub fn step(&mut self, ticks: i32, smooth: bool) -> bool {
        let goal = if self.open { FULL } else { 0 };
        if self.pull.is_some() || self.slide == goal || ticks <= 0 {
            return false;
        }
        for _ in 0..if smooth { ticks } else { 0 } {
            let left = goal - self.slide;
            self.slide += left / 8 + left.signum(); // signum = -1, 0 หรือ 1: ก้าวสุดท้ายจึงไปถึงเสมอ
        }
        if !smooth {
            self.slide = goal;
        }
        true
    }

    pub fn lift(&mut self) {
        self.used = crate::pic::ticks();
        self.open = true;
    }

    // ปุ่มซ้ายของเมาส์: down = กดอยู่, was = เมื่อกี้กดอยู่ไหม คืน true = ต้องวาดใหม่
    pub fn pointer(&mut self, x: i32, y: i32, down: bool, was: bool, (w, h): (i32, i32)) -> bool {
        self.used = crate::pic::ticks();
        if self.reveal && !down {
            self.reveal = false;
            return true;
        }
        match self.pull {
            None if down && !was && !self.open => self.pull = Some((y, 0)),
            None if down && !was => {
                self.click(x, y, w, h);
                return true;
            }
            Some((from, far)) if down => {
                self.pull = Some((from, far.max((from - y).abs())));
                let slide = ((from - y) * FULL / h.max(1)).clamp(0, FULL);
                return core::mem::replace(&mut self.slide, slide) != slide;
            }
            Some((_, far)) => {
                // ปล่อยมือ: ปัดขึ้นไปพอ หรือแค่คลิก = เปิด, ไม่พอ = เด้งกลับ
                self.pull = None;
                self.open = far <= TAP || self.slide > FULL / 10;
            }
            None => {}
        }
        false
    }

    // แผ่นสร้างบัญชี หรือพื้นที่ของรูป ชื่อ และช่องรหัส (ไม่มีแผ่นให้เห็น)
    fn panel(&self, w: i32, h: i32) -> Rect {
        let (pw, ph) = if self.setup { (420, 400) } else { (320, 320) };
        Rect::new((w - pw) / 2, (h - ph) / 2, pw, ph)
    }

    // ปุ่มตาในช่องรหัส
    fn eye(&self, field: Rect) -> Rect {
        Rect::new(field.right() - 40, field.y, 40, field.h)
    }

    // ช่องกรอกที่แสดง: (ลำดับใน fields, ป้าย, กรอบ)
    fn boxes(&self, p: Rect) -> Vec<(usize, &'static str, Rect)> {
        let field = |y: i32| Rect::new(p.x + 40, p.y + y, p.w - 80, 30);
        if self.setup {
            alloc::vec![(0, "User name", field(112)), (1, "Password", field(182)), (2, "Password again", field(252))]
        } else {
            alloc::vec![(1, if self.locked { "Disk password" } else { "Password" }, Rect::new(p.x, p.y + 218, p.w, 40))]
        }
    }

    fn button(&self, p: Rect) -> Rect {
        Rect::new(p.x + 40, p.bottom() - 84, p.w - 80, 34)
    }

    // ลูกศรเปลี่ยนบัญชีข้างรูป (มีเมื่อมีหลายบัญชี)
    fn arrows(&self, p: Rect) -> [Rect; 2] {
        let y = p.y + AVATAR_SIZE / 2 - 18;
        [Rect::new(p.x, y, 36, 36), Rect::new(p.right() - 36, y, 36, 36)]
    }

    pub fn key(&mut self, key: Key) {
        self.used = crate::pic::ticks();
        self.reveal = false;
        if self.waiting.is_some() {
            return;
        }
        if !self.open {
            self.pull = None;
            self.open = true;
            // ตัวอักษรไปต่อที่ช่องรหัส แป้นอื่น (Enter, Space, ลูกศร) แค่เปิดหน้าปก
            if !matches!(key, Key::Char(c) if !c.is_control() && c != ' ') {
                return;
            }
        }
        match key {
            Key::Char('\n') if self.setup && self.focus < 2 => self.focus += 1,
            Key::Char('\n') => self.submit(),
            Key::Char('\t') | Key::Down if self.setup => self.focus = (self.focus + 1) % 3,
            Key::Up if self.setup => self.focus = (self.focus + 2) % 3,
            Key::Left | Key::Up => self.switch(-1),
            Key::Right | Key::Down | Key::Char('\t') => self.switch(1),
            Key::Escape if self.has_cover() && self.fields[1].is_empty() => self.close(),
            Key::Escape => self.fields[self.focus].clear(),
            Key::Char('\u{8}') => {
                self.fields[self.focus].pop();
            }
            Key::Char(c) if !c.is_control() => {
                let limit = if self.focus == 0 { 16 } else { users::MAX_PASSWORD };
                if self.fields[self.focus].len() + c.len_utf8() <= limit {
                    self.fields[self.focus].push(c);
                }
                self.message.clear();
            }
            _ => {}
        }
    }

    // กลับไปหน้าปก
    fn close(&mut self) {
        self.fields[1].clear();
        self.message.clear();
        self.open = false;
    }

    fn switch(&mut self, step: i32) {
        if !self.locked && !self.setup && self.users.len() > 1 {
            let n = self.users.len() as i32;
            self.chosen = (self.chosen as i32 + step).rem_euclid(n) as usize; // rem_euclid = หารเอาเศษที่ไม่ติดลบ
            self.fields[1].clear();
            self.message.clear();
        }
    }

    fn click(&mut self, x: i32, y: i32, w: i32, h: i32) {
        if self.waiting.is_some() {
            return;
        }
        let p = self.panel(w, h);
        if let Some((i, ..)) = self.boxes(p).into_iter().find(|(_, _, r)| r.contains(x, y)) {
            self.focus = i;
            self.reveal = !self.setup && self.eye(self.boxes(p)[0].2).contains(x, y);
        } else if self.setup && self.button(p).contains(x, y) {
            self.submit();
        } else if self.arrows(p)[0].contains(x, y) {
            self.switch(-1);
        } else if self.arrows(p)[1].contains(x, y) {
            self.switch(1);
        }
    }

    fn submit(&mut self) {
        if crate::pic::ticks() < self.retry_at {
            return;
        }
        // take = เอารหัสออกจากช่องไปเลย ไม่ทิ้งค้างไว้ในหน้าจอนี้
        let password = core::mem::take(&mut self.fields[1]);
        let answer: Answer = Arc::new(SpinLock::new(None));
        let result = answer.clone();
        let spawned = if self.locked {
            crate::tasks::spawn("unlock", false, move || {
                let _root = crate::tasks::AsUser::root();
                // ปลดล็อกแล้วยังไม่ใช่การล็อกอิน: update สร้างหน้าใหม่จากบัญชีบนดิสก์
                *result.lock() = Some(Err(match crate::fs::open_locked(&password) {
                    Ok(key) => {
                        crate::update::boot(Some(key)); // มีรุ่นใหม่กว่าอยู่บนดิสก์ที่เพิ่งเปิดได้ = ส่งเครื่องต่อให้มัน
                        users::prepare();
                        crate::net::reload_settings();
                        String::new()
                    }
                    Err(why) => String::from(why),
                }));
                String::new()
            })
        } else if self.setup {
            let again = core::mem::take(&mut self.fields[2]);
            let name = self.fields[0].clone();
            if let Err(why) = users::check_name(&name) {
                self.message = alloc::format!("Name: {}", why);
                self.focus = 0;
                return;
            }
            if password != again {
                self.message = String::from("The two passwords are not the same");
                self.focus = 1;
                return;
            }
            crate::tasks::spawn("login", false, move || {
                *result.lock() = Some(users::create_first(&name, &password));
                String::new()
            })
        } else {
            let Some(user) = self.users.get(self.chosen).cloned() else { return };
            crate::tasks::spawn("login", false, move || {
                let ok = users::verify(&user.name, &password);
                *result.lock() = Some(if ok { Ok(user) } else { Err(String::from("Wrong password, try again")) });
                String::new()
            })
        };
        match spawned {
            Some(task) => {
                crate::tasks::release(task); // ผลกลับมาทาง answer
                self.message = String::from(if self.locked { "Unlocking the disk..." } else if self.setup { "Creating your account..." } else { "Checking..." });
                self.waiting = Some(answer);
            }
            None => self.message = String::from("The system is too busy, try again"),
        }
    }

    // เรียกเป็นระยะ: (ต้องวาดใหม่ไหม, ผู้ใช้ที่ล็อกอินสำเร็จ)
    pub fn update(&mut self) -> (bool, Option<User>) {
        let faces = crate::face::version();
        if core::mem::replace(&mut self.faces, faces) != faces {
            return (true, None);
        }
        let Some(answer) = &self.waiting else {
            if self.open && self.has_cover() && crate::pic::ticks() > self.used + IDLE_TICKS {
                self.close();
            }
            return (false, None);
        };
        let Some(result) = answer.lock().take() else { return (false, None) };
        self.waiting = None;
        match result {
            Ok(user) => (true, Some(user)),
            Err(_) if self.locked && !crate::storage::is_locked() && crate::storage::ready() => {
                *self = Login::new();
                (true, None)
            }
            Err(why) => {
                self.message = why;
                self.focus = if self.setup { 0 } else { 1 };
                self.used = crate::pic::ticks();
                self.retry_at = self.used + RETRY_TICKS;
                (true, None)
            }
        }
    }

    // เวลาและวันที่ (top = ขอบบนของตัวเลข) ตัวหนังสือสีเข้มบนพื้นหลังสว่าง สีขาวมีเงาบนพื้นหลังอื่น
    fn draw_time(&self, c: &mut Canvas, w: i32, top: i32, clock: Option<DateTime>, bright: bool) {
        let Some(t) = clock else { return };
        if !bright {
            self.draw_time_in(c, w, top + 2, t, Rgb(20, 24, 32));
        }
        self.draw_time_in(c, w, top, t, cover_ink(bright));
    }

    fn draw_time_in(&self, c: &mut Canvas, w: i32, top: i32, t: DateTime, ink: Rgb) {
        crate::art::draw_clock(c, w / 2, top, &alloc::format!("{:02}:{:02}", t.hour, t.minute), ink);
        const DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
        const MONTHS: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
        let date = alloc::format!("{} {} {}", DAYS[t.weekday()], t.day, MONTHS[(t.month as usize).clamp(1, 12) - 1]);
        c.draw_text_scaled((w - crate::gfx::text_width_big(&date)) / 2, top + crate::art::DIGIT_H + 16, &date, ink, 2);
    }

    // หน้าปก เลื่อนขึ้นไปแล้ว up จุด
    fn draw_cover(&self, c: &mut Canvas, w: i32, h: i32, up: i32, clock: Option<DateTime>, bright: bool) {
        use crate::art::{draw_tinted, Icon};
        let ink = cover_ink(bright);
        let top = h / 5 - up;
        if self.away {
            draw_tinted(c, w / 2 - 14, top - 52, 28, Icon::LineLock, ink);
        }
        self.draw_time(c, w, top, clock, bright);
        let hint = "Swipe up or press any key";
        let y = h - 64 - up;
        draw_tinted(c, w / 2 - 14, y - 34, 28, Icon::LineUp, ink);
        if !bright {
            c.draw_text((w - text_width(hint)) / 2, y + 1, hint, Rgb(20, 24, 32));
        }
        c.draw_text((w - text_width(hint)) / 2, y, hint, ink);
    }

    pub fn draw(&self, c: &mut Canvas, w: i32, h: i32, clock: Option<DateTime>, bright: bool) {
        if self.setup {
            return self.draw_setup(c, w, h);
        }
        // พื้นหลังค่อย ๆ เบลอตามที่ปัดขึ้นไป
        let screen = Rect::new(0, 0, w, h);
        let depth = (self.slide * 256 / FULL) as u32;
        match crate::blur::picture().filter(|p| p.len() == (w * h) as usize) {
            Some(soft) => c.blend_image(screen, w as usize, h as usize, &soft, depth),
            None => c.blend_rect(screen, Rgb(0, 0, 0), depth * 120 / 256),
        }
        let up = h * self.slide / FULL;
        if self.slide < FULL {
            self.draw_cover(c, w, h, up, clock, bright);
        }
        if self.slide > 0 {
            let p = self.panel(w, h);
            self.draw_unlock(c, Rect::new(p.x, p.y + h - up, p.w, p.h)); // ตามหน้าปกขึ้นมา ห่างกันหนึ่งจอพอดี
        }
    }

    // รูปวงกลม ชื่อ และช่องรหัส ลอยอยู่บนพื้นหลังเบลอ
    fn draw_unlock(&self, c: &mut Canvas, p: Rect) {
        use crate::art::{draw_tinted, Icon};
        let middle = p.x + p.w / 2;
        let circle = Rect::new(middle - AVATAR_SIZE / 2, p.y, AVATAR_SIZE, AVATAR_SIZE);
        for (grow, alpha) in [(6, 10), (3, 16)] {
            c.blend_round(Rect::new(circle.x - grow, circle.y - grow + 4, circle.w + 2 * grow, circle.h + 2 * grow), AVATAR_SIZE / 2 + grow, Rgb(0, 0, 0), alpha);
        }
        c.blend_round(circle, AVATAR_SIZE / 2, WHITE, 255);
        if self.locked {
            draw_tinted(c, middle - 44, p.y + AVATAR_SIZE / 2 - 44, 88, Icon::LineLock, Rgb(30, 26, 22));
        } else if let Some(face) = self.users.get(self.chosen).and_then(|u| crate::face::big(u.uid)) {
            c.draw_rgba(circle.x, circle.y, AVATAR_SIZE, &face);
        } else {
            Icon::DuckInk.draw(c, middle - 44, p.y + AVATAR_SIZE / 2 - 44, 88);
        }
        let name = if self.locked { "This disk is encrypted" } else { self.users.get(self.chosen).map_or("", |u| u.name.as_str()) };
        c.draw_text_scaled(middle - crate::gfx::text_width_big(name) / 2, p.y + AVATAR_SIZE + 24, name, WHITE, 2);
        if self.users.len() > 1 {
            for (r, label) in self.arrows(p).into_iter().zip(["<", ">"]) {
                c.blend_round(r, 18, WHITE, 46);
                c.draw_text(r.x + (r.w - text_width(label)) / 2, r.y + 10, label, WHITE);
            }
        }

        // ช่องแบบกระจก: ขอบสว่าง เนื้อมืดโปร่ง
        let (_, hint, r) = self.boxes(p)[0];
        let inside = Rect::new(r.x + 1, r.y + 1, r.w - 2, r.h - 2);
        c.blend_round(r, 9, WHITE, 84);
        c.blend_round(inside, 8, Rgb(0, 0, 0), 92);
        let typed = &self.fields[1];
        let eye = self.eye(r);
        let (left, room) = (r.x + 14, r.w - 14 - eye.w - 6);
        let mut end = left;
        if self.waiting.is_some() || typed.is_empty() {
            c.draw_text(left + 2, r.y + 12, if self.waiting.is_some() { self.message.as_str() } else { hint }, Rgb(206, 202, 198));
        } else if self.reveal {
            // ยาวเกินช่อง: แสดงท้าย ๆ
            let mut shown = typed.as_str();
            while text_width(shown) > room {
                shown = &shown[shown.chars().next().map_or(shown.len(), |c| c.len_utf8())..];
            }
            c.draw_text(left, r.y + 12, shown, WHITE);
            end = left + text_width(shown) + 1;
        } else {
            let dots = (typed.chars().count() as i32).min(room / 15);
            for i in 0..dots {
                c.blend_round(Rect::new(left + i * 15, r.y + 15, 11, 11), 5, WHITE, 255);
            }
            end = left + dots * 15;
        }
        if self.waiting.is_none() {
            c.fill_rect(Rect::new(end, r.y + 11, 1, 18), WHITE);
            if !typed.is_empty() {
                draw_tinted(c, eye.x + 8, eye.y + 9, 22, Icon::LineEye, if self.reveal { WHITE } else { SOFT_WHITE });
            }
        }

        let (note, color) = if self.waiting.is_none() && !self.message.is_empty() {
            (self.message.as_str(), Rgb(255, 205, 190))
        } else if keyboard::thai_mode() {
            ("Keyboard: Thai  (` switches)", SOFT_WHITE)
        } else if self.locked {
            ("Forgot it? Type the recovery key", SOFT_WHITE)
        } else {
            return;
        };
        c.draw_text(middle - text_width(note) / 2, r.bottom() + 16, note, color);
    }

    // สร้างบัญชีแรก: แผ่นเดียวกลางจอ
    fn draw_setup(&self, c: &mut Canvas, w: i32, h: i32) {
        let p = self.panel(w, h);
        if duck() {
            for (grow, alpha) in [(10, 10), (6, 14), (2, 22)] {
                c.blend_round(Rect::new(p.x - grow, p.y - grow + 8, p.w + 2 * grow, p.h + 2 * grow), 28 + grow, Rgb(110, 60, 0), alpha);
            }
            c.blend_round(p, 28, PANEL.now(), 255);
        } else {
            c.blend_round(Rect::new(p.x - 4, p.y + 2, p.w + 8, p.h + 8), 20, Rgb(0, 0, 0), 60);
            c.blend_round(p, 16, PANEL.now(), 222);
        }
        let middle = |c: &mut Canvas, y: i32, text: &str, color: Rgb| {
            c.draw_text(p.x + (p.w - text_width(text)) / 2, p.y + y, text, color);
        };
        // โลโก้เหนือกรอบ (จอเตี้ยจนไม่มีที่ = ไม่วาด)
        if p.y >= 130 {
            crate::art::Icon::Logo.draw(c, p.x + (p.w - 88) / 2, p.y - 112, 88);
        }
        middle(c, 28, "Welcome to DuckyOS", TEXT.now());
        if self.saved {
            middle(c, 52, "Create the first account. It can use sudo.", DIM.now());
        } else {
            middle(c, 52, "No drive to keep it on: lost when turned off", ERROR.now());
        }
        for (i, label, r) in self.boxes(p) {
            c.draw_text(r.x, r.y - 20, label, DIM.now());
            c.blend_round(r, if duck() { 12 } else { 6 }, FIELD.now(), 255);
            let active = self.focus == i && self.waiting.is_none();
            if active && !duck() {
                c.blend_round(Rect::new(r.x + 6, r.bottom() - 2, r.w - 12, 2), 1, ACCENT.now(), 255);
            }
            if active && duck() {
                // ช่องที่พิมพ์อยู่: ขอบส้มรอบช่อง
                c.blend_round(r, 12, ACCENT.now(), 255);
                c.blend_round(Rect::new(r.x + 2, r.y + 2, r.w - 4, r.h - 4), 10, PANEL.now(), 255);
            }
            // รหัสผ่านแสดงเป็น * และยาวเกินช่องแสดงแค่ท้าย ๆ
            let shown = if i == 0 { self.fields[0].clone() } else { "*".repeat(self.fields[i].chars().count().min(34)) };
            c.draw_text(r.x + 8, r.y + 7, &shown, INK.now());
            if active {
                c.fill_rect(Rect::new(r.x + 9 + text_width(&shown), r.y + 6, 1, 18), INK.now());
            }
        }
        let b = self.button(p);
        c.blend_round(b, if duck() { 17 } else { 8 }, if self.waiting.is_some() { EDGE.now() } else { ACCENT.now() }, 255);
        let label = "Create account";
        c.draw_text(b.x + (b.w - text_width(label)) / 2, b.y + 9, label, WHITE);
        let (note, color) = if !self.message.is_empty() {
            (self.message.as_str(), if self.waiting.is_some() { DIM.now() } else { ERROR.now() })
        } else if keyboard::thai_mode() {
            ("Keyboard: Thai  (` switches)", DIM.now())
        } else {
            ("Empty password = anyone here can log in", DIM.now())
        };
        c.draw_text(p.x + (p.w - text_width(note)) / 2, p.bottom() - 34, note, color);
    }
}
