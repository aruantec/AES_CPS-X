import zipfile,sys,struct
from z3 import BitVec, BitVecVal, Solver, RotateLeft, sat, Extract
b=zipfile.ZipFile(sys.argv[1]).read(sys.argv[2])
w=struct.unpack('>%dI'%(len(b)//4),b)
def rotxor(val, xv):
    res = val + RotateLeft(val,2)
    return RotateLeft(res,4) ^ (res & (val ^ xv))
k1=BitVec('k1',32); k2=BitVec('k2',32); F=BitVec('F',16)
def mask(addr):
    a = BitVecVal(addr,32) ^ k1
    lo16 = Extract(15,0,a); hi16 = Extract(31,16,a)
    k2lo = Extract(15,0,k2); k2hi = Extract(31,16,k2)
    v = rotxor(lo16 ^ 0xffff, k2lo)
    v = v ^ hi16 ^ 0xffff
    v = rotxor(v, k2hi)
    return v ^ lo16 ^ k2lo
START=int(sys.argv[4]); STEP=int(sys.argv[5])
s=Solver(); s.set('timeout', 600000)
for j in range(int(sys.argv[3]) if len(sys.argv)>3 else 16):
    i=START+j*STEP
    s.add(mask(i*4) == (BitVecVal(w[i]&0xffff,16) ^ F))
r=s.check(); print(r)
if r==sat:
    md=s.model(); K1=md[k1].as_long(); K2=md[k2].as_long(); FF=md[F].as_long()
    print('keys %08x %08x filler %04x'%(K1,K2,FF))
    def rol(v,n): return ((v<<n)|(v>>(16-n)))&0xffff
    def rx(v,x):
        res=(v+rol(v,2))&0xffff
        return rol(res,4)^(res&(v^x))
    def m_py(addr):
        a=(addr^K1)&0xffffffff
        v=(a&0xffff)^0xffff; v=rx(v,K2&0xffff); v^=(a>>16)^0xffff; v=rx(v,K2>>16); v^=(a&0xffff)^(K2&0xffff)
        return (v|(v<<16))&0xffffffff
    ok=sum(1 for i in range(START,START+180) if (w[i]^m_py(i*4))==(FF|FF<<16))
    print('run words matching filler: %d of 180'%ok)
    import collections
    dec=[w[i]^m_py(i*4) for i in range(0x8000)]
    print('most common:', [(hex(k),n) for k,n in collections.Counter(dec).most_common(5)])
    print('first decrypted words:', [hex(w[i]^m_py(i*4)) for i in range(8)])
