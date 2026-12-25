# An independent model of the format 2 encodings (spec F10 section 13.2). It prints the
# digest and length of each payload, record hash and wire page that tests.rs freezes. It
# shares no code with the encoder, so run it again when the specified encoding changes.
import struct,hashlib,uuid
H=lambda b:hashlib.sha256(b).digest()
u64=lambda v:struct.pack('<Q',v); i64=lambda v:struct.pack('<q',v); u32=lambda v:struct.pack('<I',v)
U=lambda n:uuid.UUID(int=n).bytes
s=lambda x:u64(len(x))+x
S=U(0x51);D=U(0xd1);D2=U(0xd2);Z=bytes(32);N=U(0)
def idmap(pred,members):
    b=pred+u64(len(members))
    for o,i,f in members:
        b+=u64(o)+i+u64(len(f))
        for a,e,p in f: b+=a+u64(e)+u64(p)
    return b
dig=lambda m:H(b'sparkles-public-identity-map-v2\0'+m)
L=dig(idmap(Z,[(0,D,[])]))
def hdr(ds,lin,pos,h,inc=N,ep=0): return u32(2)+S+ds+lin+u64(pos)+h+inc+u64(ep)
def rec(ds,lin,pos,parent,tag,pay,inc=N,ep=0): return H(b'sparkles-replication-record-v2\0'+hdr(ds,lin,pos,parent,inc,ep)+bytes([tag])+H(pay))
def changes(c):
    c=sorted(c); b=b'sparkles-replication-changes-v1\0'+u64(len(c))
    for t,l in c: b+=bytes([t])+s(l)
    return H(b)
q1=b'<http://e/s> <http://e/p> <http://e/o>'; q2=b'<http://e/s> <http://e/p> "v" <http://e/g>'
ch=changes([(1,q1),(0,q2)])
meta=u64(1)+i64(1700000000123)+bytes([2])+u64(1)+u64(1)+u64(5)+bytes([1])+u64(9)+b'\1'+s(b'hello')+b'\0'
data=D+u64(0)+meta+b'\1'+b'\1'+s(b'topic')+U(0xb1)+u64(4)+u64(1)+b'\2'+b'\1'+u64(1)+u64(3)+u64(7)+b'\1'+b'\0'+bytes([0xcc])*32+b'\1'+s(b'ctl')+ch
r1=rec(D,L,1,Z,1,data)
sett=s(b'')+s(b't1')+u64(2)+s(b'gone.json')+b'\0'+s(b'prefixes.json')+b'\1'+s(b'{}')+u64(2)+s(b'ex')+b'\1'+s(b'http://e/')+s(b'old')+b'\0'+b'\0'+b'\1'+bytes([0xee])*32
r2=rec(D,L,2,r1,2,sett)
m2=idmap(L,[(0,D2,[(D,1,2)])]); L2=dig(m2)
dec=H(b'sparkles-local-promotion-v2\0'+S+D+u64(2)+r2+L2)
term=D+u64(2)+r2+dec+m2+L2
r3=rec(D2,L2,3,r2,5,term)
life=U(0xb1)+u64(1)+s(b'topic')+b'\1'+b'\1'+D+u64(1)+b'\0'+b'\1'+u64(1)+s(b'protected')+s(b'\1')
r4=rec(D2,L2,4,r3,3,life)
ctl=u64(1)+b'\1'+D2+D2+u64(1)+u64(1)+r1+s(b'frame')
r5=rec(D2,L2,5,r4,4,ctl)
cut=hdr(D2,L2,3,r3)+u64(3)+b'\1'+u64(1)+D2+u64(1)+u64(0)+b'\1'+s(b't1')+b'\1'+dec+m2
for n,v in dict(data=data,settings=sett,term=term,branch=life,control=ctl,r1=r1,r2=r2,r3=r3,r4=r4,r5=r5,cut=H(cut)).items():
    print(n, v.hex() if len(v)==32 else H(v).hex(), len(v))

# The binary wire: RDF Patch rows in the Thrift compact protocol.
def var(n):
    b=b''
    while n>=128: b+=bytes([n&127|128]); n>>=7
    return b+bytes([n])
def st(*fields):
    b=b'';last=0
    for i,ty,v in fields: b+=bytes([(i-last)<<4|ty])+v; last=i
    return b+b'\0'
t=lambda i,x:(i,8,var(len(x.encode()))+x.encode())
o=lambda i,v:(i,12,v)
XI='http://www.w3.org/2001/XMLSchema#integer'
iri=lambda x:st(o(1,st(t(1,x))))
lit=lambda x:st(o(3,st(*([t(1,x)] if isinstance(x,str) else [t(1,str(x)),t(3,XI)]))))
head=lambda n,x:st(o(1,st(t(1,n),o(2,lit(x)))))
txn=lambda c:st((6,5,var(c*2)))
def row(ds,lin,pos,parent,h,name,pay,end):
    f=[('replicationFormat',2),('streamId',str(uuid.UUID(bytes=S))),('datasetId',str(uuid.UUID(bytes=ds))),
       ('lineage',lin.hex()),('streamPos',pos),('parentRecordHash',parent.hex()),
       ('clusterIncarnation',str(uuid.UUID(int=0))),('fencingEpoch',0),('recordHash',h.hex()),('variant',name),('payload',pay.hex())]
    return b''.join(head(*x) for x in f)+end
spo=lambda ob,*g:st(o(1,iri('http://e/s')),o(2,iri('http://e/p')),o(3,ob),*g)
quads=txn(0)+st(o(2,spo(iri('http://e/o'))))+st(o(3,spo(lit('v'),o(4,iri('http://e/g')))))+txn(1)
z=txn(3)
wire=(row(D,L,1,Z,r1,'data-commit',data,quads)+row(D,L,2,r1,r2,'settings-update',sett,z)
    +row(D2,L2,3,r2,r3,'term-start',term,z)+row(D2,L2,4,r3,r4,'branch-lifecycle',life,z)
    +row(D2,L2,5,r4,r5,'control-only',ctl,z))
print('wire', H(wire).hex(), len(wire))
