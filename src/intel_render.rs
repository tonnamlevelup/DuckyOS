// intel_render.rs — แบ่งการ์ดจอ Intel ให้หลายโปรแกรมใช้ (ประตูที่โปรแกรมเห็นคือ linux_i915.rs, ส่วนที่แตะการ์ดคือ intel_gpu.rs)
//
// แนวคิด OS:
// - Places = ตารางหน้าของโปรแกรมหนึ่งบนการ์ด (สี่ชั้นแบบเดียวกับของ CPU) การ์ดทำงานให้โปรแกรมไหนก็เห็นเฉพาะ RAM ของโปรแกรมนั้น
//   ที่อยู่ที่ไม่ได้ใช้ชี้ไปที่ "หน้าทิ้ง" ของโปรแกรมเอง: การ์ดชอบอ่านล่วงหน้าเกินท้ายของ ถ้าไม่มีอะไรอยู่ตรงนั้นมันจะค้าง
// - Block = ก้อน RAM ที่โปรแกรมกับการ์ดใช้ร่วมกัน (ภาพ จุดยอด รายการคำสั่ง) อยู่ใน RAM ธรรมดา CPU อ่านได้ทันที ไม่ต้องก๊อปจากการ์ด
// - Context = "ตัวเอง" ของโปรแกรมบนการ์ด (รีจิสเตอร์ทั้งหมดของเครื่องยนต์ 3D) เหมือน context ของ CPU ตอนสลับงาน
// - งานทุกงานเข้าคิวเดียว ทำทีละ context ตามลำดับ: เลขงานเรียงกัน "งานที่ N เสร็จ" จึงแปลว่าทุกงานก่อนหน้าเสร็จด้วย
//   fence ของ Linux ทั้งหมด (syncobj, sync_file) จึงเป็นแค่เลขงาน
// - งานที่ไม่เสร็จใน 4 วินาที = รีเซ็ตเครื่องยนต์ context นั้นใช้ต่อไม่ได้ (โปรแกรมสร้างใหม่เอง) คนอื่นทำต่อ
//
// ความปลอดภัย ห้ามผ่อน: RAM ที่การ์ดเคยเห็นคืนได้หลัง (1) งานที่ใช้มันเสร็จ (2) ถอดจากตารางหน้า (3) การ์ดลืม TLB แล้วเท่านั้น
// ลำดับกุญแจ: Places → CORE ห้ามกลับด้าน และห้ามทิ้ง (drop) Context/Places/Block ขณะถือ CORE

use crate::intel_commands::*;
use crate::intel_gpu::{flush_entry, flush_page, Card, Pages, Window};
use crate::spin::SpinLock;
use crate::tasks;
use crate::vm::SharedMemory;
use alloc::collections::{BTreeMap, VecDeque};
use alloc::format;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

const RESERVE: usize = 24 << 20; // เก็บให้เคอร์เนล (เท่ากับ vm.rs)
const MOST_CONTEXTS: u32 = 96;
const CONTEXT_PAGES: usize = 24; // หน้ารายงาน + รีจิสเตอร์ + สถานะ 3D (การ์ดใช้ 22)
const RING_PAGES: usize = 4;
const SLOT: u64 = 32; // หน้าต่อหนึ่ง context ในตารางรวม
const MOST_WAITING: usize = 6; // งานที่ค้างต่อ context เกินนี้ คนสั่งต้องรอ
const MOST_TOGETHER: usize = 8; // งานต่อกันของ context เดียว ส่งให้การ์ดครั้งเดียว
const MOST_TABLES: usize = 16_384; // ตารางหน้าต่อโปรแกรม (64 MB)
const TOO_LONG: u64 = 4_000_000_000;
const TOO_MANY_HANGS: u32 = 5;
const OWN_PAGE: u64 = OWN_PTE | 1 << 7; // หน้าของโปรแกรม: ใช้ cache ร่วมกับ CPU
const SPARE_AT: usize = 0x800; // ในหน้ารายงาน: ที่จดชั่วคราวของ at_switch
const TICKET_AT: usize = 0x400;

pub static BELL: AtomicU32 = AtomicU32::new(0); // กระดิ่ง "มีงานเสร็จ"
static WORK: AtomicU32 = AtomicU32::new(0); // กระดิ่ง "มีงานมา"
static READY: AtomicBool = AtomicBool::new(false);
static DONE: AtomicU64 = AtomicU64::new(0); // งานถึงเลขนี้เสร็จแล้ว
static CARD: SpinLock<Option<Arc<Card>>> = SpinLock::new(None);
static CORE: SpinLock<Option<Core>> = SpinLock::new(None);
static SLOTS: SpinLock<[u64; 2]> = SpinLock::new([0; 2]);
static RAM_BYTES: AtomicUsize = AtomicUsize::new(0);
static NEXT_BLOCK: AtomicU32 = AtomicU32::new(1);
static HANGS: AtomicU32 = AtomicU32::new(0);
static TROUBLE: SpinLock<String> = SpinLock::new(String::new());
static JOBS: AtomicU64 = AtomicU64::new(0);
static BUSY_US: AtomicU64 = AtomicU64::new(0);

// โปรแกรมใช้การ์ดนี้ได้ไหม
pub fn ready() -> bool {
    READY.load(Ordering::Acquire)
}

pub fn card() -> Option<Arc<Card>> {
    CARD.lock().clone()
}

// ---------- ก้อน RAM ----------

pub struct Block {
    pub id: u32,
    pub size: u64,
    pub memory: Arc<SharedMemory>,
    pub frames: Vec<u64>,
    pub layout: [AtomicU32; 2], // แบบเรียงจุดกับไบต์ต่อแถวที่ Mesa จดไว้ (เราไม่ใช้เอง)
    busy: AtomicU64,            // งานล่าสุดที่ใช้
}

impl Block {
    pub fn new(size: u64) -> Option<Arc<Block>> {
        let count = (size as usize).div_ceil(PAGE);
        let bytes = count * PAGE;
        // หน้าพวกนี้ยกลง swap ไม่ได้: ทุกโปรแกรมรวมกันใช้ได้ไม่เกินหนึ่งในสามของ RAM
        if RAM_BYTES.fetch_add(bytes, Ordering::Relaxed) + bytes > crate::heap::size() / 3 {
            RAM_BYTES.fetch_sub(bytes, Ordering::Relaxed);
            return None;
        }
        let memory = SharedMemory::fixed(count).or_else(|| crate::vm::reclaim(bytes).then(|| SharedMemory::fixed(count)).flatten());
        let Some(memory) = memory else {
            RAM_BYTES.fetch_sub(bytes, Ordering::Relaxed);
            return None;
        };
        let id = NEXT_BLOCK.fetch_add(1, Ordering::Relaxed);
        Some(Arc::new(Block { id, size: bytes as u64, frames: memory.frames(), memory, layout: [AtomicU32::new(0), AtomicU32::new(0)], busy: AtomicU64::new(0) }))
    }

    pub fn busy(&self) -> u64 {
        self.busy.load(Ordering::Relaxed)
    }

    pub fn used_by(&self, job: u64) {
        self.busy.fetch_max(job, Ordering::Relaxed);
    }

    // ก๊อปจุดออกมา เริ่มที่ไบต์ที่ at (เกินขอบ = ศูนย์)
    pub fn copy(&self, mut at: usize, mut out: &mut [u32]) {
        while !out.is_empty() {
            let n = ((PAGE - at % PAGE) / 4).clamp(1, out.len());
            let (part, rest) = out.split_at_mut(n);
            match self.frames.get(at / PAGE).filter(|_| at % 4 == 0) {
                // SAFETY: หน้านี้เป็นของ memory ที่ถืออยู่ โปรแกรมเขียนพร้อมกันได้ ผลแย่สุดคือสีเพี้ยน
                Some(&frame) => unsafe { core::ptr::copy_nonoverlapping((frame as *const u8).add(at % PAGE), part.as_mut_ptr() as *mut u8, n * 4) },
                None => part.fill(0),
            }
            at += n * 4;
            out = rest;
        }
    }
}

impl Drop for Block {
    fn drop(&mut self) {
        RAM_BYTES.fetch_sub(self.size as usize, Ordering::Relaxed);
    }
}

// ---------- ตารางหน้าของโปรแกรม ----------

pub struct Places {
    tables: Vec<u64>,  // ทุกหน้าที่เป็นตาราง [0..4] = หน้าทิ้ง และตารางเปล่าชั้น 1, 2, 3; [4] = ชั้นบนสุด
    blocks: BTreeMap<u64, Arc<Block>>, // ที่อยู่ → ของที่วางอยู่
    by_id: BTreeMap<u32, u64>,
    leaving: Vec<u32>, // โปรแกรมเลิกใช้แล้ว แต่การ์ดยังใช้อยู่ตอนนั้น
}

pub enum Refused {
    Busy(u64), // ต้องรองานนี้เสร็จก่อน
    NoMemory,
    Bad,
}

impl Places {
    pub fn new() -> Option<Places> {
        let mut new = Places { tables: Vec::new(), blocks: BTreeMap::new(), by_id: BTreeMap::new(), leaving: Vec::new() };
        let mut below = 0;
        for level in 0..5 {
            below = new.table(if level == 0 { 0 } else { below | if level == 1 { OWN_PAGE } else { OWN_PTE } })?;
        }
        Some(new)
    }

    // หน้าใหม่ที่ทุกช่องเป็นค่านี้
    fn table(&mut self, fill: u64) -> Option<u64> {
        if self.tables.len() >= MOST_TABLES {
            return None;
        }
        let frame = crate::heap::take_frame(RESERVE)?;
        // SAFETY: หน้าเพิ่งได้มา เป็นของเราคนเดียว
        unsafe { core::slice::from_raw_parts_mut(frame as *mut u64, 512).fill(fill) };
        flush_page(frame);
        self.tables.push(frame);
        Some(frame)
    }

    fn top(&self) -> u64 {
        self.tables[4]
    }

    // ช่องของหน้านี้ในตารางชั้นล่างสุด (สร้างชั้นที่ยังไม่มี)
    fn slot(&mut self, at: u64) -> Option<u64> {
        let mut table = self.top();
        for (level, shift) in [(3usize, 39), (2, 30), (1, 21)] {
            let place = table + (at >> shift & 511) * 8;
            // SAFETY: table เป็นหน้าใน self.tables เสมอ: ค่าในตารางมาจากฟังก์ชันนี้กับ new เท่านั้น
            let entry = unsafe { (place as *const u64).read_volatile() };
            table = entry & 0x7F_FFFF_F000;
            if table == self.tables[level] {
                table = self.table(self.tables[level - 1] | if level == 1 { OWN_PAGE } else { OWN_PTE })?;
                unsafe { (place as *mut u64).write_volatile(table | OWN_PTE) };
                flush_entry(place);
            }
        }
        Some(table + (at >> 12 & 511) * 8)
    }

    fn set(&mut self, at: u64, count: usize, frame: impl Fn(usize) -> u64) -> Option<()> {
        let mut i = 0;
        while i < count {
            let place = self.slot(at + (i * PAGE) as u64)?;
            let n = (512 - (place as usize & 0xFFF) / 8).min(count - i); // ช่องที่เหลือของตารางใบนี้
            for k in 0..n {
                unsafe { ((place + k as u64 * 8) as *mut u64).write_volatile(frame(i + k) | OWN_PAGE) };
            }
            (0..n).step_by(8).chain([n - 1]).for_each(|k| flush_entry(place + k as u64 * 8));
            i += n;
        }
        Some(())
    }

    // วางของที่ที่อยู่นี้ (โปรแกรมเป็นคนเลือกที่) ของเดิมที่ทับกันถูกถอดก่อน: gone = ของที่ถอดออก คืนได้หลังการ์ดลืม TLB
    pub fn place(&mut self, block: &Arc<Block>, at: u64, gone: &mut Vec<Arc<Block>>) -> Result<(), Refused> {
        let at = at & 0xFFFF_FFFF_FFFF;
        if at % PAGE as u64 != 0 || at < PAGE as u64 || at + block.size > 1 << 48 {
            return Err(Refused::Bad);
        }
        match self.by_id.get(&block.id) {
            Some(&old) if old == at => {
                self.leaving.retain(|&id| id != block.id);
                return Ok(());
            }
            Some(_) => self.take_away(block.id, gone)?,
            None => {}
        }
        let end = at + block.size;
        while let Some((_, old)) = self.blocks.range(..end).next_back().filter(|(start, b)| **start + b.size > at) {
            let id = old.id;
            self.take_away(id, gone)?;
        }
        self.set(at, block.frames.len(), |i| block.frames[i]).ok_or(Refused::NoMemory)?;
        self.blocks.insert(at, block.clone());
        self.by_id.insert(block.id, at);
        Ok(())
    }

    fn take_away(&mut self, id: u32, gone: &mut Vec<Arc<Block>>) -> Result<(), Refused> {
        let Some(&at) = self.by_id.get(&id) else { return Ok(()) };
        let Some(block) = self.blocks.get(&at).cloned() else { return Ok(()) };
        if !is_done(block.busy()) {
            return Err(Refused::Busy(block.busy()));
        }
        let nothing = self.tables[0];
        self.set(at, block.frames.len(), |_| nothing).ok_or(Refused::NoMemory)?;
        self.by_id.remove(&id);
        self.blocks.remove(&at);
        self.leaving.retain(|&l| l != id);
        gone.push(block);
        Ok(())
    }

    // โปรแกรมปิด handle: ถอดเลยถ้าการ์ดไม่ได้ใช้อยู่ ไม่งั้นถอดรอบหน้า (sweep)
    pub fn leave(&mut self, id: u32) {
        if self.by_id.contains_key(&id) && !self.leaving.contains(&id) {
            self.leaving.push(id);
        }
    }

    pub fn sweep(&mut self, gone: &mut Vec<Arc<Block>>) {
        for id in core::mem::take(&mut self.leaving) {
            if self.take_away(id, gone).is_err() {
                self.leaving.push(id);
            }
        }
    }
}

impl Drop for Places {
    fn drop(&mut self) {
        let blocks: Vec<Arc<Block>> = core::mem::take(&mut self.blocks).into_values().collect();
        // Context ถือ Places ไว้ และงานถือ Context: มาถึงตรงนี้ = การ์ดทำงานของโปรแกรมนี้หมดแล้ว
        if !bury(blocks) {
            return; // การ์ดอาจยังจำที่อยู่ของตารางพวกนี้: ยอมเสียไปดีกว่าให้คนอื่นใช้
        }
        self.tables.drain(..).for_each(crate::heap::drop_frame);
    }
}

// คืนของที่ถอดจากตารางหน้าแล้ว: การ์ดต้องลืมที่อยู่ก่อน false = การ์ดไม่ตอบ (ของถูกเก็บไว้ตลอดไป)
pub fn bury(gone: Vec<Arc<Block>>) -> bool {
    let forgot = card().is_none_or(|c| c.forget_places());
    if !forgot {
        core::mem::forget(gone);
    }
    forgot
}

// ---------- context ----------

pub struct Context {
    slot: u32,
    pages: Pages,   // หน้ารายงาน + ภาพของรีจิสเตอร์
    ring: Pages,
    window: Window,
    _places: Arc<SpinLock<Places>>, // ตารางหน้าต้องอยู่จน context นี้เลิก
    state: SpinLock<(u32, bool)>, // (tail ใน ring, เคยทำงานแล้ว)
    waiting: AtomicUsize,
    pub lost: AtomicU32, // 1 = งานของ context นี้ทำการ์ดค้าง 2 = การ์ดปิดไปแล้ว
}

impl Context {
    pub fn new(places: Arc<SpinLock<Places>>) -> Option<Arc<Context>> {
        let card = card()?;
        let at_switch = CORE.lock().as_ref().map(|c| c.at_switch)?;
        let slot = {
            let mut slots = SLOTS.lock();
            let free = (1..=MOST_CONTEXTS).find(|&i| slots[i as usize / 64] >> (i % 64) & 1 == 0)?;
            slots[free as usize / 64] |= 1 << (free % 64);
            free
        };
        let made = (|| {
            let (pages, ring) = (Pages::new(CONTEXT_PAGES)?, Pages::new(RING_PAGES)?);
            let window = Window::new(&card, slot as u64 * SLOT, &[&pages, &ring])?;
            Some((pages, ring, window))
        })();
        let Some((pages, ring, window)) = made else {
            SLOTS.lock()[slot as usize / 64] &= !(1 << (slot % 64));
            return None;
        };
        let (slices, parts, units, _) = card.units();
        let power = all_units(units.div_ceil((slices.count_ones() * parts.count_ones()).max(1)));
        let job = Job { engine: RENDER, power, ring: window.at(CONTEXT_PAGES), ring_size: (RING_PAGES * PAGE) as u32, tail: 0, tables: places.lock().top(), at_switch: Some(at_switch) };
        pages.put(PAGE / 4, &state(&job));
        Some(Arc::new(Context { slot, pages, ring, window, _places: places, state: SpinLock::new((0, false)), waiting: AtomicUsize::new(0), lost: AtomicU32::new(0) }))
    }

    // เขียนคำสั่งต่อท้าย ring (ไม่พอก่อนถึงขอบ = เติมว่างแล้ววนไปต้น)
    fn append(&self, tail: &mut u32, words: &[u32]) {
        let room = RING_PAGES * 1024 - *tail as usize / 4;
        if words.len() >= room {
            self.ring.put(*tail as usize / 4, &alloc::vec![0; room]);
            *tail = 0;
        }
        self.ring.put(*tail as usize / 4, words);
        *tail += words.len() as u32 * 4;
    }
}

impl Drop for Context {
    fn drop(&mut self) {
        // ฟิลด์ถูกทิ้งตามลำดับที่ประกาศ (pages ก่อน window): การ์ดต้องเลิกเห็นหน้าพวกนี้ก่อน จึงถอดเองตรงนี้
        self.window.clear();
        SLOTS.lock()[self.slot as usize / 64] &= !(1 << (self.slot % 64));
    }
}

// ---------- คิว ----------

struct Work {
    number: u64,
    context: Arc<Context>,
    batch: u64,
    _keep: Vec<Arc<Block>>,
}

struct Core {
    card: Arc<Card>,
    report: Pages, // หน้ารายงาน, หน้าสถานะ 3D เริ่มต้น, หน้า at_switch
    window: Window,
    at_switch: (u32, u32),
    fixes: Vec<(u32, u32)>,
    next: u64,
    queue: VecDeque<Work>,
    running: Vec<Work>,
    since: u64,   // งานที่ทำอยู่คืบหน้าล่าสุดเมื่อไร
    started: u64,
    reached: u64, // เสร็จถึงงานไหนแล้ว (ไว้รอการ์ดเก็บ context)
    idle: bool,
    awake: bool,
    silent: u32, // กี่ครั้งที่การ์ดไม่บอกว่าว่าง
}

pub fn is_done(job: u64) -> bool {
    job <= DONE.load(Ordering::Acquire)
}

impl Core {
    fn new(card: Arc<Card>) -> Result<Core, String> {
        let report = Pages::new(3).ok_or("not enough memory")?;
        let window = Window::new(&card, 0, &[&report]).ok_or("the address table is too small")?;
        report.put(1024, &blank_state(window.at(1)));
        let switch = at_switch(window.at(0) + SPARE_AT as u32);
        report.put(2048, &switch);
        let at_switch = (window.at(2), switch.len() as u32 * 4);
        card.hold()?;
        let (_, _, _, small) = card.units();
        let fixes = context_fixes(card.newer(), small);
        let started = card.start(window.at(0));
        card.release();
        started?;
        let next = DONE.load(Ordering::Relaxed) + 1;
        Ok(Core { card, report, window, at_switch, fixes, next, queue: VecDeque::new(), running: Vec::new(), since: 0, started: 0, reached: next - 1, idle: true, awake: false, silent: 0 })
    }

    // ดูว่าการ์ดทำถึงไหน แล้วส่งงานถัดไป over = ของที่เลิกใช้แล้ว (ทิ้งหลังปล่อยกุญแจ)
    fn step(&mut self, over: &mut Vec<Work>) {
        let now = crate::pic::nanoseconds();
        if let Some(last) = self.running.last().map(|w| w.number) {
            let done = DONE.load(Ordering::Relaxed);
            let reached = done + (self.report.read(TICKET_AT / 4).wrapping_sub(done as u32) as i32).max(0) as u64;
            if reached > self.reached && reached <= last {
                (self.reached, self.since) = (reached, now);
                DONE.store(reached, Ordering::Release);
            }
            self.idle |= self.card.went_idle();
            if self.reached == last && (self.idle || now - self.since > 5_000_000) {
                if !self.idle {
                    self.silent += 1;
                    if self.silent.is_power_of_two() {
                        serial_println!("intel: the card did not say that it is idle, going on ({} so far)", self.silent);
                    }
                }
                JOBS.fetch_add(self.running.len() as u64, Ordering::Relaxed);
                BUSY_US.fetch_add((now - self.started) / 1000, Ordering::Relaxed);
                self.finish(over);
            } else if now - self.since > TOO_LONG {
                self.hang(over);
            }
        }
        if self.running.is_empty() {
            self.launch(now, over);
        }
        if self.running.is_empty() && self.awake && now - self.since > 200_000_000 {
            self.card.set_speed(false);
            self.card.release();
            self.awake = false;
        }
    }

    fn finish(&mut self, over: &mut Vec<Work>) {
        for work in self.running.drain(..) {
            work.context.waiting.fetch_sub(1, Ordering::Relaxed);
            over.push(work);
        }
    }

    fn launch(&mut self, now: u64, over: &mut Vec<Work>) {
        // งานของ context ที่ใช้ไม่ได้แล้ว: ข้าม (ไม่มีอะไรวิ่งอยู่ งานก่อนหน้าจึงเสร็จหมดแล้ว)
        while let Some(work) = self.queue.pop_front_if(|w| w.context.lost.load(Ordering::Relaxed) != 0) {
            self.passed(work.number);
            work.context.waiting.fetch_sub(1, Ordering::Relaxed);
            over.push(work);
        }
        let Some(first) = self.queue.front() else { return };
        let context = first.context.clone();
        if !self.awake {
            if let Err(why) = self.card.hold() {
                self.give_up(&why);
                return;
            }
            self.card.set_speed(true);
            self.awake = true;
        }
        let mut state = context.state.lock();
        let (tail, seasoned) = &mut *state;
        if !*seasoned {
            let mut words = Vec::new();
            first_job(&mut words, &self.fixes, self.window.at(1));
            words.resize(words.len().next_multiple_of(2), 0);
            context.append(tail, &words);
        }
        while self.running.len() < MOST_TOGETHER {
            let Some(work) = self.queue.pop_front_if(|w| Arc::ptr_eq(&w.context, &context)) else { break };
            let mut words = Vec::with_capacity(64);
            job(&mut words, work.batch, self.window.at(0) + TICKET_AT as u32, work.number as u32);
            context.append(tail, &words);
            self.running.push(work);
        }
        context.pages.put(PAGE / 4 + STATE_TAIL, &[*tail]);
        if core::mem::replace(seasoned, true) {
            context.pages.put(PAGE / 4 + STATE_CONTROL, &[KEEP_STATE]);
        }
        drop(state);
        (self.idle, self.since, self.started) = (false, now, now);
        self.card.submit(context.window.at(0), context.slot);
    }

    // การ์ดค้าง: จดสภาพ ตัด context ที่ทำอยู่ เริ่มเครื่องยนต์ใหม่
    fn hang(&mut self, over: &mut Vec<Work>) {
        let text = format!("a job did not finish (job {}, reached {})\n{}", self.running.last().map_or(0, |w| w.number), self.reached, self.card.condition());
        serial_println!("intel: {}", text);
        *TROUBLE.lock() = text;
        if let Some(work) = self.running.first() {
            work.context.lost.store(1, Ordering::Relaxed);
        }
        let last = self.running.last().map_or(self.reached, |w| w.number);
        let again = self.card.start(self.window.at(0));
        if again.is_err() {
            // การ์ดอาจยังวิ่งอยู่: ของที่มันใช้ห้ามคืน (คนที่รอไปต่อได้)
            self.running.drain(..).for_each(core::mem::forget);
        }
        self.report.put(TICKET_AT / 4, &[last as u32]);
        self.passed(last);
        self.finish(over);
        let hangs = HANGS.fetch_add(1, Ordering::Relaxed) + 1;
        match again {
            Err(why) => self.give_up(&why),
            Ok(()) if hangs >= TOO_MANY_HANGS => self.give_up("the card hangs again and again"),
            Ok(()) => {}
        }
    }

    fn passed(&mut self, number: u64) {
        self.reached = self.reached.max(number);
        DONE.fetch_max(number, Ordering::Release);
    }

    // เลิกใช้การ์ด: หยุดมันก่อน แล้วงานที่ค้างทั้งหมดถูกข้ามใน launch (โปรแกรมรู้จากคำตอบของงานถัดไป) โปรแกรมใหม่วาดด้วย CPU
    fn give_up(&mut self, why: &str) {
        serial_println!("intel: switched off: {}", why);
        READY.store(false, Ordering::Release);
        *TROUBLE.lock() += &format!("\nswitched off: {}", why);
        if !self.running.is_empty() {
            let stopped = self.card.stop().is_ok();
            for work in core::mem::take(&mut self.running).into_iter().rev() {
                if stopped {
                    self.queue.push_front(work);
                } else {
                    core::mem::forget(work);
                }
            }
        }
        self.queue.iter().for_each(|w| w.context.lost.store(2, Ordering::Relaxed));
    }

    fn at_rest(&self) -> bool {
        self.running.is_empty() && self.queue.is_empty() && !self.awake
    }
}

// ให้คิวเดินต่อ: ใครรออยู่ก็เรียก ไม่ต้องรองาน intel
pub fn pump() {
    let before = DONE.load(Ordering::Relaxed);
    let mut over = Vec::new();
    if let Some(mut core) = CORE.try_lock() {
        if let Some(core) = core.as_mut() {
            core.step(&mut over);
        }
    }
    if DONE.load(Ordering::Relaxed) != before {
        tasks::ring(bell());
    }
    drop(over);
}

pub fn bell() -> tasks::Bells {
    tasks::bell(&BELL, 0)
}

// ส่งรายการคำสั่งที่ batch (ในที่อยู่ของ places) เข้าคิว คืนเลขงาน คนเรียกถือกุญแจของ places อยู่
pub fn give(context: &Arc<Context>, batch: u64, keep: Vec<Arc<Block>>) -> Option<u64> {
    let mut guard = CORE.lock();
    let core = guard.as_mut().filter(|_| ready())?;
    let number = core.next;
    core.next += 1;
    keep.iter().for_each(|b| b.used_by(number));
    context.waiting.fetch_add(1, Ordering::Relaxed);
    core.queue.push_back(Work { number, context: context.clone(), batch: batch & 0xFFFF_FFFF_FFFF, _keep: keep });
    Some(number)
}

pub fn wake() {
    pump();
    tasks::ring(tasks::bell(&WORK, 0));
}

#[derive(PartialEq)]
pub enum Waited {
    Done,
    Late,
    Stopped,
}

// รอจนเงื่อนไขเป็นจริง หรือถึงเวลา until (นาโนวินาทีตั้งแต่เปิดเครื่อง)
pub fn wait_until(until: u64, done: impl Fn() -> bool) -> Waited {
    let start = crate::pic::nanoseconds();
    loop {
        if done() {
            return Waited::Done;
        }
        pump();
        let now = crate::pic::nanoseconds();
        if done() {
            return Waited::Done;
        }
        if now >= until {
            return Waited::Late;
        }
        if tasks::should_stop() {
            return Waited::Stopped;
        }
        match now - start {
            0..20_000 => core::hint::spin_loop(),
            20_000..50_000_000 => tasks::relax(),
            _ => tasks::sleep(1),
        }
    }
}

pub fn wait(job: u64, until: u64) -> Waited {
    wait_until(until, || is_done(job))
}

// งานค้างของ context นี้เยอะเกินไป: รอก่อนสั่งเพิ่ม
pub fn wait_for_room(context: &Context) -> Waited {
    wait_until(u64::MAX, || context.waiting.load(Ordering::Relaxed) < MOST_WAITING || !ready())
}

// ---------- งานประจำ ----------

fn keeper() -> String {
    while ready() || CORE.lock().as_ref().is_some_and(|c| !c.at_rest()) {
        let seen = tasks::event_count();
        pump();
        let busy = CORE.lock().as_ref().is_some_and(|c| !c.running.is_empty() || !c.queue.is_empty());
        if busy {
            tasks::relax();
        } else {
            tasks::wait_on(seen, crate::pic::ticks() + 25, tasks::bell(&WORK, 0));
        }
    }
    String::new()
}

// `sudo gpu intel off`: โปรแกรมที่เปิดใหม่กลับไปวาดด้วย CPU ตัวที่เปิดอยู่ต้องเปิดใหม่
pub fn turn_off() -> &'static str {
    if !ready() {
        return "it is off";
    }
    if let Some(core) = CORE.lock().as_mut() {
        core.give_up("asked to");
    }
    wake();
    "off. Close Brave and open it again: the CPU draws"
}

// ปิดการ์ดให้นิ่งก่อนส่งเครื่องให้เคอร์เนลอื่นหรือรีสตาร์ท
pub fn let_go() {
    if !READY.swap(false, Ordering::AcqRel) {
        return;
    }
    if let Some(card) = card() {
        if card.hold().is_ok() {
            let _ = card.stop();
        }
    }
}

// บรรทัดสำหรับคำสั่ง gpu
pub fn about() -> Vec<String> {
    let mut out = Vec::new();
    if ready() {
        let contexts: u32 = SLOTS.lock().iter().map(|s| s.count_ones()).sum();
        out.push(format!("3D for Linux programs: on, {} contexts, {} MB of RAM, {} jobs in {} ms, {} hangs", contexts, RAM_BYTES.load(Ordering::Relaxed) >> 20, JOBS.load(Ordering::Relaxed), BUSY_US.load(Ordering::Relaxed) / 1000, HANGS.load(Ordering::Relaxed)));
        if let Some(card) = card() {
            let awake = card.hold().is_ok();
            let (now, low, high) = card.speed();
            if awake {
                card.release();
            }
            out.push(format!("speed {} MHz now, {} to {} MHz possible", now, low, high));
        }
        if crate::intel_gpu::faking() {
            use crate::intel_fake::{BATCHES, TROUBLES, WORDS};
            out.push(format!("(a pretend card: {} hand-overs, {} words read, {} troubles)", BATCHES.load(Ordering::Relaxed), WORDS.load(Ordering::Relaxed), TROUBLES.load(Ordering::Relaxed)));
        }
    } else if crate::intel_gpu::model().is_some() {
        out.push(String::from("3D for Linux programs: off. Turn it on: sudo gpu intel (save your work first)"));
    }
    let trouble = TROUBLE.lock();
    if !trouble.is_empty() {
        out.push(format!("last trouble: {}", *trouble));
    }
    out
}

// ---------- เปิดใช้ ----------

// `sudo gpu intel`: เตรียมการ์ด ลองงานจริงหลายแบบ ผ่านหมด = ให้โปรแกรม Linux ใช้ได้จนปิดเครื่อง | path = ไฟล์ที่จดทุกขั้นก่อนทำ
pub fn turn_on(path: &str) -> String {
    static BUSY: AtomicBool = AtomicBool::new(false);
    if ready() {
        return String::from("it is already on. Open Brave again to use it");
    }
    if BUSY.swap(true, Ordering::SeqCst) {
        return String::from("already trying");
    }
    let mut lines: Vec<String> = Vec::new();
    let mut note = |line: String| {
        serial_println!("intel: {}", line);
        lines.push(line);
        let _ = crate::fs::write_any(path, (lines.join("\n") + "\n").as_bytes());
        crate::fs::save_now();
    };
    HANGS.store(0, Ordering::Relaxed);
    TROUBLE.lock().clear();
    let result = prepare(&mut note);
    if result.is_err() {
        READY.store(false, Ordering::Release);
    }
    note(match &result {
        Ok(()) => String::from("GOOD: Linux programs can draw with the graphics card now. Close Brave and open it again"),
        Err(why) => format!("NOT YET: {}", why),
    });
    BUSY.store(false, Ordering::SeqCst);
    lines.join("\n")
}

fn prepare(note: &mut dyn FnMut(String)) -> Result<(), String> {
    let old = card();
    let card = match old {
        Some(card) => card,
        None => Card::open()?,
    };
    note(format!("Intel graphics {:04x}, revision {:02x}, DuckyOS {}", card.id, card.revision, crate::update::VERSION));
    *CARD.lock() = Some(card.clone());
    note(String::from("waking it up"));
    card.hold()?;
    let (slices, parts, units, small) = card.units();
    let (now, low, high) = card.speed();
    note(format!("{} units (parts {:#x}/{:#x}, small {:?}), {} MHz now, {} to {} MHz possible, sleep {:#x}", units, slices, parts, small, now, low, high, card.read(POWER_DOWN)));
    note(String::from("starting the 3D engine"));
    // ของรอบก่อนต้องคืนช่องในตารางรวมให้หมดก่อน: รอบใหม่ใช้ช่องเดียวกัน
    let rest = wait_until(crate::pic::nanoseconds() + 2_000_000_000, || CORE.lock().as_ref().is_none_or(|c| c.at_rest()));
    let old = CORE.lock().take();
    drop(old);
    let core = if rest == Waited::Done { Core::new(card.clone()) } else { Err(String::from("the card is still busy")) };
    card.release();
    *CORE.lock() = Some(core?);
    READY.store(true, Ordering::Release);
    try_out(note)?;
    tasks::spawn("intel", false, keeper).ok_or("no room for a task")?;
    Ok(())
}

// สองโปรแกรมสมมติ สลับกันทำงาน: แต่ละงานเขียนเลขของตัวเองลง RAM ของตัวเอง ที่ที่อยู่เดียวกัน (คนละตารางหน้า)
fn try_out(note: &mut dyn FnMut(String)) -> Result<(), String> {
    const AT: u64 = 0x7F12_3456_7000; // ที่อยู่สูง: ต้องใช้ตารางครบทุกชั้น
    const ROUNDS: u32 = 50;
    let soon = || crate::pic::nanoseconds() + 6_000_000_000;
    let make = |mark: u32| -> Option<(Arc<Context>, Arc<Block>, u64)> {
        let mut places = Places::new()?;
        let block = Block::new(2 * PAGE as u64)?;
        // หน้าแรก = รายการคำสั่ง (เขียนเลขลงหน้าที่สอง), หน้าที่สอง = ผล
        let to = AT + PAGE as u64;
        let words = [0x20 << 23 | 2, to as u32, (to >> 32) as u32, mark, 3 << 29 | 3 << 27 | 2 << 24 | 4, WRITE_VALUE | 1 << 20, to as u32 + 8, (to >> 32) as u32, mark + 1, 0, 0x0A << 23, 0];
        words.iter().enumerate().for_each(|(i, &w)| unsafe { (block.frames[0] as *mut u32).add(i).write_volatile(w) });
        flush_page(block.frames[0]);
        places.place(&block, AT, &mut Vec::new()).ok()?;
        Some((Context::new(Arc::new(SpinLock::new(places)))?, block, AT))
    };
    note(String::from("first job through the program's own page tables"));
    let a = make(0x1111_0000).ok_or("not enough memory")?;
    let result = |b: &Block| { flush_page(b.frames[1]); unsafe { ((b.frames[1] as *const u32).read_volatile(), (b.frames[1] as *const u32).add(2).read_volatile()) } };
    let send = |x: &(Arc<Context>, Arc<Block>, u64)| give(&x.0, x.2, alloc::vec![x.1.clone()]).ok_or("the card was switched off");
    let trouble = || format!("the job did not work\n{}", *TROUBLE.lock());
    let start = crate::pic::nanoseconds();
    let job = send(&a)?;
    if wait(job, soon()) != Waited::Done || a.0.lost.load(Ordering::Relaxed) != 0 {
        return Err(trouble());
    }
    let took = (crate::pic::nanoseconds() - start) / 1000;
    if result(&a.1) != (0x1111_0000, 0x1111_0001) {
        return Err(format!("the job wrote {:x?}", result(&a.1)));
    }
    note(format!("done after {} us, the values are right", took));
    note(String::from("two programs in turn"));
    let b = make(0x2222_0000).ok_or("not enough memory")?;
    let start = crate::pic::nanoseconds();
    let mut last = 0;
    for _ in 0..ROUNDS {
        for x in [&a, &b] {
            unsafe { (x.1.frames[1] as *mut u32).write_volatile(0) };
            if wait_for_room(&x.0) != Waited::Done {
                return Err(String::from("stopped"));
            }
            last = send(x)?;
        }
    }
    if wait(last, soon()) != Waited::Done || HANGS.load(Ordering::Relaxed) != 0 {
        return Err(trouble());
    }
    let took = (crate::pic::nanoseconds() - start) / 1000;
    let (ra, rb) = (result(&a.1), result(&b.1));
    if (ra, rb) != ((0x1111_0000, 0x1111_0001), (0x2222_0000, 0x2222_0001)) {
        return Err(format!("the programs wrote {:x?} {:x?}", ra, rb));
    }
    let speed = card().map_or(0, |c| c.speed().0);
    note(format!("{} jobs in {} us at {} MHz, each wrote only its own memory", ROUNDS * 2, took, speed));
    Ok(())
}
