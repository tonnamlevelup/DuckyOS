# a pretend far away web server, to test our TCP: python tcppeer.py LISTEN_PORT QEMU_PORT DELAY_MS LOSS_PERCENT SWAP_PERCENT [SECONDS]
# QEMU: -netdev socket,id=n1,udp=127.0.0.1:QEMU_PORT,localaddr=127.0.0.1:LISTEN... see router6.py ; the OS gets 10.9.0.15 and finds the server at http://10.9.0.2/SIZE
import socket, sys, struct, random, hashlib, time, heapq
me, qemu, delay, loss, swap = int(sys.argv[1]), int(sys.argv[2]), float(sys.argv[3]) / 1000, float(sys.argv[4]) / 100, float(sys.argv[5]) / 100
until = time.time() + float(sys.argv[6] if len(sys.argv) > 6 else 60)
s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM); s.bind(('127.0.0.1', me)); to = ('127.0.0.1', qemu)
s.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, 1 << 23); s.setsockopt(socket.SOL_SOCKET, socket.SO_SNDBUF, 1 << 23)
MAC = bytes.fromhex('020000000002'); IP = bytes([10, 9, 0, 2]); THEM = bytes([10, 9, 0, 15]); random.seed(3)
log = lambda *a: print(*a, flush=True)
def csum(b):
    if len(b) & 1: b += b'\0'
    t = sum(struct.unpack('>%dH' % (len(b) // 2), b))
    while t >> 16: t = (t & 0xffff) + (t >> 16)
    return ~t & 0xffff
later = []; count = 0
def frame(mac, proto, dst, body):
    h = struct.pack('>BBHHHBBH4s4s', 0x45, 0, 20 + len(body), 1, 0, 64, proto, 0, IP, dst)
    return mac + MAC + b'\x08\x00' + h[:10] + struct.pack('>H', csum(h)) + h[12:] + body
def push(f, wait):
    global count
    count += 1; heapq.heappush(later, (time.perf_counter() + wait, count, f))
SIZE = 1460; conns = {}
def tcp(mac, port, fl, seq, ack, data=b'', opt=b'', lossy=False):
    h = struct.pack('>HHIIBBHHH', 80, port, seq & 0xffffffff, ack & 0xffffffff, (20 + len(opt)) // 4 << 4, fl, 65000, 0, 0) + opt + data
    c = csum(IP + THEM + struct.pack('>HH', 6, len(h)) + h); h = h[:16] + struct.pack('>H', c) + h[18:]
    if lossy and random.random() < loss: return
    push(frame(mac, 6, THEM, h), delay + (random.random() * 0.004 + 0.001 if lossy and random.random() < swap else 0))
less = lambda a, b: ((a - b) & 0xffffffff) >= 0x80000000
class Conn: pass
def work(c, now):
    # send what fits in their window; resend holes they told us about (SACK) or that are too old
    if not c.data: return
    end = c.una + min(c.win, 1 << 20)
    burst = 0
    while c.nxt < len(c.data) and c.nxt < end and burst < 64:
        n = min(SIZE, len(c.data) - c.nxt); c.flying[c.nxt] = now; tcp(c.mac, c.port, 0x18, 1001 + c.nxt, c.ack, c.data[c.nxt:c.nxt + n], lossy=True); c.nxt += n; burst += 1; c.sent += 1
    for at, when in list(c.flying.items())[:200]:
        hole = any(a > at for a, b in c.sacks)
        if at not in c.done and (now - when > 2 * delay + 0.3 or hole and now - when > 2 * delay + 0.012):
            c.flying[at] = now; c.again += 1; tcp(c.mac, c.port, 0x18, 1001 + at, c.ack, c.data[at:at + SIZE], lossy=True)
    if c.una >= len(c.data) and not c.fin:
        c.fin = True; tcp(c.mac, c.port, 0x11, 1001 + len(c.data), c.ack)
        t = now - c.began; log('sent %d bytes in %.2f s = %.1f Mbps, %d packets, %d again, biggest window %d, sack %s' % (len(c.data), t, len(c.data) * 8 / t / 1e6, c.sent, c.again, c.big, c.sacked))
def got(mac, p):
    n, proto = struct.unpack('>H', p[2:4])[0], p[9]; hl = (p[0] & 15) * 4; b = p[hl:n]
    if proto == 17 and b[2:4] == b'\0\x43':
        q = b[8:]; kind = q[q.index(b'\x63\x82\x53\x63') + 4:]; kind = kind[2]; opts = b'\x63\x82\x53\x63\x35\x01' + (b'\x02' if kind == 1 else b'\x05') + b'\x36\x04' + IP + b'\x33\x04\0\1\0\0\x01\x04\xff\xff\xff\0\x03\x04' + IP + b'\x06\x04' + IP + b'\xff'
        r = b'\x02\x01\x06\0' + q[4:8] + bytes(8) + THEM + IP + bytes(4) + q[28:44] + bytes(192) + opts
        push(frame(b'\xff' * 6, 17, b'\xff' * 4, struct.pack('>HHHH', 67, 68, 8 + len(r), 0) + r), 0.001)
    elif proto == 6 and p[16:20] == IP:
        if csum(p[12:20] + struct.pack('>HH', 6, len(b)) + b): return log('BAD CHECKSUM')
        port, _, seq, ack, off, fl, win = struct.unpack('>HHIIBBH', b[:16]); opt, d = b[20:(off >> 4) * 4], b[(off >> 4) * 4:]
        if fl & 2:
            c = conns[port] = Conn(); c.mac, c.port, c.ack, c.una, c.nxt, c.flying, c.done, c.sacks, c.data, c.fin, c.sent, c.again, c.big, c.sacked, c.shift, c.up = mac, port, seq + 1, 0, 0, {}, set(), [], None, False, 0, 0, 0, False, 0, b''
            i = 0
            while i < len(opt):
                if opt[i] == 1: i += 1; continue
                if opt[i] == 0: break
                if opt[i] == 3: c.shift = opt[i + 2]
                i += opt[i + 1]
            c.early = {}; log('SYN options', opt.hex()); return tcp(mac, port, 0x12, 1000, c.ack, opt=bytes([2, 4, 5, 0xb4, 1, 3, 3, 7, 1, 1, 4, 2]))
        c = conns.get(port)
        if not c or fl & 4: return
        c.win = win << c.shift; c.big = max(c.big, c.win); c.una = max(c.una, (ack - 1001) & 0xffffffff if not less(ack, 1001) else 0)
        if c.data:
            for at in [a for a in c.flying if a + SIZE <= c.una]: del c.flying[at]
            i = 0; c.sacks = []
            while i < len(opt):
                if opt[i] == 1: i += 1; continue
                if opt[i] == 0: break
                if opt[i] == 5:
                    c.sacked = True
                    for j in range(i + 2, i + opt[i + 1], 8):
                        a, z = struct.unpack('>II', opt[j:j + 8]); c.sacks.append((a - 1001, z - 1001))
                    for at in c.flying:
                        if any(a <= at and min(at + SIZE, len(c.data)) <= z for a, z in c.sacks): c.done.add(at)
                i += opt[i + 1]
        if d:
            if random.random() < loss: return
            if seq == c.ack & 0xffffffff:
                c.up += d; c.ack += len(d)
                while (c.ack & 0xffffffff) in c.early: e = c.early.pop(c.ack & 0xffffffff); c.up += e; c.ack += len(e)
            elif less(c.ack & 0xffffffff, seq): c.early[seq] = d
            tcp(mac, port, 0x10, 1001 + (c.nxt if c.data else 0), c.ack)
            if c.data is None and b'\r\n\r\n' in c.up:
                h, _, body = c.up.partition(b'\r\n\r\n'); w = h.split(); want = [int(l.split(b':')[1]) for l in h.lower().split(b'\r\n') if l.startswith(b'content-length')]
                if not hasattr(c, 'start'): c.start = time.perf_counter()
                if want and len(body) < want[0]: return
                if want: t = time.perf_counter() - c.start; out = b'got %d md5 %s\n' % (len(body), hashlib.md5(body).hexdigest().encode()); log('received %d bytes in %.2f s = %.1f Mbps' % (len(body), t, len(body) * 8 / t / 1e6))
                else: out = random.Random(int(w[1][1:] or b'9')).randbytes(int(w[1][1:] or b'9'))
                log(w[0].decode(), w[1].decode(), 'md5', hashlib.md5(body if want else out).hexdigest())
                c.data = b'HTTP/1.1 200 OK\r\nContent-Length: %d\r\nConnection: close\r\n\r\n' % len(out) + out; c.began = time.perf_counter()
        if fl & 1: tcp(mac, port, 0x10, 1002 + len(c.data or b''), seq + len(d) + 1)
s.setblocking(False)
said = 0
while time.time() < until:
    busy = False
    if time.time() > said + 1:
        said = time.time()
        for c in conns.values():
            if c.data and not c.fin: log('  ... %d of %d sent, %d confirmed, window %d, %d on the way, %d again' % (c.nxt, len(c.data), c.una, c.win, len(c.flying), c.again))
    for _ in range(200):
        try: f = s.recv(4000)
        except (BlockingIOError, ConnectionResetError): break
        busy = True
        if f[12:14] == b'\x08\x06' and f[20:22] == b'\0\1' and f[38:42] == IP: push(f[6:12] + MAC + b'\x08\x06' + f[14:20] + b'\0\2' + MAC + IP + f[22:32], 0.001)
        elif f[12:14] == b'\x08\x00': got(f[6:12], f[14:])
    now = time.perf_counter()
    while later and later[0][0] <= now: s.sendto(heapq.heappop(later)[2], to); busy = True
    for c in conns.values(): work(c, now)
    if not busy: time.sleep(0.0005)
