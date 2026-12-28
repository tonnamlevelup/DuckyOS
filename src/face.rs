// face.rs — รูปโปรไฟล์ของแต่ละคน: หน้าใส่รหัสและหน้า Accounts
//
// - รูปที่เลือกถูกตัดเป็นสี่เหลี่ยมจัตุรัสแล้วเก็บเป็น PNG เล็ก ๆ ที่ ~/.face (ลบต้นฉบับได้)
// - หน้าล็อกยังไม่มีใครล็อกอิน: งาน "faces" อ่านในนามของเจ้าของแต่ละไฟล์ และจำกัดขนาดก่อนถอดเสมอ
// - ถอดและย่อในงานเบื้องหลังทั้งหมด desktop หยิบแต่ภาพที่ตัดเป็นวงกลมแล้ว

use crate::fs::FS;
use crate::image::{self, Image};
use crate::spin::SpinLock;
use crate::tasks;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering};

const FILE: &str = ".face";
const SIDE: usize = 192; // ขนาดในไฟล์
pub const BIG: usize = 140; // หน้าใส่รหัส
pub const SMALL: usize = 28; // แถวในหน้า Accounts
const MOST: usize = 1 << 20;

struct Face {
    uid: u32,
    big: Arc<Vec<u8>>,
    small: Arc<Vec<u8>>,
}

static FACES: SpinLock<Vec<Face>> = SpinLock::new(Vec::new());
static VERSION: AtomicU32 = AtomicU32::new(0);

// เปลี่ยนเมื่อมีรูปใหม่หรือรูปหายไป
pub fn version() -> u32 {
    VERSION.load(Ordering::Acquire)
}

pub fn big(uid: u32) -> Option<Arc<Vec<u8>>> {
    FACES.lock().iter().find(|f| f.uid == uid).map(|f| f.big.clone())
}

pub fn small(uid: u32) -> Option<Arc<Vec<u8>>> {
    FACES.lock().iter().find(|f| f.uid == uid).map(|f| f.small.clone())
}

// ย่อแล้วตัดเป็นวงกลมขอบเรียบ (สีคูณความทึบไว้แล้ว แบบที่ draw_rgba ต้องการ)
fn round(picture: &Image, side: usize) -> Arc<Vec<u8>> {
    let small = image::fit(Image { width: picture.width, height: picture.height, pixels: picture.pixels.clone() }, side, side, false);
    let r = side as i64 * 8; // หน่วยละ 1/16 จุด
    let mut out = Vec::with_capacity(side * side * 4);
    for (i, p) in small.pixels.iter().enumerate() {
        let (x, y) = ((i % side) as i64 * 16, (i / side) as i64 * 16);
        // แต่ละจุดดู 16 จุดย่อย อยู่ในวงกี่จุด = ทึบแค่ไหน
        let inside = (0..16).filter(|k| {
            let (dx, dy) = (x + 2 + k % 4 * 4 - r, y + 2 + k / 4 * 4 - r);
            dx * dx + dy * dy <= r * r
        }).count() as u32;
        let a = inside * 255 / 16;
        out.extend([p & 255, p >> 8 & 255, p >> 16 & 255, 255].map(|v| (v * a / 255) as u8));
    }
    Arc::new(out)
}

fn remember(uid: u32, picture: &Image) {
    let face = Face { uid, big: round(picture, BIG), small: round(picture, SMALL) };
    let mut faces = FACES.lock();
    faces.retain(|f| f.uid != uid);
    faces.push(face);
    drop(faces);
    VERSION.fetch_add(1, Ordering::AcqRel);
}

fn forget(uid: u32) {
    FACES.lock().retain(|f| f.uid != uid);
    VERSION.fetch_add(1, Ordering::AcqRel);
}

// หน้าล็อกอินเปิดขึ้นมา: อ่านรูปของทุกคนที่ยังไม่มี
pub fn load(users: &[crate::users::User]) {
    let wanted: Vec<crate::users::User> = users.iter().filter(|u| small(u.uid).is_none()).cloned().collect();
    if wanted.is_empty() {
        return;
    }
    let task = tasks::spawn("faces", false, move || {
        for user in wanted {
            // อ่านในนามของเจ้าของ: ทางลัดที่ชี้ไปไฟล์ของคนอื่นจึงอ่านไม่ออก
            let _him = tasks::AsUser::new(crate::users::cred_of(&user));
            let path = crate::fs::join(&user.home, FILE);
            let ok = FS.lock().stat(&path).is_ok_and(|e| !e.is_dir && e.special == 0 && e.size <= MOST);
            let data = if ok { crate::fs::read_any(&path).ok() } else { None };
            if let Some(p) = data.and_then(|d| image::decode(&d).ok()) {
                remember(user.uid, &p);
            }
        }
        String::new()
    });
    if let Some(task) = task {
        tasks::release(task);
    }
}

// ผู้ใช้เลือกรูปนี้ (ผลบอกทางแจ้งเตือน)
pub fn choose(path: String) {
    let task = tasks::spawn("face", true, move || {
        let text = match make(&path) {
            Ok(()) => String::from("This is your profile picture now"),
            Err(why) => alloc::format!("Can't use this picture: {}", why),
        };
        crate::downloads::tell(text);
        String::new()
    });
    if let Some(task) = task {
        tasks::release(task);
    }
}

fn make(path: &str) -> Result<(), String> {
    let text = |e: crate::fs::FsError| alloc::format!("{}", e);
    let data = crate::fs::read_any(path).map_err(text)?;
    let picture = image::decode_large(&data, crate::heap::free_bytes()).map_err(|e| alloc::format!("{}", e))?;
    let picture = image::fit(picture, SIDE, SIDE, false);
    let rgb: Vec<u8> = picture.pixels.iter().flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8]).collect();
    let png = crate::png::encode(SIDE, SIDE, &rgb);
    let home = crate::fs::join(&crate::users::home(), FILE);
    FS.lock().write(&home, &png, false).map_err(text)?;
    remember(tasks::cred().uid, &picture);
    Ok(())
}

pub fn remove() {
    let path = crate::fs::join(&crate::users::home(), FILE);
    let _ = FS.lock().remove(&path);
    forget(tasks::cred().uid);
}
