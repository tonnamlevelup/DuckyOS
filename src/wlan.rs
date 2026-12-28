// wlan.rs — ภาษาของ Wi-Fi (802.11) และการเข้ารหัสแบบ WPA2 ไม่พึ่งเคอร์เนลและไม่ขึ้นกับการ์ด (ทดสอบ: tools/wifitest)
//
// แนวคิด:
// - เข้าร่วมเครือข่ายมีสามขั้น: ขอคุยด้วย (authentication) → ขอเข้าร่วม (association) → พิสูจน์ว่ารู้รหัสผ่าน (4-way handshake)
// - รหัสผ่านไม่เคยถูกส่งออกอากาศ: สองฝั่งสุ่มเลขแลกกัน แล้วต่างคนต่างคำนวณกุญแจของรอบนี้จาก (รหัสผ่าน + เลขสุ่มสองตัว)
//   ลายเซ็น (MIC) ในข้อความแต่ละใบจะถูกก็ต่อเมื่อได้กุญแจตัวเดียวกัน = รู้รหัสผ่านเหมือนกัน
// - หลังจากนั้นทุกเฟรมเข้ารหัสด้วย AES (CCMP) และมีเลขลำดับที่ห้ามซ้ำ: คนที่อัดเฟรมเก่าไว้แล้วส่งซ้ำจะถูกทิ้ง
//
// - ความเร็วแบบใหม่ (802.11n/ac): ช่องสัญญาณกว้างขึ้น สองสายพร้อมกัน และเราเตอร์ส่งหลายสิบเฟรมติดกันแล้วรอคำตอบทีเดียว (A-MPDU)
//   เฟรมที่หายในชุดถูกส่งใหม่ทีหลัง จึงมาถึงไม่เรียงกัน: `Queue` เรียงให้ตามเลขลำดับก่อนถอดรหัส
//
// ความปลอดภัย ห้ามผ่อน:
// - ทุกค่าที่มาจากอากาศต้องตรวจความยาวก่อนอ่าน
// - กุญแจเดิมห้ามติดตั้งซ้ำ (เลขลำดับจะกลับไปเริ่มใหม่ = ช่องโหว่ KRACK)
// - เครือข่ายที่มีรหัส: เฟรมข้อมูลที่ไม่เข้ารหัสถูกทิ้ง ยกเว้นข้อความจับมือ, เฟรมที่ถูกแบ่งมาถูกทิ้ง
// - เฟรมที่รวมหลายก้อน (A-MSDU) รับเฉพาะที่เข้ารหัส และทิ้งทั้งเฟรมถ้าก้อนแรกหน้าตาเป็นเฟรมธรรมดาที่ถูกพลิกบิต (FragAttacks, CVE-2020-24588)
// - รหัสผ่านและกุญแจห้ามออกทาง log หรือ serial

use aes::cipher::{Block, BlockCipherDecrypt, BlockCipherEncrypt, KeyInit};
use aes::Aes128;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

pub type Mac = [u8; 6];

// ---------- SHA-1 (WPA2 กำหนดให้ใช้) ----------

struct Sha1 {
    h: [u32; 5],
    part: [u8; 64],
    have: usize,
    total: u64,
}

impl Sha1 {
    fn new() -> Sha1 {
        Sha1 { h: [0x6745_2301, 0xEFCD_AB89, 0x98BA_DCFE, 0x1032_5476, 0xC3D2_E1F0], part: [0; 64], have: 0, total: 0 }
    }

    fn block(h: &mut [u32; 5], b: &[u8; 64]) {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([b[i * 4], b[i * 4 + 1], b[i * 4 + 2], b[i * 4 + 3]]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = *h;
        for (i, &x) in w.iter().enumerate() {
            let (f, k) = match i / 20 {
                0 => (b & c | !b & d, 0x5A82_7999),
                1 => (b ^ c ^ d, 0x6ED9_EBA1),
                2 => (b & c | b & d | c & d, 0x8F1B_BCDC),
                _ => (b ^ c ^ d, 0xCA62_C1D6u32),
            };
            let t = a.rotate_left(5).wrapping_add(f).wrapping_add(e).wrapping_add(k).wrapping_add(x);
            (e, d, c, b, a) = (d, c, b.rotate_left(30), a, t);
        }
        for (old, new) in h.iter_mut().zip([a, b, c, d, e]) {
            *old = old.wrapping_add(new);
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total += data.len() as u64;
        while !data.is_empty() {
            let n = data.len().min(64 - self.have);
            self.part[self.have..self.have + n].copy_from_slice(&data[..n]);
            self.have += n;
            data = &data[n..];
            if self.have == 64 {
                Sha1::block(&mut self.h, &self.part);
                self.have = 0;
            }
        }
    }

    fn finish(mut self) -> [u8; 20] {
        let bits = self.total * 8;
        self.update(&[0x80]);
        while self.have != 56 {
            self.update(&[0]);
        }
        self.update(&bits.to_be_bytes());
        let mut out = [0; 20];
        out.chunks_mut(4).zip(self.h).for_each(|(o, h)| o.copy_from_slice(&h.to_be_bytes()));
        out
    }
}

// HMAC: จำสถานะหลังกินกุญแจไว้ ใช้ซ้ำได้ (PBKDF2 ทำ 8192 ครั้งด้วยกุญแจเดียว)
pub struct Hmac {
    inner: [u32; 5],
    outer: [u32; 5],
}

impl Hmac {
    pub fn new(key: &[u8]) -> Hmac {
        let mut k = [0u8; 64];
        if key.len() > 64 {
            let mut s = Sha1::new();
            s.update(key);
            k[..20].copy_from_slice(&s.finish());
        } else {
            k[..key.len()].copy_from_slice(key);
        }
        let start = |x: u8| {
            let mut h = Sha1::new().h;
            Sha1::block(&mut h, &k.map(|b| b ^ x));
            h
        };
        Hmac { inner: start(0x36), outer: start(0x5C) }
    }

    pub fn sign(&self, parts: &[&[u8]]) -> [u8; 20] {
        let after = |h: [u32; 5]| Sha1 { h, part: [0; 64], have: 0, total: 64 };
        let mut inner = after(self.inner);
        parts.iter().for_each(|p| inner.update(p));
        let mut outer = after(self.outer);
        outer.update(&inner.finish());
        outer.finish()
    }
}

// รหัสผ่าน + ชื่อเครือข่าย → กุญแจหลัก (ช้าโดยตั้งใจ: คนเดารหัสต้องเสียเวลาเท่านี้ต่อหนึ่งคำ)
// พิมพ์เลขฐานสิบหก 64 ตัว = ให้กุญแจหลักมาตรง ๆ | None = รหัสผ่านแบบนี้เป็นไปไม่ได้
pub fn master_key(password: &str, ssid: &[u8]) -> Option<[u8; 32]> {
    let p = password.as_bytes();
    let mut out = [0u8; 32];
    if p.len() == 64 {
        for (o, pair) in out.iter_mut().zip(p.chunks(2)) {
            *o = u8::from_str_radix(core::str::from_utf8(pair).ok()?, 16).ok()?;
        }
        return Some(out);
    }
    if !(8..=63).contains(&p.len()) || p.iter().any(|b| !(32..127).contains(b)) || ssid.is_empty() {
        return None;
    }
    let hmac = Hmac::new(p);
    for (i, part) in out.chunks_mut(20).enumerate() {
        let mut u = hmac.sign(&[ssid, &(i as u32 + 1).to_be_bytes()]);
        let mut sum = u;
        for _ in 1..4096 {
            u = hmac.sign(&[&u]);
            sum.iter_mut().zip(u).for_each(|(s, b)| *s ^= b);
        }
        part.copy_from_slice(&sum[..part.len()]);
    }
    Some(out)
}

// กุญแจของรอบนี้: 16 ไบต์เซ็นข้อความ + 16 เปิดซองกุญแจกลุ่ม + 16 เข้ารหัสข้อมูล
pub fn session_keys(master: &[u8; 32], a: &Mac, b: &Mac, x: &[u8; 32], y: &[u8; 32]) -> [u8; 48] {
    let hmac = Hmac::new(master);
    let mut out = [0u8; 48];
    for (i, part) in out.chunks_mut(20).enumerate() {
        let hash = hmac.sign(&[b"Pairwise key expansion\0", a.min(b), a.max(b), x.min(y), x.max(y), &[i as u8]]);
        part.copy_from_slice(&hash[..part.len()]);
    }
    out
}

fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |d, (x, y)| d | x ^ y) == 0
}

// ---------- AES ----------

fn aes(key: &[u8; 16]) -> Aes128 {
    Aes128::new_from_slice(key).unwrap_or_else(|_| unreachable!())
}

fn scramble(aes: &Aes128, b: &mut [u8; 16]) {
    let mut block = Block::<Aes128>::from(*b);
    aes.encrypt_block(&mut block);
    b.copy_from_slice(&block);
}

// เปิดซองที่หุ้มกุญแจไว้ (RFC 3394) None = ซองถูกแก้ หรือกุญแจไม่ตรง
fn unwrap_key(key: &[u8; 16], data: &[u8]) -> Option<Vec<u8>> {
    if data.len() < 24 || data.len() % 8 != 0 {
        return None;
    }
    let aes = aes(key);
    let n = data.len() / 8 - 1;
    let mut a: [u8; 8] = data[..8].try_into().ok()?;
    let mut r = data[8..].to_vec();
    for j in (0..6).rev() {
        for i in (1..=n).rev() {
            let mut b = [0u8; 16];
            let count = (n * j + i) as u64;
            b[..8].copy_from_slice(&(u64::from_be_bytes(a) ^ count).to_be_bytes());
            b[8..].copy_from_slice(&r[i * 8 - 8..i * 8]);
            let mut block = Block::<Aes128>::from(b);
            aes.decrypt_block(&mut block);
            a.copy_from_slice(&block[..8]);
            r[i * 8 - 8..i * 8].copy_from_slice(&block[8..]);
        }
    }
    same(&a, &[0xA6; 8]).then_some(r)
}

// ---------- เข้ารหัสเฟรม (CCMP) ----------

pub struct Cipher {
    key: [u8; 16],
    aes: Aes128,
    sent: u64,        // เลขลำดับล่าสุดที่ส่ง
    seen: [u64; 16],  // เลขลำดับล่าสุดที่รับ แยกตามลำดับความสำคัญ
}

const CCMP: usize = 8; // หัวที่เพิ่มหลังหัว MAC
const MIC: usize = 8;

fn head_length(frame: &[u8]) -> usize {
    24 + if frame[0] & 0x80 != 0 { 2 } else { 0 }
}

impl Cipher {
    pub fn new(key: &[u8; 16], already: u64) -> Cipher {
        Cipher { key: *key, aes: aes(key), sent: 0, seen: [already; 16] }
    }

    // ลายเซ็นเริ่มต้นและตัวนับ จากหัวเฟรม (ส่วนที่เปลี่ยนระหว่างทางได้ถูกตัดออก)
    fn begin(&self, head: &[u8], number: u64, length: usize) -> ([u8; 16], [u8; 16]) {
        let tid = if head.len() > 24 { head[24] & 0xF } else { 0 };
        let mut nonce = [0u8; 13];
        nonce[0] = tid;
        nonce[1..7].copy_from_slice(&head[10..16]);
        nonce[7..].copy_from_slice(&number.to_be_bytes()[2..]);
        let mut first = [0u8; 16];
        first[0] = 0x59;
        first[1..14].copy_from_slice(&nonce);
        first[14..].copy_from_slice(&(length as u16).to_be_bytes());
        scramble(&self.aes, &mut first);
        let mut extra = [0u8; 32];
        let size = if head.len() > 24 { 24 } else { 22 };
        extra[1] = size as u8;
        extra[2] = head[0] & 0x8F;
        extra[3] = head[1] & 0xC7 | 0x40;
        extra[4..22].copy_from_slice(&head[4..22]);
        extra[22] = head[22] & 0xF;
        extra[24] = tid;
        for part in extra.chunks(16) {
            first.iter_mut().zip(part).for_each(|(f, p)| *f ^= p);
            scramble(&self.aes, &mut first);
        }
        let mut counter = [0u8; 16];
        counter[0] = 1;
        counter[1..14].copy_from_slice(&nonce);
        (first, counter)
    }

    fn stream(&self, counter: &[u8; 16], index: u16) -> [u8; 16] {
        let mut b = *counter;
        b[14..].copy_from_slice(&index.to_be_bytes());
        scramble(&self.aes, &mut b);
        b
    }

    // head = หัว MAC (มีบิต protected แล้ว) ผลต่อท้าย out: หัว CCMP + เนื้อที่เข้ารหัส + MIC
    pub fn seal(&mut self, head: &[u8], slot: u8, parts: &[&[u8]], out: &mut Vec<u8>) {
        self.sent += 1;
        let n = self.sent.to_le_bytes();
        out.extend_from_slice(&[n[0], n[1], 0, 0x20 | slot << 6, n[2], n[3], n[4], n[5]]);
        let start = out.len();
        parts.iter().for_each(|p| out.extend_from_slice(p));
        let (mut mic, counter) = self.begin(head, self.sent, out.len() - start);
        for (i, part) in out[start..].chunks_mut(16).enumerate() {
            mic.iter_mut().zip(part.iter()).for_each(|(m, p)| *m ^= p);
            scramble(&self.aes, &mut mic);
            part.iter_mut().zip(self.stream(&counter, i as u16 + 1)).for_each(|(p, s)| *p ^= s);
        }
        let last = self.stream(&counter, 0);
        out.extend((0..MIC).map(|i| mic[i] ^ last[i]));
    }

    // เนื้อของเฟรมหลังถอด None = กุญแจไม่ตรง ถูกแก้ หรือเป็นเฟรมเก่าที่ส่งซ้ำ
    pub fn open(&mut self, frame: &[u8]) -> Option<Vec<u8>> {
        let head = head_length(frame);
        let body = frame.get(head..)?;
        if body.len() < CCMP + MIC || body[3] & 0x20 == 0 {
            return None;
        }
        let number = u64::from_le_bytes([body[0], body[1], body[4], body[5], body[6], body[7], 0, 0]);
        let tid = if head > 24 { frame[24] as usize & 0xF } else { 0 };
        if number <= self.seen[tid] {
            return None;
        }
        let (data, mic) = body[CCMP..].split_at(body.len() - CCMP - MIC);
        let mut data = data.to_vec();
        let (mut sum, counter) = self.begin(&frame[..head], number, data.len());
        for (i, part) in data.chunks_mut(16).enumerate() {
            part.iter_mut().zip(self.stream(&counter, i as u16 + 1)).for_each(|(p, s)| *p ^= s);
            sum.iter_mut().zip(part.iter()).for_each(|(m, p)| *m ^= p);
            scramble(&self.aes, &mut sum);
        }
        let last = self.stream(&counter, 0);
        sum.iter_mut().zip(last).for_each(|(s, l)| *s ^= l);
        if !same(&sum[..MIC], mic) {
            return None;
        }
        self.seen[tid] = number; // จำหลังตรวจลายเซ็นแล้วเท่านั้น ไม่งั้นคนนอกส่งเลขใหญ่ ๆ มาปิดหูเราได้
        Some(data)
    }
}

// ---------- เครือข่ายที่ได้ยิน ----------

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Security {
    Open,
    Old,     // WEP, WPA รุ่นแรก หรือ WPA2 ที่ยังใช้ TKIP: ไม่ปลอดภัยแล้ว
    Wpa2,
    Wpa3,    // รับเฉพาะ WPA3 (หรือบังคับเข้ารหัสเฟรมควบคุม)
    Company, // ต้องล็อกอินด้วยชื่อผู้ใช้ (802.1X)
}

#[derive(Clone, PartialEq, Debug)]
pub struct Network {
    pub ssid: Vec<u8>, // ชื่อตามที่ส่งมาจริง ว่าง = ซ่อนชื่อ
    pub bssid: Mac,
    pub channel: u8,
    pub dbm: i32,
    pub security: Security,
    pub rsn: Vec<u8>,     // วิธีเข้ารหัสที่ประกาศ (ใช้เทียบตอนจับมือ ว่าไม่มีใครแก้ระหว่างทาง)
    pub rates: Vec<u8>,   // หน่วย 0.5 Mbps บิต 7 = ทุกเครื่องต้องรองรับ
    pub interval: u16,    // ช่วงห่างของ beacon
    pub features: u16,
    pub protect: bool,    // มีเครื่องรุ่น 802.11b อยู่ในวง
    pub dtim: (u8, u8),   // (อีกกี่ beacon, ทุกกี่ beacon) ที่เราเตอร์จะส่งของที่ส่งถึงทุกคน
    pub clock: u64,       // นาฬิกาของเราเตอร์ใน beacon
    pub heard: u32,       // นาฬิกาของการ์ดตอนได้ยิน
    pub fast: Option<Fast>, // ใช้ 802.11n/ac ได้
}

// สิ่งที่เราเตอร์รุ่น 802.11n/ac ประกาศ (ตัดให้เหลือเท่าที่เราใช้ได้แล้ว)
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct Fast {
    pub width: u8,        // กว้างกี่ MHz: 20 40 80
    pub place: u8,        // ช่องหลักของเราอยู่ตรงไหนของช่วงกว้าง (ภาษาของการ์ด: 0 = ชิดกลางด้านล่าง, 1 = ถัดลงไป, 4 = ชิดกลางด้านบน, 5 = ถัดขึ้นไป)
    pub ac: bool,         // 802.11ac (ไม่ใช่ = 802.11n)
    pub best: [Option<u8>; 2], // MCS สูงสุดเมื่อส่งหนึ่งสาย / สองสาย
    pub short: bool,      // เว้นช่วงระหว่างสัญลักษณ์สั้นได้ (เร็วขึ้น 10%) ที่ความกว้างนี้
    pub batch: u8,        // รับเป็นชุดได้ใหญ่แค่ไหน และต้องเว้นช่วงในชุดเท่าไร (ตามที่ประกาศ)
    pub batch_ac: u8,
    pub mixed: u8,        // มีเครื่องรุ่นเก่าอยู่ในวงไหม
}

impl Fast {
    // จากรายการใน beacon: ความสามารถ n, สภาพวง n, ความสามารถ ac, สภาพวง ac
    fn new(channel: u8, can: &[u8], ring: &[u8], can_ac: Option<&[u8]>, ring_ac: Option<&[u8]>) -> Option<Fast> {
        if can.len() < 26 || ring.len() < 22 || ring[0] != channel {
            return None;
        }
        let bits = u16::from_le_bytes([can[0], can[1]]);
        let full = |b: u8| if b == 0 { None } else { Some(7 - b.leading_zeros() as u8) }; // MCS สูงสุดที่ติ๊กไว้
        let mut f = Fast {
            width: 20,
            best: [full(can[3]), full(can[4])],
            short: bits & 1 << 5 != 0,
            batch: can[2],
            mixed: ring[2] & 3,
            ..Fast::default()
        };
        f.best[0]?;
        // กว้างกว่า 20 MHz เฉพาะย่าน 5 GHz: ย่าน 2.4 มีที่แค่สามช่อง เพื่อนบ้านจะเดือดร้อน
        let second = ring[1] & 3;
        if channel > 14 && bits & 1 << 1 != 0 && ring[1] & 1 << 2 != 0 && (second == 1 || second == 3) {
            f.width = 40;
            f.place = if second == 1 { 0 } else { 4 };
            f.short = bits & 1 << 6 != 0;
        }
        if let (true, Some(can), Some(ring)) = (channel > 14, can_ac.filter(|c| c.len() >= 12), ring_ac.filter(|r| r.len() >= 5)) {
            f.ac = true;
            let bits = u32::from_le_bytes([can[0], can[1], can[2], can[3]]);
            let map = u16::from_le_bytes([can[4], can[5]]); // สายละสองบิต: 0 = ถึง 7, 1 = ถึง 8, 2 = ถึง 9, 3 = ไม่ได้
            f.best = [0, 2].map(|at| match map >> at & 3 {
                3 => None,
                n => Some(7 + n as u8),
            });
            f.best[0]?;
            f.batch_ac = (bits >> 23 & 7) as u8;
            // ช่วง 80 MHz มีสี่ช่อง กลางช่วงห่างจากช่องหลัก 2 หรือ 6
            let place = match channel as i32 - ring[1] as i32 {
                -6 => Some(1),
                -2 => Some(0),
                2 => Some(4),
                6 => Some(5),
                _ => None,
            };
            if let (40, 1, Some(place)) = (f.width, ring[0], place) {
                f.width = 80;
                f.place = place;
                f.short = bits & 1 << 5 != 0;
            }
        }
        Some(f)
    }

    // ใช้ได้ไม่กว้างเกินนี้ (การ์ดหรือกฎของช่องนี้ไม่ยอม)
    pub fn at_most(&mut self, width: u8) {
        if width < self.width {
            if self.width == 80 && width == 40 {
                // คู่ของช่องหลักอยู่ข้างบนหรือข้างล่าง
                self.place = if matches!(self.place, 1 | 4) { 0 } else { 4 };
            }
            self.width = width;
        }
    }
}

fn elements(mut rest: &[u8]) -> impl Iterator<Item = (u8, &[u8])> {
    core::iter::from_fn(move || {
        let (&kind, &length) = (rest.first()?, rest.get(1)?);
        let body = rest.get(2..2 + length as usize)?;
        rest = &rest[2 + length as usize..];
        Some((kind, body))
    })
}

impl Network {
    // เฟรม beacon หรือคำตอบของการถาม: หัว 24 ไบต์ + นาฬิกา 8 + ช่วงห่าง 2 + ความสามารถ 2 + รายการ (ชนิด, ยาว, เนื้อ)
    pub fn from_beacon(frame: &[u8], channel: u8, dbm: i32, heard: u32) -> Option<Network> {
        if !matches!(frame.first()?, 0x80 | 0x50) || frame.len() < 36 {
            return None;
        }
        let word = |at: usize| u16::from_le_bytes([frame[at], frame[at + 1]]);
        let mut n = Network {
            ssid: Vec::new(),
            bssid: frame[16..22].try_into().ok()?,
            channel,
            dbm,
            security: if word(34) & 0x10 != 0 { Security::Old } else { Security::Open },
            rsn: Vec::new(),
            rates: Vec::new(),
            interval: word(32),
            features: word(34),
            protect: false,
            dtim: (0, 0),
            clock: u64::from_le_bytes(frame[24..32].try_into().ok()?),
            heard,
            fast: None,
        };
        let (mut can, mut ring, mut can_ac, mut ring_ac, mut ranks) = (None, None, None, None, false);
        for (kind, body) in elements(&frame[36..]) {
            match kind {
                // เราเตอร์ที่ซ่อนชื่อส่งชื่อว่าง หรือศูนย์ล้วนเท่าความยาวจริง
                0 if body.iter().any(|&b| b != 0) => n.ssid = body[..body.len().min(32)].to_vec(),
                1 | 50 => n.rates.extend_from_slice(&body[..body.len().min(16)]),
                3 if body.len() == 1 => n.channel = body[0],
                5 if body.len() >= 2 => n.dtim = (body[0], body[1]),
                42 if !body.is_empty() => n.protect = body[0] & 2 != 0,
                48 if body.len() <= 64 => {
                    n.security = security(body);
                    n.rsn = body.to_vec();
                }
                45 => can = Some(body),
                61 if !body.is_empty() => {
                    n.channel = body[0];
                    ring = Some(body);
                }
                191 => can_ac = Some(body),
                192 => ring_ac = Some(body),
                221 if body.starts_with(&[0x00, 0x50, 0xF2, 2]) => ranks = true, // WMM: แยกลำดับความสำคัญ (ต้องมีจึงใช้ n/ac ได้)
                _ => {}
            }
        }
        // มาตรฐานห้ามใช้ความเร็วใหม่กับการเข้ารหัสแบบเก่า
        if let (Some(can), Some(ring), true, Security::Open | Security::Wpa2) = (can, ring, ranks, n.security) {
            n.fast = Fast::new(n.channel, can, ring, can_ac, ring_ac);
        }
        Some(n)
    }

    // ชื่อสำหรับแสดง: ใครก็ตั้งชื่ออะไรก็ได้ ตัวควบคุมจึงต้องตัดทิ้ง
    pub fn name(&self) -> String {
        show(&self.ssid)
    }
}

pub fn show(ssid: &[u8]) -> String {
    String::from_utf8_lossy(ssid).chars().filter(|c| !c.is_control()).collect()
}

// รายการ RSN: รุ่น 2 + รหัสกลุ่ม 4 + จำนวน + รหัสคู่ 4 x n + จำนวน + วิธีพิสูจน์ตัว 4 x n + ความสามารถ 2
fn security(b: &[u8]) -> Security {
    let ours = |at: usize| b.get(at..at + 4).filter(|k| k[..3] == [0x00, 0x0F, 0xAC]).map(|k| k[3]);
    let count = |at: usize| b.get(at..at + 2).map_or(0, |c| u16::from_le_bytes([c[0], c[1]]) as usize);
    let pairs = count(6).min(16);
    let at = 8 + 4 * pairs;
    let ways = count(at).min(16);
    let way = |k: u8| (0..ways).any(|i| ours(at + 2 + i * 4) == Some(k));
    let must_protect = b.get(at + 2 + ways * 4).is_some_and(|f| f & 0x40 != 0);
    if way(2) && !must_protect {
        // เราทำเฉพาะ AES ทั้งของคู่และของกลุ่ม
        return if ours(2) == Some(4) && (0..pairs).any(|i| ours(8 + i * 4) == Some(4)) { Security::Wpa2 } else { Security::Old };
    }
    if way(2) || way(6) || way(8) {
        Security::Wpa3
    } else if way(1) || way(5) {
        Security::Company
    } else {
        Security::Old
    }
}

// เครื่องเดิมได้ยินซ้ำ: เก็บค่าที่ชัดกว่า
pub fn remember(list: &mut Vec<Network>, mut n: Network) {
    if let Some(old) = list.iter_mut().find(|o| o.bssid == n.bssid) {
        n.dbm = old.dbm.max(n.dbm);
        if n.ssid.is_empty() {
            n.ssid = core::mem::take(&mut old.ssid);
        }
        *old = n;
    } else if list.len() < 256 {
        list.push(n);
    }
}

// ---------- เรียงเฟรมที่มาเป็นชุด ----------

const WINDOW: u16 = 64;
const PATIENCE: u64 = 10; // รอเฟรมที่ขาดนานสุดกี่ tick (100 ms)

// หนึ่งลำดับความสำคัญ (TID): เฟรมที่มาก่อนเวลารอที่นี่จนกว่าตัวที่ขาดจะมา หรือรอไม่ไหวแล้ว
struct Queue {
    next: u16, // เลขลำดับที่รออยู่ (12 บิต วนกลับ)
    held: Vec<(u16, Vec<u8>)>,
    since: u64, // เริ่มรอเมื่อไร
}

// b อยู่หลัง a กี่เลข
fn ahead(a: u16, b: u16) -> u16 {
    b.wrapping_sub(a) & 0xFFF
}

impl Queue {
    // ปล่อยทุกเฟรมที่เลขก่อน until แล้วต่อด้วยตัวที่เรียงกันพอดี
    fn release(&mut self, until: u16, out: &mut Vec<Vec<u8>>) {
        let limit = ahead(self.next, until);
        let next = self.next;
        self.held.sort_by_key(|h| ahead(next, h.0));
        let early = self.held.iter().take_while(|h| ahead(next, h.0) < limit).count();
        out.extend(self.held.drain(..early).map(|h| h.1));
        self.next = until;
        let mut ready = 0;
        while self.held.get(ready).is_some_and(|h| h.0 == self.next) {
            self.next = self.next + 1 & 0xFFF;
            ready += 1;
        }
        out.extend(self.held.drain(..ready).map(|h| h.1));
    }

    fn arrive(&mut self, number: u16, frame: &[u8], now: u64, out: &mut Vec<Vec<u8>>) {
        let far = ahead(self.next, number);
        if far >= 0x800 {
            return; // เลขเก่า: ได้ไปแล้ว หรือเลิกรอไปแล้ว
        }
        if far == 0 && self.held.is_empty() {
            self.next = number + 1 & 0xFFF;
            out.push(frame.to_vec());
            return;
        }
        if self.held.iter().any(|h| h.0 == number) {
            return;
        }
        if self.held.is_empty() {
            self.since = now;
        }
        self.held.push((number, frame.to_vec()));
        let before = self.next;
        // เกินหน้าต่าง: เราเตอร์เลิกส่งตัวเก่าแล้ว
        let until = if far >= WINDOW { number.wrapping_sub(WINDOW - 1) & 0xFFF } else { self.next };
        self.release(until, out);
        if self.next != before {
            self.since = now;
        }
    }

    // รอนานเกินไป: ข้ามตัวที่ขาด (ชั้น TCP จะขอใหม่เอง)
    fn tire(&mut self, now: u64, out: &mut Vec<Vec<u8>>) {
        if !self.held.is_empty() && now > self.since + PATIENCE {
            let next = self.next;
            if let Some(first) = self.held.iter().map(|h| h.0).min_by_key(|n| ahead(next, *n)) {
                self.release(first, out);
                self.since = now;
            }
        }
    }
}

// เราเตอร์ขอส่งเป็นชุด: ต้องบอกการ์ดก่อนแล้วค่อยตอบ (wifi.rs ทำ)
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Batch {
    Start { tid: u8, first: u16, window: u16, token: u8, policy: u16, timeout: u16 },
    Stop { tid: u8 },
}

// ---------- เราในฐานะสมาชิกของเครือข่าย ----------

// สิ่งที่เราขอ: AES ทั้งคู่และกลุ่ม พิสูจน์ตัวด้วยรหัสผ่าน (ต้องส่งเหมือนกันทุกไบต์ทั้งตอนขอเข้าร่วมและตอนจับมือ)
const OUR_RSN: [u8; 22] = [48, 20, 1, 0, 0, 0x0F, 0xAC, 4, 1, 0, 0, 0x0F, 0xAC, 4, 1, 0, 0, 0x0F, 0xAC, 2, 0, 0];

const LLC: [u8; 6] = [0xAA, 0xAA, 3, 0, 0, 0];
const EAPOL: [u8; 2] = [0x88, 0x8E];

// บิตใน "key information" ของข้อความจับมือ
const PAIRWISE: u16 = 1 << 3;
const INSTALL: u16 = 1 << 6;
const ACK: u16 = 1 << 7;
const SIGNED: u16 = 1 << 8;
const SECURE: u16 = 1 << 9;
const ERROR: u16 = 1 << 10;
const REQUEST: u16 = 1 << 11;
const SEALED: u16 = 1 << 12;
const VERSION: u16 = 2; // ลายเซ็น HMAC-SHA1 ซอง AES

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum News {
    Welcome,           // ขั้นที่ 1 ผ่าน
    Refused(u16),      // เราเตอร์ไม่รับ พร้อมรหัสเหตุผล
    Joined(u16),       // เข้าร่วมแล้ว ได้เลขประจำตัวนี้
    Ready,             // กุญแจพร้อม ส่งข้อมูลได้
    Left(u16),         // เราเตอร์ตัดเรา พร้อมเหตุผล
    Tampered,          // วิธีเข้ารหัสที่ประกาศกับที่เซ็นมาไม่ตรงกัน
}

#[derive(Default)]
pub struct Output {
    pub send: Vec<Vec<u8>>,    // เฟรมที่ต้องส่งออกอากาศทันที (ตามลำดับ)
    pub deliver: Vec<Vec<u8>>, // เฟรม Ethernet ที่ได้รับ
    pub batches: Vec<Batch>,
    pub news: Vec<News>,
}

pub struct Station {
    own: Mac,
    pub network: Network,
    ssid: Vec<u8>,
    master: Option<[u8; 32]>, // None = เครือข่ายเปิด
    nonce: [u8; 32],
    replay: Option<u64>,
    signing: Option<[u8; 32]>, // กุญแจเซ็น + กุญแจเปิดซอง ของรอบล่าสุด
    pair: Option<Cipher>,
    group: [Option<Cipher>; 4],
    pub joined: bool,
    pub ready: bool,
    queues: [Option<Queue>; 16],
    now: u64,
    pub asked: u32, // เราเตอร์ถามรหัสมากี่ครั้ง: ถามซ้ำทั้งที่ตอบแล้ว = รหัสผ่านน่าจะผิด
}

impl Station {
    // ssid = ชื่อที่จะขอเข้าร่วม (เครือข่ายที่ซ่อนชื่อ: ชื่อที่ผู้ใช้พิมพ์)
    pub fn new(own: Mac, network: Network, ssid: &[u8], master: Option<[u8; 32]>, nonce: [u8; 32]) -> Station {
        Station {
            own,
            network,
            ssid: ssid.to_vec(),
            master,
            nonce,
            replay: None,
            signing: None,
            pair: None,
            group: [None, None, None, None],
            joined: false,
            ready: false,
            queues: [const { None }; 16],
            now: 0,
            asked: 0,
        }
    }

    // ---------- ส่ง ----------

    fn manage(&self, kind: u8) -> Vec<u8> {
        let mut f = vec![kind, 0, 0, 0];
        f.extend_from_slice(&self.network.bssid);
        f.extend_from_slice(&self.own);
        f.extend_from_slice(&self.network.bssid);
        f.extend_from_slice(&[0, 0]);
        f
    }

    pub fn ask_to_talk(&self) -> Vec<u8> {
        let mut f = self.manage(0xB0);
        f.extend_from_slice(&[0, 0, 1, 0, 0, 0]);
        f
    }

    // ความเร็วที่ทั้งสองฝั่งรู้จัก
    pub fn rates(&self) -> Vec<u8> {
        const KNOWN: [u8; 12] = [2, 4, 11, 22, 12, 18, 24, 36, 48, 72, 96, 108];
        let mut out: Vec<u8> = Vec::new();
        for &r in self.network.rates.iter().filter(|&r| KNOWN.contains(&(r & 0x7F))) {
            if !out.iter().any(|o| o & 0x7F == r & 0x7F) && (self.network.channel <= 14 || r & 0x7F >= 12 && r & 0x7F != 22) {
                out.push(r);
            }
        }
        if out.is_empty() {
            out.extend_from_slice(&[0x8C, 18, 0x98, 36, 0xB0, 72, 96, 108]);
        }
        out
    }

    pub fn ask_to_join(&self) -> Vec<u8> {
        let mut f = self.manage(0x00);
        let mut features = 1u16;
        if self.master.is_some() {
            features |= 1 << 4;
        }
        if self.network.channel <= 14 {
            features |= self.network.features & (1 << 5 | 1 << 10);
        }
        f.extend_from_slice(&features.to_le_bytes());
        f.extend_from_slice(&[10, 0, 0, self.ssid.len() as u8]);
        f.extend_from_slice(&self.ssid);
        let rates = self.rates();
        let (first, more) = rates.split_at(rates.len().min(8));
        f.extend_from_slice(&[1, first.len() as u8]);
        f.extend_from_slice(first);
        if !more.is_empty() {
            f.extend_from_slice(&[50, more.len() as u8]);
            f.extend_from_slice(more);
        }
        if self.master.is_some() {
            f.extend_from_slice(&OUR_RSN);
        }
        if let Some(fast) = self.network.fast {
            // n: เว้นช่วงสั้นได้ ไม่ปิดเสาเพื่อประหยัดไฟ รับชุดได้ 64 KB สองสาย MCS 0-15
            let wide: u16 = if self.network.channel > 14 { 1 << 1 | 1 << 6 } else { 0 };
            f.extend_from_slice(&[45, 26]);
            f.extend_from_slice(&(wide | 0x0C | 1 << 5).to_le_bytes());
            f.extend_from_slice(&[3 | 5 << 2, 0xFF, 0xFF]);
            f.extend_from_slice(&[0; 21]);
            if fast.ac {
                // ac: เฟรมใหญ่สุด 3895 เว้นช่วงสั้นที่ 80 MHz ชุดละ 64 KB เสาคงที่ สองสาย MCS 0-9
                f.extend_from_slice(&[191, 12]);
                f.extend_from_slice(&(1u32 << 5 | 3 << 23 | 1 << 28 | 1 << 29).to_le_bytes());
                f.extend_from_slice(&[0xFA, 0xFF, 0, 0, 0xFA, 0xFF, 0, 0]);
            }
            f.extend_from_slice(&[221, 7, 0x00, 0x50, 0xF2, 2, 0, 1, 0]);
        }
        f
    }

    // คำตอบของการขอส่งเป็นชุด
    pub fn answer_batch(&mut self, b: Batch, accept: bool) -> Vec<u8> {
        let mut f = self.manage(0xD0);
        if let Batch::Start { tid, first, window, token, policy, timeout } = b {
            if accept {
                self.queues[tid as usize & 15] = Some(Queue { next: first, held: Vec::new(), since: self.now });
            }
            f.extend_from_slice(&[3, 1, token]);
            f.extend_from_slice(&(if accept { 0u16 } else { 37 }).to_le_bytes());
            // ในชุดห้ามมีเฟรมที่รวมหลายก้อน (บิต 0 = 0)
            f.extend_from_slice(&(policy & 2 | (tid as u16) << 2 | window << 6).to_le_bytes());
            f.extend_from_slice(&timeout.to_le_bytes());
        }
        f
    }

    // เวลาเดิน: เฟรมที่รอนานเกินไปปล่อยเลย
    pub fn clock(&mut self, now: u64, out: &mut Output) {
        self.now = now;
        let mut ready = Vec::new();
        self.queues.iter_mut().flatten().for_each(|q| q.tire(now, &mut ready));
        ready.iter().for_each(|f| self.received(f, true, out));
    }

    pub fn goodbye(&self) -> Vec<u8> {
        let mut f = self.manage(0xC0);
        f.extend_from_slice(&[3, 0]);
        f
    }

    // เฟรม Ethernet → เฟรม 802.11 (เข้ารหัสเมื่อ sealed)
    fn data(&mut self, to: &[u8], from: &[u8], kind: &[u8], body: &[u8], sealed: bool) -> Vec<u8> {
        let mut f = Vec::with_capacity(24 + CCMP + 8 + body.len() + MIC);
        // n/ac บังคับให้บอกลำดับความสำคัญ (QoS) ทุกเฟรม ยกเว้นข้อความจับมือที่ส่งแบบเดิมได้
        let ranked = self.network.fast.is_some() && kind != EAPOL;
        f.extend_from_slice(&[if ranked { 0x88 } else { 0x08 }, 0x01, 0, 0]);
        f.extend_from_slice(&self.network.bssid);
        f.extend_from_slice(from);
        f.extend_from_slice(to);
        f.extend_from_slice(&[0, 0]);
        if ranked {
            f.extend_from_slice(&[0, 0]);
        }
        match self.pair.as_mut().filter(|_| sealed) {
            Some(cipher) => {
                f[1] |= 0x40;
                let head = f.clone();
                cipher.seal(&head, 0, &[&LLC, kind, body], &mut f);
            }
            None => [&LLC, kind, body].iter().for_each(|p| f.extend_from_slice(p)),
        }
        f
    }

    // None = ยังส่งไม่ได้
    pub fn wrap(&mut self, ethernet: &[u8]) -> Option<Vec<u8>> {
        if !self.ready || ethernet.len() < 14 || ethernet.len() > 1514 {
            return None;
        }
        Some(self.data(&ethernet[..6], &ethernet[6..12], &ethernet[12..14], &ethernet[14..], self.master.is_some()))
    }

    // ---------- รับ ----------

    pub fn input(&mut self, f: &[u8], out: &mut Output) {
        if f.len() >= 20 && f[0] == 0x84 && f[4..10] == self.own && f[10..16] == self.network.bssid {
            // เราเตอร์เลิกส่งเฟรมเก่าของชุดนี้แล้ว (block ack request): เริ่มนับจากเลขนี้
            let (tid, first) = (f[17] >> 4, u16::from_le_bytes([f[18], f[19]]) >> 4);
            let mut ready = Vec::new();
            if let Some(q) = self.queues[tid as usize].as_mut().filter(|q| ahead(q.next, first) < 0x800) {
                q.release(first, &mut ready);
            }
            return ready.iter().for_each(|f| self.received(f, true, out));
        }
        if f.len() < 24 || f[0] & 3 != 0 || f[10..16] != self.network.bssid {
            return;
        }
        let (to_us, to_all) = (f[4..10] == self.own, f[4] & 1 != 0);
        if !(to_us || to_all) || f[1] & 0x04 != 0 || f[22] & 0xF != 0 {
            return; // ไม่ใช่ของเรา หรือเป็นชิ้นส่วนที่ถูกแบ่ง
        }
        match f[0] >> 2 & 3 {
            0 if f[1] & 0x40 == 0 => self.managed(f, to_us, out),
            2 if f[0] & 0x40 == 0 && f[1] & 3 == 2 => {
                let tid = if f[0] & 0x80 != 0 && f.len() >= 26 && to_us { f[24] as usize & 15 } else { 99 };
                match self.queues.get_mut(tid).and_then(|q| q.as_mut()) {
                    Some(q) => {
                        let mut ready = Vec::new();
                        q.arrive(u16::from_le_bytes([f[22], f[23]]) >> 4, f, self.now, &mut ready);
                        ready.iter().for_each(|f| self.received(f, true, out));
                    }
                    None => self.received(f, to_us, out),
                }
            }
            _ => {}
        }
    }

    fn managed(&mut self, f: &[u8], to_us: bool, out: &mut Output) {
        let word = |at: usize| f.get(at..at + 2).map(|w| u16::from_le_bytes([w[0], w[1]]));
        match f[0] {
            0xB0 if to_us && !self.joined && word(26) == Some(2) => out.news.push(match word(28) {
                Some(0) if word(24) == Some(0) => News::Welcome,
                why => News::Refused(why.unwrap_or(1)),
            }),
            0x10 | 0x30 if to_us && !self.joined => match (word(26), word(28)) {
                (Some(0), Some(id)) => {
                    self.joined = true;
                    out.news.push(News::Joined(id & 0x3FFF));
                    if self.master.is_none() {
                        self.ready = true;
                        out.news.push(News::Ready);
                    }
                }
                (why, _) => out.news.push(News::Refused(why.unwrap_or(1))),
            },
            0xD0 if to_us && self.joined && f.get(24) == Some(&3) => match (f.get(25), word(26)) {
                // ขอส่งเป็นชุด: เลขคำถาม, เงื่อนไข (นโยบาย, TID, ขนาด), หมดอายุ, เลขลำดับแรก
                (Some(0), _) if f.len() >= 33 => {
                    let at = |i: usize| u16::from_le_bytes([f[i], f[i + 1]]);
                    let (terms, timeout, first) = (at(27), at(29), at(31) >> 4);
                    let window = match terms >> 6 {
                        0 => WINDOW,
                        n => n.min(WINDOW),
                    };
                    out.batches.push(Batch::Start { tid: (terms >> 2 & 15) as u8, first, window, token: f[26], policy: terms, timeout });
                }
                // เลิกส่งเป็นชุด (เฉพาะชุดที่เราเตอร์เป็นคนส่ง)
                (Some(2), Some(terms)) if terms & 1 << 11 != 0 => {
                    let tid = (terms >> 12) as u8;
                    let mut ready = Vec::new();
                    if let Some(mut q) = self.queues[tid as usize].take() {
                        let end = q.next.wrapping_add(0x7FF) & 0xFFF;
                        q.release(end, &mut ready);
                        out.batches.push(Batch::Stop { tid });
                    }
                    ready.iter().for_each(|f| self.received(f, true, out));
                }
                _ => {}
            },
            0xC0 | 0xA0 => {
                self.joined = false;
                self.ready = false;
                out.news.push(News::Left(word(24).unwrap_or(1)));
            }
            _ => {}
        }
    }

    fn received(&mut self, f: &[u8], to_us: bool, out: &mut Output) {
        let head = head_length(f);
        let sealed = f[1] & 0x40 != 0;
        let several = head > 24 && f.len() > 24 && f[24] & 0x80 != 0; // หลายก้อนรวมในเฟรมเดียว (A-MSDU)
        if !self.joined || f.len() < head || f[16..22] == self.own || several && !(sealed && to_us && self.network.fast.is_some()) {
            return; // หรือเสียงสะท้อนของตัวเอง
        }
        let body = if sealed {
            // ถึงเราคนเดียวต้องใช้กุญแจคู่ ถึงทุกคนต้องใช้กุญแจกลุ่ม ห้ามสลับ
            let Some(&slot) = f.get(head + 3) else { return };
            let slot = slot as usize >> 6;
            let cipher = if to_us { self.pair.as_mut().filter(|_| slot == 0) } else { self.group[slot].as_mut() };
            match cipher.and_then(|c| c.open(f)) {
                Some(b) => b,
                None => return,
            }
        } else {
            f[head..].to_vec()
        };
        if several {
            return self.unpack(&body, out);
        }
        if body.len() < 8 || body[..6] != LLC {
            return;
        }
        if body[6..8] == EAPOL {
            if to_us && self.master.is_some() {
                self.handshake(&body[8..], sealed, out);
            }
            return;
        }
        if !self.ready || !sealed && self.master.is_some() {
            return;
        }
        let mut e = Vec::with_capacity(body.len() + 6);
        e.extend_from_slice(&f[4..10]);
        e.extend_from_slice(&f[16..22]);
        e.extend_from_slice(&body[6..]);
        out.deliver.push(e);
    }

    // เฟรมที่รวมหลายก้อน: (ถึง 6, จาก 6, ยาว 2, เนื้อ) เติมให้หาร 4 ลงตัว ต่อกัน
    fn unpack(&mut self, body: &[u8], out: &mut Output) {
        // บิตที่บอกว่า "รวมหลายก้อน" ไม่อยู่ในลายเซ็น: คนกลางทางพลิกได้ เฟรมธรรมดาที่ถูกพลิกจะขึ้นต้นด้วยหัว LLC ตรงที่ควรเป็นที่อยู่
        if !self.ready || body.starts_with(&LLC) {
            return;
        }
        let mut rest = body;
        while rest.len() >= 14 {
            let length = u16::from_be_bytes([rest[12], rest[13]]) as usize;
            let Some(inside) = rest.get(14..14 + length) else { return };
            let fits = rest[..6] == self.own || rest[0] & 1 != 0;
            if fits && rest[6..12] != self.own && inside.len() >= 8 && inside[..6] == LLC && inside[6..8] != EAPOL {
                let mut e = Vec::with_capacity(length + 6);
                e.extend_from_slice(&rest[..12]);
                e.extend_from_slice(&inside[6..]);
                out.deliver.push(e);
            }
            rest = rest.get((14 + length).next_multiple_of(4)..).unwrap_or(&[]);
        }
    }

    // ---------- จับมือ ----------

    // ข้อความ: หัว 802.1X 4 ไบต์ + ชนิด 1 + ข้อมูล 2 + ยาว 2 + ลำดับ 8 + เลขสุ่ม 32 + iv 16 + เลขเฟรมกลุ่ม 8 + 8 + MIC 16 + ยาว 2 + เนื้อ
    fn handshake(&mut self, m: &[u8], sealed: bool, out: &mut Output) {
        let Some(master) = self.master else { return };
        if m.len() < 99 || m[1] != 3 || m[4] != 2 {
            return;
        }
        let m = &m[..m.len().min(4 + u16::from_be_bytes([m[2], m[3]]) as usize)];
        if m.len() < 99 {
            return;
        }
        let info = u16::from_be_bytes([m[5], m[6]]);
        let Some(data) = m.get(99..99 + u16::from_be_bytes([m[97], m[98]]) as usize) else { return };
        if info & 7 != VERSION || info & ACK == 0 || info & (ERROR | REQUEST) != 0 {
            return;
        }
        let count = u64::from_be_bytes(m[9..17].try_into().unwrap_or([0; 8]));
        if self.replay.is_some_and(|r| count <= r) {
            return;
        }
        let theirs: [u8; 32] = m[17..49].try_into().unwrap_or([0; 32]);
        if info & PAIRWISE != 0 && info & SIGNED == 0 {
            // ข้อความที่ 1: เลขสุ่มของเราเตอร์ (ยังไม่มีลายเซ็น ใครก็ปลอมได้ จึงยังไม่เชื่ออะไรทั้งนั้น แค่ตอบ)
            let keys = session_keys(&master, &self.own, &self.network.bssid, &self.nonce, &theirs);
            let nonce = self.nonce;
            let reply = answer(m, VERSION | PAIRWISE | SIGNED, &nonce, &OUR_RSN, &keys[..16]);
            out.send.push(self.eapol(&reply, sealed));
            self.asked += 1;
            return;
        }
        if info & SIGNED == 0 || info & (SECURE | SEALED) != SECURE | SEALED {
            return;
        }
        // จากตรงนี้ต้องมีลายเซ็นที่ถูกต้อง
        let first = info & PAIRWISE != 0;
        let keys = if first { Some(session_keys(&master, &self.own, &self.network.bssid, &self.nonce, &theirs)) } else { None };
        let signing: [u8; 32] = match (&keys, self.signing) {
            (Some(k), _) => k[..32].try_into().unwrap_or([0; 32]),
            (None, Some(s)) => s,
            _ => return,
        };
        let mut blank = m.to_vec();
        blank[81..97].fill(0);
        if !same(&Hmac::new(&signing[..16]).sign(&[&blank])[..16], &m[81..97]) {
            return;
        }
        let Some(inside) = unwrap_key(signing[16..].try_into().unwrap_or(&[0; 16]), data) else { return };
        self.replay = Some(count);
        let mut group = None;
        let mut rsn = None;
        for (kind, body) in elements(&inside) {
            match (kind, body) {
                (48, _) if rsn.is_none() => rsn = Some(body),
                (0xDD, [0x00, 0x0F, 0xAC, 1, slot, _, key @ ..]) if key.len() == 16 => group = Some((*slot as usize & 3, key)),
                _ => {}
            }
        }
        if first {
            if info & INSTALL == 0 {
                return;
            }
            // เราเตอร์เซ็นรับรองวิธีเข้ารหัสที่มันประกาศ: ไม่ตรงกับที่ได้ยิน = มีคนแก้ beacon ระหว่างทาง
            if rsn != Some(&self.network.rsn[..]) {
                out.news.push(News::Tampered);
                return;
            }
        }
        let Some((slot, key)) = group else { return };
        // ตอบก่อนเปลี่ยนกุญแจ: อีกฝั่งยังใช้ของเดิมอยู่จนกว่าจะได้คำตอบนี้
        let reply = answer(m, VERSION | info & PAIRWISE | SIGNED | SECURE, &[0; 32], &[], &signing[..16]);
        out.send.push(self.eapol(&reply, sealed));
        let key: [u8; 16] = key.try_into().unwrap_or([0; 16]);
        let already = u64::from_le_bytes([m[65], m[66], m[67], m[68], m[69], m[70], 0, 0]);
        if !self.group[slot].as_ref().is_some_and(|c| same(&c.key, &key)) {
            self.group[slot] = Some(Cipher::new(&key, already));
        }
        if let Some(k) = keys {
            self.signing = Some(signing);
            let key: [u8; 16] = k[32..].try_into().unwrap_or([0; 16]);
            if !self.pair.as_ref().is_some_and(|c| same(&c.key, &key)) {
                self.pair = Some(Cipher::new(&key, 0));
            }
            if !self.ready {
                self.ready = true;
                out.news.push(News::Ready);
            }
        }
    }

    // ตอบแบบเดียวกับที่ถามมา: ถามแบบไม่เข้ารหัส = อีกฝั่งยังไม่มีกุญแจ
    fn eapol(&mut self, message: &[u8], sealed: bool) -> Vec<u8> {
        let (to, from) = (self.network.bssid, self.own);
        self.data(&to, &from, &EAPOL, message, sealed)
    }
}

// ข้อความตอบ: ลำดับเดียวกับที่ถาม + ลายเซ็น
fn answer(question: &[u8], info: u16, nonce: &[u8; 32], data: &[u8], signing: &[u8]) -> Vec<u8> {
    let mut m = vec![0u8; 99];
    m[0] = question[0].min(2);
    m[1] = 3;
    m[2..4].copy_from_slice(&(95 + data.len() as u16).to_be_bytes());
    m[4] = 2;
    m[5..7].copy_from_slice(&info.to_be_bytes());
    m[9..17].copy_from_slice(&question[9..17]);
    m[17..49].copy_from_slice(nonce);
    m[97..99].copy_from_slice(&(data.len() as u16).to_be_bytes());
    m.extend_from_slice(data);
    let mic = Hmac::new(signing).sign(&[&m]);
    m[81..97].copy_from_slice(&mic[..16]);
    m
}

// ---------- ตรวจสูตรกับตัวอย่างที่รู้คำตอบ (ตอนบูตก่อนใช้การ์ด และใน tools/wifitest) ----------

pub fn self_test() -> bool {
    let hex = |s: &str| -> Vec<u8> { (0..s.len()).step_by(2).filter_map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect() };
    let master = master_key("password", b"IEEE").is_some_and(|k| k[..] == hex("f42c6fc52df0ebef9ebb4b90b38a5f902e83fe1b135a70e23aed762e9710a12e"));
    let wrapped = hex("1fa68b0a8112b447aef34bd8fb5a7b829d3e862371d2cfe5");
    let kek: [u8; 16] = core::array::from_fn(|i| i as u8);
    let envelope = unwrap_key(&kek, &wrapped).is_some_and(|k| k == hex("00112233445566778899aabbccddeeff"));
    // ตัวอย่าง CCMP ในภาคผนวกของมาตรฐาน 802.11
    let key: [u8; 16] = hex("c97c1f67ce371185514a8a19f2bdd52f").try_into().unwrap_or([0; 16]);
    let head = hex("0848c32c0fd2e128a57c5030f1844408abaea5b8fcba8033");
    let plain = hex("f8ba1a55d02f85ae967bb62fb6cda8eb7e78a050");
    let mut cipher = Cipher::new(&key, 0);
    cipher.sent = 0xB503_9776_E70C - 1;
    let mut frame = head.clone();
    cipher.seal(&head, 0, &[&plain], &mut frame);
    let sealed = frame[32..] == hex("f3d0a2fe9a3dbf2342a643e43246e80c3c04d01978 45ce0b16f97623".replace(' ', "").as_str())[..];
    master && envelope && sealed && cipher.open(&frame).is_some_and(|p| p == plain) && cipher.open(&frame).is_none()
}
