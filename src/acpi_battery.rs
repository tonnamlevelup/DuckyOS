// acpi_battery.rs — ถามแบตเตอรี่และสายชาร์จผ่าน ACPI (ไม่พึ่งเคอร์เนล ทดสอบด้วย tools/amltest)
//
// แนวคิด OS:
// - ชื่อมาตรฐานของ ACPI: อุปกรณ์ PNP0C0A = แบตเตอรี่ มีเมธอด _STA (มีแบตอยู่ไหม), _BIF/_BIX (ข้อมูลประจำก้อน), _BST (ตอนนี้)
//   อุปกรณ์ ACPI0003 = สายชาร์จ มี _PSR (เสียบอยู่ไหม)
// - ข้างในเมธอดมักอ่านจาก EC (Embedded Controller) ชิปเล็กที่คุมแบต แป้น พัดลม คุยผ่านพอร์ตสองช่อง:
//   ช่องคำสั่ง/สถานะ (0x66) กับช่องข้อมูล (0x62) บิต 0 ของสถานะ = มีข้อมูลให้อ่าน, บิต 1 = ยังอ่านที่เราส่งไปไม่เสร็จ

use crate::aml::{Host, Machine, Value};
use alloc::string::String;
use alloc::vec::Vec;

pub trait Ports {
    fn inb(&mut self, port: u16) -> u8;
    fn outb(&mut self, port: u16, value: u8);
    fn pause(&mut self, microseconds: u64);
}

#[derive(Clone, Copy)]
pub struct Controller {
    pub data: u16,
    pub command: u16,
}

const FULL: u8 = 1; // มีข้อมูลให้เราอ่าน
const BUSY: u8 = 2; // ยังไม่ได้อ่านที่เราส่ง

impl Controller {
    fn wait(&self, p: &mut impl Ports, bit: u8, on: bool) -> Option<()> {
        // ปกติตอบในไม่กี่สิบไมโครวินาที ช้ากว่านั้นค่อยหลับรอ (ไม่เกินครึ่งวินาที)
        for i in 0..150 {
            let status = p.inb(self.command);
            if status == 0xFF {
                return None; // ไม่มีชิปอยู่ที่พอร์ตนี้
            }
            if (status & bit != 0) == on {
                return Some(());
            }
            p.pause(if i < 100 { 10 } else { 10_000 });
        }
        None
    }

    fn start(&self, p: &mut impl Ports, command: u8, address: u8) -> Option<()> {
        self.wait(p, BUSY, false)?;
        if p.inb(self.command) & FULL != 0 {
            p.inb(self.data); // ของค้างจากครั้งก่อน
        }
        p.outb(self.command, command);
        self.wait(p, BUSY, false)?;
        p.outb(self.data, address);
        self.wait(p, BUSY, false)
    }

    pub fn read(&self, p: &mut impl Ports, address: u8) -> Option<u8> {
        self.start(p, 0x80, address)?;
        self.wait(p, FULL, true)?;
        Some(p.inb(self.data))
    }

    pub fn write(&self, p: &mut impl Ports, address: u8, value: u8) -> Option<()> {
        self.start(p, 0x81, address)?;
        p.outb(self.data, value);
        self.wait(p, BUSY, false)
    }
}

// แบตเตอรี่หนึ่งก้อน (ความจุเป็น mWh หรือ mAh แล้วแต่เครื่อง)
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Cell {
    pub watts: bool, // true = mWh / mW, false = mAh / mA
    pub design: Option<u32>,
    pub full: Option<u32>,
    pub left: Option<u32>,
    pub rate: Option<u32>,
    pub millivolts: Option<u32>,
    pub charging: bool,
    pub discharging: bool,
    pub cycles: Option<u32>,
    pub model: String,
    pub chemistry: String,
}

pub struct Reader<H: Host> {
    pub machine: Machine<H>,
    batteries: Vec<usize>,
    adapters: Vec<usize>,
    lids: Vec<usize>,
    about: Vec<Option<Cell>>, // ข้อมูลประจำก้อน (อ่านช้า เปลี่ยนนาน ๆ ที)
}

impl<H: Host> Reader<H> {
    // None = เครื่องนี้ไม่มีแบตเตอรี่ในตาราง
    pub fn new(host: H, tables: &[&[u8]]) -> Option<Reader<H>> {
        let mut m = Machine::new(host);
        for table in tables {
            let _ = m.load(table);
        }
        let batteries = m.devices("PNP0C0A");
        if batteries.is_empty() {
            return None;
        }
        let adapters = m.devices("ACPI0003");
        let lids = m.devices("PNP0C0D");
        let controllers = m.devices("PNP0C09");

        // เตรียมเครื่องตามลำดับของสเปก: _INI ของสิ่งที่เกี่ยวกับแบตเท่านั้น จากบนลงล่าง
        let mut ready: Vec<usize> = Vec::new();
        for &device in controllers.iter().chain(&batteries).chain(&adapters) {
            let mut chain = Vec::new();
            let mut at = Some(device);
            while let Some(node) = at {
                chain.push(node);
                at = m.parent(node);
            }
            for node in chain.into_iter().rev() {
                if ready.contains(&node) {
                    continue;
                }
                ready.push(node);
                if m.number(node, b"_STA").is_some_and(|s| s & 0b1001 == 0) {
                    break; // ไม่มีอยู่จริง ข้างใต้ก็ไม่ต้อง
                }
                if let Some(init) = m.child(node, b"_INI") {
                    let _ = m.eval(init, Vec::new());
                }
            }
        }
        // บอก firmware ว่า OS พร้อมให้โค้ดของมันใช้ EC แล้ว (_REG ชนิด 3)
        for node in controllers {
            if m.number(node, b"_STA").is_some_and(|s| s & 1 == 0) {
                continue;
            }
            let ports = m.child(node, b"_CRS").and_then(|crs| {
                let v = m.eval(crs, Vec::new()).ok()?;
                two_ports(&m.raw(&v)?)
            });
            let (data, command) = ports.unwrap_or((0x62, 0x66));
            m.host.embedded(Controller { data, command });
            if let Some(reg) = m.child(node, b"_REG") {
                let _ = m.eval(reg, alloc::vec![Value::Int(3), Value::Int(1)]);
            }
            break;
        }
        let about = alloc::vec![None; batteries.len()];
        Some(Reader { machine: m, batteries, adapters, lids, about })
    }

    pub fn names(&self) -> Vec<String> {
        self.batteries.iter().chain(&self.adapters).map(|&n| self.machine.path_of(n)).collect()
    }

    // เสียบสายชาร์จอยู่ไหม None = เครื่องไม่บอก
    pub fn plugged(&mut self) -> Option<bool> {
        let m = &mut self.machine;
        self.adapters.iter().filter_map(|&a| m.number(a, b"_PSR")).map(|n| n != 0).reduce(|a, b| a || b)
    }

    // ฝาพับเปิดอยู่ไหม None = ไม่มีฝา หรือเครื่องไม่บอก
    pub fn lid_open(&mut self) -> Option<bool> {
        let lid = *self.lids.first()?;
        self.machine.number(lid, b"_LID").map(|n| n != 0)
    }

    // แบตทุกก้อนที่ใส่อยู่ fresh = อ่านข้อมูลประจำก้อนใหม่ด้วย
    pub fn read(&mut self, fresh: bool) -> Vec<Cell> {
        let mut out = Vec::new();
        for i in 0..self.batteries.len() {
            let node = self.batteries[i];
            if self.machine.number(node, b"_STA").is_some_and(|s| s & 0x10 == 0) {
                self.about[i] = None; // ช่องว่าง หรือถอดออก
                continue;
            }
            if fresh || self.about[i].is_none() {
                self.about[i] = self.read_about(node);
            }
            let Some(mut cell) = self.about[i].clone() else { continue };
            if let Some(now) = self.list(node, b"_BST") {
                let state = self.known(now.first()).unwrap_or(0);
                cell.discharging = state & 1 != 0;
                cell.charging = state & 2 != 0;
                // บางเครื่องส่งกระแสตอนจ่ายไฟเป็นเลขติดลบ 16 บิต
                cell.rate = self.known(now.get(1)).map(|r| if (0x8000..=0xFFFF).contains(&r) { 0x10000 - r } else { r });
                cell.left = self.known(now.get(2));
                cell.millivolts = self.known(now.get(3)).filter(|&v| v > 0);
            }
            out.push(cell);
        }
        out
    }

    fn list(&mut self, node: usize, name: &[u8; 4]) -> Option<Vec<Value>> {
        let method = self.machine.child(node, name)?;
        let v = self.machine.eval(method, Vec::new()).ok()?;
        self.machine.items(&v)
    }

    // เลขในรายการ (0xFFFFFFFF = ไม่รู้)
    fn known(&mut self, v: Option<&Value>) -> Option<u32> {
        let n = self.machine.int(v?).ok()? as u32;
        (n != u32::MAX).then_some(n)
    }

    fn read_about(&mut self, node: usize) -> Option<Cell> {
        // _BIX = แบบใหม่ มีจำนวนรอบชาร์จ (เลื่อนไปหนึ่งช่องเพราะช่องแรกเป็นเลขรุ่น)
        let new = self.list(node, b"_BIX").filter(|l| l.len() >= 20);
        let extended = new.is_some();
        let list = new.or_else(|| self.list(node, b"_BIF").filter(|l| l.len() >= 13))?;
        let at = |i: usize| list.get(i);
        let first = extended as usize;
        let (model, chemistry) = if extended { (16, 18) } else { (9, 11) };
        Some(Cell {
            watts: self.known(at(first)) == Some(0),
            design: self.known(at(first + 1)).filter(|&n| n > 0),
            full: self.known(at(first + 2)).filter(|&n| n > 0),
            cycles: if extended { self.known(at(8)).filter(|&n| n > 0) } else { None },
            model: at(model).and_then(|v| self.machine.string(v)).map(|s| String::from(s.trim())).unwrap_or_default(),
            chemistry: at(chemistry).and_then(|v| self.machine.string(v)).map(|s| String::from(s.trim())).unwrap_or_default(),
            ..Cell::default()
        })
    }
}

// รายการทรัพยากรของ EC: พอร์ตแรก = ข้อมูล, พอร์ตที่สอง = คำสั่ง
fn two_ports(list: &[u8]) -> Option<(u16, u16)> {
    let mut ports = Vec::new();
    let mut at = 0;
    while at < list.len() {
        let tag = list[at];
        let length = if tag & 0x80 != 0 { 3 + u16::from_le_bytes([*list.get(at + 1)?, *list.get(at + 2)?]) as usize } else { 1 + (tag & 7) as usize };
        match tag {
            0x47 => ports.push(u16::from_le_bytes([*list.get(at + 2)?, *list.get(at + 3)?])),
            0x4B => ports.push(u16::from_le_bytes([*list.get(at + 1)?, *list.get(at + 2)?])),
            0x79 => break,
            _ => {}
        }
        at += length;
    }
    Some((*ports.first()?, *ports.get(1)?))
}
