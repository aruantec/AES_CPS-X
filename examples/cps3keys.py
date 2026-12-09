# CPS-3 key recovery from a set's BIOS (needs the z3-solver package).
# usage: python cps3keys.py <reference set.zip> <target set.zip> [attempts]
# The reference plaintext is SFIII 3rd Strike's BIOS, decrypted with the key
# cps3keys_padding.py recovers from its zero-padding runs:
#   python cps3keys_padding.py sfiii3.zip sfiii3_euro.29f400.u2 48 32472 4
# Where the target's plaintext matches the reference, ciphertext ^ plaintext
# is the target's mask; a mask repeats 16 bits in both halves, so matching
# words select themselves. Random 14-word subsets are solved and the key
# explaining the most words wins.
import zipfile,sys,struct,random,collections
from z3 import BitVec, BitVecVal, Solver, RotateLeft, sat, Extract
def rol(v,n): return ((v<<n)|(v>>(16-n)))&0xffff
def rx(v,x):
    res=(v+rol(v,2))&0xffff
    return rol(res,4)^(res&(v^x))
def m_py(addr,K1,K2):
    a=(addr^K1)&0xffffffff
    v=(a&0xffff)^0xffff; v=rx(v,K2&0xffff); v^=(a>>16)^0xffff; v=rx(v,K2>>16); v^=(a&0xffff)^(K2&0xffff)
    return (v|(v<<16))&0xffffffff
def words(zp):
    z=zipfile.ZipFile(zp); n=[x for x in z.namelist() if x.endswith('.u2')][0]
    b=z.read(n); return struct.unpack('>%dI'%(len(b)//4),b)
ref=words(sys.argv[1]); RK1,RK2=0xa55432b4,0x0c129981
P=[ref[i]^m_py(i*4,RK1,RK2) for i in range(0x8000)]
w=words(sys.argv[2])
cand=[i for i in range(0x8000) if (P[i]>>16)!=(P[i]&0xffff) and ((w[i]^P[i])>>16)==((w[i]^P[i])&0xffff)]
print('words whose mask fits:', len(cand))
def rotxor(val, xv):
    res = val + RotateLeft(val,2)
    return RotateLeft(res,4) ^ (res & (val ^ xv))
k1=BitVec('k1',32); k2=BitVec('k2',32)
def mask(addr):
    a = BitVecVal(addr,32) ^ k1
    lo16 = Extract(15,0,a); hi16 = Extract(31,16,a)
    k2lo = Extract(15,0,k2); k2hi = Extract(31,16,k2)
    v = rotxor(lo16 ^ 0xffff, k2lo)
    v = v ^ hi16 ^ 0xffff
    v = rotxor(v, k2hi)
    return v ^ lo16 ^ k2lo
random.seed(3)
best=None
for attempt in range(int(sys.argv[3]) if len(sys.argv)>3 else 8):
    s=Solver(); s.set('timeout', 120000)
    for i in random.sample(cand, min(14,len(cand))):
        s.add(mask(i*4)==BitVecVal((w[i]^P[i])&0xffff,16))
    if s.check()!=sat: continue
    md=s.model(); K1=md[k1].as_long(); K2=md[k2].as_long()
    fit=sum(1 for i in cand if (w[i]^m_py(i*4,K1,K2))==P[i])
    if best is None or fit>best[0]: best=(fit,K1,K2)
    if fit*10 > len(cand)*9: break
if best:
    fit,K1,K2=best
    dec=[w[i]^m_py(i*4,K1,K2) for i in range(0x8000)]
    same=sum(1 for i in range(0x8000) if dec[i]==P[i])
    print('keys %08x %08x  fits %d of %d candidates; identical words %d'%(K1,K2,fit,len(cand),same))
    print('vectors:', [hex(x) for x in dec[:4]])
else:
    print('no fit')
