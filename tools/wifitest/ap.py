"""An access point written from the standard, separately from src/wlan.rs: AES comes from Windows (bcrypt.dll), HMAC and PBKDF2 from Python.
usage: python ap.py   (after cargo build --release)"""
import ctypes, hashlib, hmac, os, subprocess, sys

bc = ctypes.WinDLL("bcrypt")
alg = ctypes.c_void_p()
assert bc.BCryptOpenAlgorithmProvider(ctypes.byref(alg), "AES", None, 0) == 0
mode = "ChainingModeECB\0".encode("utf-16-le")
assert bc.BCryptSetProperty(alg, "ChainingMode", mode, len(mode), 0) == 0


def ecb(key, data):
    k, n, out = ctypes.c_void_p(), ctypes.c_ulong(), ctypes.create_string_buffer(len(data))
    assert bc.BCryptGenerateSymmetricKey(alg, ctypes.byref(k), None, 0, key, len(key), 0) == 0
    assert bc.BCryptEncrypt(k, data, len(data), None, None, 0, out, len(data), ctypes.byref(n), 0) == 0
    bc.BCryptDestroyKey(k)
    return out.raw


xor = lambda a, b: bytes(x ^ y for x, y in zip(a, b))


def wrap(kek, plain):
    a, r = b"\xa6" * 8, [plain[i:i + 8] for i in range(0, len(plain), 8)]
    for j in range(6):
        for i in range(len(r)):
            b = ecb(kek, a + r[i])
            a, r[i] = xor(b[:8], (len(r) * j + i + 1).to_bytes(8, "big")), b[8:]
    return a + b"".join(r)


def ccm(key, head, pn, body, decrypt=False):
    """returns (text, mic of the plain text)"""
    qos = head[24] & 15 if len(head) > 24 else 0
    nonce = bytes([qos]) + head[10:16] + pn.to_bytes(6, "big")
    ctr = lambda i: ecb(key, b"\x01" + nonce + i.to_bytes(2, "big"))
    other = b"".join(xor(body[i:i + 16], ctr(i // 16 + 1)) for i in range(0, len(body), 16))
    plain = other if decrypt else body
    aad = bytes([head[0] & 0x8F, head[1] & 0xC7 | 0x40]) + head[4:22] + bytes([head[22] & 15, 0])
    if len(head) > 24:
        aad += bytes([qos, 0])
    pad = lambda b: b + bytes(-len(b) % 16)
    x = bytes(16)
    for blocks in (b"\x59" + nonce + len(plain).to_bytes(2, "big"), pad(len(aad).to_bytes(2, "big") + aad), pad(plain)):
        for i in range(0, len(blocks), 16):
            x = ecb(key, xor(x, blocks[i:i + 16]))
    return other, xor(x[:8], ctr(0))


def prf(key, label, data, size):
    out = b""
    while len(out) < size:
        out += hmac.new(key, label + b"\0" + data + bytes([len(out) // 20]), hashlib.sha1).digest()
    return out[:size]


AP, STA, PEER = bytes.fromhex("0a5566778899"), bytes.fromhex("0211223344aa"), bytes.fromhex("0eaabbccddee")
RSN = bytes.fromhex("30140100000fac040100000fac040100000fac020c00")
LLC = bytes.fromhex("aaaa03000000")
exe = os.path.join(os.path.dirname(os.path.abspath(__file__)), "target", "release", "wifitest.exe")
checks = 0


def ok(what, text):
    global checks
    checks += 1
    if not what:
        sys.exit("FAILED: " + text)


class Station:
    def __init__(self):
        self.p = subprocess.Popen([exe, "talk"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)

    def __call__(self, line):
        self.p.stdin.write(line + "\n")
        self.p.stdin.flush()
        out = []
        while (l := self.p.stdout.readline().strip()) != ".":
            ok(l, "the station program died")
            kind, _, rest = l.partition(" ")
            out.append((kind, bytes.fromhex(rest) if kind in ("send", "got") else rest))
        return out


class Router:
    def __init__(self, ssid=b"Duck \xe0\xb8\x9a\xe0\xb9\x89\xe0\xb8\xb2\xe0\xb8\x99", password="quack quack", known=None, rsn=RSN, beacon_rsn=None, open_=False, fast=b""):
        self.s, self.ssid, self.open = Station(), ssid, open_
        self.rsn = rsn
        self.pmk = hashlib.pbkdf2_hmac("sha1", password.encode(), ssid, 4096, 32)
        self.anonce, self.snonce_in = os.urandom(32), os.urandom(32)
        self.gtk, self.slot, self.count = os.urandom(16), 1, 1
        self.pn, self.gpn, self.tk, self.last = 0, 100, None, 0
        self.protect = False
        cap = 0x0421 if open_ else 0x0431
        beacon = b"\x80\0\0\0" + b"\xff" * 6 + AP + AP + b"\0\0" + bytes(8) + (100).to_bytes(2, "little") + cap.to_bytes(2, "little")
        beacon += bytes([0, len(ssid)]) + ssid + bytes.fromhex("010882848b960c121824030106050401030000" "3204" "3048606c")
        beacon += b"" if open_ else (beacon_rsn or rsn)
        beacon += fast
        self.fast, self.seq = bool(fast), {}
        r = self.s("new %s %s %s %s %s" % (STA.hex(), beacon.hex(), ssid.hex(), "-" if open_ else (known or password).replace(" ", "\x20") if " " not in (known or password) else hashlib.pbkdf2_hmac("sha1", (known or password).encode(), ssid, 4096, 32).hex(), self.snonce_in.hex()))
        self.said = r[0][1].replace("Some(Fast { ", "")
        ok(r[1][1].startswith("Open" if open_ else "Wpa2"), "security of the beacon: %r" % r)

    def manage(self, kind, body, to=STA, src=AP):
        return self.s("in " + (bytes([kind, 0, 0, 0]) + to + src + src + b"\0\0" + body).hex())

    def associate(self):
        f = self.s("talk")[0][1]
        ok(f == b"\xb0\0\0\0" + AP + STA + AP + b"\0\0" + bytes([0, 0, 1, 0, 0, 0]), "authentication frame")
        ok(self.manage(0xB0, bytes([0, 0, 2, 0, 0, 0])) == [("news", "Welcome")], "welcome")
        f = self.s("join")[0][1]
        ok(f[:24] == b"\0\0\0\0" + AP + STA + AP + b"\0\0", "association head")
        items, at = {}, 28
        while at < len(f):
            items[f[at]] = f[at + 2:at + 2 + f[at + 1]]
            at += 2 + f[at + 1]
        ok(at == len(f) and items[0] == self.ssid, "association name")
        ok(items[1] == bytes.fromhex("82848b960c121824") and items[50] == bytes.fromhex("3048606c"), "rates")
        ok(self.open == (48 not in items), "RSN element")
        self.items = items
        ok(self.fast == (45 in items) == (221 in items), "HT and WMM elements")
        self.sta_rsn = b"" if self.open else bytes([48, len(items[48])]) + items[48]
        r = self.manage(0x10, bytes.fromhex("3104" "0000" "05c0") + b"\x01\x01\x82")
        ok(r[0] == ("news", "Joined(5)"), "joined %r" % r)
        return r

    # ---- data

    def to_station(self, body, to=STA, src=PEER, sealed=None, group=False, pn=None, qos=False, flags=0, seq=None, several=False, flip=False, build=False):
        sealed = self.protect if sealed is None else sealed
        head = bytes([0x88 if qos else 0x08, 2 | (0x40 if sealed else 0) | flags, 0, 0]) + to + AP + src + (b"\x30\x12" if seq is None else (seq << 4).to_bytes(2, "little")) + (bytes([0x80 if several else 0, 0]) if qos else b"")
        if not sealed:
            return self.s("in " + (head + body).hex())
        if pn is None:
            if group:
                self.gpn += 1
            else:
                self.pn += 1
            pn = self.gpn if group else self.pn
        key = self.gtk if group else self.tk
        c, mic = ccm(key, head, pn, body)
        n = pn.to_bytes(6, "little")
        f = head + n[:2] + bytes([0, 0x20 | (self.slot << 6 if group else 0)]) + n[2:] + c + mic
        if flip:
            f = f[:24] + bytes([f[24] ^ 0x80]) + f[25:]
        self.frame = f
        if build:
            return f
        return self.s("in " + f.hex())

    def from_station(self, f, sealed=None):
        sealed = self.protect if sealed is None else sealed
        ranked = self.fast and not (sealed is False) and f[0] == 0x88
        size = 26 if ranked else 24
        ok(f[0] == (0x88 if ranked else 8) and f[1] == (0x41 if sealed else 1) and f[4:10] == AP and f[10:16] == STA, "head of a data frame " + f[:24].hex())
        body = f[size:]
        if sealed:
            pn = int.from_bytes(body[:2] + body[4:8], "little")
            ok(pn > self.last and body[3] == 0x20, "packet number")
            self.last = pn
            body, mic = ccm(self.tk, f[:size], pn, body[8:-8], True)
            ok(mic == f[-8:], "MIC of a data frame")
        ok(body[:6] == LLC, "LLC")
        return f[16:22], body[6:8], body[8:]

    # ---- handshake

    def message(self, info, nonce=bytes(32), rsc=0, data=b"", kck=None, count=None):
        self.count += 1
        m = bytes([2, 3]) + (95 + len(data)).to_bytes(2, "big") + b"\x02" + info.to_bytes(2, "big") + b"\0\x10" + (count or self.count).to_bytes(8, "big")
        m += nonce + bytes(16) + rsc.to_bytes(8, "little") + bytes(8)
        tail = len(data).to_bytes(2, "big") + data
        return m + (hmac.new(kck, m + bytes(16) + tail, hashlib.sha1).digest()[:16] if kck else bytes(16)) + tail

    def send(self, m, **k):
        return self.to_station(LLC + b"\x88\x8e" + m, src=AP, **k)

    def reply(self, f, info, sealed=None):
        to, kind, m = self.from_station(f, sealed)
        ok(to == AP and kind == b"\x88\x8e" and m[1] == 3 and m[4] == 2 and int.from_bytes(m[2:4], "big") + 4 == len(m), "EAPOL head")
        ok(int.from_bytes(m[5:7], "big") == info, "key information %s" % m[5:7].hex())
        ok(int.from_bytes(m[9:17], "big") == self.count, "replay counter")
        return m, lambda kck: hmac.new(kck, m[:81] + bytes(16) + m[97:], hashlib.sha1).digest()[:16] == m[81:97]

    def one(self):
        r = self.send(self.message(0x008A, self.anonce))
        ok(len(r) == 1, "answer to message 1")
        m, signed = self.reply(r[0][1], 0x010A)
        snonce = m[17:49]
        self.ptk = prf(self.pmk, b"Pairwise key expansion", min(AP, STA) + max(AP, STA) + min(self.anonce, snonce) + max(self.anonce, snonce), 48)
        ok(m[99:] == self.sta_rsn, "RSN in message 2")
        return signed(self.ptk[:16])

    def three(self, **k):
        kde = self.rsn + b"\xdd\x16\x00\x0f\xac\x01" + bytes([self.slot, 0]) + self.gtk
        kde += b"\xdd" + bytes(-(len(kde) + 1) % 8)
        self.m3 = self.message(0x13CA, self.anonce, self.gpn, wrap(self.ptk[16:32], kde), self.ptk[:16], **k)
        return self.send(self.m3)

    def finish(self):
        ok(self.one(), "MIC of message 2")
        r = self.three()
        m, signed = self.reply(r[0][1], 0x030A)
        ok(signed(self.ptk[:16]) and r[1:] == [("news", "Ready")], "message 4 %r" % r)
        self.tk, self.protect = self.ptk[32:], True


def ether(to, src, body):
    return to + src + b"\x08\x00" + body


def traffic(r):
    for size in (0, 1, 15, 16, 17, 40, 1000, 1500):
        body = os.urandom(size)
        out = r.s("out " + ether(PEER, STA, body).hex())
        ok(r.from_station(out[0][1]) == (PEER, b"\x08\x00", body), "data out")
        ok(r.to_station(LLC + b"\x08\x00" + body) == [("got", ether(STA, PEER, body))], "data in, %d bytes" % size)
        ok(r.to_station(LLC + b"\x08\x00" + body, to=b"\xff" * 6, group=True) == [("got", ether(b"\xff" * 6, PEER, body))], "broadcast in")


r = Router()
r.associate()
ok(r.s("out " + ether(PEER, STA, b"x").hex()) == [("closed", "")], "no data before the keys")
r.finish()
traffic(r)
body = LLC + b"\x08\x00" + b"hello"
# attacks
ok(r.to_station(body) != [] and r.s("in " + r.frame.hex()) == [], "a repeated frame is dropped")
ok(r.to_station(body, sealed=False) == [], "plain data is dropped")
ok(r.to_station(body, to=b"\xff" * 6, sealed=False) == [], "plain broadcast is dropped")
r.pn += 1
good = r.to_station(body, pn=r.pn + 5) and r.frame
r.pn += 5
for at in range(24, len(good)):
    bad = bytearray(good)
    bad[at] ^= 1
    if at in (24, 25, 28, 29, 30, 31):
        bad[28] |= 0x10  # keep the number new
    ok(r.s("in " + bytes(bad).hex()) == [], "a changed frame is dropped (%d)" % at)
gk = r.gtk
save, r.tk = r.tk, gk
ok(r.to_station(body, pn=999999) == [], "a personal frame with the group key is dropped")
r.tk = save
ok(r.to_station(body, qos=True, pn=r.pn + 50) == [("got", ether(STA, PEER, b"hello"))], "QoS data")
r.pn += 50
last = r.last
# message 3 again (the answer was lost): answer again, never start the packet numbers over (KRACK)
r.protect = False
again = r.three()
ok(len(again) == 1, "message 3 again")
r.reply(again[0][1], 0x030A, sealed=False)
r.protect = True
out = r.s("out " + ether(PEER, STA, b"x").hex())
r.from_station(out[0][1])
ok(r.last > last, "packet numbers go on")
ok(r.to_station(body, pn=3) == [], "receive numbers go on")
ok(r.send(r.m3) == [], "an old message 3 is dropped")
# new group key
r.gtk, r.slot, r.gpn = os.urandom(16), 2, 7
kde = b"\xdd\x16\x00\x0f\xac\x01" + bytes([r.slot, 0]) + r.gtk
out = r.send(r.message(0x1382, rsc=7, data=wrap(r.ptk[16:32], kde), kck=r.ptk[:16]))
m, signed = r.reply(out[0][1], 0x0302)
ok(signed(r.ptk[:16]) and len(out) == 1, "group handshake")
traffic(r)
ok(r.send(r.message(0x1382, data=wrap(r.ptk[16:32], kde), kck=os.urandom(16))) == [], "a forged group key is dropped")
# new pairwise keys while connected
r.anonce = os.urandom(32)
ok(r.one(), "new keys: message 2")
out = r.three()
r.reply(out[0][1], 0x030A)
ok(len(out) == 1, "new keys: message 4")
r.tk, r.pn, r.last = r.ptk[32:], 0, 0
traffic(r)
ok(r.manage(0xC0, b"\x07\0", src=PEER) == [], "a stranger cannot throw us out")
ok(r.manage(0xC0, b"\x07\0") == [("news", "Left(7)")], "deauthentication")
ok(r.s("out " + ether(PEER, STA, b"x").hex()) == [("closed", "")], "no data after leaving")

r = Router(password="quack quack", known="wrong password")
r.associate()
ok(not r.one(), "a wrong password must give a wrong MIC")
ok(r.three() == [], "message 3 of a router we do not share the password with")

changed = RSN[:-2] + b"\0\0"
r = Router(beacon_rsn=changed)
r.associate()
ok(r.one() and r.three() == [("news", "Tampered")], "a changed beacon is noticed")

r = Router(ssid=b"Free", open_=True)
ok(r.associate()[1:] == [("news", "Ready")], "open network")
out = r.s("out " + ether(PEER, STA, b"abc").hex())
ok(r.from_station(out[0][1]) == (PEER, b"\x08\x00", b"abc"), "open data out")
ok(r.to_station(body) == [("got", ether(STA, PEER, b"hello"))], "open data in")

# ---------- 802.11n/ac ----------
HT = bytes.fromhex("2d1a" "6e00" "17" "ffff") + bytes(21)
ring = lambda ch, second: bytes([61, 22, ch, second | 4, 0]) + bytes(19)
VHT = bytes.fromhex("bf0c" "20008001" "faff0000faff0000")
WMM = bytes.fromhex("dd070050f202000100")
for ch, elements, want in [
    (6, HT + ring(6, 0) + WMM, "width: 20, place: 0, ac: false, best: [Some(7), Some(7)], short: true"),
    (6, HT + ring(6, 1) + WMM, "width: 20,"),  # never 40 MHz on 2.4 GHz
    (6, HT + ring(6, 0), "None"),  # no WMM
    (40, HT + ring(40, 3) + WMM, "width: 40, place: 4, ac: false"),
    (36, HT + ring(36, 1) + VHT + bytes([192, 5, 1, 42, 0, 0, 0]) + WMM, "width: 80, place: 1, ac: true, best: [Some(9), Some(9)]"),
    (48, HT + ring(48, 3) + VHT + bytes([192, 5, 1, 42, 0, 0, 0]) + WMM, "width: 80, place: 5, ac: true"),
    (44, HT + ring(44, 1) + VHT + bytes([192, 5, 1, 60, 0, 0, 0]) + WMM, "width: 40, place: 0, ac: true"),  # the centre makes no sense
    (44, HT + ring(44, 1) + VHT + bytes([192, 5, 0, 0, 0, 0, 0]) + WMM, "width: 40, place: 0, ac: true"),
]:
    r = Router(fast=elements)
    ok(want in r.said, "channel %d: %s" % (ch, r.said))

r = Router(fast=HT + ring(6, 0) + WMM)
r.associate()
ok(r.items[45] == bytes.fromhex("2c00" "17" "ffff") + bytes(21) and 191 not in r.items, "HT element on 2.4 GHz " + r.items[45].hex())
r.finish()
traffic(r)
f = r.s("out " + ether(PEER, STA, b"x").hex())[0][1]
ok(f[0] == 0x88 and f[24:26] == b"\0\0", "data frames carry QoS")
r.from_station(f)
packet = lambda i: LLC + b"\x08\x00" + b"packet %d" % i
got = lambda *n: [("got", ether(STA, PEER, b"packet %d" % i)) for i in n]


def ask(first, token=7, terms=0x1002, tid=0):
    return r.manage(0xD0, bytes([3, 0, token]) + (terms | tid << 2).to_bytes(2, "little") + b"\0\0" + (first << 4).to_bytes(2, "little"))


ok("Start" in ask(4090)[0][1], "the router asks to send batches")
f = r.s("accept")[0][1]
ok(f[0] == 0xD0 and f[24:] == bytes([3, 1, 7, 0, 0]) + (0x1002).to_bytes(2, "little") + b"\0\0", "yes to batches of 64 " + f[24:].hex())
frames = {i: r.to_station(packet(i), qos=True, seq=(4090 + i) & 4095, build=True) for i in range(300)}
feed = lambda i: r.s("in " + frames[i].hex())
r.s("clock 1000")
ok(feed(0) == got(0) and feed(1) == got(1), "in order")
ok(feed(3) == [] and feed(4) == [] and feed(7) == [], "early ones wait")
ok(feed(2) == got(2, 3, 4), "the missing one lets them go")
ok(feed(3) == [] and feed(2) == [], "old ones are dropped")
ok(feed(6) == [] and feed(5) == got(5, 6, 7), "over the end of the numbers (4095 -> 0)")
ok(feed(9) == [] and r.s("clock 1005") == [] and r.s("clock 1011") == got(9), "a lost one is not waited for forever")
ok(feed(8) == [] and feed(10) == got(10), "and is not wanted later")
ok(feed(12) == [] and feed(13) == [] and feed(80) == got(12, 13), "a frame past the window moves it")
bar = b"\x84\0\0\0" + STA + AP + b"\x05\0" + (((4090 + 80) & 4095) << 4).to_bytes(2, "little")
ok(r.s("in " + bar.hex()) == got(80), "a block ack request moves it")
import random
random.seed(1)
order = list(range(81, 260))
for i in range(0, len(order), 20):
    part = order[i:i + 20]
    random.shuffle(part)
    order[i:i + 20] = part
out = [x for i in order for x in feed(i)]
ok(out == got(*range(81, 260)), "shuffled within the window")
again = [x for i in order for x in feed(i)]
ok(again == [], "the same batch again gives nothing")
r.pn = max(r.pn, 300) + 200
ok(feed(262) == [], "waits")
ok(r.manage(0xD0, bytes([3, 2]) + (0x0800).to_bytes(2, "little") + b"\x01\0") == [("batch", "Stop { tid: 0 }")] + got(262), "the router ends the batches")
ok(r.to_station(packet(5), qos=True, seq=9) == got(5), "no order without a batch")
ok("Start" in ask(0, tid=3)[0][1] and r.s("refuse")[0][1][24:29] == bytes([3, 1, 7, 37, 0]), "no to batches")

# several packets in one frame (A-MSDU)
part = lambda to, src, i: to + src + len(packet(i)).to_bytes(2, "big") + packet(i)
pad = lambda b: b + bytes(-len(b) % 4)
ok(r.to_station(pad(part(STA, PEER, 1)) + part(STA, PEER, 2), qos=True, several=True) == got(1, 2), "two packets in one frame")
ok(r.to_station(packet(3), qos=True, flip=True) == [], "a normal frame with the bit turned on is dropped whole")
evil = LLC + b"\x08\x00" + bytes(4) + (40).to_bytes(2, "big") + part(STA, PEER, 4) + bytes(60)
ok(r.to_station(evil, qos=True, flip=True) == [], "FragAttacks: a crafted packet inside a normal frame is dropped")
ok(r.to_station(pad(part(PEER, AP, 1)) + part(STA, PEER, 2), qos=True, several=True) == got(2), "parts for others are dropped")
ok(r.to_station(part(STA, AP, 1)[:-3], qos=True, several=True) == [], "a cut off part is dropped")
ok(r.to_station(part(STA, PEER, 1), qos=True, several=True, sealed=False) == [], "plain ones are dropped")
eap = LLC + b"\x88\x8e" + b"x" * 20
ok(r.to_station(STA + AP + len(eap).to_bytes(2, "big") + eap, qos=True, several=True) == [], "no handshake inside")
print(checks, "checks OK")
