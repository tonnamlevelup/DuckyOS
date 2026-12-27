// iwl.rs — ไดรเวอร์การ์ด Wi-Fi Intel Wireless-AC 8265 (ขั้นที่ 1: ปลุกการ์ด โหลด firmware ค้นหาสัญญาณ)
//
// แนวคิด:
// - การ์ดนี้เป็นคอมพิวเตอร์ตัวเล็กของตัวเอง เปิดเครื่องมาว่างเปล่า ต้องส่งโปรแกรมของมัน (firmware ของ Intel) ให้ก่อนทุกครั้ง
//   โหลดสองรอบ: ชุด INIT ปรับเทียบวิทยุและอ่านค่าประจำการ์ด (MAC) แล้วรีเซ็ต โหลดชุดใช้งานจริงและส่งผลปรับเทียบกลับเข้าไป
// - จากนั้นคุยกันด้วย "คำสั่ง" ผ่านวงแหวนใน RAM: เราเขียนคำสั่ง การ์ดมาดึงไปเอง แล้วเขียนคำตอบลงกล่องขาเข้า
//   กล่องเดียวกันนี้รับทั้งคำตอบ ข่าว (ค้นหาเสร็จแล้ว) และเฟรมวิทยุที่ได้ยิน
// - ไม่ใช้ interrupt: งาน "wifi" วนดูกล่องขาเข้าเอง
//
// ลำดับการสั่งงานและเลขรีจิสเตอร์อ่านจากไดรเวอร์ iwm(4) ของ OpenBSD (ISC และ BSD ดูข้อความใน third_party/intel-wifi/README.md)
// ตัว firmware ไม่อยู่ใน repo: ตัวบูต UEFI อ่านจากแผ่นบูตมาให้ (module ที่ขึ้นต้นด้วยหัวของ Intel)

use crate::pci;
use crate::usb::delay_us;
use crate::wifi::{log, Network};
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{fence, Ordering};

pub const DEVICES: [u16; 1] = [0x24FD];

type Res<T> = Result<T, String>;

// ---------- รีจิสเตอร์ ----------

const HW_IF_CONFIG: usize = 0x000;
const INT_COALESCING: usize = 0x004;
const INT: usize = 0x008;
const INT_MASK: usize = 0x00C;
const FH_INT_STATUS: usize = 0x010;
const RESET: usize = 0x020;
const GP_CNTRL: usize = 0x024;
const HW_REV: usize = 0x028;
const GIO_REG: usize = 0x03C;
const DRV_GP1_CLR: usize = 0x05C;
const MBOX_SET: usize = 0x088;
const MAC_SHADOW: usize = 0x0A8;
const GIO_CHICKEN: usize = 0x100;
const DBG_HPET_MEM: usize = 0x240;
const DBG_LINK_PWR: usize = 0x250;
const MEM_RADDR: usize = 0x40C;
const MEM_WADDR: usize = 0x410;
const MEM_WDAT: usize = 0x418;
const MEM_RDAT: usize = 0x41C;
const PRPH_WADDR: usize = 0x444;
const PRPH_RADDR: usize = 0x448;
const PRPH_WDAT: usize = 0x44C;
const PRPH_RDAT: usize = 0x450;
const WRPTR: usize = 0x460;

const INT_FH_TX: u32 = 1 << 27;
const INT_SW_ERR: u32 = 1 << 25;
const INT_HW_ERR: u32 = 1 << 29;

const SCD: u32 = 0xA0_2C00; // ตัวจัดคิวส่ง
const SCD_TXFACT: u32 = SCD + 0x10;
const RELEASE_CPU_RESET: u32 = 0x300C;
const LMPM_CHICK: u32 = 0xA0_1FF8;

fn tx_config(channel: usize) -> usize {
    0x1D00 + 0x20 * channel
}

// ---------- คำสั่ง ----------

const ALIVE: u16 = 0x01;
const INIT_COMPLETE: u16 = 0x04;
const PHY_CONTEXT: u16 = 0x08;
const ADD_STA: u16 = 0x18;
const SCD_QUEUE_CFG: u16 = 0x1D;
const PHY_CONFIGURATION: u16 = 0x6A;
const CALIB_RESULT: u16 = 0x6B;
const PHY_DB: u16 = 0x6C;
const POWER_TABLE: u16 = 0x77;
const NVM_ACCESS: u16 = 0x88;
const TX_ANT: u16 = 0x98;
const BT_CONFIG: u16 = 0x9B;
const SCAN_COMPLETE: u16 = 0x0F;
const RX_PHY: u16 = 0xC0;
const RX_MPDU: u16 = 0xC1;
const MCC_UPDATE: u16 = 0xC8;
const SF_CFG: u16 = 0xD1;
const BEACON_FILTER: u16 = 0xD2;
const LTR_CONFIG: u16 = 0xEE;
// กลุ่มในไบต์บน
const SCAN_CFG: u16 = 0x10C;
const SCAN_REQ: u16 = 0x10D;
const PAGING: u16 = 0x14F;
const TEMP_THRESHOLDS: u16 = 0x404;
const DQA_ENABLE: u16 = 0x500;

const COMMAND_QUEUE: usize = 0;
const AUX_QUEUE: usize = 1;
const AUX_STATION: u8 = 1;
const RING: usize = 256;

// ---------- หน่วยความจำที่การ์ดอ่าน/เขียนเอง ----------

struct Dma {
    at: *mut u8,
    size: usize,
}

unsafe impl Send for Dma {}

impl Dma {
    fn new(size: usize) -> Dma {
        let layout = core::alloc::Layout::from_size_align(size, 4096).unwrap();
        let at = unsafe { alloc::alloc::alloc_zeroed(layout) };
        assert!(!at.is_null(), "out of memory for the Wi-Fi card");
        Dma { at, size }
    }

    // RAM ของเคอร์เนล: ที่อยู่ที่ใช้ = ที่อยู่จริง
    fn address(&self) -> u64 {
        self.at as u64
    }

    fn put(&self, at: usize, data: &[u8]) {
        assert!(at + data.len() <= self.size);
        unsafe { core::ptr::copy_nonoverlapping(data.as_ptr(), self.at.add(at), data.len()) };
    }

    fn take(&self, at: usize, length: usize) -> Vec<u8> {
        assert!(at + length <= self.size);
        let mut out = vec![0u8; length];
        unsafe { core::ptr::copy_nonoverlapping(self.at.add(at), out.as_mut_ptr(), length) };
        out
    }

    fn read16(&self, at: usize) -> u16 {
        assert!(at + 2 <= self.size);
        unsafe { (self.at.add(at) as *const u16).read_volatile() }
    }

    fn clear(&self) {
        unsafe { core::ptr::write_bytes(self.at, 0, self.size) };
    }
}

impl Drop for Dma {
    fn drop(&mut self) {
        let layout = core::alloc::Layout::from_size_align(self.size, 4096).unwrap();
        unsafe { alloc::alloc::dealloc(self.at, layout) };
    }
}

fn u16_at(b: &[u8], at: usize) -> u16 {
    b.get(at..at + 2).map_or(0, |s| u16::from_le_bytes(s.try_into().unwrap()))
}

fn u32_at(b: &[u8], at: usize) -> u32 {
    b.get(at..at + 4).map_or(0, |s| u32::from_le_bytes(s.try_into().unwrap()))
}

fn put16(b: &mut [u8], at: usize, v: u16) {
    b[at..at + 2].copy_from_slice(&v.to_le_bytes());
}

fn put32(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

fn words(list: &[u32]) -> Vec<u8> {
    list.iter().flat_map(|w| w.to_le_bytes()).collect()
}

// ---------- ไฟล์ firmware ----------

const CPU_SEPARATOR: u32 = 0xFFFF_CCCC;
const PAGING_SEPARATOR: u32 = 0xAAAA_BBBB;

struct Section {
    place: u32, // ไปอยู่ตรงไหนในการ์ด
    data: &'static [u8],
}

pub struct Firmware {
    run: Vec<Section>,
    init: Vec<Section>,
    calibration: [(u32, u32); 2], // (flow, event) ของชุดใช้งานจริง / INIT
    phy: u32,
    paging: usize,
    channels: usize, // ค้นหาได้กี่ช่องต่อครั้ง
    api: [u32; 4],
    can: [u32; 4],
}

impl Firmware {
    pub fn is_one(data: &[u8]) -> bool {
        data.len() > 88 && u32_at(data, 0) == 0 && u32_at(data, 4) == 0x0A4C_5749
    }

    pub fn parse(data: &'static [u8]) -> Option<Firmware> {
        if !Firmware::is_one(data) {
            return None;
        }
        let mut f = Firmware { run: Vec::new(), init: Vec::new(), calibration: [(0, 0); 2], phy: 0, paging: 0, channels: 40, api: [0; 4], can: [0; 4] };
        let mut at = 88;
        while at + 8 <= data.len() {
            let (kind, length) = (u32_at(data, at), u32_at(data, at + 4) as usize);
            let body = data.get(at + 8..(at + 8).checked_add(length)?)?;
            at += 8 + length.div_ceil(4) * 4;
            match kind {
                19 | 20 if length > 4 => {
                    let list = if kind == 19 { &mut f.run } else { &mut f.init };
                    list.push(Section { place: u32_at(body, 0), data: &body[4..] });
                }
                22 if length == 12 && u32_at(body, 0) < 2 => f.calibration[u32_at(body, 0) as usize] = (u32_at(body, 4), u32_at(body, 8)),
                23 => f.phy = u32_at(body, 0),
                29 | 30 if length == 8 && u32_at(body, 0) < 4 => (if kind == 29 { &mut f.api } else { &mut f.can })[u32_at(body, 0) as usize] = u32_at(body, 4),
                31 => f.channels = u32_at(body, 0).clamp(1, 60) as usize,
                32 => f.paging = u32_at(body, 0) as usize,
                _ => {}
            }
        }
        (!f.run.is_empty() && !f.init.is_empty() && f.paging % 4096 == 0 && f.paging <= 32 * 32768).then_some(f)
    }

    fn api(&self, bit: usize) -> bool {
        self.api[bit / 32] >> (bit % 32) & 1 != 0
    }

    fn can(&self, bit: usize) -> bool {
        self.can[bit / 32] >> (bit % 32) & 1 != 0
    }

    // คำสั่งที่เราเขียนตรงกับ firmware รุ่นนี้ไหม (รุ่นอื่นใช้รูปแบบอื่น)
    fn fits(&self) -> bool {
        // ค้นหาแบบ UMAC, จองคิวแบบ DQA, คำสั่งค้นหารุ่น 7 (adaptive dwell รุ่นแรก), ADD_STA มีชนิดสถานี
        self.can(2) && self.can(12) && self.api(32) && !self.api(42) && !self.api(58) && self.api(30)
    }

    pub fn about(&self) -> String {
        format!("firmware: {} + {} sections, paging {} KB, phy {:#x}", self.run.len(), self.init.len(), self.paging >> 10, self.phy)
    }
}

// ---------- การ์ด ----------

pub struct Card {
    device: pci::Device,
    base: usize,
    revision: u32,
    firmware: Firmware,
    tx: [Dma; 2],        // วงแหวนส่ง: คำสั่ง, สถานีช่วยงาน (ค้นหา)
    unused: Dma,         // คิวที่ไม่ใช้ชี้มาที่นี่
    next: usize,         // ช่องคำสั่งถัดไป
    command: Dma,        // เนื้อคำสั่ง (ส่งทีละคำสั่ง)
    bytes: Dma,          // ตารางความยาวเฟรมของตัวจัดคิว
    keep_warm: Dma,
    rx_ring: Dma,
    rx_status: Dma,
    rx: Vec<Dma>,        // กล่องขาเข้า 256 ใบ ใบละ 4 KB
    rx_at: usize,
    paging: Vec<Dma>,
    scheduler: u32,      // ที่อยู่ข้อมูลของตัวจัดคิวในการ์ด (firmware บอก)
    error_table: u32,
    alive: Option<bool>,
    init_done: bool,
    calibration: Vec<(u16, Vec<u8>)>,
    phy: Vec<u8>,        // ข้อมูลสัญญาณของเฟรมถัดไป
    scan_done: bool,
    pub heard: Vec<Network>,
    pub mac: [u8; 6],
    tx_antennas: u32,
    rx_antennas: u32,
    channels: Vec<u8>,
    ltr: bool,
    pub ready: bool,
}

impl Card {
    pub fn find(firmware: Firmware) -> Res<Card> {
        let device = pci::find_any(0x8086, &DEVICES).ok_or("no Intel 8265 Wi-Fi card in this computer")?;
        if !firmware.fits() {
            return Err(String::from("this firmware file is another version than the driver knows (it needs iwlwifi-8265-36.ucode)"));
        }
        device.enable_io_and_dma();
        let base = device.mmio_base(0).ok_or("the card has no memory window")? as usize;
        let phy = firmware.phy;
        let mut card = Card {
            device,
            base,
            revision: 0,
            firmware,
            tx: [Dma::new(RING * 128), Dma::new(RING * 128)],
            unused: Dma::new(RING * 128),
            next: 0,
            command: Dma::new(8192),
            bytes: Dma::new(31 * 640),
            keep_warm: Dma::new(4096),
            rx_ring: Dma::new(RING * 4),
            rx_status: Dma::new(16),
            rx: (0..RING).map(|_| Dma::new(4096)).collect(),
            rx_at: 0,
            paging: Vec::new(),
            scheduler: 0,
            error_table: 0,
            alive: None,
            init_done: false,
            calibration: Vec::new(),
            phy: Vec::new(),
            scan_done: false,
            heard: Vec::new(),
            mac: [0; 6],
            tx_antennas: phy >> 16 & 0xF,
            rx_antennas: phy >> 20 & 0xF,
            channels: Vec::new(),
            ltr: false,
            ready: false,
        };
        for (i, b) in card.rx.iter().enumerate() {
            card.rx_ring.put(i * 4, &((b.address() >> 8) as u32).to_le_bytes());
        }
        card.revision = card.read(HW_REV);
        if card.revision == u32::MAX {
            return Err(String::from("the card does not answer (its registers read as ff)"));
        }
        // ตระกูล 8000: step อยู่คนละบิต
        card.revision = card.revision & 0xFFF0 | (card.revision << 2 & 0xC);
        log(format!("card: Intel 8265 at {:#x}, hardware {:#x}", base, card.revision));
        Ok(card)
    }

    // ---------- อ่าน/เขียนรีจิสเตอร์ ----------

    fn read(&self, at: usize) -> u32 {
        unsafe { ((self.base + at) as *const u32).read_volatile() }
    }

    fn write(&self, at: usize, v: u32) {
        unsafe { ((self.base + at) as *mut u32).write_volatile(v) };
    }

    fn write8(&self, at: usize, v: u8) {
        unsafe { ((self.base + at) as *mut u8).write_volatile(v) };
    }

    fn set(&self, at: usize, bits: u32) {
        self.write(at, self.read(at) | bits);
    }

    fn unset(&self, at: usize, bits: u32) {
        self.write(at, self.read(at) & !bits);
    }

    // รอจนบิตใน mask เท่ากับ want
    fn poll(&self, at: usize, want: u32, mask: u32, us: u32) -> bool {
        for _ in 0..us / 10 + 1 {
            if self.read(at) & mask == want & mask {
                return true;
            }
            delay_us(10);
        }
        false
    }

    // ขอให้การ์ดตื่นระหว่างแตะส่วนข้างใน (prph, หน่วยความจำของมัน)
    fn awake<T>(&self, f: impl FnOnce() -> T) -> Res<T> {
        self.set(GP_CNTRL, 1 << 3);
        delay_us(2);
        if !self.poll(GP_CNTRL, 1, 1 | 1 << 4, 150_000) {
            return Err(format!("the card does not wake up (GP_CNTRL {:#x})", self.read(GP_CNTRL)));
        }
        let out = f();
        self.unset(GP_CNTRL, 1 << 3);
        Ok(out)
    }

    fn inner_read(&self, at: u32) -> u32 {
        self.write(PRPH_RADDR, at & 0xF_FFFF | 3 << 24);
        self.read(PRPH_RDAT)
    }

    fn inner_write(&self, at: u32, v: u32) {
        self.write(PRPH_WADDR, at & 0xF_FFFF | 3 << 24);
        self.write(PRPH_WDAT, v);
    }

    fn memory_write(&self, at: u32, list: &[u32]) {
        self.write(MEM_WADDR, at);
        list.iter().for_each(|&v| self.write(MEM_WDAT, v));
    }

    fn memory_read(&self, at: u32, count: usize) -> Vec<u32> {
        self.write(MEM_RADDR, at);
        (0..count).map(|_| self.read(MEM_RDAT)).collect()
    }

    // ---------- ปลุก/หยุด ----------

    fn hardware_ready(&self) -> bool {
        self.set(HW_IF_CONFIG, 1 << 22);
        let ready = self.poll(HW_IF_CONFIG, 1 << 22, 1 << 22, 50);
        if ready {
            self.set(MBOX_SET, 0x20);
        }
        ready
    }

    fn prepare(&self) -> Res<()> {
        if self.hardware_ready() {
            return Ok(());
        }
        // ระบบจัดการของ Intel (ME) อาจถือการ์ดอยู่: ขอ
        self.set(DBG_LINK_PWR, 1 << 31);
        delay_us(1000);
        for _ in 0..10 {
            self.set(HW_IF_CONFIG, 1 << 27);
            for _ in 0..750 {
                if self.hardware_ready() {
                    return Ok(());
                }
                delay_us(200);
            }
            delay_us(25_000);
        }
        Err(String::from("something else (Intel ME?) keeps the card"))
    }

    // ตำแหน่งของ capability "PCI Express" ในพื้นที่ตั้งค่าของการ์ด
    fn express(&self) -> Option<u8> {
        let mut at = self.device.read32(0x34) as u8 & 0xFC;
        for _ in 0..48 {
            if at < 0x40 {
                return None;
            }
            let head = self.device.read32(at);
            if head as u8 == 0x10 {
                return Some(at);
            }
            at = (head >> 8) as u8 & 0xFC;
        }
        None
    }

    fn power_up(&mut self) -> Res<()> {
        self.set(GIO_CHICKEN, 1 << 23);
        self.set(DBG_HPET_MEM, 0xFFFF_0000);
        self.set(HW_IF_CONFIG, 1 << 19);
        if let Some(at) = self.express() {
            if self.device.read32(at + 0x10) & 0b10 != 0 {
                self.set(GIO_REG, 0b10);
            } else {
                self.unset(GIO_REG, 0b10);
            }
            self.ltr = self.device.read32(at + 0x28) & 1 << 10 != 0;
        }
        self.set(GP_CNTRL, 1 << 2);
        if !self.poll(GP_CNTRL, 1, 1, 25_000) {
            return Err(format!("the clock of the card does not start (GP_CNTRL {:#x})", self.read(GP_CNTRL)));
        }
        Ok(())
    }

    fn start(&mut self) -> Res<()> {
        self.prepare()?;
        self.write(RESET, 1 << 7);
        delay_us(5000);
        self.power_up()?;
        self.write(INT_MASK, 0);
        // ชิปรุ่น C บอกตัวเองว่าเป็นรุ่นอื่นในรีจิสเตอร์ปกติ ของจริงอยู่ข้างใน
        let step = self.awake(|| {
            self.inner_write(0xA0_3030, self.inner_read(0xA0_3030) | 1 << 31);
            self.inner_read(0xA2_00B0) >> 24 & 0xF
        })?;
        if step == 3 {
            self.revision = self.revision & !0xC | 2 << 2;
        }
        if self.read(GP_CNTRL) & 1 << 27 == 0 {
            return Err(String::from("the radio is switched off (airplane key or a switch on the computer)"));
        }
        Ok(())
    }

    fn silence(&self) {
        self.write(INT_MASK, 0);
        self.write(INT, u32::MAX);
        self.write(FH_INT_STATUS, u32::MAX);
    }

    fn stop_receiving(&self) -> Res<()> {
        self.awake(|| {
            self.write(0x1C00, 0);
            self.poll(0x1C44, 1 << 24, 1 << 24, 10_000);
        })
    }

    pub fn stop(&mut self) {
        self.ready = false;
        self.silence();
        let _ = self.awake(|| {
            self.inner_write(SCD_TXFACT, 0);
            for channel in 0..8 {
                self.write(tx_config(channel), 0);
                self.poll(0x1EB0, 1 << (16 + channel), 1 << (16 + channel), 4000);
            }
        });
        let _ = self.stop_receiving();
        self.unset(GP_CNTRL, 1 << 3);
        self.set(DBG_LINK_PWR, 1 << 31);
        self.set(HW_IF_CONFIG, 1 << 27 | 1 << 28);
        delay_us(1000);
        self.unset(DBG_LINK_PWR, 1 << 31);
        delay_us(5000);
        self.set(RESET, 1 << 9);
        self.poll(RESET, 1 << 8, 1 << 8, 100);
        self.unset(GP_CNTRL, 1 << 2);
        self.write(RESET, 1 << 7);
        delay_us(5000);
        self.silence();
        self.rx_status.clear();
        self.rx_at = 0;
        self.next = 0;
        self.bytes.clear();
        let _ = self.prepare();
    }

    // วงแหวนรับ/ส่ง (ทำใหม่ทุกครั้งก่อนโหลด firmware)
    fn set_up_rings(&mut self) -> Res<()> {
        self.power_up()?;
        let phy = self.firmware.phy;
        let (kind, step, dash) = (phy & 3, phy >> 2 & 3, phy >> 4 & 3);
        let mask = 0x3 | 0xC | 0xC00 | 0xC000 | 0x3000 | 0x200 | 0x100;
        let value = (self.revision >> 2 & 3) << 2 | self.revision & 3 | kind << 10 | step << 14 | dash << 12;
        self.write(HW_IF_CONFIG, self.read(HW_IF_CONFIG) & !mask | value);

        self.rx_status.clear();
        self.rx_at = 0;
        self.stop_receiving()?;
        self.awake(|| {
            self.write(0x1C08, 0);
            self.write(0x1C10, 0);
            self.write(0x1BCC, 0);
            self.write(0x1BC8, 0);
            self.write(0x1BC4, (self.rx_ring.address() >> 8) as u32);
            self.write(0x1BC0, (self.rx_status.address() >> 4) as u32);
            self.write(0x1C00, 1 << 31 | 0x4 | 0x1000 | 0x11 << 4 | 8 << 20); // 256 กล่อง กล่องละ 4 KB
            self.write8(INT_COALESCING, 0x40);
        })?;
        self.write(0x1BC8, 8);

        self.next = 0;
        self.bytes.clear();
        self.tx.iter().for_each(|t| t.clear());
        self.awake(|| {
            self.inner_write(SCD_TXFACT, 0);
            self.write(0x197C, (self.keep_warm.address() >> 4) as u32);
            for queue in 0..31 {
                let ring = self.tx.get(queue).unwrap_or(&self.unused);
                let at = match queue {
                    0..=15 => 0x19D0 + 4 * queue,
                    16..=19 => 0x1BF0 + 4 * (queue - 16),
                    _ => 0x1B20 + 4 * (queue - 20),
                };
                self.write(at, (ring.address() >> 8) as u32);
            }
            let control = self.inner_read(SCD + 0x1A8);
            self.inner_write(SCD + 0x1A8, control | 0x4_0000 | 1);
        })?;
        self.set(MAC_SHADOW, 0x800F_FFFF);
        Ok(())
    }

    // ---------- โหลด firmware ----------

    fn send_piece(&self, place: u32, address: u64, length: usize) -> Res<()> {
        let extended = (0x4_0000..=0x5_7FFF).contains(&place);
        self.awake(|| {
            if extended {
                self.inner_write(LMPM_CHICK, self.inner_read(LMPM_CHICK) | 1);
            }
            self.write(INT, INT_FH_TX);
            self.write(FH_INT_STATUS, 0x3);
            self.write(tx_config(9), 0);
            self.write(0x19C8, place);
            self.write(0x1900 + 8 * 9, address as u32);
            self.write(0x1900 + 8 * 9 + 4, ((address >> 32) as u32 & 0xF) << 28 | length as u32);
            self.write(tx_config(9) + 8, 1 << 20 | 1 << 12 | 3);
            self.write(tx_config(9), 1 << 31 | 1 << 20);
        })?;
        let mut done = false;
        for _ in 0..100_000 {
            if self.read(INT) & INT_FH_TX != 0 || self.read(FH_INT_STATUS) & 0x3 != 0 {
                done = true;
                break;
            }
            delay_us(10);
        }
        self.write(INT, INT_FH_TX);
        self.write(FH_INT_STATUS, 0x3);
        if extended {
            self.awake(|| self.inner_write(LMPM_CHICK, self.inner_read(LMPM_CHICK) & !1))?;
        }
        if done { Ok(()) } else { Err(format!("the card did not take a piece of the firmware for {:#x} (INT {:#x})", place, self.read(INT))) }
    }

    fn load(&mut self, init: bool) -> Res<()> {
        self.alive = None;
        self.init_done = false;
        self.silence();
        self.set_up_rings()?;
        self.write(DRV_GP1_CLR, 0x2);
        self.write(DRV_GP1_CLR, 0x4);
        self.write(INT, u32::MAX);
        self.write(DRV_GP1_CLR, 0x2);
        self.write(DRV_GP1_CLR, 0x2);
        self.awake(|| self.inner_write(RELEASE_CPU_RESET, 1 << 24))?;
        let piece = Dma::new(0x2_0000);
        let sections = if init { &self.firmware.init } else { &self.firmware.run };
        let mut at = 0;
        // ข้างในมีสอง CPU: ของตัวแรกจบที่ตัวคั่น แล้วเป็นของตัวที่สอง
        for cpu in 0..2 {
            let mut marks = 1u32;
            while let Some(s) = sections.get(at).filter(|s| s.place != CPU_SEPARATOR && s.place != PAGING_SEPARATOR) {
                for (i, part) in s.data.chunks(piece.size).enumerate() {
                    piece.put(0, part);
                    fence(Ordering::SeqCst);
                    self.send_piece(s.place + (i * piece.size) as u32, piece.address(), part.len())?;
                }
                self.awake(|| self.set(0x1AF0, marks << (cpu * 16)))?;
                marks = marks << 1 | 1;
                at += 1;
            }
            at += 1;
            self.awake(|| self.write(0x1AF0, if cpu == 0 { 0xFFFF } else { 0xFFFF_FFFF }))?;
        }
        if !self.wait(2000, |c| c.alive.is_some())? {
            let status = self.awake(|| (self.inner_read(0xA0_1E30), self.inner_read(0xA0_1E34)))?;
            return Err(format!("the firmware does not start (INT {:#x}, cpu status {:#x} {:#x})", self.read(INT), status.0, status.1));
        }
        if self.alive != Some(true) {
            return Err(String::from("the firmware says it could not start"));
        }
        self.after_alive()?;
        if !init && self.firmware.paging > 0 {
            self.send_paging()?;
        }
        Ok(())
    }

    fn after_alive(&mut self) -> Res<()> {
        let scheduler = self.scheduler;
        self.awake(|| {
            self.memory_write(scheduler + 0x600, &[0; (0x808 - 0x600) / 4]);
            self.inner_write(SCD + 0x08, (self.bytes.address() >> 10) as u32);
            self.inner_write(SCD + 0x244, 0);
            // คิวคำสั่ง (0) ออกทาง FIFO 7
            let status = SCD + 0x10C + 4 * COMMAND_QUEUE as u32;
            self.write(WRPTR, (COMMAND_QUEUE as u32) << 8);
            self.inner_write(status, 1 << 19);
            self.inner_write(SCD + 0x248, self.inner_read(SCD + 0x248) & !(1 << COMMAND_QUEUE));
            self.inner_write(SCD + 0x68 + 4 * COMMAND_QUEUE as u32, 0);
            self.memory_write(scheduler + 0x600 + 8 * COMMAND_QUEUE as u32, &[0]);
            self.memory_write(scheduler + 0x604 + 8 * COMMAND_QUEUE as u32, &[64 | 64 << 16]);
            self.inner_write(status, 1 << 3 | 7 | 1 << 4 | 0x017F_0000);
            self.inner_write(SCD + 0x254, self.inner_read(SCD + 0x254) | 1 << COMMAND_QUEUE);
            self.inner_write(SCD_TXFACT, 0xFF);
            for channel in 0..8 {
                self.write(tx_config(channel), 1 << 31 | 8);
            }
            self.set(0x1E98, 2);
        })
    }

    // firmware ใหญ่กว่าหน่วยความจำของการ์ด: ส่วนที่เหลืออยู่ใน RAM เรา การ์ดมาหยิบเองเป็นหน้า
    fn send_paging(&mut self) -> Res<()> {
        let at = self.firmware.run.iter().position(|s| s.place == PAGING_SEPARATOR).ok_or("the firmware has no paging part")? + 1;
        let (Some(first), Some(rest)) = (self.firmware.run.get(at), self.firmware.run.get(at + 1)) else {
            return Err(String::from("the paging part of the firmware is missing"));
        };
        if first.data.len() > 4096 || rest.data.len() < self.firmware.paging {
            return Err(String::from("the paging part of the firmware has a strange size"));
        }
        let mut blocks = vec![Dma::new(4096)];
        blocks[0].put(0, first.data);
        for part in rest.data[..self.firmware.paging].chunks(32768) {
            let block = Dma::new(32768);
            block.put(0, part);
            blocks.push(block);
        }
        let pages = self.firmware.paging / 4096;
        let count = blocks.len() - 1;
        let mut c = words(&[0x200 | 0x100 | (pages - 8 * (count - 1)) as u32, 15, count as u32]);
        c.resize(12 + 33 * 4, 0);
        for (i, b) in blocks.iter().enumerate() {
            put32(&mut c, 12 + i * 4, (b.address() >> 12) as u32);
        }
        self.paging = blocks;
        self.command(PAGING, &c).map(|_| ())
    }

    // ---------- คำสั่ง ----------

    // ส่งหนึ่งคำสั่งแล้วรอคำตอบ (คำสั่งที่มีเลขกลุ่มในไบต์บนใช้หัวแบบยาว)
    fn command(&mut self, id: u16, data: &[u8]) -> Res<Vec<u8>> {
        let (group, code) = ((id >> 8) as u8, id as u8);
        let slot = self.next;
        let mut packet = if group == 0 {
            vec![code, 0, slot as u8, COMMAND_QUEUE as u8]
        } else {
            let n = (data.len() as u16).to_le_bytes();
            vec![code, group, slot as u8, COMMAND_QUEUE as u8, n[0], n[1], 0, 0]
        };
        packet.extend_from_slice(data);
        if packet.len() > 4092 {
            return Err(format!("command {:#x} is too long", id));
        }
        self.command.put(0, &packet);
        let address = self.command.address();
        let mut entry = [0u8; 128];
        entry[3] = 1; // หนึ่งก้อน
        put32(&mut entry, 4, address as u32);
        put16(&mut entry, 8, (address >> 32) as u16 & 0xF | (packet.len() as u16) << 4);
        self.tx[COMMAND_QUEUE].put(slot * 128, &entry);
        // ความยาวที่ตัวจัดคิวเห็น (หน่วย 4 ไบต์ รวม CRC กับตัวคั่น) ช่อง 0-63 เก็บซ้ำท้ายตาราง
        self.bytes.put(COMMAND_QUEUE * 640 + slot * 2, &2u16.to_le_bytes());
        if slot < 64 {
            self.bytes.put(COMMAND_QUEUE * 640 + (256 + slot) * 2, &2u16.to_le_bytes());
        }
        fence(Ordering::SeqCst);
        self.next = (slot + 1) % RING;
        self.write(WRPTR, (COMMAND_QUEUE as u32) << 8 | self.next as u32);
        let mut answer = None;
        let end = crate::pic::nanoseconds() + 2_000_000_000;
        while answer.is_none() {
            for (head, body) in self.receive()? {
                if head[3] & 0x80 == 0 && head[3] as usize == COMMAND_QUEUE && head[2] as usize == slot && head[0] == code {
                    answer = Some((head[1], body));
                } else {
                    self.news(head, &body);
                }
            }
            if answer.is_none() {
                if crate::pic::nanoseconds() > end {
                    return Err(format!("no answer to command {:#x}", id));
                }
                crate::tasks::sleep(1);
            }
        }
        let (flags, body) = answer.unwrap();
        if group == 0 && flags & 0x40 != 0 {
            return Err(format!("the firmware refused command {:#x}", id));
        }
        Ok(body)
    }

    // ทุกอย่างที่มาถึงตั้งแต่ครั้งก่อน: (หัว: code flags idx queue, เนื้อ)
    fn receive(&mut self) -> Res<Vec<([u8; 4], Vec<u8>)>> {
        let state = self.read(INT);
        if state != u32::MAX && state & (INT_SW_ERR | INT_HW_ERR) != 0 {
            return Err(self.explain_crash(state));
        }
        self.write(INT, state);
        self.write(FH_INT_STATUS, u32::MAX);
        let mut out = Vec::new();
        let ready = self.rx_status.read16(0) as usize & 0xFFF & (RING - 1);
        fence(Ordering::SeqCst);
        if ready == self.rx_at {
            return Ok(out);
        }
        while self.rx_at != ready {
            // กล่องหนึ่งมีได้หลายก้อนต่อกัน เริ่มที่ขอบ 64 ไบต์
            let page = self.rx[self.rx_at].take(0, 4096);
            let mut at = 0;
            while at + 8 <= page.len() {
                let word = u32_at(&page, at);
                let length = (word & 0x3FFF) as usize; // รวมหัว 4 ไบต์
                let head = [page[at + 4], page[at + 5], page[at + 6], page[at + 7]];
                if word == 0x5555_0000 || (head[0] == 0 && head[1] == 0 && head[2] == 0 && head[3] & 0x7F == 0) || length < 4 || at + 4 + length > page.len() {
                    break;
                }
                out.push((head, page[at + 8..at + 4 + length].to_vec()));
                at += (4 + length).div_ceil(64) * 64;
            }
            // ล้างหัว: รอบหน้าของที่ค้างจะไม่ถูกอ่านซ้ำ
            self.rx[self.rx_at].put(0, &[0; 8]);
            self.rx_at = (self.rx_at + 1) % RING;
        }
        let back = (ready + RING - 1) % RING;
        fence(Ordering::SeqCst);
        self.write(0x1BC8, back as u32 & !7);
        Ok(out)
    }

    // ข่าวที่ไม่ใช่คำตอบของคำสั่ง
    fn news(&mut self, head: [u8; 4], body: &[u8]) {
        let id = (head[1] as u16) << 8 | head[0] as u16;
        match id {
            ALIVE => {
                self.error_table = u32_at(body, 20);
                self.scheduler = u32_at(body, 40);
                self.alive = Some(u16_at(body, 0) == 0xCAFE && self.scheduler != 0);
                log(format!("firmware {}.{} is alive: {:#x}", u32_at(body, 8), u32_at(body, 4), u16_at(body, 0)));
            }
            INIT_COMPLETE => self.init_done = true,
            CALIB_RESULT if body.len() >= 4 => {
                let (kind, length) = (u16_at(body, 0), u16_at(body, 2) as usize);
                if let Some(data) = body.get(4..4 + length) {
                    // ชนิด 4 กับ 5 มีหลายกลุ่มช่องสัญญาณ เลขกลุ่มอยู่สองไบต์แรก
                    let group = |d: &[u8]| if kind == 4 || kind == 5 { u16_at(d, 0) } else { 0 };
                    self.calibration.retain(|(k, d)| *k != kind || group(d) != group(data));
                    self.calibration.push((kind, data.to_vec()));
                }
            }
            RX_PHY => self.phy = body.to_vec(),
            RX_MPDU => {
                let length = u16_at(body, 0) as usize;
                if let Some(frame) = body.get(4..4 + length) {
                    let state = u32_at(body, 4 + length);
                    if state & 0b11 == 0b11 {
                        // สัญญาณ: ค่าบวกของ -dBm ต่อเสา เอาเสาที่แรงสุด
                        let energy = u32_at(&self.phy, 28);
                        let dbm = (0..3).map(|i| (energy >> (i * 8)) as u8).filter(|&e| e != 0).map(|e| -(e as i32)).max().unwrap_or(-100);
                        if let Some(n) = Network::from_beacon(frame, u16_at(&self.phy, 22) as u8, dbm) {
                            crate::wifi::remember(&mut self.heard, n);
                        }
                    }
                }
            }
            _ if id == 0x100 | SCAN_COMPLETE || id == SCAN_COMPLETE => self.scan_done = true,
            _ => {}
        }
    }

    fn wait(&mut self, ms: u64, mut done: impl FnMut(&Card) -> bool) -> Res<bool> {
        let end = crate::pic::nanoseconds() + ms * 1_000_000;
        loop {
            for (head, body) in self.receive()? {
                self.news(head, &body);
            }
            if done(self) {
                return Ok(true);
            }
            if crate::pic::nanoseconds() > end {
                return Ok(false);
            }
            if crate::tasks::should_stop() {
                return Err(String::from("stopped"));
            }
            crate::tasks::sleep(1);
        }
    }

    // firmware ล่ม: มันจดสาเหตุไว้ในหน่วยความจำของการ์ด
    fn explain_crash(&self, state: u32) -> String {
        let table = if self.error_table >= 0x80_0000 { self.awake(|| self.memory_read(self.error_table, 34)).unwrap_or_default() } else { Vec::new() };
        for (i, line) in table.chunks(6).enumerate() {
            log(format!("  {:2}: {:08x?}", i * 6, line));
        }
        format!("the firmware of the card crashed: INT {:#x}, error {:#x}, last command {:#x}", state, table.get(1).unwrap_or(&0), table.get(29).unwrap_or(&0))
    }

    // ---------- เปิดใช้ ----------

    fn read_settings(&mut self, section: u16) -> Res<Vec<u8>> {
        let mut out = Vec::new();
        loop {
            let mut c = [0u8; 8];
            put16(&mut c, 2, section);
            put16(&mut c, 4, out.len() as u16);
            put16(&mut c, 6, 2048);
            let answer = self.command(NVM_ACCESS, &c)?;
            let length = u16_at(&answer, 2) as usize;
            if u16_at(&answer, 6) != 0 || u16_at(&answer, 0) as usize != out.len() || answer.len() < 8 + length {
                return Err(format!("settings {} of the card cannot be read (status {})", section, u16_at(&answer, 6)));
            }
            out.extend_from_slice(&answer[8..8 + length]);
            if length < 2048 || out.len() >= 32768 {
                return Ok(out);
            }
        }
    }

    // ค่าประจำการ์ด: MAC, เสาอากาศ, ช่องที่ใช้ได้
    fn know_yourself(&mut self) -> Res<()> {
        let sku = self.read_settings(12)?;
        let radio = u32_at(&sku, 0);
        if radio >> 24 & 0xF != 0 {
            self.tx_antennas &= radio >> 24 & 0xF;
        }
        if radio >> 28 != 0 {
            self.rx_antennas &= radio >> 28;
        }
        let own = self.read_settings(11).unwrap_or_default();
        let good = |m: &[u8]| m.len() == 6 && m[0] & 1 == 0 && m != [0; 6] && m != [0x02, 0xCC, 0xAA, 0xFF, 0xEE, 0x00];
        if let Some(m) = own.get(2..8).filter(|m| good(m)) {
            self.mac.copy_from_slice(m);
        } else {
            let (a, b) = self.awake(|| (self.inner_read(0xA0_3080).to_le_bytes(), self.inner_read(0xA0_3084).to_le_bytes()))?;
            self.mac = [a[3], a[2], a[1], a[0], b[1], b[0]];
            if !good(&self.mac) {
                return Err(String::from("the card has no address (MAC)"));
            }
        }
        const NUMBERS: [u8; 51] = [
            1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 36, 40, 44, 48, 52, 56, 60, 64, 68, 72, 76, 80, 84, 88, 92, 96, 100, 104, 108, 112, 116, 120, 124, 128, 132, 136, 140,
            144, 149, 153, 157, 161, 165, 169, 173, 177, 181,
        ];
        let rules = self.read_settings(3)?;
        self.channels = NUMBERS.iter().enumerate().filter(|(i, _)| u16_at(&rules, i * 2) & 1 != 0).map(|(_, &n)| n).collect();
        self.channels.truncate(self.firmware.channels);
        log(format!("address {}, antennas {:#x}/{:#x}, {} channels", crate::wifi::address(&self.mac), self.tx_antennas, self.rx_antennas, self.channels.len()));
        if self.channels.is_empty() || self.tx_antennas == 0 || self.rx_antennas == 0 {
            return Err(String::from("the settings of the card make no sense"));
        }
        Ok(())
    }

    fn phy_configuration(&mut self, init: bool) -> Res<()> {
        let (flow, event) = self.firmware.calibration[init as usize];
        self.command(PHY_CONFIGURATION, &words(&[self.firmware.phy, flow, event])).map(|_| ())
    }

    pub fn open(&mut self) -> Res<()> {
        let result = self.open_steps();
        if result.is_err() {
            self.stop();
        }
        result
    }

    fn open_steps(&mut self) -> Res<()> {
        self.start()?;
        log(String::from("card awake, sending the first firmware (measures the radio)"));
        self.load(true)?;
        self.know_yourself()?;
        let mut c = words(&[3, 0x1000, 0x2000]);
        c.extend(words(&[1_000_000; 10]));
        c.extend((0..5).flat_map(|_| words(&[400, 160])));
        self.command(SF_CFG, &c)?;
        self.command(TX_ANT, &words(&[self.tx_antennas]))?;
        self.calibration.clear();
        self.phy_configuration(true)?;
        if !self.wait(3000, |c| c.init_done)? {
            return Err(String::from("measuring the radio does not end"));
        }
        self.wait(50, |_| false)?; // ผลที่ยังเดินทางอยู่
        log(format!("radio measured: {} results. Sending the real firmware", self.calibration.len()));
        if self.calibration.is_empty() {
            return Err(String::from("no results from measuring the radio"));
        }
        self.stop();

        self.start()?;
        self.load(false)?;
        self.command(TX_ANT, &words(&[self.tx_antennas]))?;
        let mut results = core::mem::take(&mut self.calibration);
        results.sort_by_key(|(kind, d)| (*kind, if *kind >= 4 { u16_at(d, 0) } else { 0 }));
        for (kind, data) in results.iter().filter(|(kind, _)| [1, 2, 4, 5].contains(kind)) {
            let mut c = vec![0u8; 4];
            put16(&mut c, 0, *kind);
            put16(&mut c, 2, data.len() as u16);
            c.extend_from_slice(data);
            self.command(PHY_DB, &c)?;
        }
        self.phy_configuration(false)?;
        self.command(BT_CONFIG, &words(&[3, 0x10]))?;
        self.command(DQA_ENABLE, &words(&[COMMAND_QUEUE as u32]))?;
        self.add_helper()?;
        for id in 0..3 {
            let rx = self.rx_antennas << 1 | 1 << 10 | 1 << 12;
            // ช่อง 1 ย่าน 2.4 GHz กว้าง 20 MHz ไว้ก่อน (เปลี่ยนตอนเชื่อมต่อ)
            self.command(PHY_CONTEXT, &words(&[id, 1, 0, 0, 1 | 1 << 8, self.tx_antennas, rx, 0, 0]))?;
        }
        if self.ltr {
            self.command(LTR_CONFIG, &words(&[1, 0, 0, 0, 0, 0, 0, 0]))?;
        }
        if self.firmware.can(74) {
            self.command(TEMP_THRESHOLDS, &[0; 20])?;
        }
        self.command(POWER_TABLE, &[1, 0, 0, 0])?;
        if self.firmware.can(1) {
            // ประเทศ "ZZ" = ใช้กฎที่เข้มที่สุดจนกว่าจะรู้ว่าอยู่ที่ไหน
            let mut c = [0u8; 28];
            put16(&mut c, 0, (b'Z' as u16) << 8 | b'Z' as u16);
            c[2] = 0x10;
            if let Err(e) = self.command(MCC_UPDATE, &c) {
                log(format!("country rules: {}", e)); // การ์ดที่ไม่ใช้ระบบนี้ปฏิเสธได้
            }
        }
        self.scan_settings()?;
        self.command(BEACON_FILTER, &[0; 44])?;
        self.ready = true;
        log(String::from("the card is ready"));
        Ok(())
    }

    // สถานีช่วยงานของ firmware: ใช้ส่งคำถามระหว่างค้นหา
    fn add_helper(&mut self) -> Res<()> {
        self.awake(|| self.write(WRPTR, (AUX_QUEUE as u32) << 8))?;
        self.command(SCD_QUEUE_CFG, &[0, AUX_STATION, 8, AUX_QUEUE as u8, 1, 0, 5, 64, 0, 0, 0, 0])?;
        let mut c = [0u8; 48];
        put16(&mut c, 2, 0xFFFF);
        put32(&mut c, 4, 4);
        c[16] = AUX_STATION;
        c[35] = 4;
        put32(&mut c, 40, 1 << AUX_QUEUE);
        let answer = self.command(ADD_STA, &c)?;
        if u32_at(&answer, 0) & 0xFF != 1 {
            return Err(format!("the helper station was refused ({:#x})", u32_at(&answer, 0)));
        }
        Ok(())
    }

    fn scan_settings(&mut self) -> Res<()> {
        const RATES: u32 = 0xFFF;
        let flags = 0x1 | 0x8 | 0x100 | 0x200 | 0x400 | 0x800 | 0x4000 | 0x8000 | 0x2000 | 0x2_0000 | (self.channels.len() as u32) << 26;
        let mut c = words(&[flags, self.tx_antennas, self.rx_antennas, RATES | RATES << 16, 0, 0]);
        c.extend_from_slice(&[10, 110, 44, 90]);
        c.extend_from_slice(&self.mac);
        c.extend_from_slice(&[AUX_STATION, 0]);
        c.extend_from_slice(&self.channels);
        c.resize(36 + self.firmware.channels, 0);
        self.command(SCAN_CFG, &c).map(|_| ())
    }

    // ฟังทุกช่อง (ไม่ส่งอะไรออกอากาศ) ผลอยู่ใน heard
    pub fn scan(&mut self) -> Res<()> {
        self.heard.clear();
        self.scan_done = false;
        let most = self.firmware.channels;
        let mut c = vec![0u8; 48 + 8 * most + 1220];
        put32(&mut c, 8, 2);
        put16(&mut c, 12, 0x4 | 0x20 | 0x8 | 0x2000 | if self.firmware.can(9) && self.firmware.can(10) { 0x100 } else { 0 });
        (c[16], c[17], c[18]) = (10, 110, 44);
        (c[19], c[20]) = (2, 10);
        put16(&mut c, 22, 300);
        put32(&mut c, 40, 2);
        c[45] = self.channels.len() as u8;
        for (i, &channel) in self.channels.iter().enumerate() {
            c[48 + i * 8 + 4] = channel;
            c[48 + i * 8 + 5] = 1;
        }
        let tail = 48 + 8 * most;
        c[tail + 2] = 1; // หนึ่งรอบ
        // แบบคำถาม (probe request) ที่ firmware ใช้ถ้าต้องถาม: หัว MAC + ชื่อว่าง + ความเร็วของสองย่าน
        let mut frame = vec![0x40u8, 0, 0, 0];
        frame.extend_from_slice(&[0xFF; 6]);
        frame.extend_from_slice(&self.mac);
        frame.extend_from_slice(&[0xFF; 6]);
        frame.extend_from_slice(&[0, 0, 0, 0]);
        let head = frame.len();
        frame.extend_from_slice(&[1, 8, 2, 4, 11, 22, 12, 18, 24, 36, 50, 4, 48, 72, 96, 108]);
        if self.firmware.can(9) {
            frame.extend_from_slice(&[3, 1, 0]);
        }
        let middle = frame.len();
        frame.extend_from_slice(&[1, 8, 12, 18, 24, 36, 48, 72, 96, 108]);
        let end = frame.len();
        for (i, (from, to)) in [(0, head), (head, middle), (middle, end), (end, end)].into_iter().enumerate() {
            put16(&mut c, tail + 12 + i * 4, from as u16);
            put16(&mut c, tail + 14 + i * 4, (to - from) as u16);
        }
        c[tail + 28..tail + 28 + frame.len()].copy_from_slice(&frame);
        self.command(SCAN_REQ, &c)?;
        if !self.wait(20_000, |c| c.scan_done)? {
            log(String::from("the search did not say it is done after 20 seconds"));
        }
        Ok(())
    }
}
