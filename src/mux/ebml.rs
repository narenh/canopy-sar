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

/// One Tracks entry.
#[derive(Clone, Debug)]
pub struct TrackEntry {
    pub number: u64,
    /// 1 video, 2 audio, 0x11 subtitle.
    pub kind: u64,
    pub codec_id: String,
    pub codec_private: Vec<u8>,
    /// ContentCompression of the track's frames: (algorithm, settings). 0 zlib, 3 header stripping.
    pub compression: Option<(u64, Vec<u8>)>,
    /// A ContentEncoding other than compression (encryption).
    pub encrypted: bool,
}

/// What precedes the first Cluster: Info, Tracks, and where the Cues are.
pub struct MkvHead {
    pub seg_data: u64,
    pub segment_end: u64,
    pub timestamp_scale: u64,
    pub tracks: Vec<TrackEntry>,
    pub cues_pos: Option<u64>,
    pub writing_app: String,
}

/// One CueTrackPositions entry.
#[derive(Clone, Copy, Debug)]
pub struct TrackCue {
    /// CueTime, in TimestampScale ticks.
    pub time: u64,
    /// Absolute byte position of the cluster.
    pub cluster_pos: u64,
    pub relative_pos: Option<u64>,
    /// CueDuration, in ticks.
    pub duration: Option<u64>,
}

fn track_entry(entry: &[u8]) -> TrackEntry {
    let mut t = TrackEntry { number: 0, kind: 0, codec_id: String::new(), codec_private: Vec::new(), compression: None, encrypted: false };
    for (k, v) in children(entry) {
        match k {
            0xD7 => t.number = uint(v),
            0x83 => t.kind = uint(v),
            0x86 => t.codec_id = String::from_utf8_lossy(v).trim_end_matches('\0').to_string(),
            0x63A2 => t.codec_private = v.to_vec(),
            0x6D80 => for (ek, enc) in children(v) {
                if ek != 0x6240 { continue; }
                for (ck, c) in children(enc) {
                    if ck == 0x5034 {
                        let (mut algo, mut settings) = (0, Vec::new());
                        for (kk, vv) in children(c) { if kk == 0x4254 { algo = uint(vv); } if kk == 0x4255 { settings = vv.to_vec(); } }
                        t.compression = Some((algo, settings));
                    }
                    if ck == 0x5035 { t.encrypted = true; }
                }
            },
            _ => {}
        }
    }
    t
}

/// Reads the top-level elements before the first Cluster.
pub fn read_head(src: &mut dyn ByteSource) -> anyhow::Result<MkvHead> {
    let size = src.size();
    let (id, _, _) = header_at(src, 0)?;
    if id != 0x1A45DFA3 { bail!("not EBML"); }
    let (_, ebml_data, ebml_size) = header_at(src, 0)?;
    let seg_off = ebml_data + ebml_size;
    let (sid, seg_data, seg_size) = header_at(src, seg_off)?;
    if sid != SEGMENT { bail!("no Segment"); }
    let segment_end = if seg_size == u64::MAX { size } else { (seg_data + seg_size).min(size) };

    // Top-level elements up to the first Cluster; Cues may be there or behind a SeekHead entry.
    let mut head = MkvHead { seg_data, segment_end, timestamp_scale: 1_000_000, tracks: Vec::new(), cues_pos: None, writing_app: String::new() };
    let mut off = seg_data;
    while off < segment_end {
        let (eid, edata, esize) = header_at(src, off)?;
        if eid == CLUSTER || esize == u64::MAX { break; }
        match eid {
            TRACKS => {
                let mut b = vec![0u8; esize as usize];
                read_exact_at(src, edata, &mut b)?;
                for (cid, entry) in children(&b) { if cid == 0xAE { head.tracks.push(track_entry(entry)); } }
            }
            SEEK_HEAD | INFO => {
                let mut b = vec![0u8; esize as usize];
                read_exact_at(src, edata, &mut b)?;
                for (cid, c) in children(&b) {
                    if eid == INFO && cid == 0x2AD7B1 { head.timestamp_scale = uint(c); }
                    if eid == INFO && cid == 0x5741 { head.writing_app = String::from_utf8_lossy(c).to_string(); }
                    if eid == SEEK_HEAD && cid == 0x4DBB {
                        let mut sid_v = 0; let mut pos = None;
                        for (k, v) in children(c) { if k == 0x53AB { sid_v = uint(v); } if k == 0x53AC { pos = Some(uint(v)); } }
                        if sid_v == CUES { head.cues_pos = pos.map(|p| seg_data + p); }
                    }
                }
            }
            CUES => { head.cues_pos = Some(off); }
            _ => {}
        }
        off = edata + esize;
    }
    Ok(head)
}

/// Every cue of `track`, in file order. None when the file has no Cues.
pub fn read_track_cues(src: &mut dyn ByteSource, head: &MkvHead, track: u64) -> anyhow::Result<Option<Vec<TrackCue>>> {
    let Some(cues_pos) = head.cues_pos else { return Ok(None) };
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
                    let (mut t, mut cp, mut rel, mut dur) = (0, None, None, None);
                    for (kk, vv) in children(v) {
                        match kk { 0xF7 => t = uint(vv), 0xF1 => cp = Some(uint(vv)), 0xF0 => rel = Some(uint(vv)), 0xB2 => dur = Some(uint(vv)), _ => {} }
                    }
                    if t == track { if let (Some(tm), Some(cp)) = (time, cp) {
                        cues.push(TrackCue { time: tm, cluster_pos: head.seg_data + cp, relative_pos: rel, duration: dur });
                    } }
                }
                _ => {}
            }
        }
    }
    Ok(Some(cues))
}

/// Reads the Cues of the first video track. None when the file has no Cues.
pub fn read_video_cues(src: &mut dyn ByteSource) -> anyhow::Result<Option<MkvIndex>> {
    let head = read_head(src)?;
    let Some(track) = head.tracks.iter().find(|t| t.kind == 1).map(|t| t.number) else {
        if head.cues_pos.is_none() { return Ok(None); }
        bail!("no video track in Tracks");
    };
    let Some(tc) = read_track_cues(src, &head, track)? else { return Ok(None) };
    let scale = head.timestamp_scale as i128;
    let mut cues: Vec<Cue> = tc.iter().map(|c| Cue { time_ns: (c.time as i128 * scale) as i64, cluster_pos: c.cluster_pos, relative_pos: c.relative_pos }).collect();
    cues.sort_by_key(|c| (c.cluster_pos, c.relative_pos.unwrap_or(0)));
    cues.dedup_by_key(|c| (c.cluster_pos, c.relative_pos));
    Ok(Some(MkvIndex { cues, segment_end: head.segment_end }))
}

/// A Matroska block element (SimpleBlock or BlockGroup) read from the start of a buffer.
pub enum Block<'a> {
    /// The buffer does not start with a block element.
    NotBlock,
    /// The element is `needed` bytes long; the buffer holds fewer. `track` when the buffer holds the
    /// block's track number.
    Short { needed: usize, track: Option<u64> },
    /// Lacing (several frames in one block), which subtitle tracks do not use.
    Laced { track: u64 },
    Frame { track: u64, rel_time: i16, duration: Option<u64>, data: &'a [u8] },
}

pub fn parse_block(b: &[u8]) -> Block<'_> {
    let Some((id, il)) = vint(b, 0, true) else { return Block::NotBlock };
    if id != 0xA3 && id != 0xA0 { return Block::NotBlock; }
    let Some((size, sl)) = vint(b, il, false) else { return Block::NotBlock };
    if size == u64::MAX || size > 64 << 20 { return Block::NotBlock; }
    let end = il + sl + size as usize;
    if end > b.len() {
        let at = il + sl;
        let track = if id == 0xA3 { vint(b, at, false).map(|t| t.0) } else {
            // A BlockGroup's Block usually comes first.
            match vint(b, at, true) {
                Some((0xA1, cl)) => vint(b, at + cl, false).and_then(|(_, szl)| vint(b, at + cl + szl, false)).map(|t| t.0),
                _ => None,
            }
        };
        return Block::Short { needed: end, track };
    }
    let body = &b[il + sl..end];
    let (block, duration) = if id == 0xA3 { (body, None) } else {
        let mut blk = None; let mut dur = None;
        for (k, v) in children(body) { if k == 0xA1 { blk = Some(v); } if k == 0x9B { dur = Some(uint(v)); } }
        let Some(blk) = blk else { return Block::NotBlock };
        (blk, dur)
    };
    let Some((track, tl)) = vint(block, 0, false) else { return Block::NotBlock };
    if block.len() < tl + 3 { return Block::NotBlock; }
    let rel_time = i16::from_be_bytes([block[tl], block[tl + 1]]);
    if block[tl + 2] & 0x06 != 0 { return Block::Laced { track }; }
    Block::Frame { track, rel_time, duration, data: &block[tl + 3..] }
}

/// The length of an EBML element header (ID and size) at the start of `b`.
pub fn element_header_len(b: &[u8]) -> Option<(u64, usize, u64)> {
    let (id, il) = vint(b, 0, true)?;
    let (size, sl) = vint(b, il, false)?;
    Some((id, il + sl, size))
}
