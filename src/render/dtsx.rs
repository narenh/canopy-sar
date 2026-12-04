//! Port of AetherEngine's `DTSXObjectAudioDecoder` over FFmpeg's `dca` decoder with FFmpegBuild's
//! `x_heights` patch: the 7.1 bed as coded plus the four height channels, the heights folded into
//! the bed at the presentation's gain.

use super::decoder::ObjectDecoder;
use super::layout::{Bed, BedFold, DecodedBlock, ElementState, MetadataUpdate, Role, Speaker};
use super::trace;
use crate::ffi::{self, sys};
use anyhow::anyhow;
use std::collections::VecDeque;
use std::ffi::CString;

use sys::AVChannel as C;
const CHANNELS: [(C, Role); 12] = [
    (C::AV_CHAN_FRONT_CENTER, Role::Bed(Speaker::Center)), (C::AV_CHAN_FRONT_LEFT, Role::Bed(Speaker::Left)),
    (C::AV_CHAN_FRONT_RIGHT, Role::Bed(Speaker::Right)), (C::AV_CHAN_SIDE_LEFT, Role::Bed(Speaker::SideLeft)),
    (C::AV_CHAN_SIDE_RIGHT, Role::Bed(Speaker::SideRight)), (C::AV_CHAN_LOW_FREQUENCY, Role::Lfe),
    (C::AV_CHAN_BACK_LEFT, Role::Bed(Speaker::RearLeft)), (C::AV_CHAN_BACK_RIGHT, Role::Bed(Speaker::RearRight)),
    (C::AV_CHAN_TOP_FRONT_LEFT, Role::Bed(Speaker::TopFrontLeft)), (C::AV_CHAN_TOP_FRONT_RIGHT, Role::Bed(Speaker::TopFrontRight)),
    (C::AV_CHAN_TOP_BACK_LEFT, Role::Bed(Speaker::TopRearLeft)), (C::AV_CHAN_TOP_BACK_RIGHT, Role::Bed(Speaker::TopRearRight)),
];
const BED_COUNT: usize = 8;
pub const STANDARD_FOLD_GAIN: f32 = 23170.0 / 32768.0;
const PRIMING_FRAMES: i32 = 2;
const VERDICT_FRAMES: i32 = 8;

fn bed_roles() -> Vec<Role> { CHANNELS[..BED_COUNT].iter().map(|c| c.1).collect() }
fn element_roles() -> Vec<Role> { CHANNELS[BED_COUNT..].iter().map(|c| c.1).collect() }

pub fn folds(gain: f32) -> Vec<BedFold> {
    let roles = element_roles();
    let beds = bed_roles();
    [(Speaker::TopFrontLeft, Speaker::Left), (Speaker::TopFrontRight, Speaker::Right),
     (Speaker::TopRearLeft, Speaker::RearLeft), (Speaker::TopRearRight, Speaker::RearRight)]
        .iter().map(|(h, s)| BedFold {
            element: roles.iter().position(|r| *r == Role::Bed(*h)).unwrap(),
            plane: beds.iter().position(|r| *r == Role::Bed(*s)).unwrap(),
            gain,
        }).collect()
}

/// `foldGain(presentation:)`.
pub fn fold_gain(presentation: i64) -> Option<f32> {
    match presentation { 1 | 0xd1 | 0xd3 => Some(STANDARD_FOLD_GAIN), 0xd0 => Some(1.0), _ => None }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Verdict { Renders(String), Refused(String) }

struct Pending { samples: Vec<f32>, frame_count: usize, input_frame_offset: i64, is_discontinuity: bool, fold_gain: f32 }

pub struct DtsxDecoder {
    ctx: *mut sys::AVCodecContext,
    parser: *mut sys::AVCodecParserContext,
    packet: *mut sys::AVPacket,
    frame: *mut sys::AVFrame,
    pending: VecDeque<Pending>,
    input_frames: i64,
    priming: i32,
    discontinuity: bool,
    nominal_frames: usize,
    frames_without_heights: i32,
}
unsafe impl Send for DtsxDecoder {}

impl Drop for DtsxDecoder {
    fn drop(&mut self) {
        unsafe {
            sys::av_parser_close(self.parser);
            sys::av_packet_free(&mut self.packet);
            sys::av_frame_free(&mut self.frame);
            sys::avcodec_free_context(&mut self.ctx);
        }
    }
}

fn parser_init() -> *mut sys::AVCodecParserContext { unsafe { sys::av_parser_init(sys::AVCodecID::AV_CODEC_ID_DTS as i32) } }

impl DtsxDecoder {
    pub fn new() -> anyhow::Result<Self> {
        unsafe {
            let codec = sys::avcodec_find_decoder(sys::AVCodecID::AV_CODEC_ID_DTS);
            if codec.is_null() { return Err(anyhow!("DTSXObjectAudioDecoder: no dca decoder in this FFmpeg")); }
            let mut ctx = sys::avcodec_alloc_context3(codec);
            let mut options: *mut sys::AVDictionary = std::ptr::null_mut();
            let k = CString::new("x_heights").unwrap(); let v = CString::new("1").unwrap();
            sys::av_dict_set(&mut options, k.as_ptr(), v.as_ptr(), 0);
            let opened = sys::avcodec_open2(ctx, codec, &mut options);
            let unknown = !sys::av_dict_get(options, k.as_ptr(), std::ptr::null(), 0).is_null();
            sys::av_dict_free(&mut options);
            let parser = parser_init();
            let packet = sys::av_packet_alloc();
            let frame = sys::av_frame_alloc();
            if opened < 0 || unknown || parser.is_null() {
                sys::avcodec_free_context(&mut ctx);
                return Err(anyhow!(if unknown { "DTSXObjectAudioDecoder: this FFmpeg cannot decode DTS:X heights (no x_heights option)".to_string() }
                    else { format!("DTSXObjectAudioDecoder: dca decoder did not open ({})", ffi::err_text(opened)) }));
            }
            Ok(DtsxDecoder { ctx, parser, packet, frame, pending: VecDeque::new(), input_frames: 0, priming: PRIMING_FRAMES,
                discontinuity: true, nominal_frames: 512, frames_without_heights: 0 })
        }
    }

    /// `verdict(feeding:)`.
    pub fn verdict(&mut self, bytes: &[u8]) -> Option<Verdict> {
        let mut verdict: Option<Verdict> = None;
        let r = self.parse(Some(bytes), &mut |d: &mut DtsxDecoder| {
            if verdict.is_some() { return Ok(()); }
            let rate = unsafe { (*d.frame).sample_rate };
            if rate != 48_000 { verdict = Some(Verdict::Refused(format!("{rate} Hz"))); return Ok(()); }
            if (8..12).all(|i| d.carries(CHANNELS[i].0)) {
                let p = d.presentation();
                verdict = Some(if fold_gain(p).is_some() { Verdict::Renders("7.1.4".into()) }
                    else { Verdict::Refused(format!("DTS:X in alternate presentation 0x{p:x}, whose height fold is not known, which plays as its 7.1 bed")) });
            } else {
                d.frames_without_heights += 1;
                if d.frames_without_heights >= VERDICT_FRAMES { verdict = Some(Verdict::Refused(d.presentation_text())); }
            }
            Ok(())
        });
        if let Err(e) = r { return Some(Verdict::Refused(e.to_string())); }
        if let Some(v) = &verdict { trace::log(|| format!("dtsx verdict {v:?}")); }
        verdict
    }

    fn parse(&mut self, bytes: Option<&[u8]>, on_frame: &mut dyn FnMut(&mut DtsxDecoder) -> anyhow::Result<()>) -> anyhow::Result<()> {
        let mut data: *const u8 = bytes.map(|b| b.as_ptr()).unwrap_or(std::ptr::null());
        let mut remaining = bytes.map(|b| b.len() as i32).unwrap_or(0);
        loop {
            let mut out: *mut u8 = std::ptr::null_mut();
            let mut out_size: i32 = 0;
            let used = unsafe { sys::av_parser_parse2(self.parser, self.ctx, &mut out, &mut out_size, data, remaining, i64::MIN, i64::MIN, 0) };
            if used < 0 { return Err(anyhow!("DTSXObjectAudioDecoder: parser: {}", ffi::err_text(used))); }
            if !data.is_null() { data = unsafe { data.add(used as usize) }; }
            remaining -= used;
            if !out.is_null() && out_size > 0 {
                self.decode(out, out_size, on_frame)?;
            } else if used == 0 {
                break;
            }
            if remaining <= 0 { break; }
        }
        Ok(())
    }

    fn decode(&mut self, data: *mut u8, size: i32, on_frame: &mut dyn FnMut(&mut DtsxDecoder) -> anyhow::Result<()>) -> anyhow::Result<()> {
        unsafe {
            (*self.packet).data = data;
            (*self.packet).size = size;
            let dur = (*self.parser).duration;
            let parsed_frames = if dur > 0 { dur as usize } else { self.nominal_frames };
            let sent = sys::avcodec_send_packet(self.ctx, self.packet);
            (*self.packet).data = std::ptr::null_mut();
            (*self.packet).size = 0;
            if sent < 0 { self.skip(parsed_frames); return Ok(()); }
            let mut decoded_any = false;
            while sys::avcodec_receive_frame(self.ctx, self.frame) >= 0 {
                decoded_any = true;
                self.nominal_frames = (*self.frame).nb_samples as usize;
                let r = on_frame(self);
                sys::av_frame_unref(self.frame);
                r?;
            }
            if !decoded_any { self.skip(parsed_frames); }
        }
        Ok(())
    }

    fn skip(&mut self, frames: usize) {
        trace::log(|| format!("dtsx skip {} frames at {}", frames, self.input_frames));
        self.input_frames += frames as i64;
        self.discontinuity = true;
    }

    fn take_frame(&mut self) -> anyhow::Result<()> {
        unsafe {
            let f = &*self.frame;
            let frames = f.nb_samples as usize;
            let offset = self.input_frames;
            self.input_frames += frames as i64;
            if frames == 0 { return Ok(()); }
            if self.priming > 0 {
                self.priming -= 1;
                trace::log(|| format!("dtsx priming frame at {offset}"));
                return Ok(());
            }
            if f.sample_rate != 48_000 { return Err(anyhow!("DTSXObjectAudioDecoder: {} Hz frame", f.sample_rate)); }
            let mut samples = vec![0f32; frames * CHANNELS.len()];
            let layout = &f.ch_layout as *const sys::AVChannelLayout;
            for index in 0..f.ch_layout.nb_channels as usize {
                let channel = sys::av_channel_layout_channel_from_index(layout, index as u32);
                let Some(slot) = CHANNELS.iter().position(|c| c.0 == channel) else {
                    return Err(anyhow!("DTSXObjectAudioDecoder: channel {} outside DTS:X's 7.1.4", channel as i32));
                };
                let source = *f.extended_data.add(index);
                if source.is_null() { continue; }
                let target = &mut samples[slot * frames..(slot + 1) * frames];
                match f.format {
                    x if x == sys::AVSampleFormat::AV_SAMPLE_FMT_S32P as i32 => {
                        let input = std::slice::from_raw_parts(source as *const i32, frames);
                        for n in 0..frames { target[n] = input[n] as f32 * (1.0f32 / 2_147_483_648.0f32); }
                    }
                    x if x == sys::AVSampleFormat::AV_SAMPLE_FMT_S16P as i32 => {
                        let input = std::slice::from_raw_parts(source as *const i16, frames);
                        for n in 0..frames { target[n] = input[n] as f32 * (1.0f32 / 32_768.0f32); }
                    }
                    x if x == sys::AVSampleFormat::AV_SAMPLE_FMT_FLTP as i32 => {
                        target.copy_from_slice(std::slice::from_raw_parts(source as *const f32, frames));
                    }
                    other => return Err(anyhow!("DTSXObjectAudioDecoder: sample format {other}")),
                }
            }
            let p = self.presentation();
            let fold = fold_gain(p).unwrap_or(STANDARD_FOLD_GAIN);
            let disc = self.discontinuity;
            trace::log(|| format!("dtsx frame at {offset} n={frames} ch={} pres={p} fold={:x} disc={disc}", f.ch_layout.nb_channels, fold.to_bits()));
            self.pending.push_back(Pending { samples, frame_count: frames, input_frame_offset: offset, is_discontinuity: disc, fold_gain: fold });
            self.discontinuity = false;
        }
        Ok(())
    }

    fn carries(&self, channel: C) -> bool {
        unsafe { sys::av_channel_layout_index_from_channel(&(*self.frame).ch_layout, channel) >= 0 }
    }

    fn presentation(&self) -> i64 {
        let mut value: i64 = 1;
        let name = CString::new("x_presentation").unwrap();
        if unsafe { sys::av_opt_get_int((*self.ctx).priv_data, name.as_ptr(), 0, &mut value) } >= 0 { value } else { 1 }
    }

    fn presentation_text(&self) -> String {
        let profile = unsafe { (*self.ctx).profile };
        let nb = unsafe { (*self.frame).ch_layout.nb_channels };
        if profile == sys::AV_PROFILE_DTS_HD_MA_X_IMAX as i32 { "DTS:X in an alternate presentation without heights, which plays as its 7.1 bed".into() }
        else if profile == sys::AV_PROFILE_DTS_HD_MA_X as i32 { "DTS:X whose heights did not decode".into() }
        else { format!("no DTS:X extension in the standard presentation, {nb} channels") }
    }

    fn state_for(role: Role) -> ElementState {
        if let Role::Bed(s) = role { ElementState { position: s.position(), gain: 1.0 } } else { ElementState { gain: 1.0, ..Default::default() } }
    }
}

impl ObjectDecoder for DtsxDecoder {
    fn push(&mut self, bytes: &[u8]) -> anyhow::Result<()> {
        self.parse(Some(bytes), &mut |d: &mut DtsxDecoder| d.take_frame())
    }

    fn next_block(&mut self) -> anyhow::Result<Option<DecodedBlock>> {
        let Some(block) = self.pending.pop_front() else { return Ok(None) };
        let n = block.frame_count;
        let mut planes = Vec::with_capacity(4);
        let mut bed_planes = Vec::with_capacity(BED_COUNT);
        for c in 0..CHANNELS.len() {
            let plane = block.samples[c * n..(c + 1) * n].to_vec();
            if c < BED_COUNT { bed_planes.push(plane) } else { planes.push(plane) }
        }
        let roles = element_roles();
        let mut updates = Vec::new();
        if block.is_discontinuity {
            updates.push(MetadataUpdate { frame_offset: 0, states: roles.iter().map(|r| Some(Self::state_for(*r))).collect() });
        }
        Ok(Some(DecodedBlock {
            sample_rate: 48_000, frame_count: n, input_frame_offset: block.input_frame_offset,
            configuration_generation: 1, is_discontinuity: block.is_discontinuity,
            roles, planes, updates,
            bed: Some(Bed { roles: bed_roles(), planes: bed_planes, folds: folds(if block.fold_gain == 1.0 { 1.0 } else { STANDARD_FOLD_GAIN }) }),
        }))
    }

    fn reset(&mut self) {
        self.pending.clear();
        unsafe {
            sys::avcodec_flush_buffers(self.ctx);
            sys::av_parser_close(self.parser);
        }
        self.parser = parser_init();
        self.input_frames = 0;
        self.priming = PRIMING_FRAMES;
        self.discontinuity = true;
        self.frames_without_heights = 0;
    }

    fn release_held_blocks(&mut self) {
        let _ = self.parse(None, &mut |d: &mut DtsxDecoder| d.take_frame());
        unsafe { sys::av_parser_close(self.parser) };
        self.parser = parser_init();
    }
}
