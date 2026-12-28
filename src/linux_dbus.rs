// linux_dbus.rs — D-Bus ของผู้ใช้แต่ละคน (session bus) และบริการแจ้งเตือน (ส่วนหนึ่งของ linux.rs)
//
// แนวคิด OS:
// - บน Linux โปรแกรมหาและเรียกกันเองผ่านคนกลางหนึ่งตัว: ทุกโปรแกรมต่อสายมาที่นี่ ได้ชื่อประจำสาย (":1.5")
//   และขอชื่อที่คนอื่นรู้จักได้ ("org.xfce.mousepad") ข้อความระบุแค่ชื่อปลายทาง คนกลางส่งต่อให้
// - บน Linux จริงคนกลางคือโปรแกรม dbus-daemon ที่นี่เป็นงานของเคอร์เนล ("dbus") รูปแบบเดียวกับ linux_wayland.rs:
//   ไม่มีใครต่ออยู่ = ไม่มีงานนี้
// - "org.freedesktop.Notifications" เป็นของเราเอง: โปรแกรมส่ง Notify มา เรากลายเป็นการ์ดบน desktop (notify.rs)
//
// ความปลอดภัย: ผู้ใช้คนละคนไม่เห็นกัน (ทุกการค้นดู uid), ผิดกติกา = ตัดสาย, ชื่อผู้ส่งเราเป็นคนเติมเสมอ,
//   มีเพดานทุกอย่าง, ข้อความในการ์ดตัดตัวควบคุมกับแท็กทิ้ง
//
// ยังไม่มี: ส่ง fd ข้ามโปรแกรม (บอกตั้งแต่ตอนทักทายว่าทำไม่ได้), เปิดบริการให้เองเมื่อมีคนเรียก (service activation)

use super::unix::{Local, Who};
use super::*;
use crate::dbus_wire::{self as wire, Message, Reader, Res, Rule, Writer, CALL, ERROR, NO_REPLY, REPLY, SIGNAL};
use crate::notify::{self, Note, Outcome};
use core::sync::atomic::AtomicBool;

pub const FILE: &str = "bus";
const BUS: &str = "org.freedesktop.DBus";
const BUS_PATH: &str = "/org/freedesktop/DBus";
const NOTES: &str = "org.freedesktop.Notifications";
const NOTES_LINE: &str = ":1.0"; // ชื่อประจำสายของบริการแจ้งเตือน: ผู้ส่งต้องเป็นชื่อแบบนี้เสมอ ไม่งั้น GLib (Discord ใช้) ทิ้งข่าวของเรา
const NOTES_PATH: &str = "/org/freedesktop/Notifications";
const GUID: &str = "6475636b796f732d6475636b796f7301"; // เลขประจำ bus (รูปแบบบังคับ 32 หลัก)
const MOST_PEERS: usize = 128;
const MOST_NAMES: usize = 64;
const MOST_RULES: usize = 1000;

static RUNNING: AtomicBool = AtomicBool::new(false);
static DOORS: SpinLock<Vec<(u32, Arc<Local>)>> = SpinLock::new(Vec::new());

pub fn add_door(uid: u32, door: Arc<Local>) {
    let mut doors = DOORS.lock();
    doors.retain(|d| d.0 != uid);
    doors.push((uid, door));
}

pub fn wake() {
    if !RUNNING.swap(true, Ordering::SeqCst) {
        let _root = tasks::AsUser::root();
        match tasks::spawn("dbus", false, serve) {
            Some(id) => tasks::release(id),
            None => RUNNING.store(false, Ordering::SeqCst),
        }
    }
    tasks::ring(notify::bell());
}

struct Peer {
    socket: Arc<Local>,
    who: Who,
    id: u32,
    inbox: Vec<u8>,
    begun: bool, // ทักทายเสร็จแล้ว จากนี้เป็นข้อความ
    named: bool, // เรียก Hello แล้ว
    rules: Vec<(String, Rule)>,
    dead: bool,
}

struct Name {
    name: String,
    uid: u32,
    owners: Vec<(u32, u32)>, // (สาย, ธง) ตัวแรก = เจ้าของ ที่เหลือรอคิว
}

struct Bus {
    peers: Vec<Peer>,
    names: Vec<Name>,
    next_peer: u32,
    next_note: u32,
    serial: u32,
}

fn serve() -> String {
    let mut bus = Bus { peers: Vec::new(), names: Vec::new(), next_peer: 1, next_note: 1, serial: 1 };
    let mut quiet = ticks();
    loop {
        let seen = tasks::event_count();
        let doors: Vec<(u32, Arc<Local>)> = DOORS.lock().clone();
        for (uid, door) in &doors {
            while let Some((socket, who)) = door.visitor() {
                if bus.peers.len() < MOST_PEERS && who.uid == *uid && wayland::may_enter(who) {
                    bus.peers.push(Peer { socket, who, id: bus.next_peer, inbox: Vec::new(), begun: false, named: false, rules: Vec::new(), dead: false });
                    bus.next_peer += 1;
                } else {
                    socket.close();
                }
            }
        }
        for i in 0..bus.peers.len() {
            bus.listen(i);
        }
        for (from, id, outcome) in notify::answers() {
            bus.tell_outcome(from, id, outcome);
        }
        while let Some(i) = bus.peers.iter().position(|p| p.dead) {
            bus.hang_up(i);
        }
        if !bus.peers.is_empty() {
            quiet = ticks();
        } else if ticks() > quiet + 200 {
            RUNNING.store(false, Ordering::SeqCst);
            if !doors.iter().any(|d| d.1.has_visitor()) || RUNNING.swap(true, Ordering::SeqCst) {
                return String::new();
            }
        }
        let bells = bus.peers.iter().map(|p| p.socket.came()).chain(doors.iter().map(|d| d.1.came())).fold(notify::bell(), tasks::both);
        tasks::wait_on(seen, u64::MAX, bells);
    }
}

fn unique(id: u32) -> String {
    format!(":1.{}", id)
}

impl Bus {
    // ---------- รับ ----------

    fn listen(&mut self, i: usize) {
        let p = &mut self.peers[i];
        let (data, fds, ended) = p.socket.take_all();
        close_all(fds.into_iter().map(Some).collect());
        p.inbox.extend_from_slice(&data);
        if p.inbox.len() > 2 * wire::MOST {
            p.dead = true;
        }
        if !p.begun && !p.dead {
            greet(p);
        }
        let inbox = core::mem::take(&mut self.peers[i].inbox);
        let mut at = 0;
        while self.peers[i].begun && !self.peers[i].dead {
            match wire::length(&inbox[at..]) {
                Ok(Some(n)) if inbox.len() - at >= n => {
                    if let Err(why) = Message::parse(&inbox[at..at + n]).and_then(|m| self.receive(i, m)) {
                        serial_println!("dbus: program {} broke the rules: {}", self.peers[i].who.pid, why);
                        self.peers[i].dead = true;
                    }
                    at += n;
                }
                Ok(_) => break,
                Err(_) => self.peers[i].dead = true,
            }
        }
        self.peers[i].inbox = inbox[at..].to_vec();
        self.peers[i].dead |= ended;
    }

    fn receive(&mut self, i: usize, m: Message) -> Res<()> {
        if m.fds != 0 {
            return Err("file descriptors were refused");
        }
        let hello = m.kind == CALL && m.to == BUS && m.member == "Hello";
        if self.peers[i].named == hello {
            return Err("Hello comes first, and once");
        }
        match m.to {
            "" if m.kind == SIGNAL => self.broadcast(i, &m),
            "" | BUS if m.kind == CALL => {
                if let Err(why) = self.own_call(i, &m) {
                    self.fail(i, &m, "org.freedesktop.DBus.Error.InvalidArgs", why);
                }
            }
            NOTES | NOTES_LINE if m.kind == CALL => {
                if let Err(why) = self.note_call(i, &m) {
                    self.fail(i, &m, "org.freedesktop.DBus.Error.InvalidArgs", why);
                }
            }
            "" | BUS | NOTES | NOTES_LINE => {}
            to => match self.find(self.peers[i].who.uid, to) {
                Some(target) => {
                    let from = unique(self.peers[i].id);
                    self.send(target, Message { from: &from, ..m }.build());
                }
                None => {
                    let why = format!("The name {} was not provided by any .service files", to);
                    self.fail(i, &m, "org.freedesktop.DBus.Error.ServiceUnknown", &why);
                }
            },
        }
        Ok(())
    }

    // ---------- ส่ง ----------

    fn send(&mut self, i: usize, data: Vec<u8>) {
        if !self.peers[i].socket.give(data, Vec::new()) {
            self.peers[i].dead = true;
        }
    }

    fn number(&mut self) -> u32 {
        self.serial = self.serial.wrapping_add(1).max(1);
        self.serial
    }

    fn reply(&mut self, i: usize, m: &Message, signature: &str, body: Writer) {
        if m.flags & NO_REPLY != 0 {
            return;
        }
        let (serial, to) = (self.number(), unique(self.peers[i].id));
        let from = if matches!(m.to, NOTES | NOTES_LINE) { NOTES_LINE } else { BUS };
        let out = Message { kind: REPLY, flags: NO_REPLY, serial, reply_to: m.serial, to: &to, from, signature, body: &body.b, ..Message::default() }.build();
        self.send(i, out);
    }

    fn fail(&mut self, i: usize, m: &Message, error: &str, why: &str) {
        if m.flags & NO_REPLY != 0 || m.kind != CALL {
            return;
        }
        let mut body = Writer::new();
        body.text(why);
        let (serial, to) = (self.number(), unique(self.peers[i].id));
        let out = Message { kind: ERROR, flags: NO_REPLY, serial, reply_to: m.serial, error, to: &to, from: BUS, signature: "s", body: &body.b, ..Message::default() }.build();
        self.send(i, out);
    }

    // ข่าวจาก bus หรือบริการของเราถึงสายเดียว
    fn signal(&mut self, i: usize, (interface, path): (&str, &str), member: &str, signature: &str, body: &Writer) {
        let from = if interface == NOTES { NOTES_LINE } else { BUS };
        let (serial, to) = (self.number(), unique(self.peers[i].id));
        let out = Message { kind: SIGNAL, flags: NO_REPLY, serial, path, interface, member, to: &to, from, signature, body: &body.b, ..Message::default() }.build();
        self.send(i, out);
    }

    fn broadcast(&mut self, i: usize, m: &Message) {
        let from = unique(self.peers[i].id);
        let (uid, id) = (self.peers[i].who.uid, self.peers[i].id);
        let data = Message { from: &from, ..*m }.build();
        for to in 0..self.peers.len() {
            let p = &self.peers[to];
            let wants = p.named && p.who.uid == uid && p.rules.iter().any(|(_, r)| r.fits(m) && self.sender_fits(r, uid, id));
            if wants {
                self.send(to, data.clone());
            }
        }
    }

    fn sender_fits(&self, rule: &Rule, uid: u32, id: u32) -> bool {
        match rule.from.as_deref() {
            None => true,
            Some(name) if name.starts_with(':') => name == unique(id),
            Some(name) => self.names.iter().any(|n| n.uid == uid && n.name == name && n.owners.first().is_some_and(|o| o.0 == id)),
        }
    }

    // ---------- ชื่อ ----------

    fn find(&self, uid: u32, name: &str) -> Option<usize> {
        let id = match name.strip_prefix(":1.") {
            Some(number) => number.parse().ok()?,
            None => self.names.iter().find(|n| n.uid == uid && n.name == name)?.owners.first()?.0,
        };
        self.peers.iter().position(|p| p.id == id && p.named && p.who.uid == uid)
    }

    // เจ้าของชื่อเปลี่ยน: บอกคนที่อยากรู้ และเจ้าของเก่ากับใหม่
    fn owner_changed(&mut self, uid: u32, name: &str, old: Option<u32>, new: Option<u32>) {
        let text = |id: Option<u32>| id.map_or(String::new(), unique);
        let mut body = Writer::new();
        body.text(name);
        body.text(&text(old));
        body.text(&text(new));
        let m = Message { kind: SIGNAL, serial: 1, path: BUS_PATH, interface: BUS, member: "NameOwnerChanged", signature: "sss", body: &body.b, ..Message::default() };
        for to in 0..self.peers.len() {
            let p = &self.peers[to];
            if p.named && p.who.uid == uid && p.rules.iter().any(|(_, r)| r.fits(&m) && r.from.as_deref().is_none_or(|f| f == BUS)) {
                self.signal(to, (BUS, BUS_PATH), "NameOwnerChanged", "sss", &body);
            }
        }
        for (id, member) in [(old, "NameLost"), (new, "NameAcquired")] {
            if let Some(to) = id.and_then(|id| self.peers.iter().position(|p| p.id == id && p.named)) {
                let mut body = Writer::new();
                body.text(name);
                self.signal(to, (BUS, BUS_PATH), member, "s", &body);
            }
        }
    }

    // ธงของ RequestName: 1 = ยอมให้แย่ง, 2 = ขอแย่ง, 4 = ไม่รอคิว
    fn request_name(&mut self, i: usize, name: &str, flags: u32) -> Res<u32> {
        let (uid, id) = (self.peers[i].who.uid, self.peers[i].id);
        let good = name.len() <= 255 && name.contains('.') && !name.starts_with([':', '.']) && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b));
        if !good {
            return Err("not a name programs can have");
        }
        if name == BUS || name == NOTES {
            return Ok(3); // มีเจ้าของแล้ว
        }
        if self.names.iter().filter(|n| n.owners.iter().any(|o| o.0 == id)).count() >= MOST_NAMES {
            return Err("too many names");
        }
        let at = match self.names.iter().position(|n| n.uid == uid && n.name == name) {
            Some(at) => at,
            None => {
                self.names.push(Name { name: name.into(), uid, owners: Vec::new() });
                self.names.len() - 1
            }
        };
        let owners = &mut self.names[at].owners;
        let first = owners.first().copied();
        match first {
            Some((owner, _)) if owner == id => {
                owners[0].1 = flags;
                return Ok(4);
            }
            Some((_, theirs)) if theirs & 1 == 0 || flags & 2 == 0 => {
                owners.retain(|o| o.0 != id);
                if flags & 4 != 0 {
                    return Ok(3);
                }
                owners.push((id, flags));
                return Ok(2);
            }
            _ => {}
        }
        owners.retain(|o| o.0 != id);
        if first.is_some_and(|f| f.1 & 4 != 0) {
            owners.remove(0); // เจ้าของเดิมไม่รอคิว
        }
        owners.insert(0, (id, flags));
        self.owner_changed(uid, name, first.map(|f| f.0), Some(id));
        Ok(1)
    }

    fn release_name(&mut self, i: usize, name: &str) -> u32 {
        let (uid, id) = (self.peers[i].who.uid, self.peers[i].id);
        let Some(at) = self.names.iter().position(|n| n.uid == uid && n.name == name) else { return 2 };
        if !self.names[at].owners.iter().any(|o| o.0 == id) {
            return 3;
        }
        self.leave_name(at, id);
        1
    }

    fn leave_name(&mut self, at: usize, id: u32) {
        let n = &mut self.names[at];
        let was = n.owners.first().map(|o| o.0);
        n.owners.retain(|o| o.0 != id);
        let now = n.owners.first().map(|o| o.0);
        let (name, uid) = (n.name.clone(), n.uid);
        if now.is_none() {
            self.names.remove(at);
        }
        if was != now {
            self.owner_changed(uid, &name, was, now);
        }
    }

    fn hang_up(&mut self, i: usize) {
        let p = self.peers.remove(i);
        p.socket.close();
        while let Some(at) = self.names.iter().position(|n| n.owners.iter().any(|o| o.0 == p.id)) {
            self.leave_name(at, p.id);
        }
        if p.named {
            self.owner_changed(p.who.uid, &unique(p.id), Some(p.id), None);
        }
    }

    // ---------- คำสั่งถึง bus เอง ----------

    fn own_call(&mut self, i: usize, m: &Message) -> Res<()> {
        let (uid, id) = (self.peers[i].who.uid, self.peers[i].id);
        let mut r = m.reader();
        let mut w = Writer::new();
        let mut name = || if m.signature.starts_with('s') { r.text() } else { Err("a name is missing") };
        let signature = match m.member {
            "Hello" => {
                self.peers[i].named = true;
                w.text(&unique(id));
                self.reply(i, m, "s", w);
                self.owner_changed(uid, &unique(id), None, Some(id));
                return Ok(());
            }
            "RequestName" => {
                let name = name()?;
                if m.signature != "su" {
                    return Err("RequestName wants a name and flags");
                }
                let flags = r.u32()?;
                w.u32(self.request_name(i, name, flags)?);
                "u"
            }
            "ReleaseName" => {
                w.u32(self.release_name(i, name()?));
                "u"
            }
            "GetNameOwner" | "NameHasOwner" | "ListQueuedOwners" | "GetConnectionUnixUser" | "GetConnectionUnixProcessID" | "GetConnectionCredentials" => {
                let name = name()?;
                let ours = matches!(name, BUS | NOTES | NOTES_LINE);
                let found = self.find(uid, name);
                if m.member == "NameHasOwner" {
                    w.u32((ours || found.is_some()) as u32);
                    self.reply(i, m, "b", w);
                    return Ok(());
                }
                if !ours && found.is_none() {
                    let why = format!("Could not get owner of name '{}': no such name", name);
                    self.fail(i, m, "org.freedesktop.DBus.Error.NameHasNoOwner", &why);
                    return Ok(());
                }
                let owner = found.map_or(String::from(if name == BUS { BUS } else { NOTES_LINE }), |f| unique(self.peers[f].id));
                let (user, pid) = found.map_or((uid, 1), |f| (self.peers[f].who.uid, self.peers[f].who.pid));
                match m.member {
                    "GetNameOwner" => {
                        w.text(&owner);
                        "s"
                    }
                    "ListQueuedOwners" => {
                        w.texts([owner.as_str()].into_iter());
                        "as"
                    }
                    "GetConnectionUnixUser" => {
                        w.u32(user);
                        "u"
                    }
                    "GetConnectionUnixProcessID" => {
                        w.u32(pid);
                        "u"
                    }
                    _ => {
                        w.list(8, |w| {
                            for (key, v) in [("UnixUserID", user), ("ProcessID", pid)] {
                                w.align(8);
                                w.text(key);
                                w.signature("u");
                                w.u32(v);
                            }
                        });
                        "a{sv}"
                    }
                }
            }
            "ListNames" => {
                let mut all = alloc::vec![String::from(BUS), String::from(NOTES), String::from(NOTES_LINE)];
                all.extend(self.peers.iter().filter(|p| p.named && p.who.uid == uid).map(|p| unique(p.id)));
                all.extend(self.names.iter().filter(|n| n.uid == uid).map(|n| n.name.clone()));
                w.texts(all.iter().map(|s| s.as_str()));
                "as"
            }
            "ListActivatableNames" => {
                w.texts([BUS, NOTES].into_iter());
                "as"
            }
            "StartServiceByName" => {
                let name = name()?;
                if name != BUS && name != NOTES && self.find(uid, name).is_none() {
                    let why = format!("The name {} was not provided by any .service files", name);
                    self.fail(i, m, "org.freedesktop.DBus.Error.ServiceUnknown", &why);
                    return Ok(());
                }
                w.u32(2); // ทำงานอยู่แล้ว
                "u"
            }
            "AddMatch" => {
                let text = name()?;
                if self.peers[i].rules.len() >= MOST_RULES || text.len() > 1024 {
                    return Err("too many match rules");
                }
                let rule = Rule::parse(text)?;
                self.peers[i].rules.push((text.into(), rule));
                ""
            }
            "RemoveMatch" => {
                let text = name()?;
                let rules = &mut self.peers[i].rules;
                match rules.iter().position(|r| r.0 == text) {
                    Some(at) => drop(rules.swap_remove(at)),
                    None => {
                        self.fail(i, m, "org.freedesktop.DBus.Error.MatchRuleNotFound", "no such rule");
                        return Ok(());
                    }
                }
                ""
            }
            "GetId" | "GetMachineId" => {
                w.text(GUID);
                "s"
            }
            "Ping" | "UpdateActivationEnvironment" => "",
            "Introspect" => {
                w.text("<node/>");
                "s"
            }
            other => {
                let why = format!("{} is not something this bus does", other);
                self.fail(i, m, "org.freedesktop.DBus.Error.UnknownMethod", &why);
                return Ok(());
            }
        };
        self.reply(i, m, signature, w);
        Ok(())
    }

    // ---------- แจ้งเตือน ----------

    fn note_call(&mut self, i: usize, m: &Message) -> Res<()> {
        let mut w = Writer::new();
        let signature = match m.member {
            "GetCapabilities" => {
                w.texts(["body", "actions", "icon-static"].into_iter());
                "as"
            }
            "GetServerInformation" => {
                for t in ["DuckyOS", "DuckyOS", env!("CARGO_PKG_VERSION"), "1.2"] {
                    w.text(t);
                }
                "ssss"
            }
            "CloseNotification" if m.signature == "u" => {
                let (id, from) = (m.reader().u32()?, self.peers[i].id);
                if notify::withdraw(from, id) {
                    self.tell_outcome(from, id, Outcome::Closed(3));
                }
                ""
            }
            "Notify" if m.signature == "susssasa{sv}i" => {
                let who = self.peers[i].who;
                let mut note = read_note(m.reader(), who)?;
                note.from = self.peers[i].id;
                // เลขเดิมใช้ต่อได้เฉพาะใบของสายนี้เอง (ห้ามทับใบของโปรแกรมอื่น)
                let mine = note.id != 0 && notify::list().iter().any(|n| n.id == note.id && n.from == note.from);
                if !mine {
                    note.id = self.next_note;
                    self.next_note = self.next_note.wrapping_add(1).max(1);
                }
                w.u32(note.id);
                self.reply(i, m, "u", w);
                if notify::quiet() || !wayland::is_logged_in(who.uid) {
                    self.tell_outcome(note.from, note.id, Outcome::Closed(1));
                    if wayland::is_logged_in(who.uid) {
                        notify::record(Arc::new(note)); // ไม่ขึ้นจอ แต่ดูย้อนหลังได้
                    }
                } else {
                    notify::post(note);
                }
                return Ok(());
            }
            "Introspect" => {
                w.text("<node/>");
                "s"
            }
            "Ping" => "",
            other => {
                let why = format!("{} is not something notifications do", other);
                self.fail(i, m, "org.freedesktop.DBus.Error.UnknownMethod", &why);
                return Ok(());
            }
        };
        self.reply(i, m, signature, w);
        Ok(())
    }

    fn tell_outcome(&mut self, from: u32, id: u32, outcome: Outcome) {
        let Some(i) = self.peers.iter().position(|p| p.id == from) else { return }; // โปรแกรมจบไปแล้ว
        let mut reason = 2;
        match outcome {
            Outcome::Action(key) => {
                let mut w = Writer::new();
                w.u32(id);
                w.text(&key);
                self.signal(i, (NOTES, NOTES_PATH), "ActionInvoked", "us", &w);
            }
            Outcome::Closed(why) => reason = why,
        }
        let mut w = Writer::new();
        w.u32(id);
        w.u32(reason);
        self.signal(i, (NOTES, NOTES_PATH), "NotificationClosed", "uu", &w);
    }
}

// ทักทายก่อนเริ่ม (SASL): ตัวตนจริงเรารู้จาก socket อยู่แล้ว ที่โปรแกรมบอกมาจึงไม่ต้องเชื่อ
fn greet(p: &mut Peer) {
    if p.inbox.first() == Some(&0) {
        p.inbox.remove(0); // โปรแกรมต้องส่งไบต์ 0 นำหนึ่งตัว
    }
    while let Some(end) = p.inbox.windows(2).position(|w| w == b"\r\n") {
        let line: Vec<u8> = p.inbox.drain(..end + 2).take(end).collect();
        let line = core::str::from_utf8(&line).unwrap_or("");
        let answer = match line {
            "BEGIN" => {
                p.begun = true;
                return;
            }
            "AUTH EXTERNAL" => String::from("DATA\r\n"), // ยังไม่บอกว่าเป็นใคร: ขอให้บอก
            l if l.starts_with("AUTH EXTERNAL ") || l == "DATA" || l.starts_with("DATA ") => format!("OK {}\r\n", GUID),
            l if l.starts_with("AUTH") => String::from("REJECTED EXTERNAL\r\n"),
            _ => String::from("ERROR\r\n"), // รวม NEGOTIATE_UNIX_FD: ส่ง fd ข้ามกันยังไม่ได้
        };
        if !p.socket.give(answer.into_bytes(), Vec::new()) {
            p.dead = true;
            return;
        }
    }
    p.dead |= p.inbox.len() > 1024;
}

// Notify(ชื่อโปรแกรม, เลขใบที่แทน, ไอคอน, หัวข้อ, เนื้อ, ปุ่ม, ของเสริม, แสดงกี่ ms)
fn read_note(mut r: Reader, who: Who) -> Res<Note> {
    let app = plain(r.text()?, 60, false);
    let id = r.u32()?;
    let icon = r.text()?;
    let title = plain(r.text()?, 200, false);
    let body = plain(r.text()?, 1000, true);
    let end = r.list(b's')?;
    let mut words = Vec::new();
    while r.at < end {
        words.push(r.text()?);
    }
    let actions = words.chunks_exact(2).take(8).map(|p| (String::from(p[0]), plain(p[1], 40, false))).collect();
    let (mut urgent, mut entry, mut raw, mut path) = (false, "", None, "");
    let end = r.list(b'{')?;
    while r.at < end {
        r.pair()?;
        let key = r.text()?;
        let sig = r.signature()?;
        let mut value = r.clone();
        r.skip_one(sig.as_bytes(), 0)?;
        match (key, sig) {
            ("urgency", "y") => urgent = value.byte()? == 2,
            ("desktop-entry", "s") => entry = value.text()?,
            ("image-data" | "image_data" | "icon_data", "(iiibiiay)") => raw = raw.or(read_picture(value)),
            ("image-path" | "image_path", "s") => path = value.text()?,
            _ => {}
        }
    }
    let expire = r.u32()? as i32;
    let programs = crate::linux_apps::list();
    let program = crate::linux_apps::find(entry).or_else(|| programs.iter().find(|p| p.0.eq_ignore_ascii_case(&app)).map(|p| p.1));
    let picture = raw.or_else(|| read_file(path, who)).or_else(|| read_file(icon, who));
    let stay = match expire {
        _ if urgent => 0,
        0 => 0,
        ms if ms > 0 => (ms as u64 / 10).clamp(200, 3000),
        _ => 600,
    };
    Ok(Note { id, from: 0, uid: who.uid, pid: who.pid, app, title, body, program, picture, actions, stay })
}

// ภาพดิบที่ส่งมากับข้อความ: กว้าง สูง ไบต์ต่อแถว มีความใส บิตต่อสี สีต่อจุด เนื้อ
fn read_picture(mut r: Reader) -> Option<Vec<u8>> {
    r.pair().ok()?;
    let mut number = || r.u32().ok().map(|v| v as usize);
    let (w, h, row, clear, bits, colors) = (number()?, number()?, number()?, number()?, number()?, number()?);
    let end = r.list(b'y').ok()?;
    let data = r.b.get(r.at..end)?;
    let fits = (1..=1024).contains(&w) && (1..=1024).contains(&h) && bits == 8 && colors == 3 + (clear != 0) as usize && row >= w * colors && row <= 8192;
    if !fits || data.len() < row * (h - 1) + w * colors {
        return None;
    }
    let pixels = (0..w * h).map(|i| {
        let p = &data[i / w * row + i % w * colors..];
        let see = if clear != 0 { 255 - p[3] as u32 } else { 0 }; // แบบของ image.rs: 0 = ทึบ
        see << 24 | (p[0] as u32) << 16 | (p[1] as u32) << 8 | p[2] as u32
    }).collect();
    Some(crate::art::fit_square(&crate::image::Image { width: w, height: h, pixels }, notify::PICTURE))
}

// ภาพที่บอกมาเป็นที่อยู่ไฟล์: เปิดในนามของผู้ใช้คนนั้น โปรแกรมจึงใช้เราอ่านไฟล์ที่มันอ่านเองไม่ได้ไม่ได้
fn read_file(path: &str, who: Who) -> Option<Vec<u8>> {
    let path = path.strip_prefix("file://").unwrap_or(path).strip_prefix('/')?;
    if path.split('/').any(|p| p == "..") {
        return None;
    }
    let path = if fs::is_shared(path) { String::from(path) } else { format!("{}/{}", crate::debian::ROOT, path) };
    let user = crate::users::by_uid(who.uid)?;
    let _them = tasks::AsUser::new(crate::users::cred_of(&user));
    let handle = fs::open_handle(&path).ok().filter(|h| h.len() <= 2 << 20)?;
    let mut data = alloc::vec![0; handle.len()];
    let n = handle.read(0, &mut data).ok()?;
    data.truncate(n);
    let image = crate::image::decode_as(&data, true).ok()?;
    Some(crate::art::fit_square(&image, notify::PICTURE))
}

// ข้อความที่จะแสดง: ตัดแท็ก <b> ฯลฯ และตัวควบคุมทิ้ง แปลง &amp; กลับ ยาวไม่เกิน most ตัว
fn plain(text: &str, most: usize, lines: bool) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        if out.chars().count() >= most {
            break;
        }
        if c == '<' {
            let letter = rest[1..].trim_start_matches('/').chars().next().is_some_and(|c| c.is_ascii_alphabetic());
            if let (true, Some(end)) = (letter, rest.find('>')) {
                rest = &rest[end + 1..];
                continue;
            }
        }
        if let Some((seen, real)) = [("&amp;", '&'), ("&lt;", '<'), ("&gt;", '>'), ("&quot;", '"'), ("&apos;", '\''), ("&#39;", '\'')].into_iter().find(|e| rest.starts_with(e.0)) {
            out.push(real);
            rest = &rest[seen.len()..];
            continue;
        }
        out.push(if c == '\n' && lines { c } else if c.is_control() { ' ' } else { c });
        rest = &rest[c.len_utf8()..];
    }
    String::from(out.trim())
}
