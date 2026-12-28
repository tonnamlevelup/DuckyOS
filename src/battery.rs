// battery.rs — แบตเตอรี่ของโน้ตบุ๊ก: งานเบื้องหลัง "battery" ถามเป็นระยะ ที่เหลือของ OS อ่านคำตอบล่าสุดจาก info()
//
// แนวคิด OS:
// - โค้ดของ firmware (AML) ที่ aml.rs แปลจะขอแตะพอร์ต/หน่วยความจำ/PCI ผ่าน Real ในไฟล์นี้
//   ที่ห้ามแตะ: RAM ที่ OS ใช้อยู่ และพอร์ตของชิปที่เราคุมเอง (interrupt, timer, แป้นพิมพ์, PCI)
// - อ่านครั้งหนึ่งอาจนานเป็นสิบมิลลิวินาที (รอชิป EC) จึงอยู่ในงานของตัวเอง หน้าจอไม่ต้องรอ

use crate::acpi_battery::{Cell, Controller, Ports, Reader};
use crate::aml::{Host, Space};
use crate::pci::{inl, Device};
use crate::port::{inb, inw, outb, outl, outw};
use crate::spin::SpinLock;
use crate::tasks;
use alloc::string::String;
use alloc::vec::Vec;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum State {
    Charging,
    Full,
    Holding, // เสียบสายอยู่แต่ไม่ได้ชาร์จ (เครื่องหยุดไว้เอง ถนอมแบต)
    Draining,
}

#[derive(Clone, PartialEq)]
pub struct Info {
    pub percent: u8,
    pub state: State,
    pub minutes: Option<u32>, // เหลือใช้ได้อีก / อีกกี่นาทีเต็ม
    pub health: Option<u8>,   // เต็มแล้วจุได้กี่ % ของตอนใหม่
    pub capacity: String,
    pub power: Option<u32>, // มิลลิวัตต์
    pub millivolts: Option<u32>,
    pub cycles: Option<u32>,
    pub model: String,
    pub count: usize,
}

static INFO: SpinLock<Option<Info>> = SpinLock::new(None);

// None = ไม่มีแบตเตอรี่ (หรือยังไม่รู้)
pub fn info() -> Option<Info> {
    INFO.lock().clone()
}

pub const LOW: u8 = 15;
const VERY_LOW: u8 = 5;

impl Info {
    pub fn plugged(&self) -> bool {
        self.state != State::Draining
    }

    pub fn state_text(&self) -> &'static str {
        match self.state {
            State::Charging => "Charging",
            State::Full => "Fully charged",
            State::Holding => "Plugged in, not charging",
            State::Draining => "On battery",
        }
    }

    pub fn time_text(&self) -> Option<String> {
        let m = self.minutes?;
        let time = if m >= 60 { alloc::format!("{} h {} min", m / 60, m % 60) } else { alloc::format!("{} min", m) };
        Some(alloc::format!("About {} {}", time, if self.state == State::Charging { "until full" } else { "left" }))
    }
}

// ---------- ทางไปหาเครื่องจริง ----------

struct Real {
    chip: Option<Controller>,
}

struct RealPorts;

impl Ports for RealPorts {
    fn inb(&mut self, port: u16) -> u8 {
        inb(port)
    }
    fn outb(&mut self, port: u16, value: u8) {
        outb(port, value)
    }
    fn pause(&mut self, us: u64) {
        if us < 1000 { crate::usb::delay_us(us as u32) } else { tasks::sleep(us.div_ceil(10_000)) }
    }
}

// ชิปที่เราคุมเอง: PIC, PIT, แป้น/เมาส์ PS/2, นาฬิกา, ตัวเลือกอุปกรณ์ PCI (รายการแนวเดียวกับที่ OS อื่นกัน)
fn ours(port: u64, bytes: usize) -> bool {
    let end = port + bytes as u64;
    [(0x00, 0x10), (0x20, 0x22), (0x40, 0x44), (0x60, 0x61), (0x64, 0x65), (0x70, 0x72), (0x81, 0x90), (0xA0, 0xA2), (0xC0, 0xE0), (0x4D0, 0x4D2), (0xCF8, 0xD00)]
        .iter()
        .any(|&(a, b)| port < b && end > a)
}

impl Real {
    // หน่วยความจำของ firmware หรืออุปกรณ์เท่านั้น
    fn memory(&self, address: u64, bytes: usize) -> Option<usize> {
        let end = address.checked_add(bytes as u64)?;
        if address < 0x1000 || end > 1 << 46 || crate::heap::is_ram(address, 1) || crate::heap::is_ram(end - 1, 1) {
            return None;
        }
        crate::paging::map_device(address, bytes as u64);
        Some(address as usize)
    }
}

impl Host for Real {
    fn read(&mut self, space: Space, address: u64, bytes: usize) -> Option<u64> {
        match space {
            Space::Memory => {
                let a = self.memory(address, bytes)?;
                // SAFETY: อยู่ในหน้าที่ map แล้ว และไม่ใช่ RAM ที่ใครใช้อยู่ (memory เช็ก)
                Some(unsafe {
                    match bytes {
                        1 => (a as *const u8).read_volatile() as u64,
                        2 => (a as *const u16).read_unaligned() as u64,
                        4 => (a as *const u32).read_unaligned() as u64,
                        _ => (a as *const u64).read_unaligned(),
                    }
                })
            }
            Space::Port => {
                if address + bytes as u64 > 0x10000 {
                    return None;
                }
                let p = address as u16;
                Some(match bytes {
                    _ if ours(address, bytes) => u64::MAX,
                    1 => inb(p) as u64,
                    2 => inw(p) as u64,
                    4 => inl(p) as u64,
                    _ => return None,
                })
            }
            Space::Pci { bus, slot, function } => {
                if address + bytes as u64 > 256 {
                    return None;
                }
                let device = Device { bus, slot, function };
                (0..bytes as u64).try_fold(0u64, |n, i| {
                    let at = (address + i) as u8;
                    Some(n | ((device.read32(at & !3) >> (8 * (at & 3)) & 0xFF) as u64) << (8 * i))
                })
            }
            Space::Embedded => {
                let chip = self.chip?;
                (0..bytes).try_fold(0u64, |n, i| Some(n | (chip.read(&mut RealPorts, u8::try_from(address + i as u64).ok()?)? as u64) << (8 * i)))
            }
            Space::Cmos => (0..bytes).try_fold(0u64, |n, i| Some(n | (crate::rtc::cmos(u8::try_from(address + i as u64).ok().filter(|&a| a < 0x80)?) as u64) << (8 * i))),
        }
    }

    fn write(&mut self, space: Space, address: u64, bytes: usize, value: u64) -> Option<()> {
        match space {
            Space::Memory => {
                let a = self.memory(address, bytes)?;
                // SAFETY: เหมือน read
                unsafe {
                    match bytes {
                        1 => (a as *mut u8).write_volatile(value as u8),
                        2 => (a as *mut u16).write_unaligned(value as u16),
                        4 => (a as *mut u32).write_unaligned(value as u32),
                        _ => (a as *mut u64).write_unaligned(value),
                    }
                }
            }
            Space::Port => {
                if address + bytes as u64 > 0x10000 {
                    return None;
                }
                let p = address as u16;
                match bytes {
                    _ if ours(address, bytes) => {}
                    1 => outb(p, value as u8),
                    2 => outw(p, value as u16),
                    4 => outl(p, value as u32),
                    _ => return None,
                }
            }
            Space::Embedded => {
                let chip = self.chip?;
                for i in 0..bytes {
                    chip.write(&mut RealPorts, u8::try_from(address + i as u64).ok()?, (value >> (8 * i)) as u8)?;
                }
            }
            // เรื่องแบตไม่ต้องแก้การตั้งค่าของอุปกรณ์อื่นหรือค่าใน BIOS: รับไว้เฉย ๆ
            Space::Pci { .. } | Space::Cmos => {}
        }
        Some(())
    }

    fn time(&mut self) -> u64 {
        crate::pic::nanoseconds() / 100
    }

    fn wait(&mut self, us: u64) {
        RealPorts.pause(us);
    }

    fn embedded(&mut self, controller: Controller) {
        self.chip = Some(controller);
    }
}

// ---------- รวมทุกก้อนเป็นคำตอบเดียว ----------

fn combine(cells: &[Cell], plugged: Option<bool>, before: Option<&Info>) -> Option<Info> {
    let first = cells.first()?;
    let sum = |f: fn(&Cell) -> Option<u32>| cells.iter().filter_map(f).map(|n| n as u64).sum::<u64>();
    let full = sum(|c| c.full.or(c.design));
    let left = sum(|c| c.left);
    if full == 0 || cells.iter().all(|c| c.left.is_none()) {
        return None;
    }
    let percent = ((left * 100 + full / 2) / full).min(100) as u8;
    let charging = cells.iter().any(|c| c.charging);
    let draining = cells.iter().any(|c| c.discharging);
    let state = if charging && plugged != Some(false) {
        State::Charging
    } else if draining || plugged == Some(false) {
        State::Draining
    } else if percent >= 95 {
        State::Full
    } else {
        State::Holding
    };
    let rate = sum(|c| c.rate);
    // มิลลิวัตต์: mW ตรง ๆ หรือ mA x โวลต์ เฉลี่ยกับครั้งก่อนไม่ให้เลขเวลากระโดด
    let power = if first.watts { rate } else { rate * first.millivolts.unwrap_or(0) as u64 / 1000 } as u32;
    let old = before.filter(|b| b.state == state).and_then(|b| b.power);
    let power = old.map_or(power, |old| ((old as u64 * 3 + power as u64) / 4) as u32);
    let energy = |n: u64| if first.watts { n } else { n * first.millivolts.unwrap_or(0) as u64 / 1000 };
    let minutes = match state {
        State::Draining => energy(left) * 60 / power.max(1) as u64,
        State::Charging => energy(full.saturating_sub(left)) * 60 / power.max(1) as u64,
        _ => u64::MAX,
    };
    let design = sum(|c| c.design);
    let unit = if first.watts { "Wh" } else { "mAh" };
    let show = |n: u64| if first.watts { alloc::format!("{}.{}", n / 1000, n / 100 % 10) } else { alloc::format!("{}", n) };
    Some(Info {
        percent,
        state,
        minutes: (power > 0 && minutes < 48 * 60).then_some(minutes as u32),
        health: (design > 0 && cells.iter().all(|c| c.full.is_some())).then(|| (full * 100 / design).min(100) as u8),
        capacity: if design > 0 { alloc::format!("{} of {} {}", show(full), show(design), unit) } else { alloc::format!("{} {}", show(full), unit) },
        power: (power > 0).then_some(power),
        millivolts: first.millivolts,
        cycles: first.cycles,
        model: if first.chemistry.is_empty() { first.model.clone() } else { alloc::format!("{}  {}", first.model, first.chemistry) },
        count: cells.len(),
    })
}

// ---------- งาน "battery" ----------

pub fn run() -> String {
    let nothing = String::new();
    let (desk, tables) = crate::acpi::code_tables();
    // SAFETY: ตารางผ่าน checksum แล้ว และอยู่ในหน่วยความจำที่ firmware จองไว้ตลอดไป
    let tables: Vec<&[u8]> = tables.iter().map(|&(start, length)| unsafe { core::slice::from_raw_parts(start as *const u8, length) }).collect();
    // เครื่องตั้งโต๊ะ/เซิร์ฟเวอร์: หลายเมนบอร์ดมีโค้ดแบตติดมาจากแบบร่าง ไม่ต้องรันของพวกนั้นเลย
    let mentions = |t: &&[u8]| t.windows(7).any(|w| w == b"PNP0C0A") || t.windows(4).any(|w| w == [0x41, 0xD0, 0x0C, 0x0A]);
    if desk || !tables.iter().any(mentions) {
        return nothing;
    }
    tasks::set_nice(0, 5);
    tasks::sleep(100); // ให้หน้าจอขึ้นก่อน
    let Some(mut reader) = Reader::new(Real { chip: None }, &tables) else { return nothing };
    serial_println!("battery: {} ({} tables, {} pieces skipped)", reader.names().join(" "), tables.len(), reader.machine.skipped);
    let mut told = 100u8;
    let mut round = 0u32;
    loop {
        reader.machine.trouble.clear();
        let plugged = reader.plugged();
        let cells = reader.read(round % 60 == 0);
        let before = INFO.lock().clone();
        let new = combine(&cells, plugged, before.as_ref());
        if round == 0 || new.is_some() != before.is_some() {
            match &new {
                Some(i) => serial_println!("battery: {} %, {}, health {:?}", i.percent, i.state_text(), i.health),
                None => serial_println!("battery: no answer ({} in place, charger {:?}) {}", cells.len(), plugged, reader.machine.trouble),
            }
        }
        if let Some(i) = &new {
            // เตือนครั้งเดียวต่อระดับ เสียบสายแล้วเริ่มนับใหม่
            let level = if i.percent <= VERY_LOW { VERY_LOW } else if i.percent <= LOW { LOW } else { 100 };
            if i.plugged() {
                told = 100;
            } else if level < told {
                told = level;
                crate::downloads::tell_everyone(if level == VERY_LOW {
                    alloc::format!("Battery almost empty ({}%): plug in the charger now, or the computer turns off", i.percent)
                } else {
                    alloc::format!("Battery low: {}% left. Plug in the charger", i.percent)
                });
            }
        }
        *INFO.lock() = new;
        round += 1;
        // ฝาพับต้องรู้เร็วกว่าแบต: ดูทุกครึ่งวินาทีระหว่างรอ
        for _ in 0..if cells.is_empty() { 60 } else { 10 } {
            match reader.lid_open() {
                Some(open) => crate::rest::lid_is(open),
                None => {}
            }
            tasks::sleep(50);
        }
    }
}
