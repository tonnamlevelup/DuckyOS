// ทดสอบ src/wlan.rs: (1) ค่าตัวอย่างของมาตรฐาน (2) คุยกับเราเตอร์ใน ap.py ซึ่งเขียนแยกกันคนละภาษา ใช้ตัวเข้ารหัสของ Windows
//   cargo run --release              ตัวอย่างมาตรฐาน + เฟรมมั่ว
//   python ap.py                     จับมือทั้งชุด (เรียกโปรแกรมนี้เอง)
extern crate alloc;
#[path = "../../../src/wlan.rs"]
#[allow(dead_code)]
mod wlan;
#[path = "../../../src/wifi_speed.rs"]
mod wifi_speed;
use std::io::{BufRead, Write};
use wlan::*;

fn unhex(s: &str) -> Vec<u8> {
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|b| format!("{:02x}", b)).collect()
}

fn talk() {
    let mut station: Option<Station> = None;
    let mut asked = None;
    for line in std::io::stdin().lock().lines() {
        let line = line.unwrap();
        let words: Vec<&str> = line.split(' ').collect();
        let mut out = Output::default();
        match words[0] {
            // new OWN BEACON SSID PASSWORD NONCE
            "new" => {
                let n = Network::from_beacon(&unhex(words[2]), 6, -50, 0).unwrap();
                println!("fast {:?}", n.fast);
                println!("network {:?} ch {} rates {}", n.security, n.channel, hex(&n.rates));
                let ssid = unhex(words[3]);
                let master = if words[4] == "-" { None } else { Some(master_key(words[4], &ssid).unwrap()) };
                station = Some(Station::new(unhex(words[1]).try_into().unwrap(), n, &ssid, master, unhex(words[5]).try_into().unwrap()));
            }
            "talk" => out.send.push(station.as_ref().unwrap().ask_to_talk()),
            "join" => out.send.push(station.as_ref().unwrap().ask_to_join()),
            "clock" => station.as_mut().unwrap().clock(words[1].parse().unwrap(), &mut out),
            "accept" => out.send.push(station.as_mut().unwrap().answer_batch(asked.unwrap(), true)),
            "refuse" => out.send.push(station.as_mut().unwrap().answer_batch(asked.unwrap(), false)),
            "bye" => out.send.push(station.as_ref().unwrap().goodbye()),
            "in" => station.as_mut().unwrap().input(&unhex(words[1]), &mut out),
            "out" => match station.as_mut().unwrap().wrap(&unhex(words[1])) {
                Some(f) => out.send.push(f),
                None => println!("closed"),
            },
            _ => panic!(),
        }
        for b in &out.batches {
            asked = Some(*b);
            println!("batch {:?}", b);
        }
        out.send.iter().for_each(|f| println!("send {}", hex(f)));
        out.deliver.iter().for_each(|f| println!("got {}", hex(f)));
        out.news.iter().for_each(|n| println!("news {:?}", n));
        println!(".");
        std::io::stdout().flush().unwrap();
    }
}

// ตารางความเร็วเทียบกับตัวเลขในมาตรฐาน 802.11n/ac และทุกแบบที่เราเตอร์ประกาศได้
fn speeds() {
    use wifi_speed::*;
    for (width, streams, mcs, short, mbps10) in [
        (20, 1, 0, false, 65), (20, 1, 7, false, 650), (20, 1, 7, true, 722), (20, 2, 7, true, 1444), (20, 2, 8, true, 1733), (40, 1, 7, true, 1500),
        (40, 2, 7, true, 3000), (40, 2, 9, true, 4000), (80, 1, 0, false, 292), (80, 1, 9, true, 4333), (80, 2, 7, true, 6500), (80, 2, 9, true, 8666), (80, 2, 9, false, 7800),
    ] {
        assert_eq!(speed_of(width, streams, mcs, short), mbps10, "{width} MHz, {streams} stream(s), MCS {mcs}, short {short}");
    }
    let mut all = 0;
    for (width, ac) in [(20, false), (40, false), (20, true), (40, true), (80, true)] {
        for top in if ac { 7..=9u8 } else { 0..=7 } {
            for second in [None, Some(top)] {
                for short in [false, true] {
                    let f = Fast { width, ac, short, best: [Some(top), second], ..Fast::default() };
                    let steps = ladder(&f);
                    assert!(steps.first() == Some(&(1, 0)));
                    assert!(steps.windows(2).all(|w| speed_of(width, w[0].0, w[0].1, false) < speed_of(width, w[1].0, w[1].1, false)));
                    for &s in &steps {
                        let (list, single) = rate_list(&f, s, SPEEDS[0]);
                        assert!(list[15] == SPEEDS[0] | ANTENNA && (single > 0) == (s.0 == 2) && single < 16);
                        for r in list {
                            // แบบใหม่บอกชนิดเดียว ความกว้างไม่เกินที่ตกลงกัน และมีเสาส่งเสมอ
                            let new = r & (1 << 26 | 1 << 8);
                            assert!(r & 3 << 14 != 0 && (new == 0 || new == if ac { 1 << 26 } else { 1 << 8 }) && r >> 11 & 3 <= wide_code(width));
                            assert!(!ac || new == 0 || r & 0xF <= top as u32);
                        }
                        all += 1;
                    }
                }
            }
        }
    }
    let f = Fast { width: 80, ac: true, best: [Some(9), Some(9)], short: true, ..Fast::default() };
    assert_eq!(ladder(&f).last(), Some(&(2, 9)));
    let (list, single) = rate_list(&f, (2, 9), SPEEDS[0]);
    assert_eq!((list[0], list[4], single), (1 << 26 | 0x19 | 3 << 14 | 1 << 30 | 2 << 11 | 1 << 13, 1 << 26 | 0x18 | 3 << 14, 14));
    println!("speeds OK, {} retry lists", all);
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("talk") {
        return talk();
    }
    assert!(self_test(), "a known answer is wrong");
    speeds();
    let k = master_key("ThisIsAPassword", b"ThisIsASSID").unwrap();
    assert_eq!(hex(&k), "0dc0d6eb90555ed6419756b9a15ec3e3209b63df707dd508d14581f8982721af");
    assert!(master_key("short", b"x").is_none() && master_key("ไทยไทยไทย", b"x").is_none());
    // เฟรมมั่ว: ห้าม panic ห้ามได้ข้อมูลหรือกุญแจ
    let mut seed = 0x1234_5678_9ABC_DEFu64;
    let mut random = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let own = [2, 1, 1, 1, 1, 1];
    let bssid = [2, 9, 9, 9, 9, 9];
    let mut beacon = vec![0x80, 0, 0, 0, 255, 255, 255, 255, 255, 255];
    beacon.extend(bssid);
    beacon.extend(bssid);
    beacon.extend([0, 0]);
    beacon.extend([0; 8]);
    beacon.extend([100, 0, 0x11, 4, 0, 1, b'x', 48, 20, 1, 0, 0, 15, 172, 4, 1, 0, 0, 15, 172, 4, 1, 0, 0, 15, 172, 2, 0, 0]);
    // เครือข่ายแบบ n/ac: ให้เฟรมมั่ววิ่งผ่านการเรียงชุดด้วย
    let mut faster = beacon.clone();
    faster[33] = 0; // ช่วงห่าง 100
    faster.extend([221, 7, 0, 0x50, 0xF2, 2, 0, 1, 0, 45, 26, 0x6E, 0, 3 | 5 << 2, 0xFF, 0xFF]);
    faster.extend([0; 21]);
    faster.extend([61, 22, 36, 5]);
    faster.extend([0; 20]);
    faster.extend([191, 12, 0x20, 0, 0x80, 1, 0xFA, 0xFF, 0, 0, 0xFA, 0xFF, 0, 0, 192, 5, 1, 42, 0, 0, 0]);
    let fast = Network::from_beacon(&faster, 36, -40, 0).unwrap().fast.unwrap();
    assert_eq!((fast.width, fast.place, fast.ac, fast.best, fast.short), (80, 1, true, [Some(9), Some(9)], true));
    let mut less = fast;
    less.at_most(40);
    assert_eq!((less.width, less.place), (40, 0));
    let mut heard = Vec::new();
    let start = std::time::Instant::now();
    let mut rounds = 0u64;
    while start.elapsed().as_secs() < 5 {
        let mut b = if random() % 2 == 0 { beacon.clone() } else { faster.clone() };
        for _ in 0..random() % 6 {
            let at = random() as usize % b.len();
            b[at] = random() as u8;
        }
        b.truncate(b.len() - random() as usize % 8);
        if let Some(n) = Network::from_beacon(&b, 1, -40, 0) {
            let _ = n.name();
            remember(&mut heard, n);
        }
        let n = Network::from_beacon(if random() % 2 == 0 { &beacon } else { &faster }, 1, -40, 0).unwrap();
        assert_eq!(n.security, Security::Wpa2);
        let mut s = Station::new(own, n, b"x", Some(k), [7; 32]);
        s.joined = random() % 4 != 0;
        for tid in 0..8 {
            s.answer_batch(Batch::Start { tid, first: random() as u16 & 0xFFF, window: 64, token: 1, policy: 2, timeout: 0 }, random() % 2 == 0);
        }
        for turn in 0..50 {
            let mut f: Vec<u8> = (0..random() % 220).map(|_| random() as u8).collect();
            if f.len() >= 24 {
                f[0] = [0x08, 0x88, 0x88, 0xB0, 0x10, 0xD0, 0x84, 0xC0][random() as usize % 8];
                f[1] = [2, 2, 0x42, 0][random() as usize % 4];
                f[4..10].copy_from_slice(if random() % 4 == 0 { &[255; 6] } else { &own });
                f[10..16].copy_from_slice(&bssid);
                f[22] = 0;
            }
            if f.len() > 40 && random() % 2 == 0 {
                f[24..32].copy_from_slice(&[0xAA, 0xAA, 3, 0, 0, 0, 0x88, 0x8E]);
                let l = f.len() - 36;
                f[32..37].copy_from_slice(&[2, 3, 0, l as u8, 2]);
                if f.len() > 135 {
                    f[37..39].copy_from_slice(&[[0u8, 0x8A], [0x13, 0xCA], [0x13, 0x82]][random() as usize % 3]);
                    f[129] = 0;
                }
            }
            let mut out = Output::default();
            if f.len() > 40 && f[0] == 0xD0 {
                f[1] = 0;
                (f[24], f[25]) = (3, [0, 2, 1][random() as usize % 3]);
            }
            s.input(&f, &mut out);
            s.clock(turn, &mut out);
            assert!(out.deliver.is_empty() && !out.news.contains(&News::Ready));
            rounds += 1;
        }
    }
    // ความเร็วของ AES ทางเดียว
    let mut open = Station::new(own, Network::from_beacon(&beacon, 1, -40, 0).unwrap(), b"x", None, [0; 32]);
    open.ready = true;
    assert!(open.wrap(&[0; 1514]).is_some());
    println!("known answers OK, {} random frames OK, {} networks", rounds, heard.len());
}
