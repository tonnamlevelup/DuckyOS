# ภาพจากการ์ดจอ Intel ขึ้นหน้าต่างถูกไหม: วาดลายด้วย CPU ลงก้อนของการ์ด (มีระยะต้นและแถวยาวกว่าภาพ) แล้วส่งเป็น dma-buf
# python3 dmabuf.py วินาที ในห้อง Debian | ต้องเห็นแถบแดง เขียว น้ำเงิน ขาว จากซ้ายไปขวา และเส้นทแยงสีดำจากซ้ายบน
import os, fcntl, struct, mmap, socket, sys, time
W,H,STRIDE,START=640,400,3072,8192
fd=os.open('/dev/dri/renderD128',os.O_RDWR)
def io(nr,b): b=bytearray(b); fcntl.ioctl(fd,(3<<30)|(len(b)<<16)|0x6400|nr,b,True); return b
h=struct.unpack_from('I',io(0x5b,struct.pack('QII',START+STRIDE*H,0,0)),8)[0]
m=mmap.mmap(fd,(START+STRIDE*H+4095)//4096*4096,mmap.MAP_SHARED,3,offset=struct.unpack_from('Q',io(0x64,struct.pack('IIQQQ',h,0,0,2,0)),8)[0])
m[:]=b'\xff\x00\xff\xff'*(len(m)//4)
for y in range(H):
    row=bytearray(b''.join(struct.pack('<I',c)*(W//4) for c in (0xffff0000,0xff00ff00,0xff0000ff,0xffffffff)))
    x=y*W//H; row[max(0,x-2)*4:(x+3)*4]=struct.pack('<I',0xff000000)*len(range(max(0,x-2),min(W,x+3)))
    m[START+y*STRIDE:START+y*STRIDE+W*4]=row[:W*4]
buf=struct.unpack_from('i',io(0x2d,struct.pack('IIi',h,0x80002,0)),8)[0]
s=socket.socket(socket.AF_UNIX); s.connect(os.environ['XDG_RUNTIME_DIR']+'/'+os.environ['WAYLAND_DISPLAY'])
msg=lambda o,c,b=b'': struct.pack('<II',o,(8+len(b))<<16|c)+b
s.sendall(msg(1,1,struct.pack('<I',2))+msg(1,0,struct.pack('<I',3))); time.sleep(0.3); d=s.recv(65536); names={}
while len(d)>=8:
    o,x=struct.unpack_from('<II',d); size=x>>16
    if o==2 and x&0xffff==0: g,l=struct.unpack_from('<II',d,8); names[d[16:16+l-1].decode()]=g
    d=d[size:]
print('dmabuf offered','zwp_linux_dmabuf_v1' in names)
def bind(name,ver,new): n=name.encode()+b'\0'; return msg(2,0,struct.pack('<II',names[name],len(n))+n.ljust((len(n)+3)//4*4,b'\0')+struct.pack('<II',ver,new))
s.sendall(bind('wl_compositor',4,4)+bind('xdg_wm_base',1,5)+bind('zwp_linux_dmabuf_v1',3,6)+msg(4,0,struct.pack('<I',7))+msg(5,2,struct.pack('<II',8,7))+msg(8,1,struct.pack('<I',9))+msg(9,2,struct.pack('<I',7)+b'dmabuf\0\0')+msg(7,6))
time.sleep(0.3); d=s.recv(65536)
while len(d)>=8:
    o,x=struct.unpack_from('<II',d)
    if o==8: s.sendall(msg(8,4,d[8:12]))
    if o==6: print('layout',x&0xffff,[hex(v) for v in struct.unpack_from('<%dI'%((x>>16)//4-2),d,8)])
    d=d[x>>16:]
s.sendall(msg(6,1,struct.pack('<I',10)))
s.sendmsg([msg(10,1,struct.pack('<IIIII',0,START,STRIDE,0,0))],[(socket.SOL_SOCKET,socket.SCM_RIGHTS,struct.pack('i',buf))])
s.sendall(msg(10,3,struct.pack('<IiiII',11,W,H,0x34325258,0))+msg(7,1,struct.pack('<Iii',11,0,0))+msg(7,2,struct.pack('<iiii',0,0,W,H))+msg(7,6))
end=time.time()+float(sys.argv[1]); s.settimeout(0.5)
while time.time()<end:
    try: d=s.recv(65536)
    except socket.timeout: continue
    if not d: print('cut off'); break
    while len(d)>=8:
        o,x=struct.unpack_from('<II',d)
        if o==1 and x&0xffff==0: print('error',d[8:x>>16])
        d=d[x>>16:]
print('end')
