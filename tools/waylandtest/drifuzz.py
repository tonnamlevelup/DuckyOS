# โปรแกรมเกเรกับ /dev/dri/renderD128: สั่งมั่ว ปิดกลางคัน แย่งกัน | python3 drifuzz.py วินาที [SEED] ในห้อง Debian
# หลังจบ: คำสั่ง gpu ต้องเหลือ 0 pictures, gpu check ต้องถูกทุกจุด, free กลับเท่าเดิม
import os, fcntl, struct, random, time, sys, mmap, signal
end=time.time()+float(sys.argv[1]); R=random.Random(int(sys.argv[2]) if len(sys.argv)>2 else 1); n=0; bad={}; good=0
def io(fd,nr,b):
    global n,good
    n+=1; b=bytearray(b)
    try: fcntl.ioctl(fd,(3<<30)|(len(b)<<16)|0x6400|nr,b,True); good+=1; return b
    except OSError as e: bad[e.errno]=bad.get(e.errno,0)+1
    except OverflowError: pass
cards=[]; maps=[]; fds=[]; kids=0
def u(): return R.choice([0,1,2,3,7,16,64,255,4096,65535,65536,1<<20,1<<31,0xffffffff,R.getrandbits(32),R.randrange(1,40)])
while time.time()<end:
    if len(cards)<6 or R.random()<0.002: cards.append([os.open('/dev/dri/renderD128',os.O_RDWR|os.O_CLOEXEC),[]])
    if len(cards)>12: os.close(cards.pop(R.randrange(len(cards)))[0])
    fd,h=R.choice(cards); r=R.random(); some=lambda: R.choice(h)[0] if h and R.random()<0.85 else u()
    if r<0.18:
        w,t=R.choice([1,16,64,256,1024]),R.choice([1,16,64,512]); b=io(fd,0x44,struct.pack('14I',2,R.choice([1,2,67]),10,w,t,1,1,0,0,0,0,0,w*t*4,0)) if R.random()<.7 else io(fd,0x44,struct.pack('14I',0,64,16,65536,1,1,1,0,0,0,0,0,65536,0))
        if b: h.append((struct.unpack_from('I',b,40)[0],w*t*4))
    elif r<0.22: io(fd,0x44,struct.pack('14I',*[u() for _ in range(14)]))
    elif r<0.34 and h:
        x=R.choice(h); b=io(fd,0x41,struct.pack('QII',0,x[0],0))
        if b:
            try: m=mmap.mmap(fd,R.choice([4096,65536,x[1],8192]),mmap.MAP_SHARED,3,offset=struct.unpack_from('Q',b)[0]); m[0:4]=b'0123'; maps.append(m)
            except (OSError,ValueError,IndexError): pass
        if len(maps)>40: maps.pop(R.randrange(len(maps))).close()
    elif r<0.55: io(fd,R.choice([0x46,0x47]),struct.pack('11I',some(),R.choice([0,0,u()]),0,0,R.choice([1,16,64,u()]),R.choice([1,16,u()]),1,R.choice([0,0,u()]),R.choice([0,0,u()]),R.choice([0,64*4,u()]),R.choice([0,u()])))
    elif r<0.65:
        k=R.randrange(0,64); body=struct.pack('%dI'%k,*[R.choice([0,u(),R.randrange(1,50)|R.randrange(0,20)<<16]) for _ in range(k)]); hs=[some() for _ in range(R.randrange(0,4))]
        import ctypes; c=ctypes.create_string_buffer(body or b'\0'); l=(ctypes.c_uint32*4)(*hs[:4])
        io(fd,0x42,struct.pack('IIQQIiIIIIQQ',R.choice([0,0,0,0,1,2]),len(body),ctypes.addressof(c),ctypes.addressof(l),len(hs),-1,0,0,0,0,0,0))
    elif r<0.72: io(fd,0x48,struct.pack('II',some(),R.choice([0,1])))
    elif r<0.80 and h: x=h.pop(R.randrange(len(h))); io(fd,0x09,struct.pack('II',x[0],0))
    elif r<0.86:
        b=io(fd,0x2d,struct.pack('IIi',some(),R.choice([0,0x80002]),0))
        if b: fds.append(struct.unpack_from('i',b,8)[0])
        if len(fds)>30: os.close(fds.pop(R.randrange(len(fds))))
    elif r<0.92 and fds:
        b=io(fd,0x2e,struct.pack('IIi',0,0,R.choice(fds)))
        if b: h.append((struct.unpack_from('I',b)[0],4096))
    elif r<0.97: io(fd,R.randrange(256),bytes(R.getrandbits(8) for _ in range(R.choice([0,4,8,16,44,56,64,200]))))
    elif r<0.975:
        kids+=1; p=os.fork()
        if p==0:
            signal.alarm(1)
            while True: io(fd,0x48,struct.pack('II',1,0)); io(fd,0x44,struct.pack('14I',2,1,10,512,512,1,1,0,0,0,0,0,1<<20,0))
        time.sleep(0.02); os.kill(p,9); os.waitpid(p,0)
print('asked',n,'accepted',good,'refused',dict(sorted(bad.items())),'children killed',kids)
