# Extracts the PCM track (track 2) of a canopy-sar MP4 into a PCM record file (i64 position,
# u32 frames, data per fragment), putting the channels back in Aether's order.
#   tools/mp4-pcm.py in.mp4 out.pcmrec <channels> [order: comma-separated Aether index of each output channel]
import struct, sys
f = open(sys.argv[1], 'rb'); out = open(sys.argv[2], 'wb'); ch = int(sys.argv[3])
perm = [int(x) for x in sys.argv[4].split(',')] if len(sys.argv) > 4 else list(range(ch))
size = f.seek(0, 2); off = 0
def box(b, i): s, t = struct.unpack_from('>I4s', b, i); return s, t
while off < size:
    f.seek(off); h = f.read(16); s, t = struct.unpack('>I4s', h[:8])
    if t == b'moof':
        f.seek(off); m = f.read(s); i = 8
        while i < s:
            bs, bt = box(m, i)
            if bt == b'traf':
                j = i + 8; tid = None; base = None; frames = 0; doff = None; sizes = 0
                while j < i + bs:
                    cs, ct = box(m, j)
                    if ct == b'tfhd': tid = struct.unpack_from('>I', m, j + 12)[0]
                    if ct == b'tfdt': base = struct.unpack_from('>Q', m, j + 12)[0]
                    if ct == b'trun':
                        n, doff = struct.unpack_from('>Ii', m, j + 12)
                        for k in range(n):
                            d, z = struct.unpack_from('>II', m, j + 20 + 8 * k); frames += d; sizes += z
                    j += cs
                if tid == 2:
                    f.seek(off + doff); data = f.read(sizes)
                    bpf = 3 * ch; o = bytearray(len(data))
                    for c in range(ch):
                        a = perm[c]
                        for q in range(3):
                            o[3*a+q::bpf] = data[3*c+q::bpf]
                    out.write(struct.pack('<qI', base, frames)); out.write(o)
            i += bs
    off += s
