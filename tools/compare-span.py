# Compares two PCM record files over the frames both cover (by position, regardless of chunking).
#   tools/compare-span.py a.pcmrec b.pcmrec <channels>
import struct, sys
ch = int(sys.argv[3]); bpf = 3 * ch
def flat(p):
    b = open(p, 'rb').read(); i = 0; segs = []
    while i < len(b):
        pos, n = struct.unpack_from('<qI', b, i); segs.append((pos, b[i+12:i+12+n*bpf])); i += 12 + n * bpf
    start = segs[0][0]; end = max(p + len(d)//bpf for p, d in segs)
    buf = bytearray((end - start) * bpf); have = bytearray(end - start)
    for p, d in segs:
        buf[(p-start)*bpf:(p-start)*bpf+len(d)] = d; have[p-start:p-start+len(d)//bpf] = b'\1' * (len(d)//bpf)
    return start, end, buf, have
sa, ea, A, ha = flat(sys.argv[1]); sb, eb, B, hb = flat(sys.argv[2])
s, e = max(sa, sb), min(ea, eb)
print(f"a {sa}..{ea}  b {sb}..{eb}  overlap {s}..{e} ({(e-s)/48000:.2f} s)")
x = A[(s-sa)*bpf:(e-sa)*bpf]; y = B[(s-sb)*bpf:(e-sb)*bpf]
if x == y: print("overlap BIT-IDENTICAL"); sys.exit(0)
diffs = 0; mx = 0; first = None
v = lambda b, k: (lambda q: q - (1 << 24) if q & 0x800000 else q)(b[3*k] | b[3*k+1] << 8 | b[3*k+2] << 16)
for k in range(len(x)//3):
    if x[3*k:3*k+3] != y[3*k:3*k+3]:
        d = abs(v(x, k) - v(y, k)); diffs += 1; mx = max(mx, d)
        if first is None: first = (s + k//ch, k % ch)
print("differing", diffs, "of", len(x)//3, "max LSB", mx, "first (frame, ch)", first); sys.exit(1)
