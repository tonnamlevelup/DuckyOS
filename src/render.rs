// render.rs — ให้โปรแกรมสั่งการ์ดจอวาดได้เอง (ส่วนกลางของเคอร์เนล; ประตูที่โปรแกรมเห็นคือ linux_dri.rs)
//
// แนวคิด OS:
// - การ์ดจอมีใบเดียว แต่คนใช้มีหลายคน: desktop และโปรแกรมทุกตัว เคอร์เนลเป็นคนแบ่ง (Linux เรียกส่วนนี้ว่า DRM)
// - แต่ละโปรแกรมได้ "context" ของตัวเอง = โลกของคำสั่งวาดที่แยกจากกัน โปรแกรมหนึ่งสั่งผิด context นั้นหยุดทำงาน
//   ตัวอื่นและ desktop ไม่กระทบ และภาพของใครใช้ได้เฉพาะ context ที่เคอร์เนลผูกให้เท่านั้น
//   นี่คือกำแพงที่กันไม่ให้โปรแกรมหนึ่งอ่านหน้าจอของอีกโปรแกรม: การเดาเลขของภาพจึงไม่ช่วยอะไร
// - "ภาพ" (Picture) อยู่ในหน่วยความจำของการ์ด มีสำเนาใน RAM เฉพาะเมื่อโปรแกรมขอเขียนหรืออ่านด้วย CPU
// - คำสั่งทุกอันเข้าคิวเดียวกันตามลำดับ โปรแกรมวาดเสร็จแล้วบอก desktop ว่า "ภาพพร้อม" ได้ทันทีโดยไม่ต้องรอการ์ด:
//   คำสั่งของ desktop ที่หยิบภาพนั้นไปวางบนจออยู่ถัดไปในคิวเสมอ
// - ภาพหนึ่งใบมีหลายคนถือได้ (โปรแกรม, หน้าต่าง, แอนิเมชันตอนปิด) คนสุดท้ายเลิกถือ = ทิ้งจากการ์ด

use crate::spin::SpinLock;
use crate::vm::SharedMemory;
use crate::{tasks, virtio_gpu};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};

const UNREF: u32 = 0x102;
const ATTACH_BACKING: u32 = 0x106;
const DETACH_BACKING: u32 = 0x107;
const CAPSET_INFO: u32 = 0x108;
const CAPSET: u32 = 0x109;
const CONTEXT_CREATE: u32 = 0x200;
const CONTEXT_DESTROY: u32 = 0x201;
const CONTEXT_ATTACH: u32 = 0x202;
const CONTEXT_DETACH: u32 = 0x203;
const CREATE_3D: u32 = 0x204;
const TO_HOST: u32 = 0x205;
const FROM_HOST: u32 = 0x206;
const SUBMIT: u32 = 0x207;

// ในรายการคำสั่งวาดของ virgl
const TRANSFER: u32 = 43;
const COPY_TRANSFER: u32 = 45;

const PAGE: usize = 4096;
const FIRST_CONTEXT: u32 = 2; // 1 = ของ desktop (virgl.rs)
const MOST_CONTEXTS: u32 = 48; // ตัวแปลคำสั่งฝั่ง QEMU รุ่นเก่ารับได้ 64
const MOST_WAITING: usize = 6; // งานที่ค้างในแถวเกินนี้ คนสั่งต้องรอ (ไม่งั้นโปรแกรมเดียวจองการ์ดล่วงหน้ายาว จอจะหน่วง)
const MOST_ON_CARD: u64 = 1536 << 20;
const FIRST_PICTURE: u32 = 0x4000_0000; // ไม่ชนกับเลขของ desktop (virgl.rs เริ่มที่ 0x1000_0000)

static NEXT_PICTURE: AtomicU32 = AtomicU32::new(FIRST_PICTURE);
static NEXT_JOB: AtomicU64 = AtomicU64::new(1);
static CONTEXTS: SpinLock<u64> = SpinLock::new(0); // บิตละ context ที่ใช้อยู่
static PICTURES: AtomicUsize = AtomicUsize::new(0);
static CARD_BYTES: AtomicUsize = AtomicUsize::new(0);
static RAM_BYTES: AtomicUsize = AtomicUsize::new(0);

// ให้โปรแกรมใช้การ์ดได้ไหม: เฉพาะเมื่อการ์ดกำลังวาด desktop อยู่จริง (ผ่านการทดสอบมาแล้ว)
pub fn offered() -> bool {
    crate::compose::active()
}

// ---------- งาน ----------

// ส่งงานให้การ์ด คืนเลขงาน ไว้ถามว่าเสร็จหรือยัง (may_wait = แถวยาวแล้วรอก่อนได้)
// drawn = "เสร็จ" หมายถึงการ์ดวาดเสร็จจริง ไม่งั้นหมายถึงรับคำสั่งไปแล้ว (ใช้ RAM ของคำสั่งนั้นใหม่ได้)
fn submit(kind: u32, context: u32, words: &[u32], payload: Vec<u8>, drawn: bool, may_wait: bool, keep: Option<Arc<SharedMemory>>) -> u64 {
    if may_wait {
        pause_until(|| virtio_gpu::waiting_jobs() < MOST_WAITING);
    }
    let number = NEXT_JOB.fetch_add(1, Ordering::Relaxed);
    virtio_gpu::give(virtio_gpu::Job::new(number, kind, context, words, payload, drawn, keep));
    number
}

pub fn is_busy(job: u64) -> bool {
    job != 0 && virtio_gpu::is_pending(job)
}

// รอจนงานนี้เสร็จ false = โปรแกรมถูกสั่งหยุดระหว่างรอ
pub fn wait(job: u64) -> bool {
    pause_until(|| !is_busy(job))
}

// ถามแล้วไปทำอย่างอื่นต่อ (Mesa ถามแบบนี้ซ้ำ ๆ ระหว่างรอเฟรม): ยังไม่เสร็จก็สะกิดไว้ให้ครั้งหน้าได้คำตอบ
pub fn ask(job: u64) -> bool {
    let busy = is_busy(job);
    if busy {
        virtio_gpu::nudge(2_000_000);
    }
    busy
}

// การ์ดไม่มี interrupt ให้ (เราไม่ได้ขอ): ถามซ้ำ ช่วงแรกถี่เพราะส่วนใหญ่เสร็จในหลักสิบไมโครวินาที นานเข้าก็ยก CPU แล้วหลับ
fn pause_until(done: impl Fn() -> bool) -> bool {
    let start = crate::pic::nanoseconds();
    let mut first = true;
    loop {
        if done() {
            return true;
        }
        if core::mem::take(&mut first) {
            virtio_gpu::nudge(0); // อาจรองานที่ยังไม่ได้กดกริ่ง
        }
        let passed = crate::pic::nanoseconds() - start;
        if passed < 20_000 {
            core::hint::spin_loop();
            continue;
        }
        if tasks::should_stop() {
            return false;
        }
        virtio_gpu::nudge(500_000);
        if passed > 30_000_000 { tasks::sleep(1) } else { tasks::relax() }
    }
}

// ---------- ความสามารถของการ์ด ----------

struct Ability {
    id: u32,
    version: u32,
    data: Vec<u8>,
}

static ABILITIES: SpinLock<Option<Vec<Ability>>> = SpinLock::new(None);

// ตารางความสามารถชุดที่ id (1 = virgl, 2 = virgl2): Mesa อ่านเพื่อเลือกว่าจะใช้คำสั่งแบบไหนได้บ้าง
pub fn abilities(id: u32, version: u32) -> Option<Vec<u8>> {
    let mut kept = ABILITIES.lock();
    if kept.is_none() {
        let mut list = Vec::new();
        for i in 0..virtio_gpu::ability_sets().min(16) {
            let Some(info) = virtio_gpu::ask_long(CAPSET_INFO, &[i, 0], 40) else { continue };
            let word = |at: usize| u32::from_le_bytes([info[at], info[at + 1], info[at + 2], info[at + 3]]);
            let (id, version, size) = (word(24), word(28), word(32) as usize);
            if !matches!(id, 1 | 2) || size == 0 || size > 1 << 16 {
                continue; // ชุดอื่น (Vulkan, ส่งต่อไดรเวอร์จริง) เราไม่มีของที่มันต้องใช้
            }
            if let Some(mut data) = virtio_gpu::ask_long(CAPSET, &[id, version], 24 + size) {
                data.drain(..24);
                list.push(Ability { id, version, data });
            }
        }
        *kept = Some(list);
    }
    kept.as_ref()?.iter().find(|a| a.id == id && a.version >= version).map(|a| a.data.clone())
}

// ---------- context ----------

pub struct Context {
    pub id: u32,
}

impl Context {
    pub fn new() -> Option<Context> {
        let id = {
            let mut used = CONTEXTS.lock();
            let free = (0..MOST_CONTEXTS).find(|i| *used & 1 << i == 0)?;
            *used |= 1 << free;
            FIRST_CONTEXT + free
        };
        let mut words = [0u32; 18];
        words[0] = 7;
        words[2] = u32::from_le_bytes(*b"prog");
        words[3] = u32::from_le_bytes(*b"ram\0");
        submit(CONTEXT_CREATE, id, &words, Vec::new(), false, true, None);
        Some(Context { id })
    }

    // รายการคำสั่งวาดจากโปรแกรม: ตัวแปลฝั่ง QEMU ตรวจเองและเห็นเฉพาะภาพที่ผูกกับ context นี้
    // เราดูแค่หัวของแต่ละคำสั่ง (ชนิด | .. | ยาวกี่คำ << 16) หาคำสั่งย้ายข้อมูล: คำแรกหลังหัวคือเลขของภาพ
    pub fn draw(&self, commands: Vec<u8>, pictures: &[Arc<Picture>]) -> u64 {
        let word = |i: usize| commands.get(i * 4..i * 4 + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
        let mut at = 0;
        while let Some(head) = word(at) {
            if matches!(head & 0xFF, TRANSFER | COPY_TRANSFER) {
                if let Some(p) = word(at + 1).and_then(|id| pictures.iter().find(|p| p.id == id)) {
                    p.lend();
                }
            }
            at += (head >> 16) as usize + 1;
        }
        let size = commands.len() as u32;
        submit(SUBMIT, self.id, &[size, 0], commands, false, true, None)
    }

    pub fn attach(&self, picture: &Picture) {
        submit(CONTEXT_ATTACH, self.id, &[picture.id, 0], Vec::new(), false, false, None);
    }

    pub fn detach(&self, picture: &Picture) {
        submit(CONTEXT_DETACH, self.id, &[picture.id, 0], Vec::new(), false, false, None);
    }

    // ย้ายส่วน area ของภาพระหว่าง RAM กับการ์ด: (x, y, z, กว้าง, สูง, ลึก), ชั้น, เริ่มไบต์ไหนใน RAM, ไบต์ต่อแถว, ต่อแผ่น
    pub fn transfer(&self, picture: &Picture, to_card: bool, area: [u32; 6], level: u32, offset: u64, stride: u32, layer: u32) -> Result<u64, NoMemory> {
        picture.memory()?;
        let [x, y, z, w, h, d] = area;
        let words = [x, y, z, w, h, d, offset as u32, (offset >> 32) as u32, picture.id, level, stride, layer];
        let job = submit(if to_card { TO_HOST } else { FROM_HOST }, self.id, &words, Vec::new(), false, true, None);
        picture.used_by(job);
        Ok(job)
    }
}

impl Drop for Context {
    fn drop(&mut self) {
        submit(CONTEXT_DESTROY, self.id, &[], Vec::new(), false, false, None);
        // เลขนี้ใช้ใหม่ได้เลย: คำสั่งสร้างครั้งหน้าอยู่หลังคำสั่งทิ้งนี้ในคิว
        *CONTEXTS.lock() &= !(1 << (self.id - FIRST_CONTEXT));
    }
}

// ---------- ภาพ ----------

pub struct NoMemory;

// สิ่งที่โปรแกรมขอ (ชื่อช่องตามสเปก virtio-gpu)
#[derive(Clone, Copy, Default)]
pub struct Shape {
    pub target: u32, // 0 = ก้อนข้อมูลธรรมดา, 2 = ภาพสองมิติ, อื่น ๆ
    pub format: u32,
    pub bind: u32, // เอาไปทำอะไร
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    pub layers: u32,
    pub last_level: u32,
    pub samples: u32,
    pub flags: u32,
}

impl Shape {
    // ในการ์ดกินราวกี่ไบต์ (คิดจุดละ 4 ไบต์ ใช้จำกัดว่าโปรแกรมหนึ่งใช้ได้เท่าไร ไม่ต้องตรงเป๊ะ)
    pub fn cost(&self) -> u64 {
        if self.target == 0 {
            return self.width as u64;
        }
        let all = |v: u32| v.max(1) as u64;
        let one = all(self.width) * all(self.height).min(1 << 15) * all(self.depth).min(1 << 12) * 4;
        one.saturating_mul(all(self.layers)).saturating_mul(all(self.samples)) * if self.last_level > 0 { 4 } else { 3 } / 3
    }
}

// สำเนาใน RAM ของภาพหนึ่งใบ
enum Copy {
    None,  // ภาพส่วนใหญ่อยู่แต่ในการ์ด
    Token, // ผูกหน้าว่างไว้หนึ่งหน้า (ดู Picture::lend)
    Real(Arc<SharedMemory>),
}

// หน้าว่างที่ใช้แทนสำเนา ไม่มีโปรแกรมไหนเห็นหน้านี้
static SPARE: SpinLock<Option<Arc<SharedMemory>>> = SpinLock::new(None);

pub struct Picture {
    pub id: u32,
    pub shape: Shape,
    pub size: usize, // ในสำเนาบน RAM
    cost: usize,
    memory: SpinLock<Copy>,
    busy: AtomicU64, // งานล่าสุดที่ใช้ภาพนี้
}

impl Picture {
    // fence = โปรแกรมสร้างของชิ้นนี้ไว้ถามว่า "วาดถึงตรงนี้หรือยัง" จึงต้องรอการ์ดวาดเสร็จจริง
    // None = ทุกโปรแกรมรวมกันใช้ที่ในการ์ดเต็มโควตาแล้ว (การ์ดจริงเต็ม = desktop เองก็วาดไม่ได้)
    pub fn new(shape: Shape, size: usize, fence: bool) -> Option<Arc<Picture>> {
        if CARD_BYTES.load(Ordering::Relaxed) as u64 + shape.cost() > MOST_ON_CARD {
            return None;
        }
        let id = NEXT_PICTURE.fetch_add(1, Ordering::Relaxed);
        let s = &shape;
        let words = [id, s.target, s.format, s.bind, s.width, s.height, s.depth, s.layers, s.last_level, s.samples, s.flags, 0];
        let job = submit(CREATE_3D, 0, &words, Vec::new(), fence, true, None);
        let cost = shape.cost() as usize;
        PICTURES.fetch_add(1, Ordering::Relaxed);
        CARD_BYTES.fetch_add(cost, Ordering::Relaxed);
        Some(Arc::new(Picture { id, shape, size, cost, memory: SpinLock::new(Copy::None), busy: AtomicU64::new(job) }))
    }

    pub fn used_by(&self, job: u64) {
        self.busy.fetch_max(job, Ordering::Relaxed);
    }

    pub fn busy(&self) -> u64 {
        self.busy.load(Ordering::Relaxed)
    }

    // สำเนาบน RAM ที่โปรแกรมกับการ์ดเห็นร่วมกัน (สร้างครั้งแรกที่มีคนขอ)
    pub fn memory(&self) -> Result<Arc<SharedMemory>, NoMemory> {
        if let Copy::Real(m) = &*self.memory.lock() {
            return Ok(m.clone());
        }
        let bytes = self.size.next_multiple_of(PAGE);
        // หน้าพวกนี้ยกลง swap ไม่ได้และไม่นับเป็นของโปรแกรมไหน: ทุกโปรแกรมรวมกันใช้ได้ไม่เกินหนึ่งในสี่ของ RAM
        if RAM_BYTES.load(Ordering::Relaxed) + bytes > crate::heap::size() / 4 {
            return Err(NoMemory);
        }
        let new = SharedMemory::fixed(bytes / PAGE).or_else(|| crate::vm::reclaim(bytes).then(|| SharedMemory::fixed(bytes / PAGE)).flatten()).ok_or(NoMemory)?;
        let mut memory = self.memory.lock();
        match &*memory {
            Copy::Real(m) => return Ok(m.clone()), // อีก thread ทำเสร็จก่อน
            Copy::Token => {
                submit(DETACH_BACKING, 0, &[self.id, 0], Vec::new(), false, false, None);
            }
            Copy::None => {}
        }
        // บอกการ์ดว่าสำเนาอยู่ที่ไหนบ้าง หน้าที่ติดกันรวมเป็นช่วงเดียว
        let mut spans: Vec<(u64, u32)> = Vec::new();
        for frame in new.frames() {
            match spans.last_mut() {
                Some((at, length)) if *at + *length as u64 == frame && *length < 1 << 30 => *length += PAGE as u32,
                _ => spans.push((frame, PAGE as u32)),
            }
        }
        let payload = spans.iter().flat_map(|&(at, length)| [at as u32, (at >> 32) as u32, length, 0]).flat_map(u32::to_le_bytes).collect();
        submit(ATTACH_BACKING, 0, &[self.id, spans.len() as u32], payload, false, false, None);
        RAM_BYTES.fetch_add(bytes, Ordering::Relaxed);
        *memory = Copy::Real(new.clone());
        Ok(new)
    }

    // อ่านมุมซ้ายบน w x h ของภาพกลับมาให้ CPU (สี 0xAARRGGBB) รอการ์ดวาดของที่ค้างจนเสร็จ: ช้า ใช้เมื่อไม่มีทางอื่น
    pub fn read_back(&self, w: usize, h: usize) -> Option<Vec<u32>> {
        let bytes = w * h * 4;
        let space = SharedMemory::fixed(bytes.div_ceil(PAGE))?;
        let mut memory = self.memory.lock();
        // ยืมที่ใหม่มาผูกแทนสำเนาเดิมชั่วคราว (โปรแกรมอาจกำลังใช้สำเนาเดิมอยู่)
        let bind = |m: &Arc<SharedMemory>| {
            let frames = m.frames();
            let payload = frames.iter().flat_map(|&f| [f as u32, (f >> 32) as u32, PAGE as u32, 0]).flat_map(u32::to_le_bytes).collect();
            submit(ATTACH_BACKING, 0, &[self.id, frames.len() as u32], payload, false, false, None)
        };
        let unbind = || submit(DETACH_BACKING, 0, &[self.id, 0], Vec::new(), false, false, None);
        if !matches!(&*memory, Copy::None) {
            unbind();
        }
        bind(&space);
        submit(FROM_HOST, 0, &[0, 0, 0, w as u32, h as u32, 1, 0, 0, self.id, 0, w as u32 * 4, 0], Vec::new(), false, false, None);
        let job = submit(DETACH_BACKING, 0, &[self.id, 0], Vec::new(), false, false, Some(space.clone()));
        match &*memory {
            Copy::Real(m) => {
                bind(m);
            }
            Copy::Token => *memory = Copy::None, // ผูกใหม่เมื่อมีคำสั่งที่ต้องใช้
            Copy::None => {}
        }
        drop(memory);
        if !wait(job) {
            return None;
        }
        let mut out: Vec<u32> = Vec::new();
        out.try_reserve_exact(w * h).ok()?;
        for (i, frame) in space.frames().into_iter().enumerate() {
            let n = (w * h - i * PAGE / 4).min(PAGE / 4);
            // SAFETY: หน้านี้เป็นของ space ที่เราถืออยู่ และการ์ดเลิกเขียนแล้ว (งานสุดท้ายเสร็จ)
            out.extend_from_slice(unsafe { core::slice::from_raw_parts(frame as *const u32, n) });
        }
        if matches!(self.shape.format, 67 | 134) {
            out.iter_mut().for_each(|p| *p = *p & 0xFF00_FF00 | (*p & 0xFF) << 16 | *p >> 16 & 0xFF); // แดงก่อน → น้ำเงินก่อน
        }
        Some(out)
    }

    // คำสั่งย้ายข้อมูลผ่านภาพพัก (COPY_TRANSFER3D) ไม่แตะสำเนาของภาพปลายทางเลย แต่ฝั่ง QEMU ไม่ยอมทำถ้าภาพนั้นไม่มีสำเนา
    // ผูกหน้าว่างหน้าเดียวให้แทนการจองเต็มขนาด: ภาพ 1920x1080 ใช้ RAM 0 แทนที่จะเป็น 8 MB
    fn lend(&self) {
        let mut memory = self.memory.lock();
        if let Copy::None = &*memory {
            let mut spare = SPARE.lock();
            if spare.is_none() {
                *spare = SharedMemory::fixed(1);
            }
            let Some(at) = spare.as_ref().and_then(|s| s.frames().first().copied()) else { return };
            let payload = [at as u32, (at >> 32) as u32, PAGE as u32, 0].iter().flat_map(|w| w.to_le_bytes()).collect();
            submit(ATTACH_BACKING, 0, &[self.id, 1], payload, false, false, None);
            *memory = Copy::Token;
        }
    }
}

impl Drop for Picture {
    fn drop(&mut self) {
        let memory = match core::mem::replace(&mut *self.memory.lock(), Copy::None) {
            Copy::Real(m) => Some(m),
            _ => None,
        };
        if memory.is_some() {
            RAM_BYTES.fetch_sub(self.size.next_multiple_of(PAGE), Ordering::Relaxed);
        }
        PICTURES.fetch_sub(1, Ordering::Relaxed);
        CARD_BYTES.fetch_sub(self.cost, Ordering::Relaxed);
        // RAM คืนได้เมื่อการ์ดเลิกจำที่อยู่นี้แล้วเท่านั้น: ให้งานทิ้งภาพถือไว้จนเสร็จ
        submit(UNREF, 0, &[self.id, 0], Vec::new(), false, false, memory);
    }
}

// (โปรแกรมที่ใช้อยู่, ภาพ, ไบต์ในการ์ด, ไบต์ใน RAM) สำหรับคำสั่ง gpu
pub fn usage() -> (u32, usize, usize, usize) {
    (CONTEXTS.lock().count_ones(), PICTURES.load(Ordering::Relaxed), CARD_BYTES.load(Ordering::Relaxed), RAM_BYTES.load(Ordering::Relaxed))
}
