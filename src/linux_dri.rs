// linux_dri.rs — /dev/dri/renderD128: ประตูที่โปรแกรม Linux ใช้สั่งการ์ดจอวาด (ส่วนหนึ่งของ linux.rs)
//
// แนวคิด OS:
// - บน Linux โปรแกรมไม่เคยแตะการ์ดจอเอง: เรียก OpenGL → ไลบรารี Mesa แปลเป็นคำสั่งของการ์ดรุ่นนั้น → ส่งให้เคอร์เนล
//   ผ่าน ioctl ของไฟล์นี้ ส่วนของเคอร์เนลเรียกว่า DRM
// - Mesa มีไดรเวอร์ชื่อ "virgl" สำหรับการ์ดของ QEMU อยู่แล้ว เราจึงพูดภาษาเดียวกับไดรเวอร์ virtio_gpu ของ Linux
// - render node (renderD128) = วาดได้อย่างเดียว ยุ่งกับจอไม่ได้ จอเป็นของ desktop (Linux แยกเป็น card0)
// - โปรแกรมเรียกภาพด้วย "handle" = เลขในตารางของไฟล์ที่ตัวเองเปิด เลขของคนอื่นใช้ไม่ได้
//   ส่งภาพให้โปรแกรมอื่น (หรือให้ desktop) ด้วยการเปลี่ยนเป็น fd ก่อน (PRIME / dma-buf) แล้วส่ง fd ไปทาง socket
//
// ที่มาของเลข: virtgpu_drm.h และ drm.h ของ Linux (MIT) ใช้เป็นข้อมูลอ้างอิง
// ที่ยังไม่มี (ตอบว่าไม่มี Mesa เลือกทางอื่นเอง): blob, fence แบบ fd, syncobj

use super::*;
use crate::render::{self, Context, Picture, Shape};
use alloc::collections::BTreeMap;

const EBUSY: i64 = 16;
const MOST_PICTURES: usize = 65_536; // ต่อโปรแกรม
const MOST_BYTES: u64 = 1 << 30;
const LONGEST_LIST: u32 = 4 << 20;

pub const MAJOR: u64 = 226;
pub const RENDER: u64 = 128;

// ไฟล์ที่เปิดไว้หนึ่งครั้ง
pub struct Card {
    inner: SpinLock<Inner>,
}

#[derive(Default)]
struct Inner {
    context: Option<Arc<Context>>, // เปิดเมื่อใช้จริง: หลายโปรแกรมแค่เปิดไฟล์มาดูว่าเป็นการ์ดอะไร
    pictures: BTreeMap<u32, Arc<Picture>>,
    next: u32,
    bytes: u64,
}

impl Card {
    pub fn open() -> Arc<Card> {
        Arc::new(Card { inner: SpinLock::new(Inner::default()) })
    }

    fn context(&self) -> Result<Arc<Context>, i64> {
        let mut inner = self.inner.lock();
        if inner.context.is_none() {
            inner.context = Some(Arc::new(Context::new().ok_or(-EBUSY)?));
        }
        inner.context.clone().ok_or(-EBUSY)
    }

    fn picture(&self, handle: u32) -> Result<Arc<Picture>, i64> {
        self.inner.lock().pictures.get(&handle).cloned().ok_or(-ENOENT)
    }

    // ใส่ภาพลงตาราง คืน handle (ภาพเดิมได้เลขเดิม: Mesa ใช้ดูว่าเป็นภาพเดียวกันไหม)
    fn keep(&self, picture: Arc<Picture>) -> Result<u32, i64> {
        let context = self.context()?;
        let mut inner = self.inner.lock();
        if let Some((handle, _)) = inner.pictures.iter().find(|(_, p)| p.id == picture.id) {
            return Ok(*handle);
        }
        let cost = picture.shape.cost();
        if inner.pictures.len() >= MOST_PICTURES || inner.bytes + cost > MOST_BYTES {
            return Err(-ENOMEM);
        }
        context.attach(&picture);
        inner.bytes += cost;
        inner.next += 1;
        let handle = inner.next;
        inner.pictures.insert(handle, picture);
        Ok(handle)
    }

    fn let_go(&self, handle: u32) -> i64 {
        let gone = {
            let mut inner = self.inner.lock();
            let Some(p) = inner.pictures.remove(&handle) else { return -EINVAL };
            inner.bytes -= p.shape.cost();
            if let Some(c) = &inner.context {
                c.detach(&p);
            }
            p
        };
        drop(gone); // คนสุดท้าย = ทิ้งจากการ์ด (นอกกุญแจ)
        0
    }

    // หน่วยความจำของภาพสำหรับ mmap: offset ที่เราบอกไปตอน MAP มีเลข handle อยู่ในนั้น
    pub fn map(&self, offset: u64, length: u64) -> Result<Arc<SharedMemory>, i64> {
        let picture = self.picture((offset >> 32) as u32).map_err(|_| -EINVAL)?;
        if offset as u32 != 0 || length > page_up(picture.size as u64) {
            return Err(-EINVAL);
        }
        picture.memory().map_err(|_| -ENOMEM)
    }

    pub fn control(&self, request: u64, argument: u64) -> i64 {
        if request >> 8 & 0xFF != 0x64 {
            return -ENOTTY;
        }
        let size = (request >> 16 & 0x3FFF).min(128);
        let mut b = [0u8; 128];
        let Some(given) = user_slice(argument, size) else { return -EFAULT };
        b[..size as usize].copy_from_slice(&given);
        drop(given);
        match self.ask(request as u8, &mut b) {
            Ok(()) => put(argument, &b[..size as usize]),
            Err(e) => e,
        }
    }

    // b = โครงสร้างของคำสั่งนั้น คำตอบเขียนกลับลงที่เดิม
    fn ask(&self, number: u8, b: &mut [u8; 128]) -> Result<(), i64> {
        let word = |i: usize| u32::from_le_bytes([b[i * 4], b[i * 4 + 1], b[i * 4 + 2], b[i * 4 + 3]]);
        let long = |i: usize| word(i) as u64 | (word(i + 1) as u64) << 32;
        let done = |e: i64| if e < 0 { Err(e) } else { Ok(()) };
        match number {
            // VERSION: ชื่อไดรเวอร์ Mesa ดูจากชื่อนี้ว่าจะใช้ virgl (รุ่น 0.0 = ไม่มี fence แบบ fd)
            0x00 => {
                let (names, mut out) = ([&b"virtio_gpu"[..], b"0", b"virtio GPU"], [0u64; 3]);
                for (i, name) in names.iter().enumerate() {
                    let (room, at) = (long(4 + i * 4), long(6 + i * 4));
                    if at != 0 && room > 0 {
                        done(put(at, &name[..name.len().min(room as usize)]))?;
                    }
                    out[i] = name.len() as u64;
                }
                b[..12].fill(0);
                (0..3).for_each(|i| b[16 + i * 16..24 + i * 16].copy_from_slice(&out[i].to_le_bytes()));
                Ok(())
            }
            // GEM_CLOSE
            0x09 => done(self.let_go(word(0))),
            // GET_CAP
            0x0C => {
                let value: u64 = match long(0) {
                    5 => 3, // PRIME: ส่งออกและรับเข้าได้
                    6 => 1, // เวลาเป็นแบบไม่ถอยหลัง
                    0x13 | 0x14 => 0,
                    _ => return Err(-EINVAL),
                };
                b[8..16].copy_from_slice(&value.to_le_bytes());
                Ok(())
            }
            // PRIME_HANDLE_TO_FD
            0x2D => {
                let (handle, flags) = (word(0), word(1));
                let fd = add_fd(Object::Picture(self.picture(handle)?), flags as u64 & 0x80000 | 2, 0);
                done(fd)?;
                b[8..12].copy_from_slice(&(fd as i32).to_le_bytes());
                Ok(())
            }
            // PRIME_FD_TO_HANDLE
            0x2E => {
                let Some(Object::Picture(p)) = object(word(2) as u64) else { return Err(-EINVAL) };
                let handle = self.keep(p)?;
                b[..4].copy_from_slice(&handle.to_le_bytes());
                Ok(())
            }
            // MAP
            0x41 => {
                let handle = word(2);
                let picture = self.picture(handle)?;
                picture.memory().map_err(|_| -ENOMEM)?;
                b[..8].copy_from_slice(&((handle as u64) << 32).to_le_bytes());
                Ok(())
            }
            // EXECBUFFER
            0x42 => {
                let (flags, size, commands, list, count) = (word(0), word(1), long(2), long(4), word(6));
                if flags != 0 || size > LONGEST_LIST || size % 4 != 0 || count as usize > MOST_PICTURES {
                    return Err(-EINVAL);
                }
                let context = self.context()?;
                let commands = user_slice(commands, size as u64).ok_or(-EFAULT)?.to_vec();
                let handles = user_slice(list, count as u64 * 4).ok_or(-EFAULT)?.to_vec();
                let mut used = Vec::with_capacity(count as usize);
                {
                    let inner = self.inner.lock();
                    for i in 0..count as usize {
                        used.push(inner.pictures.get(&u32_at(&handles, i * 4).unwrap_or(0)).ok_or(-ENOENT)?.clone());
                    }
                }
                let job = context.draw(commands, &used);
                used.iter().for_each(|p| p.used_by(job));
                Ok(())
            }
            // GETPARAM
            0x43 => {
                let value: u32 = match long(0) {
                    1 | 2 => 1,     // วาดสามมิติได้, ถามความสามารถชุดที่สองได้
                    3..=8 => 0, // blob, context แบบอื่น ฯลฯ
                    _ => return Err(-EINVAL),
                };
                done(put(long(2), &value.to_le_bytes()))
            }
            // RESOURCE_CREATE
            0x44 => {
                let shape = Shape { target: word(0), format: word(1), bind: word(2), width: word(3), height: word(4), depth: word(5), layers: word(6), last_level: word(7), samples: word(8), flags: word(9) };
                let size = word(12);
                // ก้อนข้อมูล 8 ไบต์ที่ไม่บอกว่าเอาไปทำอะไร (CUSTOM) = Mesa ใช้ถามว่าการ์ดวาดถึงไหนแล้ว
                let fence = shape.target == 0 && shape.bind == 1 << 17 && shape.width <= 8;
                if shape.cost().max(size as u64) > MOST_BYTES || shape.target > 8 || shape.target != 0 && (shape.width > 16384 || shape.height > 16384) {
                    return Err(-EINVAL);
                }
                self.context()?;
                let picture = Picture::new(shape, size.max(1) as usize, fence).ok_or(-ENOMEM)?;
                let id = picture.id;
                let handle = self.keep(picture)?;
                b[40..44].copy_from_slice(&handle.to_le_bytes());
                b[44..48].copy_from_slice(&id.to_le_bytes());
                Ok(())
            }
            // RESOURCE_INFO
            0x45 => {
                let picture = self.picture(word(0))?;
                b[4..8].copy_from_slice(&picture.id.to_le_bytes());
                b[8..12].copy_from_slice(&(page_up(picture.size as u64) as u32).to_le_bytes());
                b[12..16].fill(0);
                Ok(())
            }
            // TRANSFER_FROM_HOST / TRANSFER_TO_HOST
            0x46 | 0x47 => {
                let picture = self.picture(word(0))?;
                let area = [word(1), word(2), word(3), word(4), word(5), word(6)];
                self.context()?.transfer(&picture, number == 0x47, area, word(7), word(8) as u64, word(9), word(10)).map_err(|_| -ENOMEM)?;
                Ok(())
            }
            // WAIT
            0x48 => {
                let job = self.picture(word(0))?.busy();
                if word(1) & 1 != 0 {
                    return if render::ask(job) { Err(-EBUSY) } else { Ok(()) };
                }
                if render::wait(job) { Ok(()) } else { Err(-EINTR) }
            }
            // GET_CAPS
            0x49 => {
                let (id, version, at, room) = (word(0), word(1), long(2), word(4) as usize);
                let data = render::abilities(id, version).ok_or(-EINVAL)?;
                done(put(at, &data[..data.len().min(room)]))
            }
            0x0A..=0x0F | 0xA0..=0xFF => Err(-EACCES), // ของจอ: render node ไม่มีสิทธิ์
            _ => Err(-EINVAL),
        }
    }
}

// ioctl ของภาพที่ส่งต่อกันได้ (dma-buf): SYNC = "จะเริ่ม/เลิกแตะด้วย CPU" ของเราไม่ต้องทำอะไร
pub fn picture_control(request: u64) -> i64 {
    if request & 0xFFFF == 0x6200 { 0 } else { -ENOTTY }
}

// ---------- /dev/dri และ /sys ----------

// โปรแกรมสั่งการ์ดจอวาดได้ไหม: การ์ดของ QEMU (render.rs) หรือการ์ด Intel ในเครื่องจริง (intel_render.rs)
pub fn offered() -> bool {
    render::offered() || crate::intel_render::ready()
}

pub fn device(name: &str) -> Option<Node> {
    if !offered() {
        return None;
    }
    Some(match name {
        "" => Node::Folder(alloc::vec![(String::from("renderD128"), 2)]),
        "renderD128" if !render::offered() => Node::Thing(Object::Intel(i915::File::open())),
        "renderD128" => Node::Thing(Object::Card(Card::open())),
        _ => return None,
    })
}

// libdrm ถามจาก /sys ว่าไฟล์อุปกรณ์นี้คือการ์ดใบไหนบนบัส PCI
pub fn about(name: &str) -> Option<Node> {
    if !offered() {
        return None;
    }
    static PLACE: SpinLock<Option<(String, [u32; 3])>> = SpinLock::new(None);
    let (place, [id, class, sub]) = {
        let mut kept = PLACE.lock();
        if kept.is_none() {
            let intel = if render::offered() { None } else { crate::intel_render::card() };
            let d = if intel.is_some() { crate::pci::Device { bus: 0, slot: 2, function: 0 } } else { crate::pci::find(crate::virtio::VENDOR, 0x1050)? };
            *kept = Some(if let Some(card) = intel.filter(|_| crate::intel_gpu::faking()) {
                (String::from("0000:00:02.0"), [card.id << 16 | 0x8086, 0x0300_0000 | card.revision, 0x06DC_1028])
            } else { (format!("0000:{:02x}:{:02x}.{}", d.bus, d.slot, d.function), [d.read32(0), d.read32(8), d.read32(0x2C)]) });
        }
        kept.clone()?
    };
    let text = |s: String| Some(Node::Text(s));
    let files = |list: &[&str]| list.iter().map(|n| (String::from(*n), 8)).collect::<Vec<_>>();
    let rest = match name {
        "" => return Some(Node::Folder(alloc::vec![(format!("{}:{}", MAJOR, RENDER), proc::FOLDER)])),
        _ => name.strip_prefix("226:128")?.trim_start_matches('/'),
    };
    match rest {
        "" => {
            let mut list = files(&["dev", "uevent"]);
            list.push((String::from("device"), proc::FOLDER));
            Some(Node::Folder(list))
        }
        "dev" => text(format!("{}:{}\n", MAJOR, RENDER)),
        "uevent" => text(format!("MAJOR={}\nMINOR={}\nDEVNAME=dri/renderD128\nDEVTYPE=drm_minor\n", MAJOR, RENDER)),
        "device" => {
            let mut list = files(&["class", "device", "revision", "subsystem_device", "subsystem_vendor", "uevent", "vendor"]);
            list.push((String::from("drm"), proc::FOLDER));
            list.push((String::from("subsystem"), 10));
            Some(Node::Folder(list))
        }
        "device/drm" => Some(Node::Folder(alloc::vec![(String::from("renderD128"), proc::FOLDER)])),
        "device/drm/renderD128" => Some(Node::Folder(Vec::new())),
        "device/subsystem" => Some(Node::Link(String::from("../../../bus/pci"), None)),
        "device/vendor" => text(format!("0x{:04x}\n", id & 0xFFFF)),
        "device/device" => text(format!("0x{:04x}\n", id >> 16)),
        "device/class" => text(format!("0x{:06x}\n", class >> 8)),
        "device/revision" => text(format!("0x{:02x}\n", class & 0xFF)),
        "device/subsystem_vendor" => text(format!("0x{:04x}\n", sub & 0xFFFF)),
        "device/subsystem_device" => text(format!("0x{:04x}\n", sub >> 16)),
        "device/uevent" => text(format!("DRIVER={}\nPCI_CLASS={:X}\nPCI_ID={:04X}:{:04X}\nPCI_SUBSYS_ID={:04X}:{:04X}\nPCI_SLOT_NAME={}\n", if id & 0xFFFF == 0x8086 { "i915" } else { "virtio-pci" }, class >> 8, id & 0xFFFF, id >> 16, sub & 0xFFFF, sub >> 16, place)),
        _ => None,
    }
}
