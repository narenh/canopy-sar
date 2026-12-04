//! Port of the linear-PCM path of AetherEngine's `SpatialAudioBridge` (with `PCMBedPacker`):
//! object-audio packets in, a rendered speaker bed out as interleaved signed 24-bit little-endian
//! PCM in the layout's channel order, stamped on a 48 kHz timeline anchored on the source PTS.
//!
//! Left out of the port: the APAC encoder, binaural, level metering and logging, none of which
//! changes the PCM.

use super::decoder::ObjectDecoder;
use super::layout::{DecodedBlock, Layout};
use super::limiter::PeakLimiter;
use super::placement::{GainSnapshot, Placement};
use super::regression::BedRegression;
use super::trace;

pub const SAMPLE_RATE: u32 = 48_000;
const ENCODE_CHUNK_FRAMES: usize = 2048;
const MAX_SILENCE_FILL_FRAMES: i64 = SAMPLE_RATE as i64 * 5;

/// Rendered PCM: `frames` frames starting at `position` (48 kHz frames on the source timeline).
pub struct PcmChunk { pub position: i64, pub frames: usize, pub data: Vec<u8> }

pub struct Bridge {
    pub layout: Layout,
    decoder: Box<dyn ObjectDecoder>,
    placement: Option<Placement>,
    placement_generation: i64,
    limiter: PeakLimiter,
    output: Vec<Vec<f32>>,
    pending_frames: usize,
    splitter: Option<BedRegression>,
    gain_snapshot: GainSnapshot,
    origin_frame: Option<i64>,
    encoder_start_frame: Option<i64>,
    encoder_frames_in: i64,
    next_expected_input_offset: Option<i64>,
    drained_at_eof: bool,
    decoder_self_resets_seen: usize,
    reanchor_pending: bool,
    ready: Vec<PcmChunk>,
    pub errors: u64,
}

impl Bridge {
    pub fn new(layout: Layout, decoder: Box<dyn ObjectDecoder>) -> Self {
        let channels = layout.channel_count();
        Bridge {
            layout, decoder, placement: None, placement_generation: -1,
            limiter: PeakLimiter::new(SAMPLE_RATE),
            output: vec![vec![0.0; ENCODE_CHUNK_FRAMES * 4]; channels], pending_frames: 0,
            splitter: None, gain_snapshot: GainSnapshot::default(),
            origin_frame: None, encoder_start_frame: None, encoder_frames_in: 0,
            next_expected_input_offset: None, drained_at_eof: false,
            decoder_self_resets_seen: 0, reanchor_pending: false, ready: Vec::new(), errors: 0,
        }
    }

    /// Everything packed since the last call.
    pub fn take(&mut self) -> Vec<PcmChunk> { std::mem::take(&mut self.ready) }

    /// `feed(packet:)`. `pts48` is the packet's PTS in 48 kHz frames (None: unset).
    pub fn feed(&mut self, data: &[u8], pts48: Option<i64>) {
        if data.is_empty() { return; }
        if let Err(e) = self.decoder.push(data) {
            self.errors += 1;
            let _ = &e; trace::log(|| "bridge push failed".into());
            self.note_decoder_self_reset();
            return;
        }
        if self.origin_frame.is_none() {
            if let Some(ts) = pts48 { self.origin_frame = Some(ts); }
        }
        let r: anyhow::Result<()> = (|| {
            while let Some(block) = self.decoder.next_block()? { self.render_and_encode(block)?; }
            Ok(())
        })();
        if let Err(e) = r {
            self.errors += 1;
            let _ = &e; trace::log(|| "bridge decode failed".into());
            self.note_decoder_self_reset();
        }
    }

    fn note_decoder_self_reset(&mut self) {
        if self.decoder.self_reset_count() == self.decoder_self_resets_seen { return; }
        self.decoder_self_resets_seen = self.decoder.self_reset_count();
        self.origin_frame = None;
        self.next_expected_input_offset = None;
        self.reanchor_pending = self.encoder_start_frame.is_some();
    }

    /// `flush()`: end of input.
    pub fn flush(&mut self) {
        if self.drained_at_eof { return; }
        self.drained_at_eof = true;
        self.render_held_blocks();
        self.drain_splitter();
        self.encode_pending();
    }

    /// `startSegment()`: a seek. Everything restarts from the next packet.
    pub fn start_segment(&mut self) {
        self.decoder.reset();
        if let Some(p) = &mut self.placement { p.reset(); }
        if let Some(s) = &mut self.splitter { s.reset(); }
        self.ready.clear();
        self.limiter.reset();
        self.pending_frames = 0;
        self.origin_frame = None;
        self.encoder_start_frame = None;
        self.encoder_frames_in = 0;
        self.next_expected_input_offset = None;
        self.drained_at_eof = false;
        self.decoder_self_resets_seen = self.decoder.self_reset_count();
        self.reanchor_pending = false;
    }

    fn render_held_blocks(&mut self) {
        self.decoder.release_held_blocks();
        let r: anyhow::Result<()> = (|| {
            while let Some(block) = self.decoder.next_block()? { self.render_and_encode(block)?; }
            Ok(())
        })();
        if r.is_err() { trace::log(|| "bridge drain of held blocks failed".into()); }
    }

    fn held_back(&self) -> i64 { self.splitter.as_ref().map(|s| s.backlog() as i64).unwrap_or(0) }

    fn ensure_capacity(&mut self, frames: usize) {
        let cap = self.output[0].len();
        if frames <= cap { return; }
        let grown = frames.max(cap * 2);
        for p in self.output.iter_mut() { p.resize(grown, 0.0); }
    }

    fn render_and_encode(&mut self, block: DecodedBlock) -> anyhow::Result<()> {
        if block.sample_rate != SAMPLE_RATE { anyhow::bail!("SpatialAudioBridge: object audio at {} Hz (48 kHz only)", block.sample_rate); }
        if block.frame_count == 0 { return Ok(()); }
        let rebuilt = self.placement.is_none() || block.configuration_generation != self.placement_generation;
        if rebuilt {
            trace::log(|| format!("bridge placement {} gen={} roles={}", if self.placement.is_none() { "built" } else { "rebuilt" }, block.configuration_generation, block.roles.len()));
            self.placement = Some(Placement::new(self.layout, block.roles.clone()));
            self.placement_generation = block.configuration_generation;
        }
        if self.encoder_start_frame.is_none() {
            let s = self.origin_frame.unwrap_or(0) + block.input_frame_offset;
            trace::log(|| format!("bridge anchor {s}"));
            self.encoder_start_frame = Some(s);
        } else if self.reanchor_pending {
            self.reanchor_pending = false;
            let start = self.encoder_start_frame.unwrap();
            let target = self.origin_frame.unwrap_or(start + self.encoder_frames_in + self.pending_frames as i64 + self.held_back()) + block.input_frame_offset;
            self.place(target);
        } else if let Some(expected) = self.next_expected_input_offset {
            if block.input_frame_offset > expected {
                let start = self.encoder_start_frame.unwrap();
                let end = start + self.encoder_frames_in + self.pending_frames as i64 + self.held_back();
                self.place(end + (block.input_frame_offset - expected));
            }
        }
        self.next_expected_input_offset = Some(block.input_frame_offset + block.frame_count as i64);

        self.ensure_capacity(self.pending_frames + block.frame_count);
        if let Some(bed) = &block.bed {
            let rebuild = match &self.splitter { Some(s) => s.bed_roles != bed.roles || s.folds != bed.folds, None => true };
            if rebuild {
                self.drain_splitter();
                self.ensure_capacity(self.pending_frames + block.frame_count);
                trace::log(|| format!("bridge splitter built bed={} folds={}", bed.roles.len(), bed.folds.len()));
                self.splitter = Some(BedRegression::new(self.layout, bed.roles.clone(), bed.folds.clone()));
            }
            let placement = self.placement.as_mut().unwrap();
            placement.apply(&block.updates);
            placement.snapshot(&mut self.gain_snapshot);
            let splitter = self.splitter.as_mut().unwrap();
            splitter.set_gains(&self.gain_snapshot);
            let pf = self.pending_frames;
            self.pending_frames += splitter.process(Some(&block.planes), Some(&bed.planes), block.frame_count, &mut self.output, pf);
        } else if self.splitter.is_some() {
            self.placement.as_mut().unwrap().apply(&block.updates);
            let pf = self.pending_frames;
            self.pending_frames += self.splitter.as_mut().unwrap().process(None, None, block.frame_count, &mut self.output, pf);
        } else {
            trace::log(|| "bridge block without bed: silence".into());
            self.placement.as_mut().unwrap().apply(&block.updates);
            let pf = self.pending_frames;
            for p in self.output.iter_mut() { p[pf..pf + block.frame_count].fill(0.0); }
            self.pending_frames += block.frame_count;
        }
        if self.pending_frames >= ENCODE_CHUNK_FRAMES { self.encode_pending(); }
        Ok(())
    }

    fn place(&mut self, target: i64) {
        let Some(start) = self.encoder_start_frame else { return };
        let end = start + self.encoder_frames_in + self.pending_frames as i64 + self.held_back();
        let gap = target - end;
        if gap == 0 { return; }
        if gap > 0 && gap <= MAX_SILENCE_FILL_FRAMES {
            trace::log(|| format!("bridge silence fill {gap}"));
            self.encode_silence(gap as usize);
            return;
        }
        self.drain_splitter();
        self.encode_pending();
        self.limiter.reset();
        trace::log(|| format!("bridge re-anchor {target} (gap {gap})"));
        self.encoder_start_frame = Some(target);
        self.encoder_frames_in = 0;
    }

    fn encode_silence(&mut self, frames: usize) {
        let mut remaining = frames;
        while remaining > 0 {
            let n = remaining.min(ENCODE_CHUNK_FRAMES.saturating_sub(self.pending_frames));
            if n == 0 { self.encode_pending(); continue; }
            self.ensure_capacity(self.pending_frames + n);
            if let Some(s) = self.splitter.as_mut() {
                let pf = self.pending_frames;
                self.pending_frames += s.process(None, None, n, &mut self.output, pf);
                remaining -= n;
                if self.pending_frames >= ENCODE_CHUNK_FRAMES { self.encode_pending(); }
                continue;
            }
            let pf = self.pending_frames;
            for p in self.output.iter_mut() { p[pf..pf + n].fill(0.0); }
            self.pending_frames += n;
            remaining -= n;
            if self.pending_frames >= ENCODE_CHUNK_FRAMES { self.encode_pending(); }
        }
    }

    fn drain_splitter(&mut self) {
        let Some(backlog) = self.splitter.as_ref().map(|s| s.backlog()) else { return };
        if backlog == 0 { return; }
        self.ensure_capacity(self.pending_frames + backlog);
        let pf = self.pending_frames;
        self.pending_frames += self.splitter.as_mut().unwrap().drain(&mut self.output, pf);
    }

    fn encode_pending(&mut self) {
        if self.pending_frames == 0 { return; }
        let frames = self.pending_frames;
        self.pending_frames = 0;
        let Some(start) = self.encoder_start_frame else { return };
        self.limiter.process(&mut self.output, frames);
        let position = start + self.encoder_frames_in;
        self.ready.push(PcmChunk { position, frames, data: interleave_s24(&self.output, 0, frames) });
        self.encoder_frames_in += frames as i64;
    }
}

/// `PCMBedPacker.interleave`: rounded to 24 bits (schoolbook rounding), clamped to full scale.
pub fn interleave_s24(planes: &[Vec<f32>], offset: usize, frames: usize) -> Vec<u8> {
    let channels = planes.len();
    let mut out = vec![0u8; frames * channels * 3];
    let mut i = 0;
    for f in 0..frames {
        for c in 0..channels {
            let scaled = (planes[c][offset + f] * 8_388_608.0f32).round();
            // Swift: Int32(max(-8_388_608, min(8_388_607, scaled))) on Float
            let lo = if scaled < 8_388_607.0 { scaled } else { 8_388_607.0 };
            let v = (if lo >= -8_388_608.0 { lo } else { -8_388_608.0 }) as i32;
            out[i] = v as u8; out[i + 1] = (v >> 8) as u8; out[i + 2] = (v >> 16) as u8;
            i += 3;
        }
    }
    out
}
