"""Make an ACPI table with a pretend battery, for QEMU: -acpitable file=OUT (and for tools/amltest: battery OUT)

usage: python tools/batterytable.py OUT drain|charge|full|low|ec
  drain   starts at 22 %, loses 1 % every 2 seconds since the start, on battery
  charge  starts at 60 %, gains 1 % every 2 seconds, plugged in
  full    100 %, plugged in
  low     6 %, on battery
  add SHUT OPEN (seconds since the start) for a lid that closes and opens again
  ec      reads its numbers from an embedded controller, like a real laptop (only for amltest)
Written by hand as AML bytes: there is no ACPI compiler on this PC.
"""
import struct
import sys


def length(n):
    """PkgLength counts itself"""
    if n + 1 < 64:
        return bytes([n + 1])
    if n + 2 < 1 << 12:
        n += 2
        return bytes([0x40 | n & 15, n >> 4])
    n += 3
    return bytes([0x80 | n & 15, n >> 4 & 255, n >> 12])


def pack(op, body):
    return op + length(len(body)) + body


def num(n):
    if n < 2:
        return bytes([n])
    for op, f, top in ((0x0A, "<B", 1 << 8), (0x0B, "<H", 1 << 16), (0x0C, "<I", 1 << 32), (0x0E, "<Q", 1 << 64)):
        if n < top:
            return bytes([op]) + struct.pack(f, n)


def text(s):
    return b"\x0D" + s.encode() + b"\0"


def eisa(s):
    a, b, c = (ord(x) - 0x40 for x in s[:3])
    return b"\x0C" + struct.pack(">I", a << 26 | b << 21 | c << 16 | int(s[3:], 16))


name = lambda n, v: b"\x08" + n + v
method = lambda n, body, args=0: pack(b"\x14", n + bytes([args]) + body)
device = lambda n, body: pack(b"\x5B\x82", n + body)
package = lambda *items: pack(b"\x12", bytes([len(items)]) + b"".join(items))
store = lambda v, to: b"\x70" + v + to
index = lambda p, i: b"\x88" + p + num(i) + b"\0"
ret = lambda v: b"\xA4" + v
two = lambda op: lambda a, b, to=b"\0": bytes([op]) + a + b + to
add, sub, mul = two(0x72), two(0x74), two(0x77)
div = lambda a, b, to: b"\x78" + a + b + b"\0" + to  # quotient to TO
less = lambda a, b: b"\x95" + a + b
iff = lambda test, body: pack(b"\xA0", test + body)
TIMER = b"\x5B\x33"
L0, L1 = b"\x60", b"\x61"

FULL, DESIGN = 6720, 7600  # mAh
kind = sys.argv[2]
info = package(num(1), num(DESIGN), num(FULL), num(1), num(7600), num(700), num(336), num(10), num(10), text("DUCK 7480"), text("0"), text("LiP"), text("Pond"))
state = package(num(0), num(0), num(0), num(7600))

if kind == "ec":
    fields = pack(b"\x5B\x81", b"ECR_" + b"\x01" + b"\x00" + length(0x20 * 8 - 1)[:0])  # placeholder, replaced below
    skip = lambda bits: b"\0" + (bytes([bits]) if bits < 64 else bytes([0x40 | bits & 15, bits >> 4]))
    fields = pack(b"\x5B\x81", b"ECR_" + b"\x01" + skip(0x20 * 8) + b"BSTA\x08" + b"ACON\x01" + b"\0\x07" + b"BREM\x10" + b"BRAT\x10" + b"BVOL\x10")
    body = device(b"EC0_", name(b"_HID", eisa("PNP0C09")) + name(b"READ", num(0))
        + name(b"_CRS", pack(b"\x11", num(18) + bytes([0x47, 1, 0x62, 0, 0x62, 0, 1, 1, 0x47, 1, 0x66, 0, 0x66, 0, 1, 1, 0x79, 0])))
        + b"\x5B\x80ECR_\x03" + num(0) + num(0xFF) + fields
        + method(b"_REG", iff(b"\x93\x68" + num(3), store(b"\x69", b"READ")), 2)
        + device(b"BAT0", name(b"_HID", eisa("PNP0C0A")) + method(b"_STA", iff(b"READ", ret(num(0x1F))) + ret(num(0x0F)))
            + name(b"PBIF", info) + name(b"PBST", state) + method(b"_BIF", ret(b"PBIF"))
            + method(b"_BST", store(b"BSTA", index(b"PBST", 0)) + store(b"BRAT", index(b"PBST", 1)) + store(b"BREM", index(b"PBST", 2)) + store(b"BVOL", index(b"PBST", 3)) + ret(b"PBST")))
        + device(b"AC0_", name(b"_HID", text("ACPI0003")) + method(b"_PSR", ret(b"ACON"))))
else:
    plugged = kind in ("charge", "full")
    seconds = div(TIMER, num(10_000_000), L0)
    each = FULL * 5 // 1000  # half a percent a second
    if kind == "drain":
        level = seconds + mul(L0, num(each), L0) + sub(num(FULL * 22 // 100), L0, L0) + iff(b"\x94" + L0 + num(FULL), store(num(0), L0))
    elif kind == "charge":
        level = seconds + mul(L0, num(each), L0) + add(num(FULL * 60 // 100), L0, L0) + iff(b"\x94" + L0 + num(FULL), store(num(FULL), L0))
    else:
        level = store(num(FULL if plugged else FULL * 6 // 100), L0)
    body = (device(b"AC0_", name(b"_HID", text("ACPI0003")) + method(b"_PSR", ret(num(int(plugged)))))
        + device(b"BAT0", name(b"_HID", eisa("PNP0C0A")) + name(b"_STA", num(0x1F)) + name(b"PBIF", info) + name(b"PBST", state)
            + method(b"_BIF", ret(b"PBIF"))
            + method(b"_BST", level + store(L0, index(b"PBST", 2)) + store(num(1 if not plugged else 0 if kind == "full" else 2), index(b"PBST", 0))
                + store(num(0 if kind == "full" else 1500), index(b"PBST", 1)) + ret(b"PBST"))))

if len(sys.argv) > 4:
    shut, open_ = int(sys.argv[3]), int(sys.argv[4])
    body += device(b"LID0", name(b"_HID", eisa("PNP0C0D")) + method(b"_LID", div(TIMER, num(10_000_000), L0)
        + iff(less(L0, num(shut)), ret(num(1))) + iff(less(L0, num(open_)), ret(num(0))) + ret(num(1))))

aml = pack(b"\x10", b"\\_SB_" + body)
head = b"SSDT" + struct.pack("<IBB", 36 + len(aml), 2, 0) + b"DUCKY " + b"BATTERY " + struct.pack("<I", 1) + b"DUCK" + struct.pack("<I", 1)
table = bytearray(head + aml)
table[9] = -sum(table) & 255
open(sys.argv[1], "wb").write(table)
print(sys.argv[1], len(table), "bytes,", kind)
