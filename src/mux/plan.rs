//! The byte layout of the output, computed from the source's index before any media is read.
//!
//! ```text
//! [ftyp][moov]            init segment (movenc, empty moov) + video edit list
//! [sidx]                  one complete index of every fragment (reference track: video)
//! [moof][mdat][free] × N  fragment k occupies exactly `size` bytes at `offset`
//! ```
//!
//! Fragment k covers the video GOPs from cue k (a keyframe) up to the next fragment's cue, and
//! the audio frames [audio_start, audio_start + audio_frames) at 48 kHz. Its size is reserved in
//! advance: the source bytes between the two cues bound the video bytes, the PCM size is fixed
//! by the frame count, and the moof is bounded by a sample count limit. Whatever is left after
//! the mdat is a `free` box. So every byte offset of the output is known before rendering, and
//! a range request needs only the fragments it overlaps.

use super::boxes::W;
use super::ebml;
use super::init::{self, Init};
use crate::render::layout::Layout;
use crate::source::demux::Demuxer;
use crate::source::io::ByteSource;
use anyhow::{bail, Context};

/// Minimum fragment length; fragments start at cues, so they are at least this long.
pub const MIN_FRAGMENT_NS: i64 = 2_000_000_000;
/// Video composition times run this far ahead of decode times; the edit list takes it back out.
pub const REORDER_ALLOWANCE_S: f64 = 0.5;
pub const PCM_SAMPLE_FRAMES: u64 = 1024;

#[derive(Clone, Debug)]
pub struct FragPlan {
    /// Presentation time of the first keyframe and of the next fragment's (or the end), in ns.
    pub start_ns: i64,
    pub end_ns: i64,
    /// Upper bound on the video bytes, and on the number of video samples.
    pub video_bound: u64,
    pub max_video_samples: u64,
    /// First audio frame (48 kHz, source timeline) and frame count.
    pub audio_start: i64,
    pub audio_frames: u64,
    pub offset: u64,
    pub size: u64,
}

pub struct Plan {
    pub layout: Layout,
    pub video_stream: usize,
    pub audio_stream: usize,
    pub init: Init,
    pub sidx: Vec<u8>,
    pub fragments: Vec<FragPlan>,
    pub total_size: u64,
    pub duration_ns: i64,
}

pub fn ns_to_48k(ns: i64) -> i64 { ((ns as i128 * 48_000 + 500_000_000) .div_euclid(1_000_000_000)) as i64 }
pub fn ns_to_ts(ns: i64, ts: u32) -> i64 { ((ns as i128 * ts as i128 + 500_000_000).div_euclid(1_000_000_000)) as i64 }

pub fn moof_bound(video_samples: u64, audio_samples: u64) -> u64 { 156 + 16 * video_samples + 8 * audio_samples }

impl Plan {
    pub fn bytes_per_frame(&self) -> u64 { self.layout.channel_count() as u64 * 3 }

    /// Plans the output for `audio_stream` of the source the demuxer has open.
    pub fn new(src: &mut dyn ByteSource, demux: &Demuxer, audio_stream: usize, layout: Layout) -> anyhow::Result<Plan> {
        if !demux.format_name().starts_with("matroska") {
            bail!("only Matroska sources are supported (this one is {})", demux.format_name());
        }
        let video_stream = (0..demux.nb_streams())
            .find(|&i| demux.codecpar(i).codec_type == crate::ffi::sys::AVMediaType::AVMEDIA_TYPE_VIDEO
                && demux.stream(i).disposition & crate::ffi::sys::AV_DISPOSITION_ATTACHED_PIC as i32 == 0)
            .context("no video stream")?;
        let index = ebml::read_video_cues(src)?.context("the file has no Cues (index); remux it with mkvmerge")?;
        if index.cues.is_empty() { bail!("the Cues index no video keyframes"); }

        let start_us = demux.start_time_us();
        let duration_us = demux.duration_us();
        if duration_us <= 0 { bail!("unknown duration"); }
        let end_ns = (start_us.max(0) + duration_us) * 1000;

        let fr = demux.stream(video_stream).avg_frame_rate;
        let fps = if fr.num > 0 && fr.den > 0 { fr.num as f64 / fr.den as f64 } else { 60.0 };

        // Fragment starts: the first cue, then the first cue at least MIN_FRAGMENT_NS later.
        let cues = &index.cues;
        let mut starts = vec![0usize];
        for (i, c) in cues.iter().enumerate().skip(1) {
            if c.time_ns >= cues[*starts.last().unwrap()].time_ns + MIN_FRAGMENT_NS && c.time_ns < end_ns { starts.push(i); }
        }
        // Byte bounds of a cue's block: the cluster's data starts 5 to 12 bytes after its ID.
        let lo = |c: &ebml::Cue| c.cluster_pos + c.relative_pos.map(|r| 5 + r).unwrap_or(0);
        let hi = |i: usize| -> u64 {
            let c = &cues[i];
            match c.relative_pos {
                Some(r) => c.cluster_pos + 12 + r,
                None => cues[i..].iter().map(|x| x.cluster_pos).find(|&p| p > c.cluster_pos).unwrap_or(index.segment_end),
            }
        };

        let init = init::build(demux.codecpar(video_stream), demux.time_base(video_stream), layout, REORDER_ALLOWANCE_S)?;
        let bpf = layout.channel_count() as u64 * 3;
        let mut fragments = Vec::with_capacity(starts.len());
        for (k, &ci) in starts.iter().enumerate() {
            let start_ns = cues[ci].time_ns;
            let (fend_ns, vend) = match starts.get(k + 1) { Some(&n) => (cues[n].time_ns, hi(n)), None => (end_ns, index.segment_end) };
            if fend_ns <= start_ns { bail!("cues out of order at {start_ns} ns"); }
            let video_bound = vend.saturating_sub(lo(&cues[ci])) + 16;
            let max_video_samples = ((fend_ns - start_ns) as f64 * 1e-9 * fps * 2.0).ceil() as u64 + 64;
            let audio_start = ns_to_48k(start_ns);
            let audio_frames = (ns_to_48k(fend_ns) - audio_start) as u64;
            let audio_samples = audio_frames.div_ceil(PCM_SAMPLE_FRAMES);
            let size = moof_bound(max_video_samples, audio_samples) + 8 + video_bound + audio_frames * bpf + 8;
            fragments.push(FragPlan { start_ns, end_ns: fend_ns, video_bound, max_video_samples, audio_start, audio_frames, offset: 0, size });
        }

        let sidx = build_sidx(&fragments, init.video_timescale);
        let mut off = (init.bytes.len() + sidx.len()) as u64;
        for f in &mut fragments { f.offset = off; off += f.size; }
        Ok(Plan { layout, video_stream, audio_stream, init, sidx, fragments, total_size: off, duration_ns: end_ns })
    }

    /// The fragment containing byte `pos`.
    pub fn fragment_at(&self, pos: u64) -> Option<usize> {
        let k = self.fragments.partition_point(|f| f.offset + f.size <= pos);
        (k < self.fragments.len() && self.fragments[k].offset <= pos).then_some(k)
    }

    /// The fragment presenting time `ns`.
    pub fn fragment_for_time(&self, ns: i64) -> usize {
        self.fragments.partition_point(|f| f.end_ns <= ns).min(self.fragments.len() - 1)
    }

    pub fn header_len(&self) -> u64 { (self.init.bytes.len() + self.sidx.len()) as u64 }
}

/// sidx v1 over every fragment, reference track 1 (video). Earliest presentation time is the
/// first keyframe's presentation time after the edit list (what FFmpeg seeks against).
fn build_sidx(frags: &[FragPlan], ts: u32) -> Vec<u8> {
    let mut w = W::new();
    w.begin(b"sidx", Some((1, 0))).u32(1).u32(ts).u64(ns_to_ts(frags[0].start_ns, ts) as u64).u64(0).u16(0).u16(frags.len() as u16);
    for f in frags {
        w.u32(f.size as u32 & 0x7FFF_FFFF);
        w.u32((ns_to_ts(f.end_ns, ts) - ns_to_ts(f.start_ns, ts)) as u32);
        w.u32(0x9000_0000); // starts_with_SAP, SAP type 1
    }
    w.end();
    w.b
}
