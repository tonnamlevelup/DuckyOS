# โปรแกรมเกเรกับการ์ดจอ Intel: สั่งมั่ว ปิดกลางคัน แย่งกัน | python3 i915fuzz.py วินาที [SEED] ในห้อง Debian
# หลังจบ: คำสั่ง gpu ต้องเหลือ 0 contexts, 0 MB และ free กลับเท่าเดิม
import os, fcntl, struct, random, time, sys, mmap, ctypes
end=time.time()+float(sys.argv[1]); R=random.Random(int(sys.argv[2]) if len(sys.argv)>2 else 1); n=0; bad={}; good=0; ran=0
def io(fd,nr,b):
    global n,good
    n+=1; b=bytearray(b)
    try: fcntl.ioctl(fd,(3<<30)|(len(b)<<16)|0x6400|nr,b,True); good+=1; return b
    except OSError as e: bad[e.errno]=bad.get(e.errno,0)+1
    except OverflowError: pass
def u(): return R.choice([0,1,2,3,7,16,64,255,4096,65535,65536,1<<20,1<<31,0xffffffff,R.getrandbits(32),R.randrange(1,40)])
def far(): return R.choice([4096,8192,1<<20,1<<32,(1<<47)-4096,(1<<48)-(1<<21),0xffff800000001000,R.randrange(1,1<<14)<<12,R.getrandbits(36)<<12,u()])
files=[]; maps=[]; fds=[]
while time.time()<end:
    if len(files)<5 or R.random()<0.003: files.append(dict(fd=os.open('/dev/dri/renderD128',os.O_RDWR|os.O_CLOEXEC),h=[],c=[0],s=[]))
    if len(files)>9: os.close(files.pop(R.randrange(len(files)))['fd'])
    f=R.choice(files); fd=f['fd']; r=R.random(); some=lambda k: R.choice(f[k]) if f[k] and R.random()<0.9 else u()
    if r<0.16:
        size=R.choice([1,4096,8192,65536,1<<20,1<<21]) if R.random()<.95 else u()<<R.choice([0,12])
        b=io(fd,0x5b,struct.pack('QII',size,0,0))
        if b: f['h'].append(struct.unpack_from('I',b,8)[0])
        if len(f['h'])>60: io(fd,0x09,struct.pack('II',f['h'].pop(0),0))
    elif r<0.24 and f['h']:
        b=io(fd,0x64,struct.pack('IIQQQ',R.choice(f['h']),0,0,2,0))
        if b:
            try: m=mmap.mmap(fd,4096,mmap.MAP_SHARED,3,offset=struct.unpack_from('Q',b,8)[0]); k=R.randrange(1,200); m[0:4*k]=struct.pack('%dI'%k,*[R.choice([0,0x05000000,0x7a000004,0x10000002,0x18800101,0x11000001,u()]) for _ in range(k)]); maps.append(m)
            except (OSError,ValueError): pass
        if len(maps)>30: maps.pop(0).close()
    elif r<0.30: 
        b=io(fd,0x6d,struct.pack('II',0,0))
        if b: f['c'].append(struct.unpack_from('I',b)[0])
    elif r<0.33: 
        c=some('c'); io(fd,0x6e,struct.pack('II',c,0)); f['c']=[x for x in f['c'] if x!=c or c==0]
    elif r<0.62 and f['h']:
        k=R.randrange(1,8); hs=[some('h') for _ in range(k)] if R.random()<.3 else R.sample(f['h'],min(k,len(f['h'])))
        places=[(i+1)*(4<<20)+(R.randrange(4)<<22) for i in range(len(hs))] if R.random()<.8 else [far() for _ in hs]
        arr=b''.join(struct.pack('IIQQQQQQ',h,0 if R.random()<.99 else 1,0,0,p,0x18 if R.random()<.98 else u(),0,0) for h,p in zip(hs,places)); a=ctypes.create_string_buffer(arr)
        fn=R.randrange(0,3); fe=b''.join(struct.pack('II',some('s'),R.choice([1,2,3])) for _ in range(fn)); fb=ctypes.create_string_buffer(fe or b'\0')
        if io(fd,0x69,struct.pack('QIIIIIIQQQQ',ctypes.addressof(a),len(hs),R.choice([0,0,0,8,u()]),R.choice([0,8,4096,u()]),0,0,fn,ctypes.addressof(fb),R.choice([0,1,1,1,1,u()])|1<<18|1<<11|1<<12|(1<<19 if fn else 0),some('c'),0)): ran+=1
    elif r<0.67: io(fd,0x6c,struct.pack('IIq',some('h'),0,R.choice([0,1000,1000000,-1])))
    elif r<0.70: io(fd,0x57,struct.pack('II',some('h'),0))
    elif r<0.76 and f['h']: h=f['h'].pop(R.randrange(len(f['h']))); io(fd,0x09,struct.pack('II',h,0))
    elif r<0.80:
        b=io(fd,0x2d,struct.pack('IIi',some('h'),R.choice([0,0x80002]),0))
        if b: fds.append(struct.unpack_from('i',b,8)[0])
        if len(fds)>30: os.close(fds.pop(R.randrange(len(fds))))
    elif r<0.84 and fds:
        b=io(fd,0x2e,struct.pack('IIi',0,0,R.choice(fds)))
        if b: f['h'].append(struct.unpack_from('I',b)[0]); f['h']=list(set(f['h']))
    elif r<0.88:
        b=io(fd,0xbf,struct.pack('II',0,R.choice([0,1])))
        if b: f['s'].append(struct.unpack_from('I',b)[0])
        if len(f['s'])>40: io(fd,0xc0,struct.pack('II',f['s'].pop(0),0))
    elif r<0.92 and f['s']:
        l=(ctypes.c_uint32*3)(some('s'),some('s'),some('s')); io(fd,0xc3,struct.pack('QqIIII',ctypes.addressof(l),R.choice([0,time.monotonic_ns()+1000000]),R.randrange(1,4),R.choice([0,1,2,3]),0,0))
    elif r<0.94 and f['s']:
        b=io(fd,0xc1,struct.pack('IIiI',some('s'),1,-1,0))
        if b: fds.append(struct.unpack_from('i',b,8)[0])
    elif r<0.95 and fds:
        for q,z in ((0xc0086202,8),(0x40086203,8),(0x40086200,8),(0xc0303e03,48),(0xc0383e04,56)):
            try: fcntl.ioctl(R.choice(fds),q,bytearray(struct.pack('%dI'%(z//4),*[R.choice([0,1,R.choice(fds)]) for _ in range(z//4)])),True)
            except OSError: pass
    else: io(fd,R.randrange(0,256),struct.pack('%dI'%(k:=R.randrange(1,31)),*[u() for _ in range(k)]))
    if R.random()<0.0008 and os.fork()==0: time.sleep(R.random()*0.2); os.kill(os.getpid(),R.choice([9,11]))
print('done',n,'calls',good,'good',ran,'jobs',bad)
