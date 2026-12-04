//! ISO BMFF box writing: big-endian fields and size back-patching.

#[derive(Default)]
pub struct W { pub b: Vec<u8>, open: Vec<usize> }

impl W {
    pub fn new() -> Self { W::default() }
    pub fn u8(&mut self, v: u8) -> &mut Self { self.b.push(v); self }
    pub fn u16(&mut self, v: u16) -> &mut Self { self.b.extend_from_slice(&v.to_be_bytes()); self }
    pub fn u32(&mut self, v: u32) -> &mut Self { self.b.extend_from_slice(&v.to_be_bytes()); self }
    pub fn i32(&mut self, v: i32) -> &mut Self { self.b.extend_from_slice(&v.to_be_bytes()); self }
    pub fn u64(&mut self, v: u64) -> &mut Self { self.b.extend_from_slice(&v.to_be_bytes()); self }
    pub fn bytes(&mut self, v: &[u8]) -> &mut Self { self.b.extend_from_slice(v); self }
    /// Opens a box; `full` adds version and flags.
    pub fn begin(&mut self, typ: &[u8; 4], full: Option<(u8, u32)>) -> &mut Self {
        self.open.push(self.b.len());
        self.u32(0).bytes(typ);
        if let Some((v, f)) = full { self.u32((v as u32) << 24 | (f & 0xFF_FFFF)); }
        self
    }
    pub fn end(&mut self) -> &mut Self {
        let s = self.open.pop().expect("unbalanced box");
        let size = (self.b.len() - s) as u32;
        self.b[s..s + 4].copy_from_slice(&size.to_be_bytes());
        self
    }
    pub fn len(&self) -> usize { self.b.len() }
}

/// (type, start, header length, total size) of the boxes in `b[start..end]`.
pub fn children(b: &[u8], start: usize, end: usize) -> Vec<([u8; 4], usize, usize, usize)> {
    let mut out = Vec::new();
    let mut i = start;
    while i + 8 <= end {
        let mut size = u32::from_be_bytes(b[i..i + 4].try_into().unwrap()) as usize;
        let typ: [u8; 4] = b[i + 4..i + 8].try_into().unwrap();
        let mut hdr = 8;
        if size == 1 { size = u64::from_be_bytes(b[i + 8..i + 16].try_into().unwrap()) as usize; hdr = 16; }
        if size == 0 { size = end - i; }
        if size < hdr || i + size > end { break; }
        out.push((typ, i, hdr, size));
        i += size;
    }
    out
}
