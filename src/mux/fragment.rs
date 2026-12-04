//! One fragment: moof + mdat + free, exactly the size the plan reserved.

use super::boxes::W;
use super::plan::{moof_bound, FragPlan, Plan, PCM_SAMPLE_FRAMES, REORDER_ALLOWANCE_S};
use anyhow::bail;

/// A video sample in decode order; times in the output video timescale (source timeline).
pub struct VideoSample { pub pts: i64, pub duration: i64, pub key: bool, pub data: Vec<u8> }

const SYNC: u32 = 0x0200_0000; // sample_depends_on = 2 (does not depend on others)
const NON_SYNC: u32 = 0x0101_0000; // depends on others, sample_is_non_sync_sample

pub fn write(plan: &Plan, k: usize, video: &[VideoSample], pcm: &[u8]) -> anyhow::Result<Vec<u8>> {
    let f: &FragPlan = &plan.fragments[k];
    let vbytes: u64 = video.iter().map(|s| s.data.len() as u64).sum();
    if vbytes > f.video_bound { bail!("fragment {k}: {vbytes} video bytes exceed the {} reserved", f.video_bound); }
    if video.len() as u64 > f.max_video_samples { bail!("fragment {k}: {} video samples exceed the {} reserved", video.len(), f.max_video_samples); }
    if pcm.len() as u64 != f.audio_frames * plan.bytes_per_frame() { bail!("fragment {k}: PCM size mismatch"); }
    if video.is_empty() { bail!("fragment {k}: no video samples"); }

    // Decode times are the sorted presentation times; composition offsets add the allowance
    // that the edit list removes again.
    let vts = plan.init.video_timescale as i64;
    let allowance = (REORDER_ALLOWANCE_S * vts as f64).round() as i64;
    let mut dts: Vec<i64> = video.iter().map(|s| s.pts).collect();
    dts.sort_unstable();
    if dts[0] < 0 { bail!("fragment {k}: negative video timestamps"); }

    let n_audio = f.audio_frames.div_ceil(PCM_SAMPLE_FRAMES);
    let mut w = W::new();
    w.begin(b"moof", None);
    w.begin(b"mfhd", Some((0, 0))).u32(k as u32 + 1).end();
    // Video
    w.begin(b"traf", None);
    w.begin(b"tfhd", Some((0, 0x02_0000))).u32(1).end();
    w.begin(b"tfdt", Some((1, 0))).u64(dts[0] as u64).end();
    w.begin(b"trun", Some((1, 0x000F01))).u32(video.len() as u32);
    let video_offset_at = w.len(); w.u32(0);
    for (i, s) in video.iter().enumerate() {
        let d = if i + 1 < video.len() { dts[i + 1] - dts[i] } else { s.duration.max(1) };
        let cto = s.pts + allowance - dts[i];
        if cto < 0 { bail!("fragment {k}: frame reordering deeper than {REORDER_ALLOWANCE_S} s"); }
        w.u32(d as u32).u32(s.data.len() as u32).u32(if s.key { SYNC } else { NON_SYNC }).i32(cto as i32);
    }
    w.end().end();
    // Audio
    w.begin(b"traf", None);
    w.begin(b"tfhd", Some((0, 0x02_0020))).u32(2).u32(SYNC).end();
    w.begin(b"tfdt", Some((1, 0))).u64(f.audio_start.max(0) as u64).end();
    if f.audio_start < 0 { bail!("fragment {k}: negative audio start"); }
    w.begin(b"trun", Some((0, 0x000301))).u32(n_audio as u32);
    let audio_offset_at = w.len(); w.u32(0);
    let bpf = plan.bytes_per_frame();
    let mut left = f.audio_frames;
    while left > 0 {
        let n = left.min(PCM_SAMPLE_FRAMES);
        w.u32(n as u32).u32((n * bpf) as u32);
        left -= n;
    }
    w.end().end();
    w.end();
    let moof_len = w.len() as u64;
    if moof_len > moof_bound(f.max_video_samples, n_audio) { bail!("fragment {k}: moof exceeds its bound"); }
    w.b[video_offset_at..video_offset_at + 4].copy_from_slice(&((moof_len + 8) as u32).to_be_bytes());
    w.b[audio_offset_at..audio_offset_at + 4].copy_from_slice(&((moof_len + 8 + vbytes) as u32).to_be_bytes());

    let mut out = w.b;
    out.reserve(f.size as usize - out.len());
    out.extend_from_slice(&((8 + vbytes + pcm.len() as u64) as u32).to_be_bytes());
    out.extend_from_slice(b"mdat");
    for s in video { out.extend_from_slice(&s.data); }
    out.extend_from_slice(pcm);
    let pad = f.size - out.len() as u64;
    if pad < 8 { bail!("fragment {k}: reservation overflow"); }
    out.extend_from_slice(&(pad as u32).to_be_bytes());
    out.extend_from_slice(b"free");
    out.resize(f.size as usize, 0);
    Ok(out)
}
