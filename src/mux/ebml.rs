//! Just enough Matroska (EBML) to read a file's Cues with their relative positions, which
//! FFmpeg's demuxer drops: the byte position of every indexed video keyframe block, so the output
//! layout can be computed without reading the clusters.

use crate::source::io::ByteSource;
use anyhow::{bail, Context};

#[derive(Clone, Copy, Debug)]
pub struct Cue {
    /// CueTime × TimestampScale, in nanoseconds.
    pub time_ns: i64,
    /// Absolute byte position of the cluster.
    pub cluster_pos: u64,
    /// CueRelativePosition: offset of the block inside the cluster's data, if the muxer wrote it.
    pub relative_pos: Option<u64>,
}

pub struct MkvIndex {
    pub cues: Vec<Cue>,
    /// End of the Segment's data (or of the file).
    pub segment_end: u64,
}

fn read_exact_at(src: &mut dyn ByteSource, off: u64, buf: &mut [u8]) -> anyhow::Result<()> {
    let mut done = 0;
    while done < buf.len() {
        let n = src.read_at(off + done as u64, &mut buf[done..])?;
        if n == 0 { bail!("unexpected end of file at {}", off + done as u64); }
        done += n;
    }
    Ok(())
}

/// EBML variable-length integer at `b[i..]`: (value, length). `id` keeps the marker bits.
fn vint(b: &[u8], i: usize, id: bool) -> Option<(u64, usize)> {
    let first = *b.get(i)?;
    if first == 0 { return None; }
    let len = first.leading_zeros() as usize + 1;
    if len > 8 || i + len > b.len() { return None; }
    let mut v = if id { first as u64 } else { (first as u64) & ((1u64 << (8 - len)) - 1) };
    for k in 1..len { v = (v << 8) | b[i + k] as u64; }
    if !id && v == (1u64 << (7 * len)) - 1 { v = u64::MAX; } // unknown size
    Some((v, len))
}

fn uint(b: &[u8]) -> u64 { b.iter().fold(0u64, |a, x| (a << 8) | *x as u64) }

/// (id, data offset, data size) of the element at `off`, reading its header from the source.
fn header_at(src: &mut dyn ByteSource, off: u64) -> anyhow::Result<(u64, u64, u64)> {
    let mut h = [0u8; 12];
    let n = src.read_at(off, &mut h)?;
    let (id, il) = vint(&h[..n], 0, true).context("bad EBML id")?;
    let (size, sl) = vint(&h[..n], il, false).context("bad EBML size")?;
    Ok((id, off + (il + sl) as u64, size))
}

/// Children of an element held in memory.
fn children(b: &[u8]) -> Vec<(u64, &[u8])> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let Some((id, il)) = vint(b, i, true) else { break };
        let Some((size, sl)) = vint(b, i + il, false) else { break };
        let start = i + il + sl;
        let end = if size == u64::MAX { b.len() } else { (start as u64 + size).min(b.len() as u64) as usize };
        out.push((id, &b[start..end]));
        i = end;
    }
    out
}

const SEGMENT: u64 = 0x18538067;
const SEEK_HEAD: u64 = 0x114D9B74;
const INFO: u64 = 0x1549A966;
const CUES: u64 = 0x1C53BB6B;
const CLUSTER: u64 = 0x1F43B675;
const TRACKS: u64 = 0x1654AE6B;

/// Reads the Cues of the first video track. None when the file has no Cues.
pub fn read_video_cues(src: &mut dyn ByteSource) -> anyhow::Result<Option<MkvIndex>> {
    let size = src.size();
    let (id, data, _) = header_at(src, 0)?;
    if id != 0x1A45DFA3 { bail!("not EBML"); }
    let (_, ebml_data, ebml_size) = header_at(src, 0)?;
    let seg_off = ebml_data + ebml_size;
    let (sid, seg_data, seg_size) = header_at(src, seg_off)?;
    let _ = data;
    if sid != SEGMENT { bail!("no Segment"); }
    let segment_end = if seg_size == u64::MAX { size } else { (seg_data + seg_size).min(size) };

    // Top-level elements up to the first Cluster; Cues may be there or behind a SeekHead entry.
    let mut timestamp_scale = 1_000_000u64;
    let mut cues_pos: Option<u64> = None;
    let mut track: Option<u64> = None;
    let mut off = seg_data;
    while off < segment_end {
        let (eid, edata, esize) = header_at(src, off)?;
        if eid == CLUSTER || esize == u64::MAX { break; }
        match eid {
            TRACKS => {
                let mut b = vec![0u8; esize as usize];
                read_exact_at(src, edata, &mut b)?;
                for (cid, entry) in children(&b) {
                    if cid != 0xAE || track.is_some() { continue; }
                    let (mut num, mut typ) = (None, 0);
                    for (k, v) in children(entry) { if k == 0xD7 { num = Some(uint(v)); } if k == 0x83 { typ = uint(v); } }
                    if typ == 1 { track = num; }
                }
            }
            SEEK_HEAD | INFO => {
                let mut b = vec![0u8; esize as usize];
                read_exact_at(src, edata, &mut b)?;
                for (cid, c) in children(&b) {
                    if eid == INFO && cid == 0x2AD7B1 { timestamp_scale = uint(c); }
                    if eid == SEEK_HEAD && cid == 0x4DBB {
                        let mut sid_v = 0; let mut pos = None;
                        for (k, v) in children(c) { if k == 0x53AB { sid_v = uint(v); } if k == 0x53AC { pos = Some(uint(v)); } }
                        if sid_v == CUES { cues_pos = pos.map(|p| seg_data + p); }
                    }
                }
            }
            CUES => { cues_pos = Some(off); }
            _ => {}
        }
        off = edata + esize;
    }
    let Some(cues_pos) = cues_pos else { return Ok(None) };
    let track = track.context("no video track in Tracks")?;
    let (cid, cdata, csize) = header_at(src, cues_pos)?;
    if cid != CUES { bail!("SeekHead points at {cid:x}, not Cues"); }
    let mut b = vec![0u8; csize as usize];
    read_exact_at(src, cdata, &mut b)?;
    let mut cues = Vec::new();
    for (pid, point) in children(&b) {
        if pid != 0xBB { continue; }
        let mut time = None;
        for (k, v) in children(point) {
            match k {
                0xB3 => time = Some(uint(v)),
                0xB7 => {
                    let (mut t, mut cp, mut rel) = (0, None, None);
                    for (kk, vv) in children(v) {
                        match kk { 0xF7 => t = uint(vv), 0xF1 => cp = Some(uint(vv)), 0xF0 => rel = Some(uint(vv)), _ => {} }
                    }
                    if t == track { if let (Some(tm), Some(cp)) = (time, cp) {
                        cues.push(Cue { time_ns: (tm as i128 * timestamp_scale as i128) as i64, cluster_pos: seg_data + cp, relative_pos: rel });
                    } }
                }
                _ => {}
            }
        }
    }
    cues.sort_by_key(|c| (c.cluster_pos, c.relative_pos.unwrap_or(0)));
    cues.dedup_by_key(|c| (c.cluster_pos, c.relative_pos));
    Ok(Some(MkvIndex { cues, segment_end }))
}
