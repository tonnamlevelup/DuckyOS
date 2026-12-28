// wifi_fake.rs — เราเตอร์ Wi-Fi จำลอง (เฉพาะ build ทดสอบที่ตั้ง env MYOS_FAKE_WIFI=1)
//
// QEMU ไม่มีการ์ด Wi-Fi ให้จำลอง: ตัวนี้มีหน้าตาเหมือนไดรเวอร์ใน iwl.rs แต่ข้างในเป็นเราเตอร์ทั้งตัว
// ประกาศชื่อหลายแบบ ตรวจรหัสผ่านจริง เข้ารหัสจริง แล้วส่งข้อมูลต่อออกเน็ตผ่านการ์ดแลนของ QEMU
// จึงทดสอบหน้าจอ การจำรหัส การหลุดแล้วต่อกลับ และเน็ตทั้งสายได้โดยไม่มีการ์ดจริง
// (ตัวเข้ารหัสใช้ร่วมกับ wlan.rs ความถูกต้องของสูตรจึงต้องดูจาก tools/wifitest/ap.py)

use crate::nic::Nic;
use crate::wlan::{session_keys, Batch, Cipher, Hmac, Mac, Network};
use aes::cipher::{Block, BlockCipherEncrypt, KeyInit};
use aes::Aes128;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering};

type Res<T> = Result<T, String>;

const WPA2: [u8; 22] = [48, 20, 1, 0, 0, 15, 172, 4, 1, 0, 0, 15, 172, 4, 1, 0, 0, 15, 172, 2, 12, 0];
const WPA3: [u8; 22] = [48, 20, 1, 0, 0, 15, 172, 4, 1, 0, 0, 15, 172, 4, 1, 0, 0, 15, 172, 8, 0xCC, 0];
// (ชื่อที่ประกาศ, ชื่อจริง, รหัส, ช่อง, dBm, วิธีเข้ารหัส)
const PLACES: [(&str, &str, &str, u8, i32, &[u8]); 7] = [
    ("Duck Pond", "Duck Pond", "quack quack", 6, -48, &WPA2),
    ("Duck Pond", "Duck Pond", "quack quack", 36, -61, &WPA2),
    ("บ้านเป็ด 5G", "บ้านเป็ด 5G", "12345678", 44, -70, &WPA2),
    ("Free Wi-Fi", "Free Wi-Fi", "", 1, -80, &[]),
    ("", "secret nest", "feathers", 11, -66, &WPA2),
    ("Future", "Future", "12345678", 48, -84, &WPA3),
    ("Grandma", "Grandma", "12345678", 3, -88, &[]),
];

// สั่งให้เกิดเหตุ: 1 = ตัดสาย, 2 = เปลี่ยนกุญแจกลุ่ม, 3 = เงียบไป 15 วินาที, 4 = การ์ดพัง,
// 5 = โหมด n/ac เข้าร่วมได้แต่ข้อมูลไม่ผ่าน (อยู่แบบนั้นตลอด)
pub static EVENT: AtomicU32 = AtomicU32::new(0);
static DEAF: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

pub struct Router {
    nic: Nic,
    pub ready: bool,
    pub mac: Mac,
    pub scan_done: bool,
    pub heard: Vec<Network>,
    pub beacon: Option<Network>,
    pub frames: Vec<Vec<u8>>,
    pub missed: u32,
    pub signal: i32,
    done_at: u64,
    place: Option<usize>,
    count: u64,
    anonce: [u8; 32],
    keys: Option<[u8; 48]>,
    pair: Option<Cipher>,
    group: Option<Cipher>,
    group_key: [u8; 16],
    slot: u8,
    asked_at: u64,
    silent: u64,
    fast: bool,        // เครื่องที่เข้าร่วมใช้ n/ac
    batch: Option<u16>, // ส่งเป็นชุดอยู่ เลขลำดับถัดไป
    pool: Vec<Vec<u8>>, // ชุดที่กำลังรวบ: ส่งแบบสลับลำดับ เหมือนอากาศจริงที่มีของหาย
}

fn now() -> u64 {
    crate::pic::ticks()
}

fn bssid(i: usize) -> Mac {
    [2, 0xD0, 0xC4, 0, 0, i as u8]
}

fn beacon(i: usize) -> Vec<u8> {
    let (shown, _, password, channel, _, rsn) = PLACES[i];
    let mut f = vec![0x80, 0, 0, 0, 255, 255, 255, 255, 255, 255];
    f.extend_from_slice(&bssid(i));
    f.extend_from_slice(&bssid(i));
    f.extend_from_slice(&[0, 0]);
    f.extend_from_slice(&(now() * 10_000).to_le_bytes());
    f.extend_from_slice(&[100, 0, if password.is_empty() { 1 } else { 0x11 }, 4]);
    f.extend_from_slice(&[0, shown.len() as u8]);
    f.extend_from_slice(shown.as_bytes());
    f.extend_from_slice(&[1, 8, 0x8C, 18, 0x98, 36, 0xB0, 72, 96, 108, 3, 1, channel, 5, 4, 0, 1, 0, 0]);
    f.extend_from_slice(rsn);
    if i < 2 {
        // 802.11n (และ ac 80 MHz ที่ช่อง 36)
        f.extend_from_slice(&[221, 7, 0, 0x50, 0xF2, 2, 0, 1, 0, 45, 26, 0x6E, 0, 3 | 5 << 2, 0xFF, 0xFF]);
        f.extend_from_slice(&[0; 21]);
        f.extend_from_slice(&[61, 22, channel, if channel > 14 { 5 } else { 0 }]);
        f.extend_from_slice(&[0; 20]);
        if channel > 14 {
            f.extend_from_slice(&[191, 12, 0x20, 0, 0x80, 1, 0xFA, 0xFF, 0, 0, 0xFA, 0xFF, 0, 0, 192, 5, 1, 42, 0, 0, 0]);
        }
    }
    f
}

fn wrap_key(key: &[u8], plain: &[u8]) -> Vec<u8> {
    let aes = Aes128::new_from_slice(key).unwrap();
    let mut a = [0xA6u8; 8];
    let mut r = plain.to_vec();
    let n = r.len() / 8;
    for j in 0..6 {
        for i in 0..n {
            let mut b = [0u8; 16];
            b[..8].copy_from_slice(&a);
            b[8..].copy_from_slice(&r[i * 8..i * 8 + 8]);
            let mut block = Block::<Aes128>::from(b);
            aes.encrypt_block(&mut block);
            let count = ((n * j + i + 1) as u64).to_be_bytes();
            (0..8).for_each(|k| a[k] = block[k] ^ count[k]);
            r[i * 8..i * 8 + 8].copy_from_slice(&block[8..]);
        }
    }
    [&a[..], &r].concat()
}

impl Router {
    pub fn new() -> Res<Router> {
        let nic = Nic::wired().ok_or("the pretend router needs a wired card")?;
        let mac = nic.mac();
        Ok(Router {
            nic, ready: false, mac, scan_done: true, heard: Vec::new(), beacon: None, frames: Vec::new(), missed: 0, signal: 0, done_at: 0, place: None, count: 0,
            anonce: [0; 32], keys: None, pair: None, group: None, group_key: [0; 16], slot: 1, asked_at: 0, silent: 0, fast: false, batch: None, pool: Vec::new(),
        })
    }

    pub fn open(&mut self) -> Res<()> {
        crate::tasks::sleep(50);
        self.ready = true;
        Ok(())
    }

    pub fn stop(&mut self) {
        self.ready = false;
        self.place = None;
        self.scan_done = true;
    }

    pub fn start_scan(&mut self) -> Res<()> {
        self.heard.clear();
        self.scan_done = false;
        self.done_at = now() + 200;
        Ok(())
    }

    pub fn join(&mut self, n: &Network) -> Res<()> {
        self.place = (0..PLACES.len()).find(|&i| bssid(i) == n.bssid);
        self.frames.clear();
        self.missed = 0;
        self.signal = n.dbm;
        self.keys = None;
        self.pair = None;
        self.group = None;
        self.asked_at = 0;
        (self.fast, self.batch) = (false, None);
        self.pool.clear();
        Ok(())
    }

    pub fn limit(&self, _: &mut Network) {}

    pub fn batch(&mut self, _: Batch) -> Res<()> {
        Ok(())
    }

    pub fn joined(&mut self, _: &Network, _: u16) -> Res<()> {
        Ok(())
    }

    pub fn leave(&mut self) -> Res<()> {
        self.place = None;
        self.pair = None;
        Ok(())
    }

    pub fn better_speed(&self) -> Option<usize> {
        None
    }

    pub fn set_speed(&mut self, _: usize) -> Res<()> {
        Ok(())
    }

    pub fn mbps(&self) -> u32 {
        if self.fast { 144 } else { 54 }
    }

    pub fn pump(&mut self) -> Res<()> {
        if !self.scan_done && now() >= self.done_at {
            self.scan_done = true;
            self.heard = (0..PLACES.len()).filter_map(|i| Network::from_beacon(&beacon(i), PLACES[i].3, PLACES[i].4 - (now() / 7 % 4) as i32, 0)).collect();
        }
        let Some(place) = self.place else { return Ok(()) };
        self.beacon = Network::from_beacon(&beacon(place), PLACES[place].3, PLACES[place].4, 0);
        match EVENT.swap(0, Ordering::Relaxed) {
            1 => self.manage(0xC0, &[7, 0]),
            2 if self.pair.is_some() => {
                self.slot = 3 - self.slot;
                self.new_group();
                self.question(0x1382);
            }
            3 => self.silent = now() + 1500,
            4 => return Err(String::from("the pretend card broke")),
            5 => DEAF.store(true, Ordering::Relaxed),
            _ => {}
        }
        if now() < self.silent {
            self.missed = 50 - ((self.silent - now()) / 30) as u32;
            return Ok(());
        }
        self.missed = 0;
        // เราเตอร์จริงถามซ้ำทุกวินาทีจนกว่าจะพอใจ
        if self.keys.is_none() && self.asked_at > 0 && now() - self.asked_at > 100 {
            self.question(0x008A);
        }
        let mut b = [0u8; 1518];
        while let Some(n) = self.nic.receive(&mut b) {
            if n >= 14 && (self.pair.is_some() || PLACES[place].2.is_empty()) {
                let f = self.data(&b[..6], &b[6..12], &b[12..n], true);
                if f[0] == 0x88 && self.batch.is_some() { self.pool.push(f) } else { self.frames.push(f) }
            }
        }
        // สลับลำดับทีละแปดเฟรม และส่งซ้ำบ้าง
        let mut pool = core::mem::take(&mut self.pool);
        for part in pool.chunks_mut(8) {
            for i in 1..part.len() {
                part.swap(i, crate::random::u32() as usize % (i + 1));
            }
            self.frames.extend(part.iter().cloned());
            self.frames.extend(part.first().cloned());
        }
        Ok(())
    }

    fn new_group(&mut self) {
        crate::random::fill(&mut self.group_key);
        self.group = Some(Cipher::new(&self.group_key, 0));
    }

    fn manage(&mut self, kind: u8, body: &[u8]) {
        let ap = bssid(self.place.unwrap_or(0));
        let mut f = vec![kind, 0, 0, 0];
        f.extend_from_slice(&self.mac);
        f.extend_from_slice(&ap);
        f.extend_from_slice(&ap);
        f.extend_from_slice(&[0, 0]);
        f.extend_from_slice(body);
        self.frames.push(f);
    }

    // kind_body = ชนิด 2 ไบต์ + เนื้อ
    fn data(&mut self, to: &[u8], from: &[u8], kind_body: &[u8], sealed: bool) -> Vec<u8> {
        let ranked = self.fast && to[0] & 1 == 0 && kind_body[..2] != [0x88, 0x8E];
        let mut f = vec![if ranked { 0x88 } else { 8 }, 2, 0, 0];
        f.extend_from_slice(to);
        f.extend_from_slice(&bssid(self.place.unwrap_or(0)));
        f.extend_from_slice(from);
        let number = if ranked { self.batch.as_mut() } else { None };
        f.extend_from_slice(&number.map_or(0, |n| {
            *n = *n + 1 & 0xFFF;
            *n << 4
        }).to_le_bytes());
        if ranked {
            f.extend_from_slice(&[0, 0]);
        }
        let llc = [0xAA, 0xAA, 3, 0, 0, 0];
        let all = to[0] & 1 != 0;
        match if all { &mut self.group } else { &mut self.pair } {
            Some(c) if sealed => {
                f[1] |= 0x40;
                let head = f.clone();
                c.seal(&head, if all { self.slot } else { 0 }, &[&llc, kind_body], &mut f);
            }
            _ => {
                f.extend_from_slice(&llc);
                f.extend_from_slice(kind_body);
            }
        }
        f
    }

    fn question(&mut self, info: u16) {
        self.count += 1;
        self.asked_at = now();
        let place = self.place.unwrap_or(0);
        let mut data = Vec::new();
        if info & 0x1000 != 0 {
            if info & 8 != 0 {
                data.extend_from_slice(PLACES[place].5);
            }
            data.extend_from_slice(&[0xDD, 22, 0, 15, 172, 1, self.slot, 0]);
            data.extend_from_slice(&self.group_key);
            data.push(0xDD);
            while data.len() % 8 != 0 {
                data.push(0);
            }
            data = wrap_key(&self.keys.unwrap_or([0; 48])[16..32], &data);
        }
        let mut m = vec![0u8; 99];
        m[..2].copy_from_slice(&[2, 3]);
        m[2..4].copy_from_slice(&(95 + data.len() as u16).to_be_bytes());
        m[4] = 2;
        m[5..7].copy_from_slice(&info.to_be_bytes());
        m[9..17].copy_from_slice(&self.count.to_be_bytes());
        m[17..49].copy_from_slice(&self.anonce);
        m[97..99].copy_from_slice(&(data.len() as u16).to_be_bytes());
        m.extend_from_slice(&data);
        if let (true, Some(k)) = (info & 0x100 != 0, &self.keys) {
            let mic = Hmac::new(&k[..16]).sign(&[&m]);
            m[81..97].copy_from_slice(&mic[..16]);
        }
        let (to, from) = (self.mac, bssid(place));
        let f = self.data(&to, &from, &[&[0x88, 0x8E][..], &m].concat(), self.pair.is_some());
        self.frames.push(f);
    }

    pub fn transmit(&mut self, f: &[u8], _: bool) -> bool {
        let Some(place) = self.place else { return false };
        if now() < self.silent || f.len() < 24 {
            return true;
        }
        let (_, name, password, ..) = PLACES[place];
        match f[0] {
            0xB0 => self.manage(0xB0, &[0, 0, 2, 0, 0, 0]),
            0x00 => {
                let good = f.get(30..30 + name.len()) == Some(name.as_bytes());
                self.manage(0x10, &[0x31, 4, if good { 0 } else { 1 }, 0, 1, 0xC0]);
                self.fast = f.windows(3).any(|w| w == [45, 26, 0x2C] || w == [45, 26, 0x6E]);
                if good && !password.is_empty() {
                    crate::random::fill(&mut self.anonce);
                    self.new_group();
                    self.question(0x008A);
                }
            }
            0xD0 if f.len() >= 29 && f[24..29] == [3, 1, 9, 0, 0] => self.batch = Some(99),
            0x08 | 0x88 => {
                let head = if f[0] == 0x88 { 26 } else { 24 };
                let body = if f[1] & 0x40 != 0 {
                    match self.pair.as_mut().and_then(|c| c.open(f)) {
                        Some(b) => b,
                        None => return true,
                    }
                } else {
                    f[head..].to_vec()
                };
                if body.len() < 8 {
                    return true;
                }
                if body[6..8] == [0x88, 0x8E] {
                    self.answered(&body[8..], password, name);
                } else if self.fast && DEAF.load(Ordering::Relaxed) {
                    return true;
                } else if self.pair.is_some() || password.is_empty() {
                    let mut e = f[16..22].to_vec();
                    e.extend_from_slice(&f[10..16]);
                    e.extend_from_slice(&body[6..]);
                    return self.nic.send(&e);
                }
            }
            _ => {}
        }
        true
    }

    fn answered(&mut self, m: &[u8], password: &str, name: &str) {
        let info = u16::from_be_bytes([m[5], m[6]]);
        let mut blank = m.to_vec();
        blank[81..97].fill(0);
        let signed = |k: &[u8]| Hmac::new(k).sign(&[&blank])[..16] == m[81..97];
        if info == 0x010A {
            let master = crate::wlan::master_key(password, name.as_bytes()).unwrap();
            let snonce: [u8; 32] = m[17..49].try_into().unwrap();
            let k = session_keys(&master, &bssid(self.place.unwrap_or(0)), &self.mac, &self.anonce, &snonce);
            if signed(&k[..16]) {
                self.keys = Some(k);
                self.question(0x13CA);
            }
        } else if info == 0x030A && self.pair.is_none() {
            if let Some(k) = self.keys.filter(|k| signed(&k[..16])) {
                self.pair = Some(Cipher::new(k[32..].try_into().unwrap(), 0));
                self.asked_at = 0;
                if self.fast {
                    self.manage(0xD0, &[3, 0, 9, 0x02, 0x10, 0, 0, 0x40, 6]); // ขอส่งเป็นชุดละ 64 เริ่มที่เลข 100
                }
            }
        }
    }
}
