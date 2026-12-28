// Damaged and hostile disks: errors are fine; a crash, an endless loop or a huge allocation is not.
//   cargo run --release -- damage [ROUNDS] [SEED]
use super::*;
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::{atomic::{AtomicUsize, Ordering::Relaxed}, Mutex};

// remembers the biggest piece of memory that was asked for at once
struct Watch;
static BIGGEST: AtomicUsize = AtomicUsize::new(0);
unsafe impl GlobalAlloc for Watch {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 { BIGGEST.fetch_max(l.size(), Relaxed); System.alloc(l) }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 { BIGGEST.fetch_max(l.size(), Relaxed); System.alloc_zeroed(l) }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) { System.dealloc(p, l) }
}
#[global_allocator]
static WATCH: Watch = Watch;

// a disk that is a shared picture plus the sectors that changed
#[derive(Clone)]
struct Layer(Rc<Vec<u8>>, Rc<RefCell<HashMap<u64, Vec<u8>>>>);
impl Layer {
    fn at(&self, sector: u64, i: usize) -> Result<u64, Error> {
        sector.checked_add(i as u64).filter(|s| *s < self.0.len() as u64 / 512).ok_or(Error::Io)
    }
}
impl Device for Layer {
    fn read(&self, sector: u64, out: &mut [u8]) -> Result<(), Error> {
        let changed = self.1.borrow();
        for (i, part) in out.chunks_mut(512).enumerate() {
            let s = self.at(sector, i)?;
            part.copy_from_slice(changed.get(&s).map_or(&self.0[s as usize * 512..][..512], |d| d));
        }
        Ok(())
    }
    fn write(&self, sector: u64, data: &[u8]) -> Result<(), Error> {
        for (i, part) in data.chunks(512).enumerate() {
            let s = self.at(sector, i)?;
            self.1.borrow_mut().insert(s, part.to_vec());
        }
        Ok(())
    }
    fn flush(&self) -> Result<(), Error> { Ok(()) }
}

// what the kernel does with a disk: open it, walk it like RamFs::attach, read files, change things, grow it
fn use_it(disk: Layer, rng: &mut Rng) -> Result<usize, Error> {
    let sectors = disk.0.len() as u64 / 512;
    let mut v = Volume::mount(disk, sectors)?;
    let mut found = BTreeMap::new();
    v.each_inode(|ino, a, _| { found.insert(ino, a); })?;
    let (mut todo, mut seen, mut dirs, mut files) = (vec![ROOT], BTreeSet::from([ROOT]), vec![], vec![]);
    while let Some(dir) = todo.pop() {
        dirs.push(dir);
        for (name, ino) in v.list(dir)? {
            let Some(a) = found.get(&ino).filter(|_| seen.insert(ino)) else { continue };
            match a.mode & KIND {
                DIR => todo.push(ino),
                LINK => { v.read_link(ino)?; }
                FILE => {
                    let (extents, bs) = (v.extents(ino)?, v.block_size());
                    let from = a.size.saturating_sub(4000);
                    let _ = Volume::read_extents(&v.dev, bs, &extents, from - from % bs as u64, &mut vec![0; 5000]);
                    files.push((dir, name, ino));
                }
                _ => {}
            }
        }
    }
    if v.is_read_only() {
        return Ok(seen.len());
    }
    v.set_in_use(true, T)?;
    for i in 0..5 {
        let dir = dirs[rng.below(dirs.len())];
        let a = attr(FILE | 0o644, 1, T);
        let _ = match rng.below(4) {
            0 | 1 => v.new_inode(dir, &a).and_then(|ino| {
                v.write_file(ino, &a, &vec![1; rng.below(60_000)])?;
                v.add_entry(dir, &format!("new{i}"), ino, a.mode)
            }),
            2 if !files.is_empty() => {
                let (dir, name, ino) = files.swap_remove(rng.below(files.len()));
                v.remove_entry(dir, &name).and_then(|_| v.free_inode(ino, T))
            }
            3 if !files.is_empty() => {
                let ino = files[rng.below(files.len())].2;
                v.extents(ino).and_then(|e| v.replace(&e, &[1..3], 4)).and_then(|(e, _)| v.set_extents(ino, &a, &e))
            }
            _ => Ok(()),
        };
        v.commit(T)?;
    }
    let _ = v.grow(sectors, T);
    v.set_in_use(false, T)?;
    Ok(seen.len())
}

pub fn run(rounds: usize, seed: u64) -> usize {
    static LAST: Mutex<String> = Mutex::new(String::new());
    let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    const SIZE: usize = 12 << 20;
    let sectors = SIZE as u64 / 512;
    let journal_of = |data: &Vec<u8>| {
        let mut v = Volume::mount(Mem::new(data.clone()), sectors).unwrap();
        v.extents(8).unwrap()[0].start as usize * v.block_size()
    };
    // two healthy disks; the second one still has work waiting in its journal
    let healthy = work(SIZE, 5, 300).0 .0.borrow().data.clone();
    let journal = journal_of(&healthy);
    let mut waiting = vec![];
    for left in 1..4000 {
        // cut the power later and later, until the journal says there is something to do
        let copy = Mem::new(healthy.clone());
        let mut v = Volume::mount(copy.clone(), sectors).unwrap();
        let (mut tree, mut ids, mut same) = (snapshot(&mut v).unwrap(), rebuild(&mut v), Rng(9));
        copy.0.borrow_mut().left = Some(left * 8);
        (0..30).for_each(|_| { let _ = step(&mut v, &mut tree, &mut ids, &mut same, 30_000); });
        let _ = v.commit(T);
        let data = &copy.0.borrow().data;
        if data[journal + 0x1C..journal + 0x20] != [0; 4] {
            waiting = data.clone();
            break;
        }
    }
    assert!(!waiting.is_empty(), "no journal with work in it");
    std::panic::set_hook(Box::new(|p| if let Some(l) = p.location() { *LAST.lock().unwrap() = format!("{}:{}", l.file().rsplit(['/', '\\']).next().unwrap(), l.line()) }));
    let bases = [Rc::new(healthy), Rc::new(waiting)];
    let used = |b: &Vec<u8>| (0..b.len()).step_by(4096).filter(|&at| b[at..at + 4096].iter().any(|&x| x != 0)).collect::<Vec<_>>();
    let used = [used(&bases[0]), used(&bases[1])];
    let (mut bad, mut opened, mut slowest, mut memory) = (BTreeMap::<String, usize>::new(), 0, 0.0f64, 0);
    for round in 0..rounds {
        let disk = Layer(bases[round % 2].clone(), Rc::default());
        for _ in 0..1 + rng.below(3) {
            // the head of the disk, the groups, the journal, or any block that is not empty
            let at = match rng.below(5) {
                0 => 1024 + rng.below(0x160),
                1 => 4096 + rng.below(4 * 64),
                2 => journal + rng.below(64),
                3 => journal + 4096 * rng.below(12) + rng.below(200),
                _ => used[round % 2][rng.below(used[round % 2].len())] + { let n = [300, 4096][rng.below(2)]; rng.below(n) },
            } & !3;
            let mut sector = vec![0; 512];
            disk.read(at as u64 / 512, &mut sector).unwrap();
            let i = at % 512;
            match rng.below(4) {
                0 => sector[i + rng.below(4)] ^= 1 << rng.below(8),
                1 => sector[i + rng.below(2) * 2..][..2].copy_from_slice(&(rng.next() as u16).to_le_bytes()),
                2 => sector[i..i + 4].copy_from_slice(&(rng.next() as u32).to_le_bytes()),
                _ => {
                    let x = [0u32, 1, 2, 60, 0x400, 0x7FFF_FFFF, 0x8000_0000, 0xFFFF_FFFF][rng.below(8)];
                    sector[i..i + 4].copy_from_slice(&if rng.below(2) == 0 { x.to_le_bytes() } else { x.to_be_bytes() });
                }
            }
            disk.write(at as u64 / 512, &sector).unwrap();
        }
        BIGGEST.store(0, Relaxed);
        let clock = std::time::Instant::now();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| use_it(disk, &mut rng)));
        let (time, asked) = (clock.elapsed().as_secs_f64(), BIGGEST.load(Relaxed));
        slowest = slowest.max(time);
        memory = memory.max(asked);
        let problem = match result {
            Err(_) => format!("crash at {}", LAST.lock().unwrap()),
            _ if asked > 64 << 20 => "more than 64 MB at once".to_string(),
            _ if time > 3.0 => "slower than 3 s".to_string(),
            Ok(r) => { opened += r.is_ok() as usize; continue }
        };
        *bad.entry(problem).or_default() += 1;
    }
    println!("{rounds} damaged disks: {opened} still worked, slowest {slowest:.2} s, biggest allocation {} KB", memory >> 10);
    bad.iter().for_each(|(k, n)| println!("  {n} x {k}"));
    println!("{}", if bad.is_empty() { "good" } else { "PROBLEMS" });
    bad.len()
}
