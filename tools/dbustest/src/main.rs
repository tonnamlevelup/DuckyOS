// ทดสอบ src/dbus_wire.rs บน Windows: cd tools/dbustest; cargo run --release
extern crate alloc;
#[allow(dead_code)]
#[path = "../../../src/dbus_wire.rs"]
mod dbus_wire;
use dbus_wire::*;

// ข้อความ Hello จริงที่ libdbus ส่ง (จากสเปก + ไบต์ที่เรียงเอง)
fn hello() -> Vec<u8> {
    let mut b = vec![b'l', 1, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0];
    for (code, sig, text) in [(1u8, b'o', "/org/freedesktop/DBus"), (6, b's', "org.freedesktop.DBus"), (2, b's', "org.freedesktop.DBus"), (3, b's', "Hello")] {
        while b.len() % 8 != 0 {
            b.push(0);
        }
        b.extend([code, 1, sig, 0]);
        b.extend((text.len() as u32).to_le_bytes());
        b.extend(text.as_bytes());
        b.push(0);
    }
    let head = (b.len() - 16) as u32;
    b[12..16].copy_from_slice(&head.to_le_bytes());
    while b.len() % 8 != 0 {
        b.push(0);
    }
    b
}

fn notify() -> Vec<u8> {
    let mut w = Writer::new();
    w.text("app");
    w.u32(0);
    w.text("");
    w.text("title");
    w.text("body");
    w.texts(["default", "Open"].into_iter());
    w.list(8, |w| {
        w.align(8);
        w.text("urgency");
        w.signature("y");
        w.b.push(2);
        w.align(8);
        w.text("image-data");
        w.signature("(iiibiiay)");
        w.align(8);
        for v in [1, 1, 4, 1, 8, 4] {
            w.u32(v);
        }
        w.list(1, |w| w.b.extend([1, 2, 3, 4]));
    });
    w.u32(5000);
    Message { kind: CALL, serial: 7, path: "/a", interface: "a.b", member: "Notify", to: "c.d", signature: "susssasa{sv}i", body: &w.b, ..Message::default() }.build()
}

fn walk(b: &[u8]) {
    let _ = length(b);
    if let Ok(m) = Message::parse(b) {
        let (mut r, mut sig) = (m.reader(), m.signature.as_bytes());
        while !sig.is_empty() {
            match r.skip_one(sig, 0) {
                Ok(rest) => sig = rest,
                Err(_) => break,
            }
        }
        for n in 0..4 {
            m.arg(n);
        }
        if let Ok(rule) = Rule::parse(m.member) {
            rule.fits(&m);
        }
        let again = m.build();
        assert_eq!(Message::parse(&again).unwrap(), m);
    }
}

fn main() {
    let h = hello();
    let m = Message::parse(&h).unwrap();
    assert_eq!((m.kind, m.serial, m.member, m.to, m.path), (CALL, 1, "Hello", "org.freedesktop.DBus", "/org/freedesktop/DBus"));
    let n = notify();
    let m = Message::parse(&n).unwrap();
    let mut r = m.reader();
    let mut sig = m.signature.as_bytes();
    while !sig.is_empty() {
        sig = r.skip_one(sig, 0).unwrap();
    }
    assert_eq!(r.at, m.body.len());

    let mut w = Writer::new();
    w.text("org.x.Y");
    let s = Message { kind: SIGNAL, serial: 1, path: "/org/x/y", interface: "i.f", member: "M", signature: "s", body: &w.b, ..Message::default() };
    for (rule, fits) in [
        ("", true),
        ("type='signal',interface='i.f',member='M'", true),
        ("type='method_call'", false),
        ("path_namespace='/org/x'", true),
        ("path_namespace='/org/xx'", false),
        ("arg0='org.x.Y', path='/org/x/y'", true),
        ("arg0='org.x'", false),
        ("arg0namespace='org.x'", true),
        ("arg1='z'", false),
        ("type=signal,member=M", true),
    ] {
        assert_eq!(Rule::parse(rule).unwrap().fits(&s), fits, "{rule}");
    }
    for bad in ["type", "type='x'", "arg99='a'", "member='M", "foo='1'"] {
        assert!(Rule::parse(bad).is_err(), "{bad}");
    }
    // ชนิดซ้อนลึก ๆ ต้องไม่กิน stack จนล่ม
    let deep = "a".repeat(200);
    assert!(Reader { b: &[0; 64], at: 0 }.skip_one(deep.as_bytes(), 0).is_err());

    let mut seed = 0x1234_5678_9ABC_DEFu64;
    let mut random = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed as usize
    };
    let count = 3_000_000;
    for i in 0..count {
        let mut b = if i % 2 == 0 { h.clone() } else { n.clone() };
        for _ in 0..1 + random() % 4 {
            let at = random() % b.len();
            b[at] = if random() % 2 == 0 { random() as u8 } else { b"ysavog({})\0\x01\x04"[random() % 13] };
        }
        if random() % 8 == 0 {
            b.truncate(random() % b.len());
        }
        walk(&b);
    }
    println!("dbus: all good, {count} broken messages");
}
