// disk.rs — "ดิสก์" แบบไม่สนว่าต่อผ่านอะไร
//
// แนวคิด OS: ดิสก์มีหลายชนิด (IDE รุ่นเก่า, SATA ผ่าน AHCI, NVMe, USB) แต่ละแบบคุยกับฮาร์ดแวร์ต่างกันหมด
// OS จึงห่อทุกแบบไว้ใต้หน้าตาเดียว "อ่าน/เขียน sector ที่ N" ส่วนที่ใช้ดิสก์ (storage.rs) ไม่ต้องรู้เลยว่าเป็นแบบไหน
// (Linux เรียกชั้นนี้ว่า block device)
//
// Rust: enum ที่แต่ละแบบห่อข้อมูลคนละชนิด + match ในทุกเมธอด = ทางแทน "interface" ที่ไม่ต้องใช้ heap

use crate::ahci::AhciDisk;
use crate::ata::AtaDisk;
pub use crate::ata::{DiskError, SECTOR_SIZE};
use crate::nvme::NvmeDisk;
use crate::usb_storage::UsbDisk;
use crate::spin::{SleepLock, SpinLock};
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

// ดิสก์ลูกเดียวกันอาจถูกใช้สองที่พร้อมกัน (storage.rs เก็บไฟล์ของเรา + fat.rs อ่าน USB พาร์ทิชันอื่น)
// จึงแชร์ด้วย Arc (นับคนถือ) และให้คำสั่งดิสก์ทุกคำสั่งในเครื่องทำทีละคำสั่งผ่านกุญแจนี้ (NVMe มีกุญแจของตัวเอง ไม่ต้องรอดิสก์ช้า)
static IO: SleepLock = SleepLock::new();

// ดิสก์ทุกลูกที่เจอตอนบูต
pub static DISKS: SpinLock<Vec<Arc<Disk>>> = SpinLock::new(Vec::new());

// ไบต์ที่อ่าน/เขียนจริงทั้งหมดตั้งแต่เปิดเครื่อง (Task Manager เทียบทุกวินาทีได้ความเร็ว)
static READ_BYTES: AtomicU64 = AtomicU64::new(0);
static WRITTEN_BYTES: AtomicU64 = AtomicU64::new(0);

pub fn traffic() -> (u64, u64) {
    (READ_BYTES.load(Ordering::Relaxed), WRITTEN_BYTES.load(Ordering::Relaxed))
}

pub enum Disk {
    Ata(AtaDisk),
    Ahci(AhciDisk),
    Nvme(NvmeDisk),
    Usb(UsbDisk),
}

impl Disk {
    // ทุกชั้นข้างบนนับเป็น sector ละ 512 ไบต์เสมอ ไม่ว่าดิสก์จริงจะใช้ขนาดไหน
    pub fn sectors(&self) -> u64 {
        match self {
            Disk::Ata(d) => d.sectors as u64,
            Disk::Ahci(d) => d.sectors(),
            Disk::Nvme(d) => d.sectors(),
            Disk::Usb(d) => d.sectors(),
        }
    }

    // sector จริงของดิสก์เท่ากับกี่ sector ของเรา (1 หรือ 8): เลขในตารางพาร์ทิชันนับเป็น sector จริง
    pub fn unit(&self) -> u64 {
        match self {
            Disk::Usb(d) => d.unit(),
            _ => 1,
        }
    }

    pub fn name(&self) -> String {
        match self {
            Disk::Ata(_) => String::from("IDE disk"),
            Disk::Ahci(d) => alloc::format!("SATA disk (port {})", d.port()),
            Disk::Nvme(d) => d.name(),
            Disk::Usb(_) => String::from("USB drive"),
        }
    }

    pub fn is_usb(&self, drive: u32) -> bool {
        matches!(self, Disk::Usb(d) if d.drive == drive)
    }

    // อ่านหลาย sector ต่อกัน (buffer ยาวเป็นจำนวนเท่าของ 512) ดิสก์แบบ DMA ทำทีเดียวได้เร็วกว่ามาก
    pub fn read_sectors(&self, lba: u64, buffer: &mut [u8]) -> Result<(), DiskError> {
        check_range(lba, buffer.len(), self.sectors())?;
        READ_BYTES.fetch_add(buffer.len() as u64, Ordering::Relaxed);
        if let Disk::Nvme(d) = self {
            return d.read(lba, buffer);
        }
        let _io = IO.lock(); // _io ปล่อยกุญแจเองตอนจบฟังก์ชัน
        match self {
            Disk::Ata(d) => d.read_many(lba as u32, buffer), // check_range แล้ว: ไม่เกิน 32 บิต
            Disk::Ahci(d) => d.read(lba, buffer),
            Disk::Nvme(d) => d.read(lba, buffer),
            Disk::Usb(d) => d.read(lba, buffer),
        }
    }

    pub fn write_sectors(&self, lba: u64, buffer: &[u8]) -> Result<(), DiskError> {
        check_range(lba, buffer.len(), self.sectors())?;
        WRITTEN_BYTES.fetch_add(buffer.len() as u64, Ordering::Relaxed);
        if let Disk::Nvme(d) = self {
            return d.write(lba, buffer);
        }
        let _io = IO.lock();
        match self {
            Disk::Ata(d) => d.write_many(lba as u32, buffer),
            Disk::Ahci(d) => d.write(lba, buffer),
            Disk::Nvme(d) => d.write(lba, buffer),
            Disk::Usb(d) => d.write(lba, buffer),
        }
    }

    pub fn flush(&self) -> Result<(), DiskError> {
        if let Disk::Nvme(d) = self {
            return d.flush();
        }
        let _io = IO.lock();
        match self {
            Disk::Ata(d) => d.flush(),
            Disk::Ahci(d) => d.flush(),
            Disk::Nvme(d) => d.flush(),
            Disk::Usb(d) => d.flush(),
        }
    }
}

// แฟลชไดรฟ์ที่เสียบเข้ามาตอนเปิดเครื่องอยู่ (usb::watch)
pub fn add_usb(drive: u32, sectors: u64, unit: u64) -> Arc<Disk> {
    let disk = Arc::new(Disk::Usb(UsbDisk::new(drive, sectors, unit)));
    DISKS.lock().push(disk.clone());
    disk
}

pub fn remove_usb(drive: u32) {
    DISKS.lock().retain(|d| !d.is_usb(drive));
}

fn check_range(lba: u64, bytes: usize, sectors: u64) -> Result<(), DiskError> {
    let count = (bytes / SECTOR_SIZE) as u64;
    if bytes % SECTOR_SIZE != 0 || lba.saturating_add(count) > sectors {
        return Err(DiskError::OutOfRange);
    }
    Ok(())
}

// หาดิสก์ทุกลูกในเครื่อง: IDE ก่อน แล้ว SATA ทุกช่อง แล้ว NVMe แล้ว USB
pub fn detect_all() -> Vec<Arc<Disk>> {
    let disks: Vec<Arc<Disk>> = find_all().into_iter().map(Arc::new).collect();
    *DISKS.lock() = disks.clone(); // clone ของ Vec<Arc> = ก๊อปแค่ตัวชี้ ไม่ก๊อปดิสก์
    disks
}

fn find_all() -> Vec<Disk> {
    let mut disks = Vec::new();
    if let Some(d) = crate::ata::detect() {
        disks.push(Disk::Ata(d));
    }
    for d in crate::ahci::detect() {
        disks.push(Disk::Ahci(d));
    }
    for d in crate::nvme::detect() {
        disks.push(Disk::Nvme(d));
    }
    for d in crate::usb_storage::take_disks() {
        disks.push(Disk::Usb(d));
    }
    disks
}
