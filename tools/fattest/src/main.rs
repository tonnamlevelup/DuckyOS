// fattest - runs src/fat.rs and src/exfat.rs on Windows against damaged disks in memory.
//   cargo run --release -- [ROUNDS] [SEED]
// A damaged or hostile USB stick may give errors, but never a crash, a huge allocation, an endless loop,
// or a read or write outside its own partition.
extern crate alloc;

macro_rules! serial_println { ($($t:tt)*) => { { let _ = format!($($t)*); } } }

// ---------- the parts of the kernel that fat.rs needs ----------
mod disk {
    use std::collections::HashMap;
    use std::sync::{atomic::{AtomicU64, Ordering}, Arc, Mutex};
    pub const SECTOR_SIZE: usize = 512;
    #[derive(Debug)]
    pub enum DiskError { OutOfRange }
    pub struct Disk {
        pub base: Arc<Vec<u8>>,
        pub changed: Mutex<HashMap<u64, [u8; 512]>>,
        pub part: (u64, u64), // the only sectors that may be touched once the volume is open
        pub outside: AtomicU64,
        pub traffic: AtomicU64,
    }
    impl Disk {
        pub fn sectors(&self) -> u64 { self.base.len() as u64 / 512 }
        pub fn unit(&self) -> u64 { 1 }
        pub fn name(&self) -> String { "test".into() }
        pub fn is_usb(&self, drive: u32) -> bool { drive == 1 }
        pub fn flush(&self) -> Result<(), DiskError> { Ok(()) }
        fn check(&self, lba: u64, bytes: usize) -> Result<(), DiskError> {
            let n = bytes as u64 / 512;
            self.traffic.fetch_add(n, Ordering::Relaxed);
            if (lba < self.part.0 && (lba, n) != (0, 1)) || lba + n > self.part.1 { self.outside.fetch_add(1, Ordering::Relaxed); }
            if bytes % 512 != 0 || lba.saturating_add(n) > self.sectors() { Err(DiskError::OutOfRange) } else { Ok(()) }
        }
        pub fn read_sectors(&self, lba: u64, out: &mut [u8]) -> Result<(), DiskError> {
            self.check(lba, out.len())?;
            let c = self.changed.lock().unwrap_or_else(|e| e.into_inner());
            for (i, part) in out.chunks_mut(512).enumerate() {
                let s = lba + i as u64;
                match c.get(&s) { Some(d) => part.copy_from_slice(d), None => part.copy_from_slice(&self.base[s as usize * 512..][..512]) }
            }
            Ok(())
        }
        pub fn write_sectors(&self, lba: u64, data: &[u8]) -> Result<(), DiskError> {
            self.check(lba, data.len())?;
            let mut c = self.changed.lock().unwrap_or_else(|e| e.into_inner());
            for (i, part) in data.chunks(512).enumerate() { c.insert(lba + i as u64, part.try_into().unwrap()); }
            Ok(())
        }
    }
}
mod spin {
    pub struct SpinLock<T>(std::sync::Mutex<T>);
    impl<T> SpinLock<T> {
        pub const fn new(v: T) -> Self { SpinLock(std::sync::Mutex::new(v)) }
        pub fn lock(&self) -> std::sync::MutexGuard<'_, T> { self.0.lock().unwrap_or_else(|e| e.into_inner()) }
    }
}
mod fs {
    pub const MAX_WHOLE: usize = 64 << 20;
    #[allow(dead_code)]
    #[derive(Debug, PartialEq, Clone, Copy)]
    pub enum FsError { NotFound, InvalidName, Exists, NoFolder, IsFolder, NotEmpty, ReadOnly, DiskFull, DiskIo, Damaged, TooBig, Stopped }
    #[derive(Debug)]
    pub struct Entry { pub name: String, pub is_dir: bool, #[allow(dead_code)] pub size: usize }
    impl Entry { pub fn on_fat(name: String, is_dir: bool, size: usize) -> Entry { Entry { name, is_dir, size } } }
    pub struct Nothing;
    impl Nothing { pub fn touch(&mut self) {} }
    pub static FS: crate::spin::SpinLock<Nothing> = crate::spin::SpinLock::new(Nothing);
}
mod files { pub fn size_text(n: usize) -> String { n.to_string() } }
mod tasks { pub fn should_stop() -> bool { false } }
mod rtc {
    pub struct DateTime { pub year: u16, pub month: u8, pub day: u8, pub hour: u8, pub minute: u8, pub second: u8 }
    pub fn now() -> DateTime { DateTime { year: 2026, month: 12, day: 28, hour: 12, minute: 0, second: 0 } }
}
#[path = "../../../src/fat.rs"]
#[allow(dead_code)]
mod fat;

// ---------- how much memory was asked for at once ----------
struct Watch;
static BIGGEST: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
unsafe impl std::alloc::GlobalAlloc for Watch {
    unsafe fn alloc(&self, l: std::alloc::Layout) -> *mut u8 { BIGGEST.fetch_max(l.size(), Relaxed); std::alloc::System.alloc(l) }
    unsafe fn dealloc(&self, p: *mut u8, l: std::alloc::Layout) { std::alloc::System.dealloc(p, l) }
}
#[global_allocator]
static WATCH: Watch = Watch;

use disk::Disk;
use std::sync::{atomic::{AtomicU64, Ordering::Relaxed}, Arc};

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 { self.0 ^= self.0 << 13; self.0 ^= self.0 >> 7; self.0 ^= self.0 << 17; self.0 }
    fn below(&mut self, n: usize) -> usize { (self.next() % n.max(1) as u64) as usize }
}

const START: usize = 64; // the partition does not begin at 0 and is not the last thing on the disk
fn p16(d: &mut [u8], at: usize, v: usize) { d[at..at + 2].copy_from_slice(&(v as u16).to_le_bytes()) }
fn p32(d: &mut [u8], at: usize, v: usize) { d[at..at + 4].copy_from_slice(&(v as u32).to_le_bytes()) }

// an empty volume: bits = 12, 16, 32 or 64 (exFAT); its own sectors are unit x 512 bytes (8 = the 4096 of many USB SSDs)
fn format(bits: u32, unit: usize) -> (Vec<u8>, usize) {
    let sectors = match bits { 12 => 4000, 16 => 20_000 * if unit > 1 { 3 } else { 1 }, 32 => 80_000 * unit, _ => 20_000 };
    let mut d = vec![0u8; (START + sectors + 64) * 512];
    d[(START + sectors) * 512..].fill(0x5A); // a neighbour: must stay as it is
    d[510] = 0x55; d[511] = 0xAA;
    d[446 + 4] = if bits == 64 { 7 } else { 0x0C };
    p32(&mut d, 446 + 8, START); p32(&mut d, 446 + 12, sectors);
    let v = &mut d[START * 512..];
    v[510] = 0x55; v[511] = 0xAA;
    if bits == 64 {
        v[3..11].copy_from_slice(b"EXFAT   ");
        let (heap, clusters) = (256, (sectors - 256) / 8);
        p32(v, 72, sectors); p32(v, 80, 32); p32(v, 84, 64); p32(v, 88, heap); p32(v, 92, clusters); p32(v, 96, 4);
        (v[108], v[109], v[110]) = (9, 3, 1);
        for c in 0..5 { p32(v, 32 * 512 + c * 4, 0xFFFF_FFFF); } // 2 = bitmap, 3 = capitals, 4 = root
        let at = |c: usize| (heap + (c - 2) * 8) * 512;
        v[at(2)] = 7;
        let table: Vec<u8> = (0u16..128).flat_map(|c| if (97..123).contains(&c) { c - 32 } else { c }.to_le_bytes()).collect();
        v[at(3)..at(3) + 256].copy_from_slice(&table);
        let sum = table.iter().fold(0u32, |s, &x| s.rotate_right(1).wrapping_add(x as u32));
        let r = at(4);
        v[r] = 0x83; v[r + 1] = 3; for (i, c) in b"EXF".iter().enumerate() { v[r + 2 + i * 2] = *c; }
        v[r + 32] = 0x81; p32(v, r + 32 + 20, 2); p32(v, r + 32 + 24, clusters.div_ceil(8));
        v[r + 64] = 0x82; p32(v, r + 64 + 4, sum as usize); p32(v, r + 64 + 20, 3); p32(v, r + 64 + 24, 256);
    } else {
        let fat = match (bits, unit) { (12, _) => 12, (16, 1) => 80, (16, _) => 4, (_, 1) => 620, _ => 80 };
        p16(v, 11, 512 * unit); v[13] = 1; p16(v, 14, 32 / unit); v[16] = 2; v[21] = 0xF8;
        p32(v, 32, sectors / unit);
        if bits == 32 {
            p32(v, 36, fat); p32(v, 44, 2); p16(v, 48, 1); v[82..90].copy_from_slice(b"FAT32   ");
            p32(v, 512 * unit, 0x4161_5252); p32(v, 512 * unit + 484, 0x6141_7272);
        } else { p16(v, 17, 512); p16(v, 22, fat); v[54..62].copy_from_slice(b"FAT16   "); }
        for k in 0..2 { let f = (32 + k * fat * unit) * 512; v[f..f + 12].fill(0xFF); }
    }
    (d, sectors)
}

fn disk(base: Arc<Vec<u8>>, sectors: usize) -> Arc<Disk> {
    Arc::new(Disk { base, changed: Default::default(), part: (START as u64, (START + sectors) as u64), outside: AtomicU64::new(0), traffic: AtomicU64::new(0) })
}

// open it and use it the way the OS does, also writing. Everything may fail, nothing may crash
fn exercise(d: &Arc<Disk>, rng: &mut Rng) -> Option<usize> {
    fat::scan(&[d.clone()]);
    let name = fat::names().pop()?;
    let v = fat::index_of(&name).unwrap();
    let _ = fat::set_writable(&name, true);
    let (mut todo, mut files, mut dirs) = (vec![String::new()], vec![], vec![String::new()]);
    while let Some(dir) = todo.pop() {
        for e in fat::with(v, |v| v.list(&dir)).unwrap_or_default().into_iter().take(40) {
            assert!(!e.name.contains('/'), "a name with a slash: {:?}", e.name);
            let path = if dir.is_empty() { e.name.clone() } else { format!("{dir}/{}", e.name) };
            if e.is_dir && dirs.len() < 30 { todo.push(path.clone()); dirs.push(path) } else { files.push(path) }
        }
    }
    let seen = files.len() + dirs.len();
    for f in files.iter().take(12) { let _ = fat::read_file(v, f); }
    for i in 0..6 {
        let dir = &dirs[rng.below(dirs.len())];
        let new = format!("{dir}{}new{i} file.txt", if dir.is_empty() { "" } else { "/" });
        let old = if rng.below(2) == 0 || files.is_empty() { dirs[rng.below(dirs.len())].clone() } else { files[rng.below(files.len())].clone() };
        let _ = match rng.below(5) {
            0 | 1 => fat::write_file(v, &new, &vec![7; rng.below(9000)]),
            2 => fat::with(v, |v| v.mkdir(&new)),
            3 => fat::with(v, |v| v.rename(&old, &new)),
            _ => fat::with(v, |v| v.remove(&old)),
        };
    }
    Some(seen)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let rounds: usize = args.first().map_or(20_000, |a| a.parse().unwrap());
    let seed: u64 = args.get(1).map_or(1, |a| a.parse().unwrap());
    std::panic::set_hook(Box::new(|_| {}));
    let mut bad = 0;
    for (bits, unit) in [(12, 1), (16, 1), (32, 1), (64, 1), (16, 8), (32, 8)] {
        // a healthy volume with some folders and files
        let (raw, sectors) = format(bits, unit);
        let d = disk(Arc::new(raw), sectors);
        fat::scan(&[d.clone()]);
        let first = fat::index_of(&fat::names().pop().expect("the healthy volume does not open")).unwrap();
        fat::set_writable(&fat::names().pop().unwrap(), true).unwrap();
        for dir in ["docs", "docs/deep", "Folder with a long name"] { fat::with(first, |v| v.mkdir(dir)).unwrap(); }
        for i in 0..30 {
            let path = ["", "docs/", "docs/deep/", "Folder with a long name/"][i % 4].to_string() + &format!("file number {i} ก.txt");
            fat::write_file(first, &path, &vec![i as u8; i * 700]).unwrap();
            assert_eq!(fat::read_file(first, &path).unwrap(), vec![i as u8; i * 700]);
        }
        fat::with(first, |v| v.rename("docs/deep", "moved")).unwrap();
        fat::with(first, |v| v.remove("file number 0 ก.txt")).unwrap();
        assert_eq!(d.outside.load(Relaxed), 0);
        fat::unplugged(1);
        let mut base = (*d.base).clone();
        for (s, data) in d.changed.lock().unwrap().iter() { base[*s as usize * 512..][..512].copy_from_slice(data); }
        // where something is written: damage lands there, mostly in the first sector and the tables
        let used: Vec<usize> = (START..START + sectors).filter(|s| base[s * 512..][..512].iter().any(|&b| b != 0)).collect();
        let base = Arc::new(base);
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ bits as u64 | 1);
        let (mut opened, mut slowest, mut most, mut memory) = (0, 0.0f64, 0, 0);
        for round in 0..rounds {
            let d = disk(base.clone(), sectors);
            for _ in 0..1 + rng.below(4) {
                let s = if rng.below(2) == 0 { START } else { used[rng.below(used.len())] };
                let mut data: [u8; 512] = [0; 512];
                d.read_sectors(s as u64, &mut data).unwrap();
                let at = if s == START { if bits == 64 { 64 + rng.below(48) } else { 11 + rng.below(40) } } else { rng.below(509) };
                match rng.below(5) {
                    0 => data[at] ^= 1 << rng.below(8),
                    1 => data[at] = rng.next() as u8,
                    2 => data[at..at + 2].copy_from_slice(&(rng.next() as u16).to_le_bytes()),
                    3 => data[at & !3..(at & !3) + 4].copy_from_slice(&(rng.next() as u32).to_le_bytes()),
                    _ => data[at & !3..(at & !3) + 4].copy_from_slice(&[0u32, 1, 2, 0x7FFF_FFFF, 0x8000_0000, 0xFFFF_FFFF, 0xFFFF_FFF0][rng.below(7)].to_le_bytes()),
                }
                if bits == 64 && s != START && rng.below(2) == 0 { fix_sums(&mut data); }
                d.write_sectors(s as u64, &data).unwrap();
            }
            d.traffic.store(0, Relaxed);
            BIGGEST.store(0, Relaxed);
            let clock = std::time::Instant::now();
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| exercise(&d, &mut rng)));
            fat::unplugged(1);
            let (time, asked) = (clock.elapsed().as_secs_f64(), BIGGEST.load(Relaxed));
            slowest = slowest.max(time); most = most.max(d.traffic.load(Relaxed)); memory = memory.max(asked);
            let problem = match &result {
                Err(e) => Some(format!("crash: {}", e.downcast_ref::<String>().cloned().or(e.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default())),
                _ if d.outside.load(Relaxed) > 0 => Some("touched sectors outside the partition".into()),
                _ if asked > 80 << 20 => Some(format!("asked for {} MB at once", asked >> 20)),
                _ if time > 5.0 => Some(format!("took {time:.1} s")),
                Ok(seen) => { opened += seen.is_some() as usize; None }
            };
            if let Some(p) = problem { bad += 1; if bad <= 12 { println!("  {bits} bit, round {round}: {p}"); } }
        }
        println!("{}: {rounds} damaged disks, {opened} still opened, slowest {slowest:.2} s, most {} MB read or written, biggest allocation {} KB",
            if bits == 64 { "exFAT".into() } else if unit > 1 { format!("FAT{bits} with 4096-byte sectors") } else { format!("FAT{bits}") }, most >> 11, memory >> 10);
    }
    println!("{}", if bad == 0 { "good".into() } else { format!("{bad} PROBLEMS") });
    std::process::exit((bad > 0) as i32);
}

// exFAT ignores a file whose sum is wrong: make it right again, so the damage inside gets through
fn fix_sums(data: &mut [u8; 512]) {
    let mut i = 0;
    while i < 16 {
        let n = data[i * 32 + 1] as usize + 1;
        if data[i * 32] == 0x85 && i + n <= 16 {
            let set = &mut data[i * 32..(i + n) * 32];
            let sum = set.iter().enumerate().filter(|(k, _)| *k != 2 && *k != 3).fold(0u16, |s, (_, &b)| s.rotate_right(1).wrapping_add(b as u16));
            set[2..4].copy_from_slice(&sum.to_le_bytes());
            i += n;
        } else { i += 1; }
    }
}
