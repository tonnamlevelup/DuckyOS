# วาดด้วย OpenGL ES ผ่าน EGL แบบไม่มีหน้าต่าง อ่านกลับมาตรวจสีทุกจุด แล้ววัดความเร็ว | python3 egl.py [ขนาด] ในห้อง Debian
# ต้องได้ "wrong points 0" และชื่อการ์ดขึ้นต้นด้วย virgl
import ctypes as C, time, sys, os
print('dri', os.path.exists('/dev/dri/renderD128'), os.environ.get('LIBGL_ALWAYS_SOFTWARE'))
egl=C.CDLL('libEGL.so.1'); gl=C.CDLL('libGLESv2.so.2')
P=C.c_void_p; I=C.c_int; U=C.c_uint; F=C.c_float
egl.eglGetPlatformDisplay.restype=P; egl.eglGetPlatformDisplay.argtypes=[U,P,P]
egl.eglQueryString.restype=C.c_char_p; egl.eglQueryString.argtypes=[P,I]
egl.eglInitialize.argtypes=[P,P,P]; egl.eglChooseConfig.argtypes=[P,P,P,I,P]
egl.eglCreateContext.restype=P; egl.eglCreateContext.argtypes=[P,P,P,P]; egl.eglMakeCurrent.argtypes=[P,P,P,P]
gl.glGetString.restype=C.c_char_p
t0=time.time()
d=egl.eglGetPlatformDisplay(0x31DD,None,None)
ma,mi=I(),I()
print('init',egl.eglInitialize(d,C.byref(ma),C.byref(mi)),ma.value,mi.value,hex(egl.eglGetError()),'%.0f ms'%((time.time()-t0)*1000))
print('vendor',egl.eglQueryString(d,0x3053),egl.eglQueryString(d,0x3054))
egl.eglBindAPI(0x30A0)
cfg=P(); n=I()
egl.eglChooseConfig(d,(I*5)(0x3033,0,0x3040,4,0x3038),C.byref(cfg),1,C.byref(n))
ctx=egl.eglCreateContext(d,cfg,None,(I*3)(0x3098,3,0x3038))
print('context',bool(ctx),hex(egl.eglGetError()),'current',egl.eglMakeCurrent(d,None,None,ctx),hex(egl.eglGetError()))
for k in (0x1F00,0x1F01,0x1F02): print(gl.glGetString(k))
W=H=int(sys.argv[1]) if len(sys.argv)>1 else 256
t=U(); f=U()
gl.glGenTextures(1,C.byref(t)); gl.glBindTexture(0x0DE1,t); gl.glTexImage2D(0x0DE1,0,0x1908,W,H,0,0x1908,0x1401,None)
gl.glTexParameteri(0x0DE1,0x2801,0x2600); gl.glTexParameteri(0x0DE1,0x2800,0x2600)
gl.glGenFramebuffers(1,C.byref(f)); gl.glBindFramebuffer(0x8D40,f); gl.glFramebufferTexture2D(0x8D40,0x8CE0,0x0DE1,t,0)
print('fbo',hex(gl.glCheckFramebufferStatus(0x8D40)))
def sh(kind,src):
    s=gl.glCreateShader(kind); p=C.c_char_p(src); gl.glShaderSource(s,1,C.byref(p),None); gl.glCompileShader(s)
    ok=I(); gl.glGetShaderiv(s,0x8B81,C.byref(ok)); 
    if not ok.value:
        b=C.create_string_buffer(999); gl.glGetShaderInfoLog(s,999,None,b); print('shader',b.value)
    return s
p=gl.glCreateProgram()
gl.glAttachShader(p,sh(0x8B31,b'attribute vec2 a; varying vec2 v; uniform float s; void main(){v=a; gl_Position=vec4(a*s,0.0,1.0);}'))
gl.glAttachShader(p,sh(0x8B30,b'precision mediump float; varying vec2 v; void main(){gl_FragColor=vec4(v*0.5+0.5,1.0,1.0);}'))
gl.glBindAttribLocation(p,0,b'a'); gl.glLinkProgram(p); gl.glUseProgram(p)
gl.glUniform1f(gl.glGetUniformLocation(p,b's'),F(1.0))
v=(F*8)(-1,-1,1,-1,-1,1,1,1)
b=U(); gl.glGenBuffers(1,C.byref(b)); gl.glBindBuffer(0x8892,b); gl.glBufferData(0x8892,32,v,0x88E4)
gl.glVertexAttribPointer(0,2,0x1406,0,0,None); gl.glEnableVertexAttribArray(0)
gl.glViewport(0,0,W,H); gl.glClearColor(F(0),F(0),F(0),F(1)); gl.glClear(0x4000)
gl.glDrawArrays(5,0,4)
buf=(C.c_ubyte*(W*H*4))()
t1=time.time(); gl.glReadPixels(0,0,W,H,0x1908,0x1401,buf); print('read %.2f ms'%((time.time()-t1)*1000))
bad=0
for y in range(0,H,7):
    for x in range(0,W,7):
        o=(y*W+x)*4; want=((x+.5)/W*255,(y+.5)/H*255,255,255)
        bad+=any(abs(a-b)>1.6 for a,b in zip(buf[o:o+4],want))
print('wrong points',bad,'error',hex(gl.glGetError()))
t1=time.time(); N=2000
for i in range(N):
    gl.glClear(0x4000); gl.glDrawArrays(5,0,4)
    if i%20==19: gl.glFinish()
print('%d draws of %dx%d with 100 finishes: %.1f ms'%(N,W,H,(time.time()-t1)*1000))
t1=time.time()
for i in range(100): gl.glFinish()
print('finish %.3f ms each'%((time.time()-t1)*10))
t1=time.time()
for i in range(20): gl.glClear(0x4000); gl.glReadPixels(0,0,W,H,0x1908,0x1401,buf)
print('read back %.2f ms each'%((time.time()-t1)*50))
