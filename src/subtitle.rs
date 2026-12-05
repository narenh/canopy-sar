//! One subtitle track of a Matroska source as a sidecar file: PGS as `.sup`, text as `.srt`,
//! ASS/SSA as `.ass`. Built from the track's Cues with one small range read per block, so only
//! the subtitle bytes cross the network. Files whose subtitle tracks have no Cues are read once
//! from end to end instead (`scan`), which collects every subtitle track at once.
//!
//! Timestamps are the source's, the same timeline as the presentation times of /v1/render.mp4.

use crate::mux::ebml::{self, Block, MkvHead, TrackEntry};
use anyhow::{bail, Context};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

/// Random-access reads of exact byte ranges, without a block cache.
pub trait RangeRead: Sync {
    fn read_range(&self, from: u64, len: usize) -> anyhow::Result<Vec<u8>>;
    fn size(&self) -> u64;
}

impl RangeRead for std::fs::File {
    fn read_range(&self, from: u64, len: usize) -> anyhow::Result<Vec<u8>> {
        use std::os::unix::fs::FileExt;
        let len = len.min(self.size().saturating_sub(from) as usize);
        let mut b = vec![0u8; len];
        self.read_exact_at(&mut b, from)?;
        Ok(b)
    }
    fn size(&self) -> u64 { self.metadata().map(|m| m.len()).unwrap_or(0) }
}

impl RangeRead for crate::source::http::Shared {
    fn read_range(&self, from: u64, len: usize) -> anyhow::Result<Vec<u8>> { crate::source::http::Shared::read_range(self, from, len) }
    fn size(&self) -> u64 { crate::source::http::Shared::size(self) }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Format { Sup, Srt, Ass, Vtt }

impl Format {
    pub fn parse(s: &str) -> Option<Format> {
        match s { "sup" => Some(Format::Sup), "srt" => Some(Format::Srt), "ass" | "ssa" => Some(Format::Ass), "vtt" | "webvtt" => Some(Format::Vtt), _ => None }
    }
    pub fn name(self) -> &'static str { match self { Format::Sup => "sup", Format::Srt => "srt", Format::Ass => "ass", Format::Vtt => "vtt" } }
    pub fn content_type(self) -> &'static str {
        match self {
            Format::Sup => "application/octet-stream", Format::Srt => "application/x-subrip; charset=utf-8",
            Format::Ass => "text/x-ssa; charset=utf-8", Format::Vtt => "text/vtt; charset=utf-8",
        }
    }
    /// The format a track's codec is served in; None for codecs this does not serve.
    pub fn for_codec(codec_id: &str) -> Option<Format> {
        match codec_id {
            "S_HDMV/PGS" => Some(Format::Sup),
            "S_TEXT/UTF8" | "S_TEXT/ASCII" => Some(Format::Srt),
            "D_WEBVTT/SUBTITLES" | "D_WEBVTT/CAPTIONS" | "S_TEXT/WEBVTT" => Some(Format::Vtt),
            "S_TEXT/ASS" | "S_TEXT/SSA" | "S_ASS" | "S_SSA" => Some(Format::Ass),
            _ => None,
        }
    }
}

/// One subtitle block.
#[derive(Clone, Debug)]
pub struct Event {
    /// Absolute timestamp, in nanoseconds (source timeline).
    pub start_ns: i64,
    pub duration_ns: Option<i64>,
    /// The frame, decompressed.
    pub data: Vec<u8>,
    /// Byte position of the block in the source, for file order.
    pub pos: u64,
}

#[derive(Default)]
pub struct Stats { pub requests: AtomicU64, pub bytes: AtomicU64 }

impl Stats {
    fn add(&self, bytes: usize) { self.requests.fetch_add(1, Ordering::Relaxed); self.bytes.fetch_add(bytes as u64, Ordering::Relaxed); }
}

/// A WebVTT block: (identifier, settings, payload), one per line, which is how FFmpeg's matroska
/// demuxer reads every WebVTT track.
fn webvtt_parts(data: &[u8]) -> (String, String, String) {
    let t = String::from_utf8_lossy(data).replace("\r\n", "\n");
    let mut it = t.splitn(3, '\n');
    match (it.next(), it.next(), it.next()) {
        (Some(id), Some(settings), Some(payload)) => (id.to_string(), settings.to_string(), payload.to_string()),
        _ => (String::new(), String::new(), t.to_string()),
    }
}

fn decompress(track: &TrackEntry, data: &[u8]) -> anyhow::Result<Vec<u8>> {
    match &track.compression {
        None => Ok(data.to_vec()),
        Some((3, prefix)) => { let mut v = prefix.clone(); v.extend_from_slice(data); Ok(v) }
        Some((0, _)) => miniz_oxide::inflate::decompress_to_vec_zlib(data).map_err(|e| anyhow::anyhow!("zlib: {e:?}")),
        Some((algo, _)) => bail!("ContentCompression algorithm {algo} is not supported"),
    }
}

/// The track's events from its Cues: one read per cue (two when a block is larger than the first
/// read), on `threads` threads.
pub fn collect_by_cues(src: &dyn RangeRead, head: &MkvHead, track: &TrackEntry, cues: &[ebml::TrackCue], threads: usize, stats: &Stats) -> anyhow::Result<Vec<Event>> {
    // Most PGS display sets fit in 16 KB; text blocks are rarely over a few hundred bytes.
    let first: usize = if Format::for_codec(&track.codec_id) == Some(Format::Sup) { 16 << 10 } else { 2 << 10 };
    let scale = head.timestamp_scale as i128;
    let event = |c: &ebml::TrackCue, duration: Option<u64>, data: &[u8], pos: u64| -> anyhow::Result<Event> {
        let dur = duration.or(c.duration);
        Ok(Event { start_ns: (c.time as i128 * scale) as i64, duration_ns: dur.map(|d| (d as i128 * scale) as i64), data: decompress(track, data)?, pos })
    };
    let hint = match cues.first() {
        Some(c) => {
            let h = src.read_range(c.cluster_pos, 12)?; stats.add(h.len());
            ebml::element_header_len(&h).map(|(_, hl, _)| hl.saturating_sub(5).min(7)).unwrap_or(0)
        }
        None => 0,
    };
    let one = |c: &ebml::TrackCue| -> anyhow::Result<Event> {
        let Some(rel) = c.relative_pos else {
            // Without CueRelativePosition the block is somewhere in the cluster: read the cluster.
            let h = src.read_range(c.cluster_pos, 16)?; stats.add(h.len());
            let (_, hl, size) = ebml::element_header_len(&h).context("cluster header")?;
            let b = src.read_range(c.cluster_pos, hl + size as usize)?; stats.add(b.len());
            let events = cluster_events(&b[hl..], c.cluster_pos + hl as u64, head, track)?;
            let want = c.time as i128 * scale;
            return events.into_iter().find(|e| e.start_ns as i128 == want).context("no block at the cue's time in its cluster");
        };
        // The cluster's data starts 5 to 12 bytes after the cluster's first byte (4-byte ID, then a
        // size of 1 to 8 bytes). Read from the earliest place the block can start, try the offset
        // the file's first cluster header gives (muxers write one size length throughout), then
        // the others: every offset without reading more first, then those whose block is longer
        // than the read, shortest first.
        let base = c.cluster_pos + 5 + rel;
        let b = src.read_range(base, first + 7)?; stats.add(b.len());
        let order: Vec<usize> = std::iter::once(hint).chain((0..8).filter(|&k| k != hint)).collect();
        let mut short = Vec::new();
        for &skip in &order {
            if skip >= b.len() { continue; }
            match ebml::parse_block(&b[skip..]) {
                Block::Frame { track: t, duration, data, .. } if t == track.number => {
                    return event(c, duration, data, base + skip as u64);
                }
                Block::Laced { track: t } if t == track.number => bail!("laced subtitle block at {}", base + skip as u64),
                Block::Short { needed, track: t } if needed <= 64 << 20 && t.is_none_or(|t| t == track.number) => short.push((needed, skip)),
                _ => {}
            }
        }
        short.sort();
        for (needed, skip) in short {
            let at = base + skip as u64;
            let more = src.read_range(at, needed)?; stats.add(more.len());
            if let Block::Frame { track: t, duration, data, .. } = ebml::parse_block(&more) {
                if t == track.number { return event(c, duration, data, at); }
            }
        }
        bail!("no block of track {} at cluster {} + {rel}", track.number, c.cluster_pos)
    };
    let threads = threads.clamp(1, 32).min(cues.len().max(1));
    let mut out: Vec<Option<anyhow::Result<Event>>> = (0..cues.len()).map(|_| None).collect();
    std::thread::scope(|s| {
        let mut handles = Vec::new();
        for t in 0..threads {
            let one = &one;
            handles.push(s.spawn(move || {
                (t..cues.len()).step_by(threads).map(|i| (i, one(&cues[i]))).collect::<Vec<_>>()
            }));
        }
        for h in handles { for (i, r) in h.join().expect("subtitle reader panicked") { out[i] = Some(r); } }
    });
    let mut events = Vec::with_capacity(cues.len());
    for r in out { events.push(r.expect("every cue read")?); }
    events.sort_by_key(|e| e.pos);
    events.dedup_by_key(|e| e.pos);
    Ok(events)
}

/// Blocks of `track` among a cluster's children (`b` is the cluster's data).
fn cluster_events(b: &[u8], data_pos: u64, head: &MkvHead, track: &TrackEntry) -> anyhow::Result<Vec<Event>> {
    let mut out = Vec::new();
    let mut cluster_time = 0i64;
    let mut i = 0;
    while i < b.len() {
        let Some((id, hl, size)) = ebml::element_header_len(&b[i..]) else { break };
        let end = if size == u64::MAX { b.len() } else { (i + hl + size as usize).min(b.len()) };
        if id == 0xE7 { cluster_time = b[i + hl..end].iter().fold(0i64, |a, x| (a << 8) | *x as i64); }
        if id == 0xA3 || id == 0xA0 {
            if let Block::Frame { track: t, rel_time, duration, data, .. } = ebml::parse_block(&b[i..end]) {
                if t == track.number {
                    let scale = head.timestamp_scale as i128;
                    out.push(Event { start_ns: ((cluster_time + rel_time as i64) as i128 * scale) as i64,
                        duration_ns: duration.map(|d| (d as i128 * scale) as i64), data: decompress(track, data)?, pos: data_pos + i as u64 });
                }
            }
        }
        i = end;
    }
    Ok(out)
}

/// Requests kept in flight by `scan`.
const SCAN_AHEAD: usize = 4;

/// `scan`'s view of the file: bytes [pos0, pos0 + buf.len() - off), refilled in order by reads
/// issued up to SCAN_AHEAD chunks ahead.
struct Window<'scope> {
    buf: Vec<u8>, off: usize, pos0: u64,
    inflight: std::collections::VecDeque<std::thread::ScopedJoinHandle<'scope, anyhow::Result<Vec<u8>>>>,
    next: u64,
}

impl<'scope> Window<'scope> {
    /// Makes [pos, pos + need) available; false at the end of the file.
    fn fill<'env>(&mut self, s: &'scope std::thread::Scope<'scope, 'env>, src: &'env dyn RangeRead, end: u64, chunk: usize,
                  stats: &'env Stats, progress: &dyn Fn(u64), pos: u64, need: usize) -> anyhow::Result<bool> {
        if pos < self.pos0 { bail!("scan went backwards"); }
        let have = (self.buf.len() - self.off) as u64;
        if pos - self.pos0 >= have {
            // Past everything held: start reading at pos (a skipped element larger than the window).
            if pos - self.pos0 > have || self.inflight.is_empty() {
                for h in self.inflight.drain(..) { let _ = h.join(); }
                self.next = pos;
            }
            self.buf.clear(); self.off = 0;
            self.pos0 = pos;
        } else {
            self.off += (pos - self.pos0) as usize;
            self.pos0 = pos;
        }
        if self.off > chunk { self.buf.drain(..self.off); self.off = 0; }
        while self.buf.len() - self.off < need {
            while self.inflight.len() < SCAN_AHEAD && self.next < end {
                let at = self.next;
                let n = (chunk as u64).min(end - at) as usize;
                self.next += n as u64;
                self.inflight.push_back(s.spawn(move || { let b = src.read_range(at, n)?; stats.add(b.len()); Ok(b) }));
            }
            let Some(h) = self.inflight.pop_front() else { return Ok(false) };
            let b = h.join().map_err(|_| anyhow::anyhow!("scan read panicked"))??;
            if b.is_empty() { return Ok(false); }
            self.buf.extend_from_slice(&b);
            progress(self.pos0 + (self.buf.len() - self.off) as u64);
        }
        Ok(true)
    }
    fn at(&self) -> &[u8] { &self.buf[self.off..] }
}

/// Every subtitle track's events, read from the first Cluster to the end in `chunk`-byte reads,
/// SCAN_AHEAD at a time: the fallback for files whose subtitle tracks have no Cues. `progress`
/// gets the bytes read so far.
pub fn scan(src: &dyn RangeRead, head: &MkvHead, chunk: usize, stats: &Stats, progress: &dyn Fn(u64)) -> anyhow::Result<HashMap<u64, Vec<Event>>> {
    let subs: HashMap<u64, &TrackEntry> = head.tracks.iter().filter(|t| t.kind == 0x11).map(|t| (t.number, t)).collect();
    let mut out: HashMap<u64, Vec<Event>> = subs.keys().map(|&k| (k, Vec::new())).collect();
    let end = head.segment_end;
    let scale = head.timestamp_scale as i128;
    std::thread::scope(|s| -> anyhow::Result<()> {
        let mut w = Window { buf: Vec::new(), off: 0, pos0: head.seg_data, inflight: Default::default(), next: head.seg_data };
        let mut pos = head.seg_data;
        let mut cluster_time = 0i64;
        let r = (|| -> anyhow::Result<()> {
            while pos < end {
                if !w.fill(s, src, end, chunk, stats, progress, pos, 12)? { break; }
                let Some((id, hl, size)) = ebml::element_header_len(w.at()) else { bail!("bad element at {pos}") };
                match id {
                    // Descend into clusters (also when their size is unknown).
                    0x1F43B675 => { pos += hl as u64; continue; }
                    0xE7 => {
                        if !w.fill(s, src, end, chunk, stats, progress, pos, hl + size as usize)? { break; }
                        cluster_time = w.at()[hl..hl + size as usize].iter().fold(0i64, |a, x| (a << 8) | *x as i64);
                    }
                    0xA3 | 0xA0 => {
                        // Every byte is read anyway: take the whole block and look at its track.
                        if !w.fill(s, src, end, chunk, stats, progress, pos, hl + size as usize)? { break; }
                        if let Block::Frame { track: t, rel_time, duration, data, .. } = ebml::parse_block(&w.at()[..hl + size as usize]) {
                            if let Some(te) = subs.get(&t) {
                                out.get_mut(&t).unwrap().push(Event { start_ns: ((cluster_time + rel_time as i64) as i128 * scale) as i64,
                                    duration_ns: duration.map(|d| (d as i128 * scale) as i64), data: decompress(te, data)?, pos });
                            }
                        }
                    }
                    _ => {}
                }
                if size == u64::MAX { bail!("unknown-size element {id:x} at {pos}"); }
                pos += (hl as u64) + size;
            }
            Ok(())
        })();
        for h in w.inflight.drain(..) { let _ = h.join(); }
        r
    })?;
    Ok(out)
}

fn hms(ns: i64, frac_digits: u32, sep: char, hour_width: usize) -> String {
    let ns = ns.max(0);
    let unit = 10i64.pow(9 - frac_digits);
    let t = ns / unit;
    let f = t % 10i64.pow(frac_digits);
    let s = t / 10i64.pow(frac_digits);
    format!("{:0hw$}:{:02}:{:02}{sep}{:0fw$}", s / 3600, s / 60 % 60, s % 60, f, hw = hour_width, fw = frac_digits as usize)
}

/// The events as a file in `format`. `track` gives the codec and its CodecPrivate.
pub fn write(track: &TrackEntry, events: &[Event], format: Format) -> anyhow::Result<Vec<u8>> {
    let mut out = Vec::new();
    match format {
        Format::Sup => {
            // Each block holds whole PG segments (type, u16 size, payload); a .sup prefixes each with
            // "PG", the PTS and a DTS of 0, in 90 kHz units.
            for e in events {
                let pts = ((e.start_ns as i128 * 9) / 100_000) as u32;
                let d = &e.data;
                let mut i = 0;
                while i + 3 <= d.len() {
                    let n = u16::from_be_bytes([d[i + 1], d[i + 2]]) as usize;
                    let seg = &d[i..(i + 3 + n).min(d.len())];
                    out.extend_from_slice(b"PG"); out.extend_from_slice(&pts.to_be_bytes()); out.extend_from_slice(&0u32.to_be_bytes());
                    out.extend_from_slice(seg);
                    i += 3 + n;
                }
            }
        }
        Format::Srt => {
            // As mkvextract writes it: a byte order mark, LF line ends.
            out.extend_from_slice("\u{feff}".as_bytes());
            let mut sorted: Vec<&Event> = events.iter().collect();
            sorted.sort_by_key(|e| e.start_ns);
            for (k, e) in sorted.iter().enumerate() {
                let end = e.start_ns + e.duration_ns.unwrap_or_else(|| sorted.get(k + 1).map(|n| n.start_ns - e.start_ns).unwrap_or(2_000_000_000));
                let text = String::from_utf8_lossy(&e.data);
                let text = text.trim_end_matches(['\0', '\r', '\n']).replace("\r\n", "\n");
                out.extend_from_slice(format!("{}\n{} --> {}\n{}\n\n", k + 1, hms(e.start_ns, 3, ',', 2), hms(end, 3, ',', 2), text).as_bytes());
            }
        }
        Format::Vtt => {
            out.extend_from_slice(b"WEBVTT\n\n");
            let mut sorted: Vec<&Event> = events.iter().collect();
            sorted.sort_by_key(|e| e.start_ns);
            for (k, e) in sorted.iter().enumerate() {
                let end = e.start_ns + e.duration_ns.unwrap_or_else(|| sorted.get(k + 1).map(|n| n.start_ns - e.start_ns).unwrap_or(2_000_000_000));
                let (id, settings, payload) = webvtt_parts(&e.data);
                if !id.is_empty() { out.extend_from_slice(id.as_bytes()); out.push(b'\n'); }
                let settings = if settings.is_empty() { String::new() } else { format!(" {settings}") };
                out.extend_from_slice(format!("{} --> {}{settings}\n{}\n\n", hms(e.start_ns, 3, '.', 2), hms(end, 3, '.', 2), payload.trim_end_matches(['\0', '\n'])).as_bytes());
            }
        }
        Format::Ass => {
            let header = String::from_utf8_lossy(&track.codec_private);
            let header = header.trim_end_matches('\0');
            out.extend_from_slice(header.as_bytes());
            if !header.ends_with('\n') { out.push(b'\n'); }
            // Block: ReadOrder, Layer (or Marked), Style, Name, MarginL, MarginR, MarginV, Effect, Text.
            let mut lines: Vec<(i64, i64, String)> = Vec::new();
            for e in events {
                let s = String::from_utf8_lossy(&e.data);
                let mut f = s.splitn(3, ',');
                let order = f.next().unwrap_or("0").trim().parse::<i64>().unwrap_or(0);
                let layer = f.next().unwrap_or("0");
                let rest = f.next().unwrap_or("");
                let end = e.start_ns + e.duration_ns.unwrap_or(0);
                let centi = |ns: i64| hms(ns, 2, '.', 1);
                lines.push((e.start_ns, order, format!("Dialogue: {layer},{},{},{}\n", centi(e.start_ns), centi(end), rest.trim_end_matches(['\0', '\r', '\n']))));
            }
            lines.sort_by_key(|l| (l.1, l.0));
            for l in lines { out.extend_from_slice(l.2.as_bytes()); }
        }
    }
    Ok(out)
}

/// A request the source cannot serve (sent as 422).
#[derive(Debug)]
pub struct Unsupported(pub String);
impl std::fmt::Display for Unsupported { fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result { f.write_str(&self.0) } }
impl std::error::Error for Unsupported {}

/// How a track will be read.
pub enum Source { Cues(Vec<ebml::TrackCue>), Scan }

pub struct Resolved { pub head: MkvHead, pub track: TrackEntry, pub format: Format, pub source: Source }

/// Finds stream `stream` (FFmpeg's index, as Plex reports it) and checks it can be served in
/// `format` (or the codec's own format).
pub fn resolve(src: &mut dyn crate::source::io::ByteSource, stream: usize, format: Option<Format>) -> anyhow::Result<Resolved> {
    let d = crate::source::demux::Demuxer::open(src.reopen()?, false)?;
    if !d.format_name().starts_with("matroska") {
        return Err(Unsupported(format!("only Matroska sources are supported (this one is {})", d.format_name())).into());
    }
    if stream >= d.nb_streams() { return Err(Unsupported(format!("no stream {stream}")).into()); }
    if d.codecpar(stream).codec_type != crate::ffi::sys::AVMediaType::AVMEDIA_TYPE_SUBTITLE {
        return Err(Unsupported(format!("stream {stream} is not a subtitle track")).into());
    }
    drop(d);
    let head = ebml::read_head(src)?;
    // FFmpeg makes one stream per TrackEntry, in order, skipping the ones its matroska demuxer
    // skips (matroska_parse_tracks); attachments come after the tracks.
    let streams: Vec<&TrackEntry> = head.tracks.iter().filter(|t| {
        let c = t.codec_id.as_bytes().first().copied().unwrap_or(0);
        match t.kind { 1 => c == b'V', 2 => c == b'A', 0x11 | 0x21 => c == b'D' || c == b'S', _ => false }
    }).collect();
    let track = (*streams.get(stream).with_context(|| format!("no track for stream {stream}"))?).clone();
    if track.kind != 0x11 { bail!("stream {stream} maps to track {} of type {}, not a subtitle track", track.number, track.kind); }
    let number = track.number;
    let own = Format::for_codec(&track.codec_id).ok_or_else(|| Unsupported(format!("subtitle codec {} is not supported (PGS, text and ASS/SSA are)", track.codec_id)))?;
    if let Some(f) = format { if f != own {
        return Err(Unsupported(format!("stream {stream} is {}: ask for format={}", track.codec_id, own.name())).into());
    } }
    if track.encrypted { return Err(Unsupported("the track is encrypted".into()).into()); }
    if let Some((algo, _)) = &track.compression { if *algo != 0 && *algo != 3 {
        return Err(Unsupported(format!("ContentCompression algorithm {algo} is not supported")).into());
    } }
    let source = match ebml::read_track_cues(src, &head, number)? {
        Some(c) if !c.is_empty() => Source::Cues(c),
        _ => Source::Scan,
    };
    Ok(Resolved { head, track, format: own, source })
}
