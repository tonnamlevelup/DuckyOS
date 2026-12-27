// ทดสอบ src/aml.rs บน Windows
//   cargo run --release -- load DIR        อ่าน DSDT.aml + SSD*.aml ในโฟลเดอร์ แล้วลองเรียกทุกอย่างที่ไม่ต้องมีค่าส่งให้
//   cargo run --release -- fuzz DIR SECS   แก้ตารางมั่ว ๆ แล้วต้องไม่ล่มและไม่ค้าง
//   cargo run --release -- battery FILE    ตารางที่ ../batterytable.py สร้าง: แบตเตอรี่ + EC จำลอง
extern crate alloc;

#[allow(dead_code)]
#[path = "../../../src/aml.rs"]
mod aml;
#[allow(dead_code)]
#[path = "../../../src/acpi_battery.rs"]
mod acpi_battery;

use aml::{Host, Machine, Space, Value};
use std::collections::BTreeMap;

// เครื่องจำลอง: จำสิ่งที่เขียน อ่านที่ไม่เคยเขียน = 0
#[derive(Default)]
struct Pretend {
    memory: BTreeMap<(u8, u64), u8>,
    touched: BTreeMap<u8, usize>,
    clock: u64,
    chip: Option<(acpi_battery::Controller, Chip)>, // มี = ช่อง EC ต้องคุยผ่านพอร์ตจริง ๆ
}

// ชิป EC จำลอง: ตอบช้า และเพี้ยนถ้าผู้ใช้ไม่รอ
#[derive(Default)]
struct Chip {
    cells: BTreeMap<u8, u8>,
    status: u8,
    output: u8,
    asked: Vec<u8>,
    later: u32, // อีกกี่ครั้งที่ถูกถามสถานะกว่าจะทำเสร็จ
    talks: usize,
}

impl acpi_battery::Ports for Chip {
    fn inb(&mut self, port: u16) -> u8 {
        if port == 0x66 {
            if self.later > 0 {
                self.later -= 1;
                if self.later == 0 {
                    self.status &= !2;
                    match self.asked[..] {
                        [0x80, a] => {
                            self.output = *self.cells.get(&a).unwrap_or(&0);
                            self.status |= 1;
                            self.asked.clear();
                        }
                        [0x81, a, v] => {
                            self.cells.insert(a, v);
                            self.asked.clear();
                        }
                        _ => {}
                    }
                }
            }
            self.status
        } else {
            assert!(self.status & 1 != 0, "read before the chip has an answer");
            self.status &= !1;
            self.output
        }
    }
    fn outb(&mut self, port: u16, value: u8) {
        assert!(self.status & 2 == 0, "wrote while the chip is busy");
        if port == 0x66 {
            self.asked.clear();
        }
        self.asked.push(value);
        self.status |= 2;
        self.talks += 1;
        self.later = 1 + self.talks as u32 % 5;
    }
    fn pause(&mut self, _: u64) {}
}

fn kind(space: Space) -> u8 {
    match space {
        Space::Memory => 0,
        Space::Port => 1,
        Space::Pci { .. } => 2,
        Space::Embedded => 3,
        Space::Cmos => 5,
    }
}

impl Host for Pretend {
    fn read(&mut self, space: Space, address: u64, bytes: usize) -> Option<u64> {
        *self.touched.entry(kind(space)).or_default() += 1;
        if let (Space::Embedded, Some((c, chip))) = (space, &mut self.chip) {
            return (0..bytes).try_fold(0, |n, i| Some(n | (c.read(chip, (address as usize + i) as u8)? as u64) << (8 * i)));
        }
        Some((0..bytes).fold(0, |n, i| n | (*self.memory.get(&(kind(space), address.wrapping_add(i as u64))).unwrap_or(&0) as u64) << (8 * i)))
    }
    fn write(&mut self, space: Space, address: u64, bytes: usize, value: u64) -> Option<()> {
        for i in 0..bytes {
            self.memory.insert((kind(space), address.wrapping_add(i as u64)), (value >> (8 * i)) as u8);
        }
        Some(())
    }
    fn embedded(&mut self, c: acpi_battery::Controller) {
        println!("EC at ports {:#x} and {:#x}", c.data, c.command);
        if let Some((known, _)) = &mut self.chip {
            *known = c;
        }
    }
    fn time(&mut self) -> u64 {
        self.clock += 1000;
        self.clock
    }
    fn wait(&mut self, us: u64) {
        self.clock += us * 10;
    }
}

fn tables(dir: &str) -> Vec<(String, Vec<u8>)> {
    let mut files: Vec<_> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()).filter(|p| p.extension().is_some_and(|e| e == "aml")).collect();
    files.sort_by_key(|p| (!p.ends_with("DSDT.aml"), p.clone()));
    files.into_iter().map(|p| (p.file_name().unwrap().to_string_lossy().into(), std::fs::read(&p).unwrap())).collect()
}

fn every(m: &mut Machine<Pretend>, show: bool) -> (usize, usize) {
    let (mut good, mut bad) = (0, 0);
    for node in m.all() {
        if m.arg_count(node) > 0 {
            continue;
        }
        m.trouble.clear();
        match m.eval(node, Vec::new()) {
            Ok(_) => good += 1,
            Err(e) => {
                bad += 1;
                if show {
                    println!("  {} : {} [{}]", m.path_of(node), e.0, m.trouble);
                }
            }
        }
    }
    (good, bad)
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args[1].as_str() {
        "load" => {
            let mut m = Machine::new(Pretend::default());
            for (name, data) in tables(&args[2]) {
                let before = m.skipped;
                m.trouble.clear();
                let r = m.load(&data);
                println!("{name}: {} bytes, {:?}, skipped {} {}", data.len(), r, m.skipped - before, m.trouble);
            }
            println!("{} names, touched while loading: {:?}", m.all().len(), m.host.touched);
            for name in ["\\_INI", "\\_SB._INI", "\\_SB.PCI0._INI"] {
                if let Some(n) = m.find(name) {
                    println!("{name}: {:?}", m.eval(n, Vec::new()).map(|_| ()));
                }
            }
            let (good, bad) = every(&mut m, true);
            println!("called {good} fine, {bad} with an error");
            for id in ["PNP0C0A", "ACPI0003", "PNP0C09", "PNP0A08", "PNP0C0C", "PNP0C02"] {
                let found: Vec<String> = m.devices(id).into_iter().map(|n| m.path_of(n)).collect();
                println!("{id}: {}", found.join(" "));
            }
        }
        "fuzz" => {
            let all = tables(&args[2]);
            let end = std::time::Instant::now() + std::time::Duration::from_secs(args[3].parse().unwrap());
            let mut seed = 0x9E37_79B9_7F4A_7C15u64;
            let mut next = move || {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                seed
            };
            let (mut rounds, mut slowest) = (0, std::time::Duration::ZERO);
            while std::time::Instant::now() < end {
                let start = std::time::Instant::now();
                let mut m = Machine::new(Pretend::default());
                for (_, data) in all.iter().filter(|t| t.1.len() < 20_000 || rounds % 8 == 0) {
                    let mut data = data.clone();
                    for _ in 0..1 + next() % 40 {
                        let at = 36 + next() as usize % (data.len() - 36).max(1);
                        if at < data.len() {
                            data[at] = if next() % 2 == 0 { next() as u8 } else { data[36 + next() as usize % (data.len() - 36)] };
                        }
                    }
                    if next() % 5 == 0 {
                        data.truncate(36 + next() as usize % (data.len() - 35));
                    }
                    let _ = m.load(&data);
                }
                for node in m.all().into_iter().take(600) {
                    let count = m.arg_count(node);
                    let _ = m.eval(node, (0..count).map(|_| Value::Int(next() % 300)).collect());
                    m.devices("PNP0C0A").len();
                    if start.elapsed().as_secs() > 5 {
                        break;
                    }
                }
                slowest = slowest.max(start.elapsed());
                rounds += 1;
            }
            println!("{rounds} broken sets of tables, no crash, slowest {slowest:?}");
        }
        "battery" => {
            let table = std::fs::read(&args[2]).unwrap();
            let mut host = Pretend::default();
            let mut chip = Chip::default();
            // สิ่งที่ตาราง "ec" อ่าน: จ่ายไฟ, เสียบสายไม่อยู่, เหลือ 3000, กระแส -1200 แบบ 16 บิต, 7400 mV
            for (a, v) in [(0x20, 1), (0x21, 0), (0x22, 0xB8), (0x23, 0x0B), (0x24, 0x50), (0x25, 0xFB), (0x26, 0xE8), (0x27, 0x1C)] {
                chip.cells.insert(a, v);
            }
            let wait = acpi_battery::Controller { data: 0, command: 0 };
            chip.cells.insert(200, 0);
            let there = acpi_battery::Controller { data: 0x62, command: 0x66 };
            assert_eq!((there.write(&mut chip, 200, 77), there.read(&mut chip, 200)), (Some(()), Some(77)));
            host.chip = Some((wait, chip));
            let Some(mut r) = acpi_battery::Reader::new(host, &[&table]) else { return println!("no battery") };
            println!("{:?} skipped {} {}", r.names(), r.machine.skipped, r.machine.trouble);
            for i in 0..3 {
                println!("plugged {:?} {:?}", r.plugged(), r.read(i == 0));
            }
            let before = r.machine.all().len();
            for _ in 0..1000 {
                r.read(true);
            }
            assert_eq!(before, r.machine.all().len());
        }
        _ => {}
    }
}
