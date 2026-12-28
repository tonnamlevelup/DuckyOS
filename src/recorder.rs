// recorder.rs — แอป Sound Recorder: อัดเสียงจากไมค์เป็นไฟล์ WAV ใน ~/Recordings
//
// - อัดในงานเบื้องหลัง "record" (เขียนดิสก์ช้าก็ไม่ทำให้หน้าจอหรือไมค์สะดุด) หน้าต่างดูผลผ่าน Shared
// - หัวไฟล์ WAV จดความยาวไว้ข้างหน้า: เขียนใหม่ทุก 2 วินาที ไฟดับกลางคันก็ยังเปิดไฟล์ได้
// - ช่องเดียว (ซ้าย + ขวา) / 2: ไมค์ส่วนใหญ่มีตัวเดียว ไฟล์เล็กลงครึ่งหนึ่ง (~6 MB ต่อนาที)

use crate::desktop::fit_text;
use crate::fs::{self, FS};
use crate::gfx::{text_width, text_width_big, Canvas, Rect, Rgb};
use crate::keyboard::Key;
use crate::spin::SpinLock;
use crate::theme::{self, Tone};
use crate::{mic, tasks};
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

pub const PIXEL_WIDTH: i32 = 440;
pub const PIXEL_HEIGHT: i32 = 470;
pub const FOLDER: &str = "Recordings";
const BARS: usize = 50;
const ROWS: usize = 5;
const LONGEST: u64 = 6 * 3600 * mic::RATE as u64; // หกชั่วโมง (~2 GB): ลืมกดหยุดแล้วดิสก์ไม่เต็ม
const RED: Rgb = Rgb(232, 64, 52);
const BAD: Tone = theme::BAD;

#[derive(Default)]
pub struct Shared {
    frames: AtomicU64,
    stop: AtomicBool,
    done: SpinLock<Option<Result<String, String>>>, // ไฟล์ที่ได้ หรือเหตุที่ไม่ได้
}

pub enum Want {
    Play(String),
    Settings,
    Show(String), // เปิดโฟลเดอร์ใน Files
}

pub struct Recorder {
    shared: Option<Arc<Shared>>, // Some = กำลังอัด
    mic: mic::Info,
    bars: [u8; BARS],
    files: Vec<(String, usize)>,
    seen: u64, // รุ่นของระบบไฟล์ที่อ่านรายการไว้
    message: Option<(bool, String)>,
    due: u64,
    pub want: Option<Want>,
}

fn folder() -> String {
    fs::join(&crate::users::home(), FOLDER)
}

fn header(frames: u64) -> [u8; 44] {
    let bytes = (frames * 2) as u32;
    let mut h = [0u8; 44];
    h[..4].copy_from_slice(b"RIFF");
    h[4..8].copy_from_slice(&(36 + bytes).to_le_bytes());
    h[8..16].copy_from_slice(b"WAVEfmt ");
    // ขนาดหัว 16, แบบ 1 (ตัวเลขดิบ), 1 ช่อง, เฟรมต่อวินาที, ไบต์ต่อวินาที, ไบต์ต่อเฟรม 2, 16 บิต
    for (at, v) in [(16, 16), (24, mic::RATE as u32), (28, mic::RATE as u32 * 2)] {
        h[at..at + 4].copy_from_slice(&v.to_le_bytes());
    }
    for (at, v) in [(20, 1u16), (22, 1), (32, 2), (34, 16)] {
        h[at..at + 2].copy_from_slice(&v.to_le_bytes());
    }
    h[36..40].copy_from_slice(b"data");
    h[40..].copy_from_slice(&bytes.to_le_bytes());
    h
}

// อัดลงไฟล์จนถูกสั่งหยุด หรือครบ most เฟรม (ใช้กับคำสั่ง record ด้วย)
pub fn record(path: &str, most: u64, shared: &Shared) -> Result<(), String> {
    let ear = mic::open("Sound Recorder", 0).ok_or_else(|| String::from("No microphone found"))?;
    let result = write_all(path, most, shared, ear);
    mic::close(ear);
    result
}

fn write_all(path: &str, most: u64, shared: &Shared, ear: u32) -> Result<(), String> {
    let text = |e: fs::FsError| format!("{}", e);
    fs::write_any(path, &header(0)).map_err(text)?;
    let file = fs::open_handle(path).map_err(text)?;
    let mut block = [[0i16; 2]; 1024];
    let (mut frames, mut noted) = (0u64, 0u64);
    while !shared.stop.load(Ordering::Acquire) && !tasks::should_stop() && frames < most {
        let room = ((most - frames) as usize).min(block.len());
        let Some(n) = mic::read(ear, &mut block[..room]) else { return Err(String::from("The microphone is gone")) };
        if n == 0 {
            tasks::sleep(2);
            continue;
        }
        let bytes: Vec<u8> = block[..n].iter().flat_map(|f| (((f[0] as i32 + f[1] as i32) / 2) as i16).to_le_bytes()).collect();
        file.write(Some(44 + frames as usize * 2), &bytes).map_err(text)?;
        frames += n as u64;
        shared.frames.store(frames, Ordering::Release);
        if frames - noted > 2 * mic::RATE as u64 {
            noted = frames;
            file.write(Some(0), &header(frames)).map_err(text)?;
        }
    }
    file.write(Some(0), &header(frames)).map_err(text)?;
    file.flush().map_err(text)
}

impl Recorder {
    pub fn new() -> Recorder {
        Recorder { shared: None, mic: mic::info(), bars: [0; BARS], files: Vec::new(), seen: u64::MAX, message: None, due: 0, want: None }
    }

    fn start(&mut self) {
        self.message = None;
        let dir = folder();
        if !FS.lock().is_dir(&dir) {
            if let Err(e) = FS.lock().mkdir(&dir) {
                self.message = Some((false, format!("{}", e)));
                return;
            }
        }
        let t = crate::rtc::now();
        let path = fs::join(&dir, &format!("Recording {}-{:02}-{:02} {:02}.{:02}.{:02}.wav", t.year, t.month, t.day, t.hour, t.minute, t.second));
        let shared = Arc::new(Shared::default());
        let mine = shared.clone();
        let task = tasks::spawn("record", true, move || {
            tasks::set_nice(0, -5);
            let result = record(&path, LONGEST, &mine);
            *mine.done.lock() = Some(result.map(|_| path));
            String::new()
        });
        match task {
            Some(task) => {
                tasks::release(task); // หน้าต่างถูกปิด = Drop ตั้ง stop งานจบเองพร้อมไฟล์ที่ครบ
                self.shared = Some(shared);
                self.bars = [0; BARS];
            }
            None => self.message = Some((false, String::from("Too many tasks running"))),
        }
    }

    fn toggle(&mut self) {
        match &self.shared {
            Some(s) => s.stop.store(true, Ordering::Release),
            None if self.mic.ready => self.start(),
            None => {}
        }
    }

    pub fn update(&mut self, now: u64) -> bool {
        if now < self.due {
            return false;
        }
        self.due = now + 6;
        let info = mic::info();
        let mut changed = (info.on, info.ready, &info.sources) != (self.mic.on, self.mic.ready, &self.mic.sources);
        self.mic = info;
        if let Some(shared) = self.shared.clone() {
            self.bars.rotate_left(1);
            self.bars[BARS - 1] = self.mic.level;
            changed = true;
            if let Some(result) = shared.done.lock().take() {
                self.shared = None;
                self.message = Some(match result {
                    Ok(path) => (true, format!("Saved {}", fs::base_name(&path))),
                    Err(why) => (false, why),
                });
            }
        }
        let version = FS.lock().version();
        if version != self.seen {
            self.seen = version;
            let dir = folder(); // หาบ้านก่อนล็อก FS เสมอ (users::home ล็อกเอง)
            let mut files: Vec<(String, usize)> = FS.lock().list_dir(&dir).into_iter().filter(|e| !e.is_dir && crate::music::is_music_name(&e.name)).map(|e| (e.name, e.size)).collect();
            files.sort_by(|a, b| b.0.cmp(&a.0)); // ชื่อขึ้นต้นด้วยวันเวลา: ใหม่สุดก่อน
            changed |= files != self.files;
            self.files = files;
        }
        changed
    }

    fn button(&self) -> Rect {
        Rect::new(PIXEL_WIDTH / 2 - 34, 150, 68, 68)
    }

    fn row(&self, i: usize) -> Rect {
        Rect::new(16, 274 + i as i32 * 32, PIXEL_WIDTH - 32, 30)
    }

    fn link(&self) -> Rect {
        Rect::new(PIXEL_WIDTH - 116, 244, 100, 24)
    }

    pub fn click(&mut self, x: i32, y: i32) {
        if self.button().contains(x, y) {
            self.toggle();
        } else if (!self.mic.on || !self.mic.ready) && y < 40 {
            self.want = Some(Want::Settings);
        } else if self.link().contains(x, y) && !self.files.is_empty() {
            self.want = Some(Want::Show(folder()));
        } else if let Some((name, _)) = (0..self.files.len().min(ROWS)).find(|&i| self.row(i).contains(x, y)).map(|i| &self.files[i]) {
            self.want = Some(Want::Play(fs::join(&folder(), name)));
        }
    }

    pub fn key(&mut self, key: Key) {
        if matches!(key, Key::Char(' ' | '\n')) {
            self.toggle();
        }
    }

    pub fn draw(&self, c: &mut Canvas, x: i32, y: i32) {
        let (text, dim) = (theme::TEXT.now(), theme::DIM.now());
        c.fill_rect(Rect::new(x, y, PIXEL_WIDTH, PIXEL_HEIGHT), theme::PAGE.now());
        let source = self.mic.sources.iter().find(|s| s.2).map_or("", |s| s.0);
        let (line, color) = match (self.mic.ready, self.mic.on) {
            (false, _) => ("No microphone found", BAD.now()),
            (_, false) => ("The microphone is turned off. Click to open its settings", BAD.now()),
            _ => (source, dim),
        };
        c.draw_text(x + (PIXEL_WIDTH - text_width(line)) / 2, y + 14, line, color);
        let recording = self.shared.is_some();
        let seconds = self.shared.as_ref().map_or(0, |s| s.frames.load(Ordering::Acquire) / mic::RATE as u64);
        let clock = format!("{:02}:{:02}:{:02}", seconds / 3600, seconds / 60 % 60, seconds % 60);
        c.draw_text_scaled(x + (PIXEL_WIDTH - text_width_big(&clock)) / 2, y + 42, &clock, if recording { text } else { dim }, 2);
        // ความแรงของเสียง ไหลจากขวาไปซ้าย
        for (i, &level) in self.bars.iter().enumerate() {
            let h = (level as i32 * 56 / 100).max(3);
            c.blend_round(Rect::new(x + 20 + i as i32 * 8, y + 108 - h / 2, 5, h), 2, if recording { theme::ACCENT.now() } else { theme::BUTTON.now() }, 255);
        }
        let b = self.button();
        let b = Rect::new(b.x + x, b.y + y, b.w, b.h);
        c.blend_round(b, 34, theme::BUTTON.now(), 255);
        if recording {
            c.blend_round(Rect::new(b.x + 21, b.y + 21, 26, 26), 6, RED, 255);
        } else {
            c.blend_round(Rect::new(b.x + 10, b.y + 10, 48, 48), 24, if self.mic.ready { RED } else { dim }, 255);
        }
        if let Some((ok, message)) = &self.message {
            let shown = fit_text(message, PIXEL_WIDTH - 40);
            c.draw_text(x + (PIXEL_WIDTH - text_width(&shown)) / 2, y + 226, &shown, if *ok { theme::GOOD.now() } else { BAD.now() });
        }
        c.draw_text(x + 20, y + 248, if self.files.is_empty() { "Your recordings will be listed here" } else { "Recordings" }, dim);
        if !self.files.is_empty() {
            let l = self.link();
            let label = "Open folder";
            c.draw_text(x + l.right() - text_width(label), y + l.y + 4, label, theme::ACCENT.now());
        }
        for (i, (name, size)) in self.files.iter().take(ROWS).enumerate() {
            let r = self.row(i);
            let r = Rect::new(r.x + x, r.y + y, r.w, r.h);
            c.blend_round(r, 8, theme::CARD.now(), 255);
            let s = size.saturating_sub(44) / 2 / mic::RATE;
            let length = format!("{}:{:02}", s / 60, s % 60);
            c.draw_text(r.x + 12, r.y + 7, &fit_text(name.trim_end_matches(".wav"), r.w - 90), text);
            c.draw_text(r.right() - 12 - text_width(&length), r.y + 7, &length, dim);
        }
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        if let Some(s) = &self.shared {
            s.stop.store(true, Ordering::Release);
        }
    }
}

pub fn shared() -> Shared {
    Shared::default()
}
