//! Rendering fragments of one output. Consecutive fragments continue the same demuxers and
//! renderer, so a sequential read gives the same audio as rendering the file in one pass; any
//! other fragment restarts the renderer one second ahead of it, as Aether does on a seek.

use crate::ffi::{self, sys};
use crate::mux::fragment::{self, VideoSample};
use crate::mux::init::output_order;
use crate::mux::plan::{Plan, ns_to_ts};
use crate::pipeline::{self, ObjectCodec};
use crate::render::bridge::{Bridge, PcmChunk};
use crate::source::demux::{rescale, Demuxer, Packet, TB48K};
use crate::source::io::ByteSource;
use anyhow::{bail, Context};
use std::sync::Arc;

pub const PREROLL_FRAMES: i64 = 48_000;

pub struct Session {
    pub plan: Arc<Plan>,
    pub codec: ObjectCodec,
    video: Demuxer,
    video_next: Option<usize>,
    video_lookahead: Option<Packet>,
    audio: Demuxer,
    bridge: Bridge,
    pending: Vec<PcmChunk>,
    audio_next: Option<i64>,
    audio_eof: bool,
    order: Vec<usize>,
    /// Packets fed to the renderer, as a packet file (validation of seeks).
    pub dump: Option<std::io::BufWriter<std::fs::File>>,
}

const NS: sys::AVRational = sys::AVRational { num: 1, den: 1_000_000_000 };

impl Session {
    /// Opens the source, plans the output, and checks the track renders.
    pub fn open(src: Box<dyn ByteSource>, audio_stream: usize, layout: crate::render::layout::Layout) -> anyhow::Result<Session> {
        let mut probe_src = src.reopen()?;
        let mut video = Demuxer::open(src, false)?;
        if audio_stream >= video.nb_streams() { bail!("no stream {audio_stream}"); }
        let codec = ObjectCodec::from_codec_id(video.codecpar(audio_stream).codec_id)
            .context("the audio stream is neither TrueHD nor DTS")?;
        let plan = Arc::new(Plan::new(probe_src.as_mut(), &video, audio_stream, layout)?);
        video.select(&[plan.video_stream]);
        let mut audio = Demuxer::open_with(probe_src, false, true)?;
        audio.select(&[audio_stream]);
        if codec == ObjectCodec::TrueHD {
            // Aether renders Atmos only: the first major sync says whether the stream carries it.
            let mut verdict = None;
            for _ in 0..256 {
                match audio.read()? { Some(p) => { verdict = crate::render::majorsync::is_atmos(&p.data); if verdict.is_some() { break; } } None => break }
            }
            if verdict != Some(true) { bail!("not TrueHD Atmos (no Atmos major sync in the first packets)"); }
            audio.seek_flags(plan.video_stream, 0, true)?;
        }
        let dtsx = if codec == ObjectCodec::Dtsx {
            let mut head = Vec::new();
            while head.len() < 512 {
                match audio.read()? { Some(p) => head.push(p.data), None => break }
            }
            Some(pipeline::dtsx_decoder_for(head.iter().map(|p| p.as_slice()))?)
        } else { None };
        let bridge = pipeline::new_bridge(codec, layout, dtsx)?;
        let order = output_order(layout);
        Ok(Session { plan, codec, video, video_next: None, video_lookahead: None, audio, bridge, pending: Vec::new(),
            audio_next: None, audio_eof: false, order, dump: None })
    }

    pub fn errors(&self) -> u64 { self.bridge.errors }

    /// The bytes of fragment `k`.
    pub fn render(&mut self, k: usize) -> anyhow::Result<Vec<u8>> {
        let video = self.read_video(k)?;
        let f = self.plan.fragments[k].clone();
        let pcm = self.render_audio(f.audio_start, f.audio_frames)?;
        fragment::write(&self.plan, k, &video, &pcm)
    }

    fn read_video(&mut self, k: usize) -> anyhow::Result<Vec<VideoSample>> {
        let plan = self.plan.clone();
        let f = &plan.fragments[k];
        let vs = plan.video_stream;
        let tb = self.video.time_base(vs);
        let ts = sys::AVRational { num: 1, den: plan.init.video_timescale as i32 };
        if self.video_next != Some(k) {
            self.video_lookahead = None;
            self.video.seek(vs, rescale(f.start_ns, NS, tb))?;
        }
        let last = k + 1 == plan.fragments.len();
        let mut out = Vec::new();
        loop {
            let p = match self.video_lookahead.take() { Some(p) => Some(p), None => self.video.read()? };
            let Some(p) = p else { break };
            if p.stream != vs { continue; }
            let pts = if p.pts != ffi::NOPTS { p.pts } else { p.dts };
            if pts == ffi::NOPTS { bail!("video packet without a timestamp"); }
            let pts_ns = rescale(pts, tb, NS);
            if out.is_empty() && (!p.key || pts_ns < f.start_ns) { continue; } // before the fragment's keyframe
            if !last && p.key && pts_ns >= f.end_ns { self.video_lookahead = Some(p); break; }
            let dur = if p.duration > 0 { rescale(p.duration, tb, ts) } else { 0 };
            out.push(VideoSample { pts: rescale(pts, tb, ts), duration: dur, key: p.key, data: p.data });
        }
        if let Some(first) = out.first() {
            if first.pts != ns_to_ts(f.start_ns, plan.init.video_timescale) {
                log::warn!("fragment {k} starts at video pts {} instead of the cue's {}", first.pts, ns_to_ts(f.start_ns, plan.init.video_timescale));
            }
        }
        // A missing duration on the last sample: the median frame spacing.
        if out.len() > 1 && out.last().unwrap().duration == 0 {
            let mut p: Vec<i64> = out.iter().map(|s| s.pts).collect(); p.sort_unstable();
            let mut d: Vec<i64> = p.windows(2).map(|w| w[1] - w[0]).collect(); d.sort_unstable();
            out.last_mut().unwrap().duration = d[d.len() / 2];
        }
        self.video_next = Some(k + 1);
        Ok(out)
    }

    /// `frames` frames from `start` (48 kHz, source timeline), in the output channel order.
    fn render_audio(&mut self, start: i64, frames: u64) -> anyhow::Result<Vec<u8>> {
        let ch = self.plan.layout.channel_count();
        let bpf = ch * 3;
        let end = start + frames as i64;
        if self.audio_next != Some(start) {
            self.bridge.start_segment();
            self.pending.clear();
            self.audio_eof = false;
            let vs = self.plan.video_stream;
            let target = rescale(start - PREROLL_FRAMES, TB48K, self.audio.time_base(vs));
            self.audio.seek_flags(vs, target.max(0), true)?;
        }
        let mut out = vec![0u8; frames as usize * bpf];
        let mut covered = i64::MIN;
        let a = self.plan.audio_stream;
        let atb = self.audio.time_base(a);
        loop {
            // Copy what is ready; keep chunks reaching past this range.
            let mut keep = Vec::new();
            for c in self.pending.drain(..) {
                let (cs, ce) = (c.position, c.position + c.frames as i64);
                let (s, e) = (cs.max(start), ce.min(end));
                if s < e {
                    let src = &c.data[(s - cs) as usize * bpf..(e - cs) as usize * bpf];
                    out[(s - start) as usize * bpf..(e - start) as usize * bpf].copy_from_slice(src);
                }
                covered = covered.max(ce);
                if ce > end { keep.push(c); }
            }
            self.pending = keep;
            if covered >= end || self.audio_eof { break; }
            match self.audio.read()? {
                Some(p) if p.stream == a => {
                    let ts = if p.pts != ffi::NOPTS { p.pts } else { p.dts };
                    let pts48 = (ts != ffi::NOPTS).then(|| rescale(ts, atb, TB48K));
                    if let Some(t) = pts48 { if t > end + 10 * 48_000 { log::warn!("no rendered audio for {start}..{end}; silence"); break; } }
                    if let Some(w) = &mut self.dump {
                        use std::io::Write;
                        w.write_all(&pts48.unwrap_or(i64::MIN).to_le_bytes())?;
                        w.write_all(&(p.data.len() as u32).to_le_bytes())?;
                        w.write_all(&p.data)?;
                    }
                    self.bridge.feed(&p.data, pts48);
                    self.pending.extend(self.bridge.take());
                }
                Some(_) => {}
                None => { self.bridge.flush(); self.pending.extend(self.bridge.take()); self.audio_eof = true; }
            }
        }
        self.audio_next = Some(end);
        // Aether's channel order to the output order.
        if self.order.iter().enumerate().any(|(i, &o)| i != o) {
            let mut frame = vec![0u8; bpf];
            for fr in out.chunks_exact_mut(bpf) {
                for (k, &o) in self.order.iter().enumerate() { frame[3 * k..3 * k + 3].copy_from_slice(&fr[3 * o..3 * o + 3]); }
                fr.copy_from_slice(&frame);
            }
        }
        Ok(out)
    }
}
