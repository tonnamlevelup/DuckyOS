// e1000.rs — ไดรเวอร์การ์ดแลน Intel e1000 (82540EM และตระกูลใกล้เคียง)
// QEMU, VirtualBox และ VMware จำลองการ์ดนี้ (QEMU: -nic user,model=e1000)
//
// แนวคิด OS ที่ต่างจาก RTL8139:
// - MMIO (Memory-Mapped I/O): รีจิสเตอร์ของการ์ดถูก "วาง" ไว้ที่ที่อยู่หน่วยความจำช่วงหนึ่ง (จาก BAR0)
//   อ่าน/เขียนรีจิสเตอร์ = อ่าน/เขียนหน่วยความจำที่อยู่นั้น (ต้องใช้ read_volatile/write_volatile
//   เพื่อบอกคอมไพเลอร์ว่าห้ามตัดทิ้งหรือสลับลำดับ เพราะทุกครั้งที่แตะมีผลกับฮาร์ดแวร์)
// - วงแหวน descriptor (descriptor ring): แทนที่จะมีบัฟเฟอร์ก้อนเดียว มีตาราง "ใบสั่งงาน" หลายใบเรียงเป็นวง
//   แต่ละใบบอกที่อยู่บัฟเฟอร์ 1 ก้อน + สถานะ
//   รับ: เราเตรียมใบเปล่าให้การ์ด การ์ดเติมข้อมูลแล้วติ๊ก "เสร็จ" (DD) เราอ่านแล้วคืนใบให้การ์ด (ขยับ tail)
//   ส่ง: เราเขียนใบ (ที่อยู่ + ความยาว) แล้วขยับ tail การ์ดส่งเสร็จก็ติ๊ก DD
//   head = ตำแหน่งที่การ์ดทำถึง, tail = ตำแหน่งที่เราเตรียมถึง (การ์ดทำงานจาก head ไล่ไปจนชน tail)
// - I219 (ในโน้ตบุ๊กและเครื่องตั้งโต๊ะ Intel ตั้งแต่ปี 2015 รวม Dell Latitude 7480) คือตัวเดียวกันที่ย้ายเข้าไปอยู่ในชิปเซ็ต:
//   วงแหวนเหมือนเดิม แต่ครึ่งที่คุยกับสาย (PHY) ใช้ร่วมกับระบบจัดการของ Intel (ME) จึงต้องขอกุญแจก่อนแตะ
//   และตอนไม่มีสาย มันหลับลึก (ULP) ต้องปลุกก่อน ไม่งั้นเสียบสายแล้วก็ไม่รู้ (ดู wake_chipset_card)
// การ์ดรุ่นใหม่ ๆ แทบทุกตัว (รวม Realtek RTL8168 ในเครื่องผู้ใช้) ใช้หลักวงแหวนแบบนี้

use crate::pci;
use crate::usb::delay_us;
use core::ptr::{read_volatile, write_volatile};

const VENDOR_INTEL: u16 = 0x8086;
// รุ่นที่ใช้ชุดคำสั่งเดียวกัน: 82540EM (QEMU), 82545EM (VMware), 82543GC/82544/82541/82546
const DEVICES: &[u16] = &[0x100E, 0x100F, 0x1004, 0x1008, 0x100C, 0x1015, 0x1026, 0x1076, 0x1079, 0x107C, 0x10D3];

// I219 รุ่นในชิปเซ็ต Sunrise Point (Core รุ่นที่ 6-7) และ Cannon Point (รุ่นที่ 8-9)
const CHIPSET_DEVICES: &[u16] = &[0x156F, 0x1570, 0x15B7, 0x15B8, 0x15B9, 0x15D6, 0x15D7, 0x15D8, 0x15E3, 0x15BB, 0x15BC, 0x15BD, 0x15BE];

const REG_CTRL: usize = 0x0000;
const REG_STATUS: usize = 0x0008;
const REG_EERD: usize = 0x0014;
const REG_ICR: usize = 0x00C0;
const REG_IMC: usize = 0x00D8;
const REG_RCTL: usize = 0x0100;
const REG_TCTL: usize = 0x0400;
const REG_TIPG: usize = 0x0410;
const REG_RDBAL: usize = 0x2800;
const REG_RDBAH: usize = 0x2804;
const REG_RDLEN: usize = 0x2808;
const REG_RDH: usize = 0x2810;
const REG_RDT: usize = 0x2818;
const REG_TDBAL: usize = 0x3800;
const REG_TDBAH: usize = 0x3804;
const REG_TDLEN: usize = 0x3808;
const REG_TDH: usize = 0x3810;
const REG_TDT: usize = 0x3818;
const REG_MTA: usize = 0x5200;
const REG_RAL: usize = 0x5400;
const REG_RAH: usize = 0x5404;
// เฉพาะ I219
const REG_CTRL_EXT: usize = 0x0018;
const REG_FEXTNVM3: usize = 0x003C;
const REG_EXTCNF: usize = 0x0F00; // บิต 5 = เรา (ไม่ใช่ ME) กำลังใช้ PHY
const REG_PBA: usize = 0x1000;
const REG_KABGTXD: usize = 0x3004;
const REG_TXDCTL: usize = 0x3828;
const REG_TARC0: usize = 0x3840;
const REG_H2ME: usize = 0x5B50; // บอก ME
const REG_FWSM: usize = 0x5B54; // ME ตอบ
const REG_GCR: usize = 0x5B00;

const RX_COUNT: usize = 512; // 512 ใบ = ของที่มาเต็มสาย 1 Gbps ราว 6 ms
const TX_COUNT: usize = 128;
const BUFFER_SIZE: usize = 2048;

// descriptor ฝั่งรับ 16 ไบต์ (รูปแบบตามคู่มือ Intel) #[repr(C)] = วางในหน่วยความจำตามลำดับที่เขียน
#[repr(C)]
#[derive(Clone, Copy)]
struct RxDesc {
    address: u64,
    length: u16,
    checksum: u16,
    status: u8, // บิต 0 = DD (เสร็จ), บิต 1 = EOP (ท้ายเฟรม)
    errors: u8,
    special: u16,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct TxDesc {
    address: u64,
    length: u16,
    cso: u8,
    command: u8, // บิต 0 = EOP, บิต 1 = ใส่ CRC ให้, บิต 3 = รายงานสถานะ (RS)
    status: u8,  // บิต 0 = DD
    css: u8,
    special: u16,
}

#[repr(C, align(128))]
struct Rings {
    rx: [RxDesc; RX_COUNT],
    tx: [TxDesc; TX_COUNT],
    rx_buffers: [[u8; BUFFER_SIZE]; RX_COUNT],
    tx_buffers: [[u8; BUFFER_SIZE]; TX_COUNT],
}

const EMPTY_RX: RxDesc = RxDesc { address: 0, length: 0, checksum: 0, status: 0, errors: 0, special: 0 };
const EMPTY_TX: TxDesc = TxDesc { address: 0, length: 0, cso: 0, command: 0, status: 0, css: 0, special: 0 };

static mut RINGS: Rings = Rings {
    rx: [EMPTY_RX; RX_COUNT],
    tx: [EMPTY_TX; TX_COUNT],
    rx_buffers: [[0; BUFFER_SIZE]; RX_COUNT],
    tx_buffers: [[0; BUFFER_SIZE]; TX_COUNT],
};

pub struct E1000 {
    base: usize, // ที่อยู่ MMIO
    pub mac: [u8; 6],
    rx_next: usize,
    tx_next: usize,
    pub chipset: bool, // I219
    link: core::sync::atomic::AtomicU32, // สถานะสายที่จดลง log ล่าสุด
}

impl E1000 {
    fn read(&self, reg: usize) -> u32 {
        unsafe { read_volatile((self.base + reg) as *const u32) }
    }

    fn write(&self, reg: usize, value: u32) {
        unsafe { write_volatile((self.base + reg) as *mut u32, value) }
    }

    pub fn init() -> Option<E1000> {
        let (device, chipset) = match pci::find_any(VENDOR_INTEL, DEVICES) {
            Some(d) => (d, false),
            None => (pci::find_any(VENDOR_INTEL, CHIPSET_DEVICES)?, true),
        };
        device.enable_io_and_dma();
        let base = device.mmio_base(0)?;
        let mut nic = E1000 { base: base as usize, mac: [0; 6], rx_next: 0, tx_next: 0, chipset, link: core::sync::atomic::AtomicU32::new(u32::MAX) };
        if chipset {
            serial_println!("eth: Intel I219 [{:04x}] at {:#x}", device.read32(0) >> 16, base);
            device.wake();
            nic.wake_chipset_card();
        }

        // รีเซ็ต (CTRL บิต 26) แล้วรอ จากนั้นสั่ง "link up" (บิต 6) + ปรับความเร็วอัตโนมัติ (บิต 5)
        if chipset {
            nic.reset_chipset_card();
        } else {
            nic.write(REG_CTRL, nic.read(REG_CTRL) | (1 << 26));
            for _ in 0..100_000 {
                if nic.read(REG_CTRL) & (1 << 26) == 0 {
                    break;
                }
            }
        }
        nic.write(REG_IMC, 0xFFFF_FFFF); // ปิด interrupt ทุกแบบ (เราใช้ polling)
        let _ = nic.read(REG_ICR);
        // (I219 เลือกความเร็วเองจาก PHY: ไม่ใช้บิต 5 และห้ามบังคับความเร็ว บิต 11-12)
        let auto = if chipset { 0 } else { 1 << 5 };
        nic.write(REG_CTRL, (nic.read(REG_CTRL) | (1 << 6) | auto) & !(1 << 3 | 1 << 11 | 1 << 12 | 1 << 31));

        nic.mac = nic.read_mac();
        for i in 0..128 {
            nic.write(REG_MTA + i * 4, 0); // ไม่รับ multicast กลุ่มไหนเป็นพิเศษ
        }

        unsafe {
            let rings = &mut *core::ptr::addr_of_mut!(RINGS);
            for i in 0..RX_COUNT {
                rings.rx[i] = EMPTY_RX;
                rings.rx[i].address = rings.rx_buffers[i].as_ptr() as u64;
            }
            for i in 0..TX_COUNT {
                rings.tx[i] = EMPTY_TX;
                rings.tx[i].address = rings.tx_buffers[i].as_ptr() as u64;
                rings.tx[i].status = 1; // ว่าง (DD = 1)
            }
            let rx_ring = rings.rx.as_ptr() as u64;
            let tx_ring = rings.tx.as_ptr() as u64;
            nic.write(REG_RDBAL, rx_ring as u32);
            nic.write(REG_RDBAH, (rx_ring >> 32) as u32);
            nic.write(REG_RDLEN, (RX_COUNT * 16) as u32);
            nic.write(REG_RDH, 0);
            nic.write(REG_RDT, (RX_COUNT - 1) as u32); // ใบเปล่าให้การ์ดใช้ได้ทุกใบ (เว้นหนึ่ง: head == tail แปลว่าเต็ม)
            nic.write(REG_TDBAL, tx_ring as u32);
            nic.write(REG_TDBAH, (tx_ring >> 32) as u32);
            nic.write(REG_TDLEN, (TX_COUNT * 16) as u32);
            nic.write(REG_TDH, 0);
            nic.write(REG_TDT, 0);
        }
        // รับ: เปิด (บิต 1) + multicast ทุกกลุ่ม (บิต 4, IPv6 ใช้) + broadcast (บิต 15) + ตัด CRC ทิ้งให้ (บิต 26) บัฟเฟอร์ 2048 (บิต 16-17 = 00)
        nic.write(REG_RCTL, (1 << 1) | (1 << 4) | (1 << 15) | (1 << 26));
        if chipset {
            nic.tune_chipset_card();
        }
        // ส่ง: เปิด (บิต 1) + เติมเฟรมสั้นให้ครบ (บิต 3) + ค่ามาตรฐานของ collision
        nic.write(REG_TCTL, (1 << 1) | (1 << 3) | (0x0F << 4) | (0x40 << 12));
        nic.write(REG_TIPG, if chipset { 0x0060_2008 } else { 0x0060_200A }); // ช่องว่างระหว่างเฟรม (ค่าแนะนำในคู่มือ)
        Some(nic)
    }

    // ---------- I219 ----------

    fn wait_for(&self, reg: usize, mask: u32, want: u32, ms: u32) -> bool {
        for _ in 0..ms.max(1) {
            if self.read(reg) & mask == want {
                return true;
            }
            delay_us(1000);
        }
        self.read(reg) & mask == want
    }

    // PHY มีคนใช้สองคน (เรากับ ME): ต้องได้ธงก่อน ใครถือค้างเกินไปเราไปต่อเลย ดีกว่าไม่มีเน็ต
    fn with_phy(&self, work: impl FnOnce()) {
        const OURS: u32 = 1 << 5;
        if !self.wait_for(REG_EXTCNF, OURS, 0, 200) {
            serial_println!("eth: the PHY was still taken");
        }
        self.write(REG_EXTCNF, self.read(REG_EXTCNF) | OURS);
        if !self.wait_for(REG_EXTCNF, OURS, OURS, 1000) {
            serial_println!("eth: the management engine does not share the PHY");
        }
        work();
        self.write(REG_EXTCNF, self.read(REG_EXTCNF) & !OURS);
    }

    // ปลุก PHY จากโหมดหลับลึก (Ultra Low Power): มี ME = ขอให้มันทำ ไม่มี = ดึงขาไฟของ PHY เอง
    fn wake_chipset_card(&self) {
        let managed = self.read(REG_FWSM) & 1 << 15 != 0;
        serial_println!("eth: status {:#x}, control {:#x}/{:#x}, management {:#x}", self.read(REG_STATUS), self.read(REG_CTRL), self.read(REG_CTRL_EXT), self.read(REG_FWSM));
        if managed {
            const LOW_POWER: u32 = 1 << 11;
            const APPLY: u32 = 1 << 12;
            self.write(REG_H2ME, self.read(REG_H2ME) & !LOW_POWER | APPLY);
            // FWSM บิต 10 = ME ยังตั้งค่าอยู่
            let done = self.wait_for(REG_FWSM, 1 << 10, 0, 2500);
            self.write(REG_H2ME, self.read(REG_H2ME) & !APPLY);
            if !done {
                serial_println!("eth: the management engine did not wake the PHY");
            }
        } else {
            self.with_phy(|| {
                const HOLD: u32 = 1 << 16;
                const LEVEL: u32 = 1 << 17;
                self.write(REG_FEXTNVM3, self.read(REG_FEXTNVM3) & !0x0C00_0000 | 0x0800_0000); // เผื่อเวลาให้ PHY 50 ms
                self.write(REG_CTRL, self.read(REG_CTRL) & !LEVEL | HOLD);
                let _ = self.read(REG_STATUS);
                delay_us(1000);
                self.write(REG_CTRL, self.read(REG_CTRL) & !HOLD);
                self.wait_for(REG_CTRL_EXT, 1 << 2, 1 << 2, 100); // PHY มีไฟแล้ว
                delay_us(30_000);
            });
        }
        self.write(REG_CTRL_EXT, self.read(REG_CTRL_EXT) & !(1 << 11)); // เลิกคุยกับ PHY ผ่านทางช้า (SMBus)
    }

    // รีเซ็ตเฉพาะครึ่งในชิปเซ็ต: PHY ต่อสายค้างไว้ได้ และรีเซ็ต PHY บนรุ่นนี้ทำให้เหลือ 10 Mbps ได้
    fn reset_chipset_card(&self) {
        let address = (self.read(REG_RAL), self.read(REG_RAH));
        self.write(REG_IMC, 0xFFFF_FFFF);
        self.write(REG_RCTL, 0);
        self.write(REG_TCTL, 1 << 3);
        let _ = self.read(REG_STATUS);
        delay_us(10_000);
        self.write(REG_CTRL, self.read(REG_CTRL) | 1 << 2); // หยุดแตะ RAM ก่อน (เฟิร์มแวร์อาจใช้การ์ดค้างไว้)
        self.wait_for(REG_STATUS, 1 << 19, 0, 80);
        self.write(REG_PBA, 26); // แบ่งบัฟเฟอร์ในการ์ด: รับ 26 KB ที่เหลือส่ง
        self.with_phy(|| {
            self.write(REG_CTRL, self.read(REG_CTRL) | 1 << 26);
            delay_us(20_000); // ห้ามแตะระหว่างนี้
        });
        self.wait_for(REG_CTRL, 1 << 26, 0, 50);
        self.write(REG_CTRL, self.read(REG_CTRL) & !(1 << 2));
        self.write(REG_KABGTXD, self.read(REG_KABGTXD) | 0x0005_0000);
        if self.read(REG_RAL) == 0 && address.0 != 0 {
            self.write(REG_RAL, address.0);
            self.write(REG_RAH, address.1 | 1 << 31);
        }
    }

    fn tune_chipset_card(&self) {
        self.write(REG_CTRL_EXT, self.read(REG_CTRL_EXT) | 1 << 28 | 1 << 22); // บอก ME ว่ามีไดรเวอร์แล้ว อย่าปิด PHY
        self.write(REG_GCR, self.read(REG_GCR) & !0x3F); // ทุกการแตะ RAM ต้องผ่าน cache
        // เขียนผลกลับทีละใบ (send รอดูบิต DD ของใบนั้น)
        self.write(REG_TXDCTL, self.read(REG_TXDCTL) & !0x003F_3F3F | 0x0141_001F);
        self.write(REG_TARC0, self.read(REG_TARC0) & !(3 << 28) | 1 << 29 | 1 << 23 | 1 << 24 | 1 << 26 | 1 << 27);
    }

    fn note_link(&self, status: u32) {
        let now = status & 0xC3;
        if self.link.swap(now, core::sync::atomic::Ordering::Relaxed) != now {
            match now & 2 {
                0 => serial_println!("eth: no cable (status {:#x})", status),
                _ => serial_println!("eth: cable connected, {} Mbps, {} duplex", [10, 100, 1000, 1000][(now >> 6 & 3) as usize], if now & 1 != 0 { "full" } else { "half" }),
            }
        }
    }

    // MAC อยู่ในรีจิสเตอร์ RAL/RAH (การ์ดโหลดจาก EEPROM ให้ตอนเปิด) ถ้าว่างค่อยอ่าน EEPROM เอง
    fn read_mac(&self) -> [u8; 6] {
        let low = self.read(REG_RAL);
        let high = self.read(REG_RAH);
        if low != 0 {
            let l = low.to_le_bytes();
            let h = high.to_le_bytes();
            return [l[0], l[1], l[2], l[3], h[0], h[1]];
        }
        let mut mac = [0u8; 6];
        for word in 0..3u32 {
            self.write(REG_EERD, 1 | (word << 8)); // เริ่มอ่าน word ที่ n
            let mut value = 0;
            for _ in 0..100_000 {
                value = self.read(REG_EERD);
                if value & (1 << 4) != 0 {
                    break; // บิต 4 = อ่านเสร็จ
                }
            }
            let data = (value >> 16) as u16;
            mac[word as usize * 2] = data as u8;
            mac[word as usize * 2 + 1] = (data >> 8) as u8;
        }
        // ใส่ MAC ลง RAL/RAH พร้อมบิต "ใช้ได้" (บิต 31) การ์ดจะได้รับเฟรมที่ส่งถึงเรา
        self.write(REG_RAL, u32::from_le_bytes([mac[0], mac[1], mac[2], mac[3]]));
        self.write(REG_RAH, u32::from_le_bytes([mac[4], mac[5], 0, 0]) | (1 << 31));
        mac
    }

    pub fn link_up(&self) -> bool {
        let status = self.read(REG_STATUS);
        if self.chipset {
            self.note_link(status);
        }
        status != u32::MAX && status & (1 << 1) != 0
    }

    pub fn send(&mut self, frame: &[u8]) -> bool {
        let i = self.tx_next;
        let length = frame.len().min(BUFFER_SIZE);
        unsafe {
            let rings = &mut *core::ptr::addr_of_mut!(RINGS);
            // ใบนี้ยังส่งไม่เสร็จ (DD ยังไม่ขึ้น) = วงเต็ม รอสักพัก
            let mut waited = 0;
            while read_volatile(&rings.tx[i].status) & 1 == 0 {
                waited += 1;
                if waited > 1_000_000 {
                    return false;
                }
            }
            rings.tx_buffers[i][..length].copy_from_slice(&frame[..length]);
            write_volatile(&mut rings.tx[i].length, length as u16);
            write_volatile(&mut rings.tx[i].status, 0);
            write_volatile(&mut rings.tx[i].command, 0b1011); // EOP + ใส่ CRC + รายงานสถานะ
        }
        // fence = บังคับให้การเขียนข้างบนลงหน่วยความจำก่อนบอกการ์ด (กัน CPU/คอมไพเลอร์สลับลำดับ)
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        self.tx_next = (i + 1) % TX_COUNT;
        self.write(REG_TDT, self.tx_next as u32);
        true
    }

    pub fn receive(&mut self, out: &mut [u8; 1518]) -> Option<usize> {
        let i = self.rx_next;
        let length = unsafe {
            let rings = &mut *core::ptr::addr_of_mut!(RINGS);
            let status = read_volatile(&rings.rx[i].status);
            if status & 1 == 0 {
                return None; // ใบนี้การ์ดยังไม่เติม = ไม่มีเฟรมใหม่
            }
            let length = read_volatile(&rings.rx[i].length) as usize;
            let errors = read_volatile(&rings.rx[i].errors);
            let ok = status & 2 != 0 && errors == 0 && length <= 1518;
            let copied = if ok {
                out[..length].copy_from_slice(&rings.rx_buffers[i][..length]);
                length
            } else {
                0
            };
            write_volatile(&mut rings.rx[i].status, 0); // คืนใบให้การ์ด
            copied
        };
        core::sync::atomic::fence(core::sync::atomic::Ordering::SeqCst);
        self.write(REG_RDT, i as u32); // บอกการ์ดว่าใบนี้ใช้ได้อีกแล้ว
        self.rx_next = (i + 1) % RX_COUNT;
        Some(length)
    }
}
