// usb_storage.rs — แฟลชไดรฟ์ USB ในรูป "ดิสก์" ให้ disk.rs ใช้ (งานจริงอยู่ใน usb.rs)
use crate::ata::DiskError;
use alloc::vec::Vec;

pub struct UsbDisk {
    pub drive: u32, // เลขประจำตัวจาก usb.rs (หลุดแล้วเสียบกลับทันทีได้เลขเดิม)
    sectors: u64,   // นับเป็น 512 ไบต์
    unit: u64,      // sector จริง = กี่ sector ของเรา (8 = ไดรฟ์แบบ 4096 ไบต์)
}

impl UsbDisk {
    pub fn new(drive: u32, sectors: u64, unit: u64) -> UsbDisk {
        UsbDisk { drive, sectors, unit }
    }

    pub fn sectors(&self) -> u64 {
        self.sectors
    }

    pub fn unit(&self) -> u64 {
        self.unit
    }

    pub fn read(&self, lba: u64, out: &mut [u8]) -> Result<(), DiskError> {
        let Some(lba) = pretend(lba) else {
            out.fill(0);
            return Ok(());
        };
        if crate::usb::drive_io(self.drive, lba, out, false) { Ok(()) } else { Err(DiskError::DeviceError) }
    }

    pub fn write(&self, lba: u64, data: &[u8]) -> Result<(), DiskError> {
        let Some(lba) = pretend(lba) else { return Ok(()) };
        let mut copy = data.to_vec(); // drive_io ใช้ buffer แบบแก้ได้ร่วมกับการอ่าน
        if crate::usb::drive_io(self.drive, lba, &mut copy, true) { Ok(()) } else { Err(DiskError::DeviceError) }
    }

    pub fn flush(&self) -> Result<(), DiskError> {
        if crate::usb::drive_flush(self.drive) { Ok(()) } else { Err(DiskError::DeviceError) }
    }
}

// ไว้ทดสอบ storage::real_end: ไดรฟ์ที่บอกความจุเกินจริง ของจริงมีแค่นี้ (เลือกแบบด้วย usb::trouble)
pub const REAL: u64 = 40 << 21;

fn pretend(lba: u64) -> Option<u64> {
    if crate::usb::trouble("wrap") {
        Some(lba % REAL)
    } else if crate::usb::trouble("lost") && lba >= REAL {
        None
    } else {
        Some(lba)
    }
}

// แฟลชไดรฟ์ทุกอันที่ usb::init เจอ
pub fn take_disks() -> Vec<UsbDisk> {
    crate::usb::drives().into_iter().map(|(drive, sectors, unit)| UsbDisk::new(drive, sectors, unit)).collect()
}
