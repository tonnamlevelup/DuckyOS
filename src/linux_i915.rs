// linux_i915.rs — /dev/dri/renderD128 เมื่อเครื่องมีการ์ดจอ Intel: พูดภาษาเดียวกับไดรเวอร์ i915 ของ Linux (ส่วนหนึ่งของ linux.rs)
//
// แนวคิด OS:
// - Mesa ในห้อง Debian มีไดรเวอร์ "iris" ของการ์ดรุ่นนี้อยู่แล้ว: มันแปล OpenGL เป็นคำสั่งของการ์ดเอง แล้วขอเคอร์เนลแค่สี่อย่าง
//   (1) ขอ RAM (2) วาง RAM นั้นที่ที่อยู่ที่มันเลือกในตารางหน้าของการ์ด (softpin) (3) ส่งรายการคำสั่ง (EXECBUFFER2) (4) รอให้เสร็จ
// - เคอร์เนลไม่ต้องเข้าใจคำสั่งวาด: การ์ดเองเป็นคนกัน (รายการของโปรแกรมทำงานแบบสิทธิ์ต่ำ เห็นเฉพาะตารางหน้าของตัวเอง)
// - syncobj = กล่องใส่ "งานไหน" ที่โปรแกรมใช้รอ, sync_file = ของแบบเดียวกันในรูป fd ส่งข้ามโปรแกรมได้ ของเราทั้งคู่คือเลขงาน
//
// ที่มาของเลข: i915_drm.h, drm.h, sync_file.h ของ Linux (MIT) ใช้เป็นข้อมูลอ้างอิง
// ที่ไม่มี (ตอบว่าไม่มี Mesa เลือกทางอื่นเอง): เครื่องยนต์อื่นนอกจาก 3D, relocation, userptr, timeline, perf

use super::*;
use crate::intel_render::{self as card, Block, Context, Places, Refused, Waited};
use alloc::collections::BTreeMap;

const ETIME: i64 = 62;
const EIO: i64 = 5;
const MOST_BLOCKS: usize = 65_536;
const MOST_CONTEXTS: usize = 24; // ต่อโปรแกรม
const MOST_SYNCS: usize = 65_536;
const LARGEST: u64 = 1 << 30;

pub struct File {
    inner: SpinLock<Inner>,
    places: SpinLock<Option<Arc<SpinLock<Places>>>>, // สร้างเมื่อใช้จริง: หลายโปรแกรมแค่เปิดไฟล์มาดูว่าเป็นการ์ดอะไร
}

#[derive(Default)]
struct Inner {
    blocks: BTreeMap<u32, Arc<Block>>,
    contexts: BTreeMap<u32, Arc<Context>>, // 0 = ของที่มีให้ตั้งแต่เปิดไฟล์
    syncs: BTreeMap<u32, Option<u64>>,     // None = ยังไม่มีงาน
    next: u32,
}

impl Inner {
    fn new_number(&mut self) -> u32 {
        self.next += 1;
        self.next
    }
}

fn put_word(b: &mut [u8; 128], at: usize, value: u32) {
    b[at..at + 4].copy_from_slice(&value.to_le_bytes());
}

fn put_long(b: &mut [u8; 128], at: usize, value: u64) {
    b[at..at + 8].copy_from_slice(&value.to_le_bytes());
}

fn answer(e: i64) -> Result<(), i64> {
    if e < 0 { Err(e) } else { Ok(()) }
}

fn finished(w: Waited) -> Result<(), i64> {
    match w {
        Waited::Done => Ok(()),
        Waited::Late => Err(-ETIME),
        Waited::Stopped => Err(-EINTR),
    }
}

impl File {
    pub fn open() -> Arc<File> {
        Arc::new(File { inner: SpinLock::new(Inner::default()), places: SpinLock::new(None) })
    }

    fn places(&self) -> Result<Arc<SpinLock<Places>>, i64> {
        let mut places = self.places.lock();
        if places.is_none() {
            *places = Some(Arc::new(SpinLock::new(Places::new().ok_or(-ENOMEM)?)));
        }
        places.clone().ok_or(-ENOMEM)
    }

    fn block(&self, handle: u32) -> Result<Arc<Block>, i64> {
        self.inner.lock().blocks.get(&handle).cloned().ok_or(-ENOENT)
    }

    // ใส่ตาราง คืน handle (ของเดิมได้เลขเดิม)
    fn keep(&self, block: Arc<Block>) -> Result<u32, i64> {
        let mut inner = self.inner.lock();
        if let Some((handle, _)) = inner.blocks.iter().find(|(_, b)| b.id == block.id) {
            return Ok(*handle);
        }
        if inner.blocks.len() >= MOST_BLOCKS {
            return Err(-ENOMEM);
        }
        let handle = inner.new_number();
        inner.blocks.insert(handle, block);
        Ok(handle)
    }

    fn context(&self, id: u32) -> Result<Arc<Context>, i64> {
        if let Some(c) = self.inner.lock().contexts.get(&id) {
            return Ok(c.clone());
        }
        if id != 0 {
            return Err(-ENOENT);
        }
        let new = Context::new(self.places()?).ok_or(-ENOMEM)?;
        Ok(self.inner.lock().contexts.entry(0).or_insert(new).clone())
    }

    fn new_context(&self) -> Result<u32, i64> {
        if self.inner.lock().contexts.len() >= MOST_CONTEXTS {
            return Err(-ENOMEM);
        }
        let new = Context::new(self.places()?).ok_or(-ENOMEM)?;
        let mut inner = self.inner.lock();
        let id = inner.new_number();
        inner.contexts.insert(id, new);
        Ok(id)
    }

    // หน่วยความจำสำหรับ mmap: offset ที่เราบอกไปมีเลข handle อยู่ในนั้น
    pub fn map(&self, offset: u64, length: u64) -> Result<Arc<SharedMemory>, i64> {
        let block = self.block((offset >> 32) as u32).map_err(|_| -EINVAL)?;
        if offset as u32 != 0 || length > block.size {
            return Err(-EINVAL);
        }
        Ok(block.memory.clone())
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
        let result = self.ask(request as u8, size as usize, &mut b);
        // คำตอบที่เขียนกลับ: Linux เขียนโครงสร้างกลับแม้ตอนผิดพลาดเฉพาะบางคำสั่ง ของเราเขียนเมื่อสำเร็จ
        match result {
            Ok(()) => put(argument, &b[..size as usize]),
            Err(e) => e,
        }
    }

    // b = โครงสร้างของคำสั่งนั้น คำตอบเขียนกลับลงที่เดิม
    fn ask(&self, number: u8, size: usize, b: &mut [u8; 128]) -> Result<(), i64> {
        let word = |i: usize| u32::from_le_bytes([b[i * 4], b[i * 4 + 1], b[i * 4 + 2], b[i * 4 + 3]]);
        let long = |i: usize| word(i) as u64 | (word(i + 1) as u64) << 32;
        match number {
            // VERSION: Mesa เลือกไดรเวอร์จากชื่อนี้
            0x00 => {
                let (names, mut out) = ([&b"i915"[..], b"20201103", b"Intel Graphics"], [0u64; 3]);
                for (i, name) in names.iter().enumerate() {
                    let (room, at) = (long(4 + i * 4), long(6 + i * 4));
                    if at != 0 && room > 0 {
                        answer(put(at, &name[..name.len().min(room as usize)]))?;
                    }
                    out[i] = name.len() as u64;
                }
                put_word(b, 0, 1);
                put_word(b, 4, 6);
                put_word(b, 8, 0);
                (0..3).for_each(|i| put_long(b, 16 + i * 16, out[i]));
                Ok(())
            }
            // GEM_CLOSE
            0x09 => {
                let block = self.inner.lock().blocks.remove(&word(0)).ok_or(-EINVAL)?;
                let places = self.places.lock().clone();
                if let Some(places) = places {
                    let mut gone = Vec::new();
                    {
                        let mut places = places.lock();
                        places.leave(block.id);
                        places.sweep(&mut gone);
                    }
                    card::bury(gone);
                }
                Ok(())
            }
            // GET_CAP
            0x0C => {
                let value: u64 = match long(0) {
                    5 => 3,           // PRIME: ส่งออกและรับเข้าได้
                    6 | 0x13 => 1,    // เวลาไม่ถอยหลัง, มี syncobj
                    0x10 => 1,        // ADDFB2_MODIFIERS
                    0x14 => 0,
                    _ => return Err(-EINVAL),
                };
                put_long(b, 8, value);
                Ok(())
            }
            // PRIME_HANDLE_TO_FD
            0x2D => {
                let (handle, flags) = (word(0), word(1));
                let fd = add_fd(Object::Block(self.block(handle)?), flags as u64 & 0x80000 | 2, 0);
                answer(fd)?;
                put_word(b, 8, fd as u32);
                Ok(())
            }
            // PRIME_FD_TO_HANDLE
            0x2E => {
                let Some(Object::Block(block)) = object(word(2) as u64) else { return Err(-EINVAL) };
                put_word(b, 0, self.keep(block)?);
                Ok(())
            }
            0xBF..=0xCD => self.sync(number, b),
            // MMAP_GTT / MMAP_OFFSET: เลขที่จะเอาไป mmap
            0x64 => {
                let handle = word(0);
                self.block(handle)?;
                put_long(b, 8, (handle as u64) << 32);
                Ok(())
            }
            0x46 => {
                let value = parameter(word(0))?;
                answer(put(long(2), &value.to_le_bytes()))
            }
            // GEM_BUSY
            0x57 => {
                let busy = !card::is_done(self.block(word(0))?.busy());
                if busy {
                    card::pump();
                }
                put_word(b, 4, if busy { 1 << 16 } else { 0 });
                Ok(())
            }
            // GEM_CREATE
            0x5B if size == 16 => {
                let size = page_up(long(0));
                if size == 0 || size > LARGEST {
                    return Err(-EINVAL);
                }
                let block = Block::new(size).ok_or(-ENOMEM)?;
                let handle = self.keep(block)?;
                put_long(b, 0, size);
                put_word(b, 8, handle);
                Ok(())
            }
            // GEM_SET_DOMAIN: CPU จะแตะ รอการ์ดเลิกใช้ก่อน
            0x5F => finished(card::wait(self.block(word(0))?.busy(), u64::MAX)),
            0x60 | 0x6F => self.block(word(0)).map(|_| ()), // SW_FINISH, SET_CACHING: RAM ของเราใช้ cache ร่วมกับการ์ดเสมอ
            0x70 => {
                self.block(word(0))?;
                put_word(b, 4, 1);
                Ok(())
            }
            // SET_TILING / GET_TILING: แค่จำไว้ให้คนที่รับภาพไปถาม
            0x61 => {
                let block = self.block(word(0))?;
                if word(1) > 2 {
                    return Err(-EINVAL);
                }
                block.layout[0].store(word(1), Ordering::Relaxed);
                block.layout[1].store(word(2), Ordering::Relaxed);
                put_word(b, 12, 0);
                Ok(())
            }
            0x62 => {
                let mode = self.block(word(0))?.layout[0].load(Ordering::Relaxed);
                put_word(b, 4, mode);
                put_long(b, 8, 0);
                Ok(())
            }
            // GEM_GET_APERTURE
            0x63 => {
                put_long(b, 0, 4 << 30);
                put_long(b, 8, 4 << 30);
                Ok(())
            }
            // GEM_MADVISE: ไม่เคยทิ้งเนื้อ
            0x66 => {
                self.block(word(0))?;
                put_word(b, 8, 1);
                Ok(())
            }
            0x69 => self.execute(b),
            // GEM_WAIT
            0x6C => {
                let limit = long(2) as i64;
                let until = if limit < 0 { u64::MAX } else { crate::pic::nanoseconds().saturating_add(limit as u64) };
                finished(card::wait(self.block(word(0))?.busy(), until))
            }
            // CONTEXT_CREATE
            0x6D => {
                if size >= 16 && word(1) & 1 != 0 && long(2) != 0 {
                    return Err(-EINVAL); // แบบมีส่วนขยาย (เลือกเครื่องยนต์เอง, เนื้อหาคุ้มครอง)
                }
                put_word(b, 0, self.new_context()?);
                Ok(())
            }
            // CONTEXT_DESTROY
            0x6E => {
                let old = if word(0) == 0 { None } else { self.inner.lock().contexts.remove(&word(0)) };
                old.map(|_| ()).ok_or(-ENOENT)
            }
            // REG_READ: เฉพาะนาฬิกาของการ์ด
            0x71 => {
                if long(0) & !1 != 0x2358 {
                    return Err(-EINVAL);
                }
                put_long(b, 8, card::card().ok_or(-EIO)?.time());
                Ok(())
            }
            // GET_RESET_STATS
            0x72 => {
                let lost = self.context(word(0))?.lost.load(Ordering::Relaxed);
                put_word(b, 8, 0);
                put_word(b, 12, (lost == 1) as u32);
                put_word(b, 16, (lost == 2) as u32);
                Ok(())
            }
            // CONTEXT_GETPARAM / SETPARAM
            0x74 => {
                let value = match long(2) {
                    3 => 1 << 48, // ขนาดของตารางหน้า
                    6 => 0,
                    8 => 1,
                    9 => 1, // ทุก context ของไฟล์นี้ใช้ตารางหน้าเดียวกัน
                    _ => return Err(-EINVAL),
                };
                put_word(b, 4, 0);
                put_long(b, 16, value);
                Ok(())
            }
            0x75 => match (long(2), long(4)) {
                (5 | 6 | 8 | 11, _) | (9, 1) => Ok(()),
                _ => Err(-EINVAL),
            },
            // QUERY: ตอบรายข้อว่าไม่รู้จัก (Mesa ถามแบบเก่าแทน)
            0x79 => {
                let (count, at) = (word(0), long(2));
                if count > 64 {
                    return Err(-EINVAL);
                }
                for i in 0..count as u64 {
                    answer(put(at + i * 24 + 8, &(-(EINVAL as i32)).to_le_bytes()))?;
                }
                Ok(())
            }
            0x0A..=0x0F | 0xA0..=0xBE => Err(-EACCES), // ของจอ: render node ไม่มีสิทธิ์
            0x73 => Err(-ENODEV), // USERPTR
            _ => Err(-EINVAL),
        }
    }

    // EXECBUFFER2: วางของทุกชิ้นที่ที่อยู่ที่โปรแกรมบอก แล้วเข้าคิว
    fn execute(&self, b: &mut [u8; 128]) -> Result<(), i64> {
        let word = |i: usize| u32::from_le_bytes([b[i * 4], b[i * 4 + 1], b[i * 4 + 2], b[i * 4 + 3]]);
        let long = |i: usize| word(i) as u64 | (word(i + 1) as u64) << 32;
        const FIRST: u64 = 1 << 18;
        const FENCES: u64 = 1 << 19;
        const HARMLESS: u64 = 1 << 11 | 1 << 12; // NO_RELOC, HANDLE_LUT
        let (list, count, start, length, fences, fence_count, flags) = (long(0), word(2) as usize, word(3), word(4), long(8), word(7) as usize, long(10));
        if flags & 0x3F > 1 || flags & !(0x3F | FIRST | FENCES | HARMLESS) != 0 || count == 0 || count > MOST_BLOCKS || start % 8 != 0 || length % 8 != 0 {
            return Err(-EINVAL);
        }
        if !card::ready() {
            return Err(-EIO);
        }
        let context = self.context(word(12))?;
        if context.lost.load(Ordering::Relaxed) != 0 {
            return Err(-EIO);
        }
        let objects = user_slice(list, count as u64 * 56).ok_or(-EFAULT)?.to_vec();
        let mut used = Vec::with_capacity(count);
        let mut signals = Vec::new();
        {
            let inner = self.inner.lock();
            for o in objects.chunks_exact(56) {
                let at = |i: usize| u64::from_le_bytes(o[i..i + 8].try_into().unwrap_or_default());
                let (handle, relocations) = (at(0) as u32, at(0) >> 32);
                if relocations != 0 || at(32) & 1 << 4 == 0 {
                    return Err(-EINVAL); // ต้องเลือกที่อยู่เอง (PINNED)
                }
                used.push((inner.blocks.get(&handle).ok_or(-ENOENT)?.clone(), at(24)));
            }
        }
        if flags & FENCES != 0 {
            if fence_count > 4096 {
                return Err(-EINVAL);
            }
            let given = user_slice(fences, fence_count as u64 * 8).ok_or(-EFAULT)?.to_vec();
            let inner = self.inner.lock();
            for f in given.chunks_exact(8) {
                let (handle, what) = (u32_at(f, 0).unwrap_or(0), u32_at(f, 4).unwrap_or(0));
                let sync = inner.syncs.get(&handle).ok_or(-ENOENT)?;
                // รอ: คิวทำตามลำดับอยู่แล้ว งานที่ต้องรออยู่ก่อนหน้าเราเสมอ
                if what & 1 != 0 && sync.is_none() {
                    return Err(-EINVAL);
                }
                if what & 2 != 0 {
                    signals.push(handle);
                }
            }
        }
        let batch = if flags & FIRST != 0 { used.first() } else { used.last() }.ok_or(-EINVAL)?;
        if start as u64 + length as u64 > batch.0.size {
            return Err(-EINVAL);
        }
        let batch = batch.1 + start as u64;
        if card::wait_for_room(&context) != Waited::Done {
            return Err(-EINTR);
        }
        let places = self.places()?;
        let mut gone = Vec::new();
        let job = loop {
            let refused = {
                let mut table = places.lock();
                table.sweep(&mut gone);
                match used.iter().try_for_each(|(block, at)| table.place(block, *at, &mut gone)) {
                    // เข้าคิวขณะถือกุญแจของตาราง: ไม่มีใครถอดของออกระหว่างนั้น
                    Ok(()) => break card::give(&context, batch, used.iter().map(|u| u.0.clone()).collect()),
                    Err(why) => why,
                }
            };
            match refused {
                Refused::Busy(job) => finished(card::wait(job, u64::MAX))?,
                Refused::NoMemory => return Err(-ENOMEM),
                Refused::Bad => return Err(-EINVAL),
            }
        };
        if !gone.is_empty() {
            card::bury(gone);
        }
        let job = job.ok_or(-EIO)?;
        {
            let mut inner = self.inner.lock();
            signals.into_iter().for_each(|s| { inner.syncs.insert(s, Some(job)); });
        }
        card::wake();
        Ok(())
    }

    // syncobj: กล่องที่บอกว่ารองานไหน
    fn sync(&self, number: u8, b: &mut [u8; 128]) -> Result<(), i64> {
        let word = |i: usize| u32::from_le_bytes([b[i * 4], b[i * 4 + 1], b[i * 4 + 2], b[i * 4 + 3]]);
        let long = |i: usize| word(i) as u64 | (word(i + 1) as u64) << 32;
        let handles = |at: u64, count: u32| -> Result<Vec<u32>, i64> {
            if count == 0 || count > 4096 {
                return Err(-EINVAL);
            }
            let given = user_slice(at, count as u64 * 4).ok_or(-EFAULT)?.to_vec();
            Ok(given.chunks_exact(4).map(|c| u32::from_le_bytes([c[0], c[1], c[2], c[3]])).collect())
        };
        match number {
            // CREATE
            0xBF => {
                let mut inner = self.inner.lock();
                if inner.syncs.len() >= MOST_SYNCS {
                    return Err(-ENOMEM);
                }
                let handle = inner.new_number();
                inner.syncs.insert(handle, (word(1) & 1 != 0).then_some(0));
                drop(inner);
                put_word(b, 0, handle);
                Ok(())
            }
            0xC0 => self.inner.lock().syncs.remove(&word(0)).map(|_| ()).ok_or(-EINVAL),
            // HANDLE_TO_FD (เฉพาะแบบ sync_file)
            0xC1 => {
                if word(1) & 1 == 0 {
                    return Err(-EINVAL);
                }
                let job = self.inner.lock().syncs.get(&word(0)).copied().ok_or(-ENOENT)?.ok_or(-EINVAL)?;
                let fd = add_fd(Object::Fence(job), 0x80000 | 2, 0);
                answer(fd)?;
                put_word(b, 8, fd as u32);
                Ok(())
            }
            // FD_TO_HANDLE: ใส่งานของ sync_file ลงกล่องที่มีอยู่
            0xC2 => {
                let Some(Object::Fence(job)) = object(word(2) as u64) else { return Err(-EINVAL) };
                if word(1) & 1 == 0 {
                    return Err(-EINVAL);
                }
                *self.inner.lock().syncs.get_mut(&word(0)).ok_or(-ENOENT)? = Some(job);
                Ok(())
            }
            // WAIT (เวลาเป็นแบบนับจากเปิดเครื่อง), TIMELINE_WAIT ใช้ได้เฉพาะ "มีงานแล้วหรือยัง"
            0xC3 | 0xCA => {
                let more = if number == 0xCA { 2 } else { 0 };
                let (until, count, flags) = (long(2 + more) as i64, word(4 + more), word(5 + more));
                let (all, for_submit, available) = (flags & 1 != 0, flags & 2 != 0, flags & 4 != 0);
                let list = handles(long(0), count)?;
                let look = || -> Result<(Vec<Option<u64>>, bool), i64> {
                    let inner = self.inner.lock();
                    let jobs = list.iter().map(|h| inner.syncs.get(h).copied().ok_or(-ENOENT)).collect::<Result<Vec<_>, _>>()?;
                    let done = |j: &Option<u64>| j.is_some_and(|j| available || card::is_done(j));
                    let good = if all { jobs.iter().all(done) } else { jobs.iter().any(done) };
                    Ok((jobs, good))
                };
                let (jobs, _) = look()?;
                if !for_submit && !available && jobs.iter().any(|j| j.is_none()) {
                    return Err(-EINVAL);
                }
                finished(card::wait_until(until.max(0) as u64, || look().is_ok_and(|l| l.1)))?;
                let first = look()?.0.iter().position(|j| j.is_some_and(card::is_done)).unwrap_or(0);
                put_word(b, 24 + more * 4, first as u32);
                Ok(())
            }
            // RESET / SIGNAL
            0xC4 | 0xC5 => {
                let list = handles(long(0), word(2))?;
                let mut inner = self.inner.lock();
                for h in list {
                    *inner.syncs.get_mut(&h).ok_or(-ENOENT)? = (number == 0xC5).then_some(0);
                }
                Ok(())
            }
            _ => Err(-EINVAL),
        }
    }
}

// GETPARAM
fn parameter(which: u32) -> Result<u32, i64> {
    let card = card::card().ok_or(-EIO)?;
    let (slices, parts, units, _) = card.units();
    Ok(match which {
        4 => card.id,
        32 => card.revision,
        33 => slices.count_ones() * parts.count_ones(),
        34 => units,
        46 => slices,
        47 => parts,
        18 => 3, // ตารางหน้าของแต่ละโปรแกรมแบบ 48 บิต
        40 => 4, // MMAP_OFFSET
        51 => 12_000_000,
        5 | 9 | 12 | 13 | 15 | 17 | 19 | 25 | 26 | 28 | 30 | 35 | 37 | 43 | 45 | 48 | 49 | 50 | 52 => 1,
        10 | 11 | 14 | 20 | 22 | 23 | 27 | 31 | 36 | 38 | 39 | 41 | 42 | 44 | 53 | 55 | 56 => 0,
        58 => return Err(-ENODEV),
        _ => return Err(-EINVAL),
    })
}

// ioctl ของก้อนที่ส่งต่อกันได้ (dma-buf)
pub fn block_control(block: &Block, request: u64, argument: u64) -> i64 {
    let words = |n: u64| user_slice(argument, n * 4).map(|b| b.to_vec());
    match request & 0xFFFF {
        // SYNC: CPU จะเริ่มแตะ = รอการ์ดวาดเสร็จก่อน
        0x6200 => {
            let Some(b) = words(2) else { return -EFAULT };
            if b[0] & 4 != 0 {
                return 0;
            }
            finished(card::wait(block.busy(), u64::MAX)).map_or_else(|e| e, |_| 0)
        }
        // EXPORT_SYNC_FILE / IMPORT_SYNC_FILE
        0x6202 => {
            let fd = add_fd(Object::Fence(block.busy()), 0x80000 | 2, 0);
            if fd < 0 { fd } else { put(argument + 4, &(fd as i32).to_le_bytes()) }
        }
        0x6203 => {
            let Some(b) = words(2) else { return -EFAULT };
            let Some(Object::Fence(job)) = object(u32_at(&b, 4).unwrap_or(0) as u64) else { return -EINVAL };
            block.used_by(job);
            0
        }
        _ => -ENOTTY,
    }
}

// ioctl ของ sync_file
pub fn fence_control(job: u64, request: u64, argument: u64) -> i64 {
    match request & 0xFFFF {
        // MERGE: เสร็จเมื่อทั้งคู่เสร็จ = เลขที่มากกว่า
        0x3E03 => {
            let Some(b) = user_slice(argument, 48).map(|b| b.to_vec()) else { return -EFAULT };
            let Some(Object::Fence(other)) = object(u32_at(&b, 32).unwrap_or(0) as u64) else { return -EINVAL };
            let fd = add_fd(Object::Fence(job.max(other)), 0x80000 | 2, 0);
            if fd < 0 { fd } else { put(argument + 36, &(fd as i32).to_le_bytes()) }
        }
        // FILE_INFO: ชื่อ 32 ไบต์, สถานะ, ธง, กี่ fence, ว่าง, ที่อยู่ของรายการ
        0x3E04 => {
            let Some(mut b) = user_slice(argument, 56).map(|b| b.to_vec()) else { return -EFAULT };
            let (room, list, done) = (u32_at(&b, 40).unwrap_or(0), u64::from_le_bytes(b[48..56].try_into().unwrap_or_default()), card::is_done(job) as i32);
            if room > 0 && list != 0 {
                let mut info = [0u8; 80];
                info[..5].copy_from_slice(b"duck\0");
                info[32..37].copy_from_slice(b"i915\0");
                info[64..68].copy_from_slice(&done.to_le_bytes());
                info[72..80].copy_from_slice(&crate::pic::nanoseconds().to_le_bytes());
                let e = put(list, &info);
                if e < 0 {
                    return e;
                }
            }
            b[..32].fill(0);
            b[..5].copy_from_slice(b"duck\0");
            b[32..36].copy_from_slice(&done.to_le_bytes());
            b[40..44].copy_from_slice(&1u32.to_le_bytes());
            put(argument, &b)
        }
        _ => -ENOTTY,
    }
}
